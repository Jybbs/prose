//! The space each entry of a generation occupies, recorded as a run closes
//! and read by the next run to close.

use std::fs::Metadata;

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use super::directory::stamp;

const BLOCK: u64 = 4096;

/// The file holding a generation's [`Sizes`], named the way a temporary
/// file is, which every sweep of the generation removes.
pub(super) const SIZES: &str = ".prose-0000000000000000.tmp";

/// The space one file occupies, holding for as long as a directory
/// listing gives its name the same [`stamp`].
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Size {
    pub(super) bytes: u64,
    pub(super) stamp: u64,
}

impl Size {
    /// Takes the greater of the space allocated to the file and its length
    /// in whole blocks, since a filesystem can report the blocks of a new
    /// file only once it has flushed them.
    pub(super) fn of(metadata: &Metadata) -> Self {
        Self {
            bytes: on_disk(metadata).max(metadata.len().next_multiple_of(BLOCK)),
            stamp: stamp(metadata),
        }
    }
}

/// Each entry's size under its key.
pub(super) type Sizes = FxHashMap<[u8; 32], Size>;

/// The space one entry occupies, in the whole blocks the filesystem
/// allocated to it.
#[cfg(unix)]
pub(super) fn on_disk(metadata: &Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;

    metadata.blocks() * 512
}

#[cfg(not(unix))]
pub(super) fn on_disk(metadata: &Metadata) -> u64 {
    metadata.len().next_multiple_of(BLOCK)
}
