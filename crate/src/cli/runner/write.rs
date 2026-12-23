//! Commits a rewrite to disk atomically, through a temporary file
//! renamed over the target with its mode kept.

use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;

/// Names the file a handle opened. Unix keeps the handle open, so no
/// replacement can reuse the inode while it is compared.
#[cfg(not(windows))]
type Identity = same_file::Handle;

/// Names the file a handle opened by its volume and file index. The
/// handle closes here, because Windows denies a rename over a file that
/// any handle holds open.
#[cfg(windows)]
type Identity = (u64, u64);

/// The file as first read. The bytes are the raw input, including a
/// notebook's JSON.
pub(super) struct Original {
    bytes: Vec<u8>,
    identity: Identity,
    target: PathBuf,
}

impl Original {
    pub(super) fn read(path: &Path) -> io::Result<Self> {
        let target = fs_err::canonicalize(path)?;
        let mut file = fs_err::File::open(&target)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Self {
            bytes,
            identity: identify(file.into_file())?,
            target,
        })
    }

    pub(super) fn input(path: &Path, write_back: bool) -> io::Result<(Vec<u8>, Option<Self>)> {
        if write_back {
            let original = Self::read(path)?;
            Ok((original.bytes.clone(), Some(original)))
        } else {
            Ok((fs_err::read(path)?, None))
        }
    }

    /// Lands `contents` over the file as first read, refusing where the
    /// file changed since, unless it already holds `contents`, as it
    /// does once another path naming it has been written.
    pub(super) fn write_atomic(&self, path: &Path, contents: &str) -> io::Result<()> {
        let conflict = || {
            if fs_err::read(path).is_ok_and(|now| now == contents.as_bytes()) {
                return Ok(());
            }
            Err(io::Error::other(format!(
                "{} changed during formatting, refusing to overwrite it",
                path.display()
            )))
        };
        let mut temp = NamedTempFile::new_in(self.target.parent().unwrap_or(&self.target))?;
        temp.write_all(contents.as_bytes())?;
        // Opening for writing runs the permission check a direct write makes.
        let mut current = match fs_err::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.target)
        {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return conflict(),
            opened => opened?,
        };
        let permissions = current.metadata()?.permissions();
        let mut bytes = Vec::with_capacity(self.bytes.len());
        (&mut current)
            .take(self.bytes.len() as u64 + 1)
            .read_to_end(&mut bytes)?;
        if identify(current.into_file())? != self.identity {
            return conflict();
        }
        if permissions.readonly() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is read-only", path.display()),
            ));
        }
        temp.as_file().set_permissions(permissions)?;
        if bytes != self.bytes
            || fs_err::canonicalize(path).as_ref().ok() != Some(&self.target)
            || fs_err::File::open(&self.target)
                .and_then(|file| identify(file.into_file()))
                .ok()
                .as_ref()
                != Some(&self.identity)
        {
            return conflict();
        }
        temp.persist(&self.target).map_err(|e| e.error)?;
        Ok(())
    }
}

#[cfg(not(windows))]
fn identify(file: File) -> io::Result<Identity> {
    same_file::Handle::from_file(file)
}

#[cfg(windows)]
fn identify(file: File) -> io::Result<Identity> {
    let info = winapi_util::file::information(&file)?;
    Ok((info.volume_serial_number(), info.file_index()))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::assert_matches;

    use tempfile::TempDir;

    use super::*;

    #[cfg(unix)]
    #[test]
    fn write_atomic_holds_the_original_where_no_temporary_can_land() {
        use std::{fs::Permissions, os::unix::fs::PermissionsExt};

        let dir = TempDir::new().expect("a temporary directory");
        let file = dir.path().join("t.py");
        fs_err::write(&file, "x = 1\n").expect("seeds the file");
        fs_err::set_permissions(dir.path(), Permissions::from_mode(0o500)).expect("seals the dir");

        let result = Original::read(&file)
            .expect("original")
            .write_atomic(&file, "y = 2\n");

        fs_err::set_permissions(dir.path(), Permissions::from_mode(0o700))
            .expect("reopens the dir");
        assert_matches!(result, Err(_));
        assert_eq!(fs_err::read_to_string(&file).expect("reads"), "x = 1\n");
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_keeps_the_targets_mode() {
        use std::{fs::Permissions, os::unix::fs::PermissionsExt};

        let dir = TempDir::new().expect("a temporary directory");
        let file = dir.path().join("t.py");
        fs_err::write(&file, "x = 1\n").expect("seeds the file");
        fs_err::set_permissions(&file, Permissions::from_mode(0o755)).expect("sets the mode");

        Original::read(&file)
            .expect("original")
            .write_atomic(&file, "y = 2\n")
            .expect("writes the file");

        let mode = fs_err::metadata(&file)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(fs_err::read_to_string(&file).expect("reads"), "y = 2\n");
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_rewrites_through_a_symlink_leaving_the_link() {
        let dir = TempDir::new().expect("a temporary directory");
        let target = dir.path().join("real.py");
        let link = dir.path().join("link.py");
        fs_err::write(&target, "x = 1\n").expect("seeds the target");
        std::os::unix::fs::symlink(&target, &link).expect("links to the target");

        Original::read(&link)
            .expect("original")
            .write_atomic(&link, "y = 2\n")
            .expect("writes the file");

        assert!(link.is_symlink());
        assert_eq!(fs_err::read_to_string(&target).expect("reads"), "y = 2\n");
    }

    #[test]
    fn intervening_edits_and_identical_replacements_both_conflict() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("input.ipynb");
        for replace in [true, false] {
            fs_err::write(&path, "original").expect("seed");
            let original = Original::read(&path).expect("read");
            if replace {
                let mut next = NamedTempFile::new_in(dir.path()).expect("new");
                next.write_all(b"original").expect("copy");
                next.persist(&path).expect("editor save");
            } else {
                fs_err::write(&path, "editor!!").expect("editor save");
            }
            let err = original
                .write_atomic(&path, "formatter")
                .expect_err("conflict");
            assert!(err.to_string().contains("changed during formatting"));
            assert_eq!(
                fs_err::read_to_string(&path).expect("read"),
                if replace { "original" } else { "editor!!" }
            );
            assert_eq!(fs_err::read_dir(dir.path()).expect("dir").count(), 1);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_lock_held_on_the_target_does_not_refuse_the_rewrite() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("t.py");
        fs_err::write(&path, "before").expect("seed");
        let original = Original::read(&path).expect("read");
        let held = File::open(&path).expect("open");
        held.lock().expect("lock");
        original.write_atomic(&path, "after").expect("writes");
        assert_eq!(fs_err::read(&path).expect("read"), b"after");
    }

    #[cfg(unix)]
    #[test]
    fn hard_linked_paths_formatted_at_once_are_both_written() {
        let dir = TempDir::new().expect("tempdir");
        let paths = ["one.py", "two.py"].map(|name| dir.path().join(name));
        for _ in 0..256 {
            for path in &paths {
                let _ = fs_err::remove_file(path);
            }
            fs_err::write(&paths[0], "before").expect("seed");
            fs_err::hard_link(&paths[0], &paths[1]).expect("link");
            let start = std::sync::Barrier::new(paths.len());
            std::thread::scope(|scope| {
                let writes = paths.each_ref().map(|path| {
                    let original = Original::read(path).expect("read");
                    let start = &start;
                    scope.spawn(move || {
                        start.wait();
                        original.write_atomic(path, "after")
                    })
                });
                for write in writes {
                    write.join().expect("thread").expect("writes");
                }
            });
            for path in &paths {
                assert_eq!(fs_err::read(path).expect("read"), b"after");
            }
        }
    }

    #[test]
    fn a_second_read_of_a_file_already_written_does_not_conflict() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("t.py");
        fs_err::write(&path, "before").expect("seed");
        let originals = [(); 2].map(|()| Original::read(&path).expect("read"));
        for original in originals {
            original.write_atomic(&path, "after").expect("writes");
        }
        assert_eq!(fs_err::read(&path).expect("read"), b"after");
        assert_eq!(fs_err::read_dir(dir.path()).expect("dir").count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn retargeted_link_does_not_overwrite_either_file() {
        let dir = TempDir::new().expect("tempdir");
        let [one, two, link] = ["one.py", "two.py", "link.py"].map(|name| dir.path().join(name));
        for file in [&one, &two] {
            fs_err::write(file, "before").expect("seed");
        }
        std::os::unix::fs::symlink(&one, &link).expect("link");
        let original = Original::read(&link).expect("read");
        fs_err::remove_file(&link).expect("unlink");
        std::os::unix::fs::symlink(&two, &link).expect("link");
        assert!(original.write_atomic(&link, "after").is_err());
        for file in [&one, &two] {
            assert_eq!(fs_err::read(file).expect("read"), b"before");
        }
    }
}
