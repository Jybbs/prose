//! Commits a rewrite to disk atomically, through a temporary file
//! renamed over the target with its mode kept.

use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use same_file::Handle;
use tempfile::NamedTempFile;

/// Keep the original open so a replacement cannot reuse its file ID.
/// The bytes here are the raw input, including a notebook's JSON.
pub(super) struct Original {
    handle: Handle,
    bytes: Vec<u8>,
    target: PathBuf,
}

impl Original {
    pub(super) fn read(path: &Path) -> io::Result<Self> {
        let target = fs_err::canonicalize(path)?;
        let mut file = fs_err::File::open(&target)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(Self {
            handle: Handle::from_file(file.into_file())?,
            bytes,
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

    pub(super) fn write_atomic(&self, path: &Path, contents: &str) -> io::Result<()> {
        let conflict = || {
            io::Error::other(format!(
                "{} changed during formatting, refusing to overwrite it",
                path.display()
            ))
        };
        let mut temp = NamedTempFile::new_in(self.target.parent().unwrap_or(&self.target))?;
        temp.write_all(contents.as_bytes())?;
        let file = fs_err::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.target)
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => conflict(),
                _ => error,
            })?;
        let mut current = Handle::from_file(file.into_file())?;
        if current != self.handle {
            return Err(conflict());
        }
        // Serialize competing formatters on the original inode. An editor
        // can save either in place or by replacing the path altogether.
        current.as_file().try_lock().map_err(|_| conflict())?;
        let permissions = current.as_file().metadata()?.permissions();
        if permissions.readonly() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is read-only", path.display()),
            ));
        }
        temp.as_file().set_permissions(permissions)?;
        let mut bytes = Vec::with_capacity(self.bytes.len());
        current
            .as_file_mut()
            .take(self.bytes.len() as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes != self.bytes
            || fs_err::canonicalize(path).as_ref().ok() != Some(&self.target)
            || Handle::from_path(&self.target).as_ref().ok() != Some(&self.handle)
        {
            return Err(conflict());
        }
        temp.persist(&self.target).map_err(|e| e.error)?;
        Ok(())
    }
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
