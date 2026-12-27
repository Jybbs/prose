//! The space each entry of a generation occupies. On Unix a closing run
//! records it, and the next run to close reads the record.

#[cfg(unix)]
use std::time::Duration;
use std::{fs::File, io, time::SystemTime};

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

const BLOCK: u64 = 4096;

/// The file holding a generation's [`Sizes`], named the way a temporary
/// file is, which every sweep of the generation removes.
pub(super) const SIZES: &str = ".prose-0000000000000000.tmp";

/// The space one file occupies. On Unix it holds for as long as a
/// directory listing gives the file's name the same inode.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Size {
    pub(super) bytes: u64,
    #[cfg(unix)]
    pub(super) inode: u64,
}

impl Size {
    pub(super) fn of(stat: &Stat) -> Self {
        Self {
            bytes: stat.bytes(),
            #[cfg(unix)]
            inode: stat.inode,
        }
    }
}

/// Each entry's size under its key.
pub(super) type Sizes = FxHashMap<[u8; 32], Size>;

/// What one read of a cache file's metadata gives.
#[derive(Clone, Copy, Debug)]
pub(super) struct Stat {
    /// The space the file takes in the whole blocks allocated to it, or
    /// outside Unix its length in whole blocks.
    pub(super) allocated: u64,
    #[cfg(unix)]
    inode: u64,
    len: u64,
    pub(super) modified: SystemTime,
}

impl Stat {
    pub(super) fn of(file: &File) -> io::Result<Self> {
        #[cfg(unix)]
        return Ok(rustix::fs::fstat(file)?.into());
        #[cfg(not(unix))]
        file.metadata()?.try_into()
    }

    /// Takes the greater of the space allocated to the file and its length
    /// in whole blocks, since a filesystem can report the blocks of a new
    /// file only once it has flushed them.
    pub(super) fn bytes(&self) -> u64 {
        self.allocated.max(self.len.next_multiple_of(BLOCK))
    }
}

#[cfg(unix)]
impl From<rustix::fs::Stat> for Stat {
    fn from(stat: rustix::fs::Stat) -> Self {
        let seconds = Duration::from_secs(stat.st_mtime.unsigned_abs());
        let whole = if stat.st_mtime < 0 {
            SystemTime::UNIX_EPOCH - seconds
        } else {
            SystemTime::UNIX_EPOCH + seconds
        };
        Self {
            allocated: stat.st_blocks as u64 * 512,
            inode: stat.st_ino,
            len: stat.st_size as u64,
            modified: whole + Duration::new(0, stat.st_mtime_nsec as u32),
        }
    }
}

#[cfg(not(unix))]
impl TryFrom<std::fs::Metadata> for Stat {
    type Error = io::Error;

    fn try_from(metadata: std::fs::Metadata) -> io::Result<Self> {
        Ok(Self {
            allocated: metadata.len().next_multiple_of(BLOCK),
            len: metadata.len(),
            modified: metadata.modified()?,
        })
    }
}
