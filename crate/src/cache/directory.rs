//! Operations on immediate cache children. On Unix every lookup and
//! mutation is relative to an open directory, even if its name changes.

use std::{
    fs::{File, Metadata},
    hash::{BuildHasher, RandomState},
    io::{self, Write},
    path::{Path, PathBuf},
};

#[cfg(unix)]
use rustix::fs::{self, AtFlags, FileType, Mode, OFlags};

use super::sizes::Stat;

/// What a listing carries beside a child's name, which is its inode.
#[cfg(unix)]
pub(super) type Listed = u64;

/// What a listing carries beside a child's name, which is its metadata
/// where it is a regular file.
#[cfg(not(unix))]
pub(super) type Listed = Option<Stat>;

/// What a cache file is opened to do.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Access {
    Append,
    Create,
    Read,
    ReadWrite,
}

#[derive(Debug)]
pub(super) struct Directory {
    #[cfg(unix)]
    handle: File,
    pub(super) path: PathBuf,
}

impl Directory {
    pub(super) fn open(path: PathBuf) -> io::Result<Self> {
        check_directory(&path)?;
        #[cfg(unix)]
        let handle = fs::open(&path, DIRECTORY, Mode::empty())
            .map_err(|error| named(&path, error))?
            .into();
        Ok(Self {
            #[cfg(unix)]
            handle,
            path,
        })
    }

    pub(super) fn child(&self, name: &str) -> io::Result<Self> {
        let path = self.path.join(name);
        #[cfg(unix)]
        {
            let handle = fs::openat(&self.handle, name, DIRECTORY, Mode::empty())
                .map_err(|error| named(&path, error))?
                .into();
            Ok(Self { handle, path })
        }
        #[cfg(not(unix))]
        {
            Self::open(path)
        }
    }

    pub(super) fn create_dir(&self, name: &str) -> io::Result<()> {
        #[cfg(unix)]
        return fs::mkdirat(&self.handle, name, Mode::RWXU)
            .map_err(|error| named(&self.path.join(name), error));
        #[cfg(not(unix))]
        fs_err::create_dir(self.path.join(name))
    }

    pub(super) fn remove_dir(&self, name: &str) -> io::Result<()> {
        #[cfg(unix)]
        return Ok(fs::unlinkat(&self.handle, name, AtFlags::REMOVEDIR)?);
        #[cfg(not(unix))]
        fs_err::remove_dir(self.path.join(name))
    }

    pub(super) fn metadata(&self) -> io::Result<Metadata> {
        #[cfg(unix)]
        return self.handle.metadata();
        #[cfg(not(unix))]
        check_directory(&self.path)
    }

    pub(super) fn names(&self) -> io::Result<Vec<String>> {
        Ok(self.listed()?.into_iter().map(|(name, _)| name).collect())
    }

    /// Lists each child's name beside what the listing itself carries,
    /// opening no child.
    pub(super) fn listed(&self) -> io::Result<Vec<(String, Listed)>> {
        #[cfg(unix)]
        {
            let mut children = Vec::new();
            for entry in fs::Dir::read_from(&self.handle)? {
                let entry = entry?;
                let name = entry.file_name().to_bytes();
                if name != b"." && name != b".." {
                    children.push((String::from_utf8_lossy(name).into_owned(), entry.ino()));
                }
            }
            Ok(children)
        }
        #[cfg(not(unix))]
        {
            check_directory(&self.path)?;
            fs_err::read_dir(&self.path)?
                .map(|entry| {
                    let entry = entry?;
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let meta = entry.metadata()?;
                    let regular = meta.is_file() && !linked(&meta);
                    Ok((name, regular.then(|| meta.try_into()).transpose()?))
                })
                .collect()
        }
    }

    /// Reads the metadata of the file under `name`, failing where it is
    /// not a regular file with a single link. On Unix the read opens no
    /// file.
    pub(super) fn stat(&self, name: &str) -> io::Result<Stat> {
        #[cfg(unix)]
        return regular(fs::statat(&self.handle, name, AtFlags::SYMLINK_NOFOLLOW)?);
        #[cfg(not(unix))]
        Stat::of(&self.file(name)?)
    }

    pub(super) fn file(&self, name: &str) -> io::Result<File> {
        self.open_file(name, Access::Read)
    }

    pub(super) fn read_write(&self, name: &str) -> io::Result<File> {
        self.open_file(name, Access::ReadWrite)
    }

    pub(super) fn create(&self, name: &str) -> io::Result<File> {
        self.open_file(name, Access::Create)
    }

    pub(super) fn append(&self, name: &str) -> io::Result<File> {
        self.open_file(name, Access::Append)
    }

    fn open_file(&self, name: &str, access: Access) -> io::Result<File> {
        #[cfg(unix)]
        let file = {
            let flags = match access {
                Access::Append => OFlags::APPEND | OFlags::WRONLY,
                Access::Create => OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY,
                Access::Read => OFlags::RDONLY,
                Access::ReadWrite => OFlags::RDWR,
            };
            File::from(
                fs::openat(
                    &self.handle,
                    name,
                    flags | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
                    Mode::RUSR | Mode::WUSR,
                )
                .map_err(|error| named(&self.path.join(name), error))?,
            )
        };
        #[cfg(not(unix))]
        let file = {
            check_directory(&self.path)?;
            let mut options = std::fs::OpenOptions::new();
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x00200000;
                options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
            }
            options
                .read(access != Access::Create)
                .write(matches!(access, Access::Create | Access::ReadWrite))
                .append(access == Access::Append)
                .create_new(access == Access::Create)
                .open(self.path.join(name))
                .map_err(|error| named(&self.path.join(name), error))?
        };
        #[cfg(unix)]
        regular(fs::fstat(&file)?)?;
        #[cfg(not(unix))]
        {
            let meta = file.metadata()?;
            if !meta.is_file() || linked(&meta) {
                return Err(io::Error::other("expected a regular cache file"));
            }
        }
        #[cfg(windows)]
        if winapi_util::file::information(&file)?.number_of_links() != 1 {
            return Err(io::Error::other("expected a single link to the cache file"));
        }
        Ok(file)
    }

    pub(super) fn remove(&self, name: &str) -> io::Result<()> {
        #[cfg(unix)]
        return fs::unlinkat(&self.handle, name, AtFlags::empty())
            .map_err(|error| named(&self.path.join(name), error));
        #[cfg(not(unix))]
        fs_err::remove_file(self.path.join(name))
    }

    /// Creates the child directory `name` holding `file`, built under a
    /// temporary name and renamed into place, so that no reader finds
    /// the directory without the file.
    pub(super) fn publish_dir(&self, name: &str, file: &str, contents: &[u8]) -> io::Result<()> {
        let temp = temporary(name);
        self.create_dir(&temp)?;
        let staged = self.child(&temp)?;
        let result = staged
            .create(file)
            .and_then(|mut handle| handle.write_all(contents))
            .and_then(|()| self.rename_over(&temp, name));
        if result.is_err() {
            let _ = staged.remove(file);
            let _ = self.remove_dir(&temp);
        }
        result
    }

    /// Publish only completed files, returning what `write` does. An
    /// existing child must itself be an ordinary file, including when it
    /// occupies a valid key's name.
    pub(super) fn replace<T>(
        &self,
        name: &str,
        write: impl FnOnce(File) -> io::Result<T>,
    ) -> io::Result<T> {
        let temp = temporary(name);
        let file = self.create(&temp)?;
        let result = write(file).and_then(|written| {
            self.rename(&temp, name)?;
            Ok(written)
        });
        if result.is_err() {
            let _ = self.remove(&temp);
        }
        result
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        if let Err(error) = self.file(to)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
        self.rename_over(from, to)
    }

    fn rename_over(&self, from: &str, to: &str) -> io::Result<()> {
        #[cfg(unix)]
        return Ok(fs::renameat(&self.handle, from, &self.handle, to)?);
        #[cfg(not(unix))]
        fs_err::rename(self.path.join(from), self.path.join(to))
    }
}

#[cfg(unix)]
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW);

/// True where `meta` is a symbolic link's or, on Windows, any other
/// reparse point's.
fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.is_symlink()
}

pub(super) fn check_directory(path: &Path) -> io::Result<Metadata> {
    let meta = fs_err::symlink_metadata(path)?;
    if !meta.is_dir() || linked(&meta) {
        return Err(io::Error::other(format!(
            "unsafe cache directory: {}",
            path.display()
        )));
    }
    Ok(meta)
}

/// Puts `path` ahead of the message of `error`, keeping its kind.
pub(super) fn named(path: &Path, error: impl Into<io::Error>) -> io::Error {
    let error = error.into();
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

/// Converts the metadata of a regular file with a single link, failing
/// for any other.
#[cfg(unix)]
fn regular(stat: fs::Stat) -> io::Result<Stat> {
    if FileType::from_raw_mode(stat.st_mode).is_file() && stat.st_nlink == 1 {
        Ok(stat.into())
    } else {
        Err(io::Error::other("expected a regular cache file"))
    }
}

/// A fresh sidecar name for a write that lands at `name`.
fn temporary(name: &str) -> String {
    let nonce = RandomState::new().hash_one(name);
    format!(".prose-{nonce:016x}.tmp")
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    #[cfg(unix)]
    use std::time::{Duration, SystemTime};

    #[cfg(unix)]
    use rstest::rstest;

    #[cfg(unix)]
    use crate::cache::sizes::Size;

    #[test]
    fn a_failed_operation_names_the_path() {
        let tmp = tempfile::tempdir().expect("temporary directory");
        let dir = Directory::open(tmp.path().to_owned()).expect("cache");
        dir.create_dir("taken").expect("creates");
        for (name, error) in [
            ("taken", dir.create_dir("taken").expect_err("exists")),
            ("missing", dir.child("missing").expect_err("no child")),
            ("absent", dir.file("absent").expect_err("no file")),
        ] {
            let path = tmp.path().join(name).display().to_string();
            assert!(error.to_string().contains(&path), "{error}");
        }
    }

    /// Dates a file on either side of 1970, where a time is a negative
    /// count of seconds beside a positive count of nanoseconds.
    #[cfg(unix)]
    #[rstest]
    #[case::after_1970(SystemTime::UNIX_EPOCH + Duration::from_millis(1_500))]
    #[case::before_1970(SystemTime::UNIX_EPOCH - Duration::from_millis(1_500))]
    fn a_stat_gives_what_an_open_file_does(#[case] modified: SystemTime) {
        use std::os::unix::fs::MetadataExt;

        let tmp = tempfile::tempdir().expect("temporary directory");
        let dir = Directory::open(tmp.path().to_owned()).expect("cache");
        let mut file = dir.create("entry").expect("creates");
        file.write_all(&[0; 5_000]).expect("writes");
        file.set_modified(modified).expect("dates");

        let stat = dir.stat("entry").expect("stats");

        let meta = file.metadata().expect("metadata");
        assert_eq!(stat.modified, modified);
        assert_eq!(stat.allocated, meta.blocks() * 512);
        assert_eq!(stat.bytes(), stat.allocated.max(8_192));
        assert_eq!(Size::of(&stat).inode, meta.ino());
    }

    #[test]
    fn a_hard_link_cannot_be_read_appended_or_replaced() {
        let tmp = tempfile::tempdir().expect("temporary directory");
        let dir = Directory::open(tmp.path().to_owned()).expect("cache");
        let original = tmp.path().join("unrelated");
        let ledger = tmp.path().join("own-output");
        fs_err::write(&original, "untouched").expect("original");
        fs_err::hard_link(&original, &ledger).expect("linked ledger");

        assert!(dir.file("own-output").is_err());
        assert!(dir.read_write("own-output").is_err());
        assert!(dir.append("own-output").is_err());
        assert!(
            dir.replace("own-output", |mut file| file.write_all(b"replacement"))
                .is_err()
        );
        assert!(same_file::is_same_file(&original, ledger).expect("identity"));
        assert_eq!(fs_err::read(original).expect("original"), b"untouched");
    }
}
