//! Per-document `[tool.prose]` resolution. Each document draws its config
//! from the nearest ancestor project, falling back to its own PEP 723
//! `# /// script` block when no project governs it, then layers any
//! matching per-pattern overrides. With a `didChangeWatchedFiles` watcher
//! registered, each directory's project source is memoized and cleared on
//! a watched change. Without one, resolution re-walks on every call.

use std::{
    collections::hash_map::Entry,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::Context;
use lsp_server::{RequestId, Response};
use lsp_types::Uri;
use rustc_hash::FxHashMap;

use super::conversion;
use crate::config::{Config, ConfigSource, NoticeDedup, holding_dir};

const REGISTRATION_TIMEOUT: Duration = Duration::from_secs(10);

/// Only an acknowledged watcher can invalidate cached directory reads.
#[derive(Default)]
pub(super) struct ConfigCache {
    by_dir: FxHashMap<PathBuf, Option<ConfigSource>>,
    enabled: bool,
    pending: Option<(RequestId, Instant)>,
}

impl ConfigCache {
    pub(super) fn new(registration: Option<RequestId>) -> Self {
        Self {
            pending: registration.map(|id| (id, Instant::now() + REGISTRATION_TIMEOUT)),
            ..Self::default()
        }
    }

    /// No timer thread is needed while waiting uncached. A late answer,
    /// like a rejection, consumes the registration without enabling it.
    pub(super) fn answered(&mut self, response: &Response) {
        let Some((id, deadline)) = &self.pending else {
            return;
        };
        if response.id != *id {
            return;
        }
        self.enabled = Instant::now() < *deadline
            && matches!(&response.response_result, Ok(value) if value.is_null());
        self.pending = None;
        self.clear();
    }

    pub(super) fn clear(&mut self) {
        self.by_dir.clear();
    }

    /// A missing project allows a script block or defaults. A project or
    /// script that cannot be read leaves no safe configuration to format with.
    pub(super) fn resolve(&mut self, uri: &Uri, text: &str) -> anyhow::Result<Config> {
        let Some(path) = conversion::to_path(uri) else {
            anyhow::ensure!(
                !crate::file_uri::is_file(uri),
                "Unsupported file URI: {}",
                uri.as_str()
            );
            return Ok(Config::default());
        };
        let dir = holding_dir(&path);
        let notices = NoticeDedup::default();
        let discover = || {
            ConfigSource::discover(dir, &notices)
                .with_context(|| format!("Cannot load configuration for {}", path.display()))
        };
        let fresh;
        let project: &Option<ConfigSource> = if self.enabled {
            match self.by_dir.entry(dir.to_path_buf()) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(discover()?),
            }
        } else {
            fresh = discover()?;
            &fresh
        };
        if let Some(source) = project {
            return Ok(source.effective_config(&path));
        }
        let script = ConfigSource::from_script(&path, text.as_bytes(), &notices)
            .with_context(|| format!("Cannot load embedded configuration in {}", path.display()))?;
        Ok(script.map_or_else(Config::default, |source| source.effective_config(&path)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    use crate::{
        file_uri,
        server::uri,
        testing::{line_length, write_prose_toml, write_pyproject},
    };

    const SCRIPT: &str = "# /// script\n# [tool.prose]\n# code-line-length = 200\n# ///\nx = 1\n";

    fn watched() -> ConfigCache {
        let id = RequestId::from(1);
        let mut cache = ConfigCache::new(Some(id.clone()));
        cache.answered(&Response::new_ok(id, ()));
        cache
    }

    fn doc_uri(path: &Path) -> Uri {
        uri(&file_uri::from_path(&path.display().to_string()))
    }

    #[test]
    fn broken_config_returns_the_parse_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_prose_toml(dir.path(), "code-line-length = = oops\n");
        let file = doc_uri(&dir.path().join("mod.py"));

        let mut cache = watched();

        let error = cache.resolve(&file, "x = 1\n").expect_err("malformed TOML");
        assert!(format!("{error:#}").contains("code-line-length"));
    }

    #[test]
    fn disabled_cache_re_reads_on_each_resolve() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_prose_toml(dir.path(), "code-line-length = 100\n");
        let file = doc_uri(&dir.path().join("mod.py"));

        let mut cache = ConfigCache::default();
        assert_eq!(
            line_length(&cache.resolve(&file, "x = 1\n").expect("config")),
            Some(100)
        );

        write_prose_toml(dir.path(), "code-line-length = 80\n");
        assert_eq!(
            line_length(&cache.resolve(&file, "x = 1\n").expect("config")),
            Some(80),
            "fresh each call"
        );
    }

    #[test]
    fn enabled_cache_is_stale_until_cleared() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_prose_toml(dir.path(), "code-line-length = 100\n");
        let file = doc_uri(&dir.path().join("mod.py"));

        let mut cache = watched();
        assert_eq!(
            line_length(&cache.resolve(&file, "x = 1\n").expect("config")),
            Some(100)
        );

        write_prose_toml(dir.path(), "code-line-length = 80\n");
        assert_eq!(
            line_length(&cache.resolve(&file, "x = 1\n").expect("config")),
            Some(100),
            "stale until cleared",
        );
        cache.clear();
        assert_eq!(
            line_length(&cache.resolve(&file, "x = 1\n").expect("config")),
            Some(80)
        );
    }

    #[test]
    fn resolve_applies_a_matching_override() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_pyproject(
            dir.path(),
            "[tool.prose]\ncode-line-length = 88\n\n[[tool.prose.overrides]]\npaths = [\"gen/**\"]\ncode-line-length = 200\n",
        );
        let generated = doc_uri(&dir.path().join("gen/x.py"));
        let plain = doc_uri(&dir.path().join("src/x.py"));

        let mut cache = watched();

        assert_eq!(
            line_length(&cache.resolve(&generated, "x = 1\n").expect("config")),
            Some(200)
        );
        assert_eq!(
            line_length(&cache.resolve(&plain, "x = 1\n").expect("config")),
            Some(88)
        );
    }

    #[test]
    fn resolve_falls_back_for_a_bare_document_without_a_block() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = doc_uri(&dir.path().join("scratch.py"));

        let mut cache = watched();

        assert_eq!(
            line_length(&cache.resolve(&file, "x = 1\n").expect("config")),
            line_length(&Config::default()),
        );
    }

    #[test]
    fn resolve_falls_back_to_default_for_unsaved_buffer() {
        let mut cache = watched();
        let resolved = cache
            .resolve(&uri("untitled:Untitled-1"), "x = 1\n")
            .expect("config");
        assert_eq!(
            resolved.code_line_length,
            Config::default().code_line_length
        );
    }

    #[test]
    fn resolve_rejects_a_broken_script_block() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = doc_uri(&dir.path().join("run.py"));
        let broken = "# /// script\n# [tool.prose\n# ///\nx = 1\n";

        let mut cache = watched();

        assert!(cache.resolve(&file, broken).is_err());
    }

    #[test]
    fn resolve_ignores_the_block_of_a_project_document() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_pyproject(dir.path(), "[tool.prose]\ncode-line-length = 88\n");
        let file = doc_uri(&dir.path().join("run.py"));

        let mut cache = watched();

        assert_eq!(
            line_length(&cache.resolve(&file, SCRIPT).expect("config")),
            Some(88)
        );
    }

    #[test]
    fn resolve_reads_a_standalone_scripts_block() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = doc_uri(&dir.path().join("run.py"));

        let mut cache = watched();

        assert_eq!(
            line_length(&cache.resolve(&file, SCRIPT).expect("config")),
            Some(200)
        );
    }

    #[test]
    fn resolve_reads_config_for_an_on_disk_document() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_prose_toml(dir.path(), "code-line-length = 100\n");
        let doc = dir.path().join("mod.py");
        fs_err::write(&doc, "x = 1\n").expect("writes");
        let file = doc_uri(&doc);

        let mut cache = watched();

        assert_eq!(
            line_length(&cache.resolve(&file, "x = 1\n").expect("config")),
            Some(100)
        );
    }

    #[test]
    fn resolve_reads_prose_toml_beside_the_document() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_prose_toml(dir.path(), "code-line-length = 100\n");
        let file = doc_uri(&dir.path().join("mod.py"));

        let mut cache = watched();

        assert_eq!(
            line_length(&cache.resolve(&file, "x = 1\n").expect("config")),
            Some(100)
        );
    }

    #[test]
    fn sibling_documents_share_one_resolution() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_prose_toml(dir.path(), "code-line-length = 100\n");
        let first = doc_uri(&dir.path().join("a.py"));
        let second = doc_uri(&dir.path().join("b.py"));

        let mut cache = watched();
        assert_eq!(
            line_length(&cache.resolve(&first, "x = 1\n").expect("config")),
            Some(100)
        );

        write_prose_toml(dir.path(), "code-line-length = 80\n");
        assert_eq!(
            line_length(&cache.resolve(&second, "x = 1\n").expect("config")),
            Some(100),
            "sibling serves the memoized entry",
        );
    }

    #[test]
    fn only_a_timely_matching_success_enables_caching() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = doc_uri(&dir.path().join("file.py"));
        let id = RequestId::from(1);
        let accepted = Response::new_ok(id.clone(), ());
        let mut cache = ConfigCache::new(Some(id.clone()));
        let read =
            |cache: &mut ConfigCache| line_length(&cache.resolve(&file, "").expect("config"));
        write_prose_toml(dir.path(), "code-line-length = 80");
        assert_eq!(read(&mut cache), Some(80));
        cache.answered(&Response::new_ok(RequestId::from(2), ()));
        write_prose_toml(dir.path(), "code-line-length = 90");
        assert_eq!(read(&mut cache), Some(90));
        write_prose_toml(dir.path(), "code-line-length = 100");
        cache.answered(&accepted);
        assert_eq!(read(&mut cache), Some(100));
        write_prose_toml(dir.path(), "code-line-length = 110");
        assert_eq!(read(&mut cache), Some(100));

        let mut refused = ConfigCache::new(Some(id.clone()));
        refused.answered(&Response::new_err(id.clone(), -32601, "unsupported".into()));
        let mut expired = ConfigCache {
            pending: Some((id, Instant::now())),
            ..Default::default()
        };
        for cache in [&mut refused, &mut expired] {
            cache.answered(&accepted);
            write_prose_toml(dir.path(), "code-line-length = 80");
            assert_eq!(read(cache), Some(80));
            write_prose_toml(dir.path(), "code-line-length = 90");
            assert_eq!(read(cache), Some(90));
        }
    }
}
