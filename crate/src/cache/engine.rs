//! The on-disk cache store: directory walk, atomic insert, and
//! LRU eviction.

use std::{
    fs::{File, TryLockError},
    io::{self, BufWriter, Read, Write},
    path::PathBuf,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime},
};

use rustc_hash::FxHashSet;
use serde::{Serialize, de::DeserializeOwned};

use super::{
    CacheEntry, CacheEntryRef, CacheInfo, CacheKey, CleanReport,
    directory::{Directory, check_directory, named},
    key::{GENERATION_LEN, generation},
    sizes::{SIZES, Size, Sizes, Stat},
};

const MARKER: &str = ".prose-cache";
const SIGNATURE: &[u8] = b"prose-cache-v1\n";
/// Why a wait for a lock ran out.
const HELD: &str = "another process holds the lock";
const LEDGER: &str = "own-output";
const LEDGER_LIMIT: u64 = 1 << 20;

/// The longest a run waits for a lock that another holder keeps.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// How long a generation directory must sit untouched before a sweep
/// reclaims it.
const GENERATION_GRACE: Duration = Duration::from_hours(1);

/// The fraction of each cap an eviction pass drives down to, as a
/// multiplier over a divisor.
const LOW_WATER_DIVISOR: u64 = 5;

const LOW_WATER_MULTIPLIER: u64 = 4;

/// How far an entry's recorded mtime may lag the clock before a hit
/// rewrites it.
const MTIME_GRANULARITY: Duration = Duration::from_hours(1);

/// User-level on-disk cache.
#[derive(Debug)]
pub struct Cache {
    /// Set once a wait for this generation's lock runs out, after which
    /// the run goes on without the cache.
    blocked: AtomicBool,
    /// The size of each entry this run's inserts landed, which on Unix the
    /// run's closing sweep reads.
    pub(super) inserted: Mutex<Sizes>,
    /// The own-output marker keys this run recorded, which
    /// [`close`](Self::close) appends to the generation's ledger.
    markers: Mutex<Vec<[u8; 32]>>,
    pub(super) max_entries: usize,
    pub(super) max_size_bytes: u64,
    /// The own-output marker keys, loaded from the generation's ledger
    /// on first probe. A marked key names bytes a write-back run
    /// landed, so a later run rewriting them has found a settle
    /// defect. Advisory only, in that a lost marker loses a detection
    /// and never corrupts a run.
    pub(super) own_output: OnceLock<FxHashSet<[u8; 32]>>,
    /// This build's generation directory, where every entry lands.
    root: Directory,
    /// The directory holding every generation, swept for dead ones.
    store: Directory,
}

impl Cache {
    /// An uncapped cache rooted under `store`, one generation deep.
    #[cfg(test)]
    pub(crate) fn in_store(store: PathBuf) -> Self {
        Self::open_in(store).expect("creates the cache root")
    }

    fn open_in(store: PathBuf) -> io::Result<Self> {
        if store.as_os_str().is_empty() {
            return Err(io::Error::other("empty cache path"));
        }
        let store: PathBuf = std::path::absolute(store)?.components().collect();
        fs_err::create_dir_all(&store)?;
        check_directory(&store)?;
        let path = fs_err::canonicalize(&store)?;
        if path.parent().is_none()
            || dirs::home_dir()
                .is_some_and(|home| same_file::is_same_file(home, &path).unwrap_or(false))
        {
            return Err(io::Error::other(format!(
                "unsafe cache root: {}",
                path.display()
            )));
        }
        let store = Directory::open(store)?;
        // A new namespace keeps legacy generations unclaimed. Never
        // stamp a directory that holds anything without the marker.
        let name = format!("prose-{}", generation());
        let root = match store.child(&name) {
            Ok(root) if root.file(MARKER).is_ok() || !root.names()?.is_empty() => root,
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {
                // An interrupted sweep can leave the generation empty.
                // `remove_dir` fails on a directory holding anything, and
                // Windows renames no directory onto an existing one.
                let _ = store.remove_dir(&name);
                // The rename fails where a concurrent run published first.
                let published = store.publish_dir(&name, MARKER, SIGNATURE);
                store
                    .child(&name)
                    .map_err(|error| published.err().unwrap_or(error))?
            }
        };
        ownership(&root, false, LOCK_WAIT)?;
        Ok(Self {
            blocked: AtomicBool::new(false),
            inserted: Mutex::default(),
            markers: Mutex::default(),
            max_entries: usize::MAX,
            max_size_bytes: u64::MAX,
            own_output: OnceLock::new(),
            root,
            store,
        })
    }

    /// Sets the LRU eviction cap on the directory's entry count.
    #[must_use]
    pub fn with_max_entries(mut self, entries: u32) -> Self {
        self.max_entries = entries as usize;
        self
    }

    /// Sets the LRU eviction cap in MiB.
    #[must_use]
    pub fn with_max_size_mib(mut self, mib: u32) -> Self {
        self.max_size_bytes = u64::from(mib) * 1024 * 1024;
        self
    }

    /// Appends every marker this run recorded to the ledger in one write,
    /// starting a new ledger where they would take it past
    /// [`LEDGER_LIMIT`].
    fn append_markers(&self) -> io::Result<()> {
        let markers = std::mem::take(&mut *self.markers.lock().expect("markers mutex"));
        if markers.is_empty() {
            return Ok(());
        }
        // Lock a fresh handle to the stable marker. The ledger inode itself
        // changes during rotation.
        let _lock = self.lock(true)?;
        match self.root.append(LEDGER) {
            Ok(mut file) => {
                let bytes = markers.as_flattened();
                let len = file.metadata()?.len();
                if len.is_multiple_of(32) && len.saturating_add(bytes.len() as u64) <= LEDGER_LIMIT
                {
                    return file.write_all(bytes);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let newest = markers.len().saturating_sub(LEDGER_LIMIT as usize / 32);
        self.root.replace(LEDGER, |mut file| {
            file.write_all(markers[newest..].as_flattened())
        })
    }

    /// True where an eviction pass has driven the directory far enough
    /// below its caps to stop. The entry floor holds at one, so a cap
    /// of one still keeps an entry.
    fn below_low_water(&self, total: u64, count: usize) -> bool {
        let count = u64::try_from(count).unwrap_or(u64::MAX);
        let entries = u64::try_from(self.max_entries).unwrap_or(u64::MAX);
        total <= low_water(self.max_size_bytes) && count <= low_water(entries).max(1)
    }

    /// Removes the oldest entries until the directory is below its caps,
    /// where the metadata of every entry puts it past either one, leaving in
    /// `entries` those the directory keeps. The metadata is read here for
    /// each entry [`measure`](Self::measure) sized without it.
    fn evict(&self, entries: &mut Vec<Measured>, report: &mut CleanReport) {
        entries.retain_mut(|entry| {
            if entry.modified.is_none()
                && let Ok(stat) = self.root.stat(&entry.name)
            {
                entry.modified = Some(stat.modified);
                entry.size.bytes = stat.bytes();
            }
            entry.modified.is_some()
        });
        let mut total = occupied(entries);
        let mut count = entries.len();
        if self.within_caps(total, count) {
            return;
        }
        entries.sort_by_key(|entry| entry.modified);
        entries.retain(|entry| {
            if self.below_low_water(total, count) {
                return true;
            }
            if let Err(error) = self.root.remove(&entry.name) {
                eprintln!("warning: cache eviction: {error}");
                return true;
            }
            total = total.saturating_sub(entry.size.bytes);
            count -= 1;
            report.record(entry.size.bytes);
            false
        });
    }

    fn generations(&self) -> io::Result<impl Iterator<Item = (String, Directory)>> {
        Ok(self.store.names()?.into_iter().filter_map(|name| {
            if !hex(name.strip_prefix("prose-")?, GENERATION_LEN) {
                return None;
            }
            let dir = self.store.child(&name).ok()?;
            Some((name, dir))
        }))
    }

    fn sweep(&self, clean: bool) -> io::Result<CleanReport> {
        let mut report = CleanReport::default();
        self.sweep_staged()?;
        for (name, dir) in self.generations()? {
            let current = dir.path == self.root.path;
            if !clean && (current || !idle(&dir)?) {
                continue;
            }
            // An eviction pass leaves a held generation for a later run.
            let wait = if clean { LOCK_WAIT } else { Duration::ZERO };
            let _lock = match ownership(&dir, true, wait) {
                Ok(lock) => lock,
                Err(error) => {
                    if error.kind() == io::ErrorKind::TimedOut {
                        report.locked.push(dir.path);
                    }
                    continue;
                }
            };
            for child in dir.names()? {
                if !recognized(&child) {
                    continue;
                }
                if let Ok(stat) = dir.stat(&child) {
                    dir.remove(&child)?;
                    if child != SIZES {
                        report.record(stat.allocated);
                    }
                }
            }
            if !current && dir.names()? == [MARKER] {
                dir.remove(MARKER)?;
                let _ = self.store.remove_dir(&name);
            }
        }
        Ok(report)
    }

    /// Removes each idle staging directory an interrupted first run
    /// left in the store, keeping one that holds anything beside the
    /// marker.
    fn sweep_staged(&self) -> io::Result<()> {
        for name in self.store.names()?.into_iter().filter(|name| sidecar(name)) {
            let Ok(dir) = self.store.child(&name) else {
                continue;
            };
            if !idle(&dir)? {
                continue;
            }
            // A concurrent cleanup can remove the marker first.
            if dir.file(MARKER).is_ok()
                && dir.names()? == [MARKER]
                && let Err(error) = dir.remove(MARKER)
                && error.kind() != io::ErrorKind::NotFound
            {
                return Err(error);
            }
            let _ = self.store.remove_dir(&name);
        }
        Ok(())
    }

    /// Locks this build's generation. The first wait to run out is
    /// reported, and each later call fails without waiting.
    fn lock(&self, exclusive: bool) -> io::Result<File> {
        if self.blocked.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        ownership(&self.root, exclusive, LOCK_WAIT).inspect_err(|error| {
            if error.kind() == io::ErrorKind::TimedOut
                && !self.blocked.swap(true, Ordering::Relaxed)
            {
                eprintln!("warning: cache disabled: {error}");
            }
        })
    }

    /// Sizes each entry the directory lists, reading an entry's metadata
    /// only where neither this run's inserts nor `recorded` holds the size
    /// of the file now under its name.
    #[cfg(unix)]
    fn measure(&self, recorded: &Sizes) -> io::Result<Vec<Measured>> {
        let inserted = self.inserted.lock().expect("inserted mutex");
        Ok(self
            .root
            .listed()?
            .into_iter()
            .filter_map(|(name, inode)| {
                let key = entry_key(&name)?;
                let known = [&*inserted, recorded]
                    .into_iter()
                    .filter_map(|sizes| sizes.get(&key))
                    .find(|size| size.inode == inode);
                let (size, modified) = match known {
                    Some(size) => (*size, None),
                    None => {
                        let stat = self.root.stat(&name).ok()?;
                        let bytes = stat.bytes();
                        (Size { bytes, inode }, Some(stat.modified))
                    }
                };
                Some(Measured {
                    key,
                    modified,
                    name,
                    size,
                })
            })
            .collect())
    }

    /// Sizes each entry from the directory listing alone, which counts a
    /// file with a second link until an eviction opens it.
    #[cfg(not(unix))]
    fn measure(&self) -> io::Result<Vec<Measured>> {
        Ok(self
            .root
            .listed()?
            .into_iter()
            .filter(|(name, _)| hex(name, 64))
            .filter_map(|(name, stat)| {
                Some(Measured {
                    modified: None,
                    name,
                    size: Size::of(&stat?),
                })
            })
            .collect())
    }

    /// Decodes the file under `name`, returned beside its open handle.
    fn read<T: DeserializeOwned>(&self, name: &str) -> Option<(File, T)> {
        let mut file = self.root.file(name).ok()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        let value = postcard::from_bytes(&bytes).ok()?;
        Some((file, value))
    }

    fn try_insert(&self, key: &CacheKey, value: &CacheEntryRef<'_>) -> io::Result<Size> {
        let _lock = self.lock(false)?;
        self.write(key.0.to_hex().as_str(), value)
    }

    /// True where a directory of `count` entries occupying `total` bytes
    /// sits inside both configured caps.
    fn within_caps(&self, total: u64, count: usize) -> bool {
        total <= self.max_size_bytes && count <= self.max_entries
    }

    /// Publishes `value` under `name`, returning the size of the file
    /// written.
    fn write(&self, name: &str, value: &impl Serialize) -> io::Result<Size> {
        self.root.replace(name, |file| {
            let mut buf = BufWriter::new(file);
            postcard::to_io(value, &mut buf).map_err(io::Error::other)?;
            buf.flush()?;
            Ok(Size::of(&Stat::of(buf.get_ref())?))
        })
    }

    /// Removes recognized entries and sidecars in owned generations,
    /// naming in the report each generation another holder kept locked.
    ///
    /// # Errors
    ///
    /// Returns the underlying IO error if the sweep fails.
    pub fn clean(&self) -> io::Result<CleanReport> {
        self.sweep(true)
    }

    /// Ends a run, appending the markers it recorded and then honoring the
    /// caps where it inserted an entry. A failed ledger write only loses
    /// advisory markers.
    pub fn close(&self) {
        let _ = self.append_markers();
        if self.inserted() {
            self.compact();
        }
    }

    /// Runs the LRU eviction pass to honor the configured size and
    /// entry-count caps, and returns what it removed. An entry whose size is
    /// already known has its metadata read only where the sizes
    /// [`measure`](Self::measure) gives put the directory past a cap.
    pub fn compact(&self) -> CleanReport {
        let mut report = self.sweep(false).unwrap_or_else(|error| {
            eprintln!("warning: cache eviction: {error}");
            CleanReport::default()
        });
        for dir in &report.locked {
            eprintln!("warning: cache eviction: {}: {HELD}", dir.display());
        }
        let Ok(_lock) = self.lock(true) else {
            return report;
        };
        #[cfg(unix)]
        let recorded = self
            .read::<Sizes>(SIZES)
            .map_or_else(Sizes::default, |(_, sizes)| sizes);
        let measured = self.measure(
            #[cfg(unix)]
            &recorded,
        );
        let Ok(mut entries) = measured else {
            return report;
        };
        if !self.within_caps(occupied(&entries), entries.len()) {
            self.evict(&mut entries, &mut report);
        }
        #[cfg(unix)]
        {
            let sizes: Sizes = entries
                .iter()
                .map(|entry| (entry.key, entry.size))
                .collect();
            if sizes != recorded {
                let _ = self.write(SIZES, &sizes);
            }
        }
        report
    }

    /// Reports the cache directory's path, entry count, and byte total,
    /// plus the oldest and newest entry mtimes when any entry exists.
    pub fn info(&self) -> CacheInfo {
        let mut info = CacheInfo {
            path: self.store.path.clone(),
            ..Default::default()
        };
        for (_, dir) in self.generations().into_iter().flatten() {
            let _lock = match ownership(&dir, false, LOCK_WAIT) {
                Ok(lock) => lock,
                Err(error) => {
                    if error.kind() == io::ErrorKind::TimedOut {
                        eprintln!("warning: cache info: {error}");
                    }
                    continue;
                }
            };
            for stat in entries_in(&dir) {
                let modified = stat.modified;
                info.entries += 1;
                info.bytes += stat.allocated;
                info.oldest_mtime = Some(info.oldest_mtime.map_or(modified, |o| o.min(modified)));
                info.newest_mtime = info.newest_mtime.max(Some(modified));
            }
        }
        info
    }

    /// Atomically writes `value` for `key` via a temporary sidecar and
    /// `rename`. Any encode, write, or rename failure drops the insert
    /// silently and the tempfile is removed on drop. The size cap is
    /// honored by [`compact`](Self::compact), which on Unix reads a landed
    /// write's size back from this run.
    pub fn insert(&self, key: &CacheKey, value: &CacheEntryRef<'_>) {
        if let Ok(size) = self.try_insert(key, value) {
            self.inserted
                .lock()
                .expect("inserted mutex")
                .insert(key.0.into(), size);
        }
    }

    /// True once a write has landed in this run.
    #[must_use]
    pub fn inserted(&self) -> bool {
        !self.inserted.lock().expect("inserted mutex").is_empty()
    }

    /// Returns the entry stored at `key` if present and well-formed,
    /// bumping the entry's mtime where the recorded one has aged past
    /// [`MTIME_GRANULARITY`].
    pub fn lookup(&self, key: &CacheKey) -> Option<CacheEntry> {
        let _lock = self.lock(false).ok()?;
        let (file, entry) = self.read(key.0.to_hex().as_str())?;
        let now = SystemTime::now();
        if stale(&file, now) {
            let _ = file.set_modified(now);
        }
        Some(entry)
    }

    /// Opens or creates the cache directory with an unbounded size cap.
    ///
    /// Resolves the path through `PROSE_CACHE_DIR` →
    /// `dirs::cache_dir().join("prose")`.
    ///
    /// # Errors
    ///
    /// Returns `io::ErrorKind::NotFound` when no override is set and
    /// the platform exposes no cache directory, or any underlying IO
    /// error encountered while creating the directory.
    pub fn open() -> io::Result<Self> {
        let store = cache_root().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "no platform cache directory is available",
            )
        })?;
        Self::open_in(store)
    }

    /// True where `key` names bytes a write-back run of this generation
    /// landed as its own output, read on first probe from the ledger and
    /// the markers this run has yet to append to it.
    pub fn owns_output(&self, key: &CacheKey) -> bool {
        self.own_output
            .get_or_init(|| {
                let mut bytes = Vec::new();
                if let Ok(_lock) = self.lock(false)
                    && let Ok(mut file) = self.root.file(LEDGER)
                {
                    let _ = file.read_to_end(&mut bytes);
                }
                let markers = self.markers.lock().expect("markers mutex");
                bytes
                    .as_chunks::<32>()
                    .0
                    .iter()
                    .chain(&*markers)
                    .copied()
                    .collect()
            })
            .contains(key.0.as_bytes())
    }

    #[cfg(test)]
    fn path_for(&self, key: &CacheKey) -> PathBuf {
        self.root.path.join(key.0.to_hex().as_str())
    }

    /// Marks `key` as this run's own output, which reaches the ledger as
    /// the run [`close`](Self::close)s.
    pub fn record_own_output(&self, key: &CacheKey) {
        self.markers
            .lock()
            .expect("markers mutex")
            .push(key.0.into());
    }
}

/// One entry a closing sweep weighs against the caps.
struct Measured {
    #[cfg(unix)]
    key: [u8; 32],
    /// When the entry was last written or read, `None` until its metadata
    /// is read.
    modified: Option<SystemTime>,
    name: String,
    size: Size,
}

/// Takes the lock on `file` and returns the handle holding it, failing
/// with `TimedOut` where another holder outlasts `wait`.
///
/// A contended lock blocks on a thread of its own while the caller waits on
/// the channel, and a lock granted past the deadline releases as its handle
/// drops. A zero `wait` tries the lock once and starts no thread.
fn acquire(file: File, exclusive: bool, wait: Duration) -> io::Result<File> {
    let tried = if exclusive {
        file.try_lock()
    } else {
        file.try_lock_shared()
    };
    match tried {
        Ok(()) => Ok(file),
        Err(TryLockError::Error(error)) => locked(Err(error)).map(|()| file),
        Err(TryLockError::WouldBlock) => {
            let held = || io::Error::new(io::ErrorKind::TimedOut, HELD);
            if wait.is_zero() {
                return Err(held());
            }
            let (sender, receiver) = mpsc::sync_channel(1);
            thread::Builder::new().spawn(move || {
                let taken = if exclusive {
                    file.lock()
                } else {
                    file.lock_shared()
                };
                let _ = sender.send(locked(taken).map(|()| file));
            })?;
            receiver.recv_timeout(wait).unwrap_or_else(|_| Err(held()))
        }
    }
}

/// Passes a lock call's result through, except where the filesystem
/// supports no file locks, leaving the caller to run unlocked.
fn locked(result: io::Result<()>) -> io::Result<()> {
    result.or_else(|error| {
        #[cfg(unix)]
        if error.raw_os_error() == Some(rustix::io::Errno::NOLCK.raw_os_error()) {
            return Ok(());
        }
        match error.kind() {
            io::ErrorKind::Unsupported => Ok(()),
            _ => Err(error),
        }
    })
}

/// Locks the marker of `dir` and checks its signature, returning the
/// handle that holds the lock. An exclusive lock opens the marker for
/// writing, without which NFS on Linux refuses the lock.
fn ownership(dir: &Directory, exclusive: bool, wait: Duration) -> io::Result<File> {
    let file = if exclusive {
        dir.read_write(MARKER)?
    } else {
        dir.file(MARKER)?
    };
    let mut file = acquire(file, exclusive, wait).map_err(|error| named(&dir.path, error))?;
    let mut signature = [0; SIGNATURE.len()];
    if file.metadata()?.len() != SIGNATURE.len() as u64
        || file.read_exact(&mut signature).is_err()
        || signature != SIGNATURE
    {
        return Err(io::Error::other(format!(
            "unrecognized cache marker in {}",
            dir.path.display()
        )));
    }
    Ok(file)
}

fn cache_root() -> Option<PathBuf> {
    std::env::var_os("PROSE_CACHE_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::cache_dir().map(|d| d.join("prose")))
}

/// The key an entry named `name` stores, `None` for any other file.
#[cfg(unix)]
fn entry_key(name: &str) -> Option<[u8; 32]> {
    hex(name, 64)
        .then(|| blake3::Hash::from_hex(name).ok())?
        .map(Into::into)
}

fn entries_in(dir: &Directory) -> impl Iterator<Item = Stat> {
    dir.names()
        .into_iter()
        .flatten()
        .filter(|name| hex(name, 64))
        .filter_map(|name| dir.stat(&name).ok())
}

fn hex(name: &str, len: usize) -> bool {
    name.len() == len
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// True where `dir` has sat unmodified past [`GENERATION_GRACE`].
fn idle(dir: &Directory) -> io::Result<bool> {
    Ok(dir
        .metadata()?
        .modified()?
        .elapsed()
        .is_ok_and(|age| age >= GENERATION_GRACE))
}

fn recognized(name: &str) -> bool {
    name == LEDGER || hex(name, 64) || sidecar(name)
}

/// True where `name` is one a temporary file or directory takes.
fn sidecar(name: &str) -> bool {
    name.strip_prefix(".prose-")
        .and_then(|s| s.strip_suffix(".tmp"))
        .is_some_and(|s| hex(s, 16))
}

/// The level `cap` is driven down to once an eviction pass starts.
fn low_water(cap: u64) -> u64 {
    cap / LOW_WATER_DIVISOR * LOW_WATER_MULTIPLIER
}

/// The space `entries` take together.
fn occupied(entries: &[Measured]) -> u64 {
    entries
        .iter()
        .fold(0, |total, entry| total.saturating_add(entry.size.bytes))
}

/// True where `file`'s recorded mtime is older than
/// [`MTIME_GRANULARITY`], or where the metadata read fails.
fn stale(file: &File, now: SystemTime) -> bool {
    file.metadata()
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|m| now.duration_since(m).ok())
        .is_none_or(|age| age >= MTIME_GRANULARITY)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use std::{path::Path, sync::Barrier, time::Instant};
    use tempfile::TempDir;

    use super::*;
    use crate::{
        cache::{
            NotebookCells, NotebookCellsRef, Rewrite,
            key::tests::{CONFIG_A, key, rules},
            records::RenderedText,
        },
        diagnostics::Diagnostic,
        rules::align_equals::AlignEquals,
        testing::{format_diagnostic, range},
        unstable::UnstableRewrite,
    };

    /// A length past a one-MiB cap.
    const OVER_A_MIB: usize = 2 * 1024 * 1024;

    /// The markers one full ledger holds.
    const SLOTS: usize = LEDGER_LIMIT as usize / 32;

    /// Backdates the file or directory at `path` past the sweep's grace
    /// window.
    fn age(path: &Path) {
        let stale = SystemTime::now() - Duration::from_hours(24);
        fs_err::File::open(path)
            .expect("opens the path")
            .set_modified(stale)
            .expect("backdates the path");
    }

    /// The size of the entry `key` names, from its metadata.
    fn size_of(cache: &Cache, key: &CacheKey) -> Size {
        Size::of(&stat_of(cache, key))
    }

    /// The metadata of the entry `key` names.
    fn stat_of(cache: &Cache, key: &CacheKey) -> Stat {
        cache.root.stat(key.0.to_hex().as_str()).expect("stats")
    }

    /// Writes an entry under `key` by extending an empty file past a one-MiB
    /// cap, which leaves a hole where the filesystem keeps one.
    fn sparse_entry(cache: &Cache, key: &CacheKey) -> std::path::PathBuf {
        let path = cache.path_for(key);
        fs_err::File::create(&path)
            .expect("creates sparse entry")
            .set_len(OVER_A_MIB as u64)
            .expect("extends sparse entry");
        path
    }

    /// Takes every permission from the file at `path`, so that opening it
    /// fails.
    #[cfg(unix)]
    fn seal(path: &Path) {
        use std::os::unix::fs::PermissionsExt;

        fs_err::set_permissions(path, PermissionsExt::from_mode(0o000)).expect("seals the entry");
    }

    fn cache_in(tmp: &TempDir, max_mib: u32) -> Cache {
        Cache {
            max_size_bytes: u64::from(max_mib) * 1024 * 1024,
            ..Cache::in_store(tmp.path().join("cache"))
        }
    }

    /// Builds a fresh temp dir beside a 100 MiB cache rooted inside it.
    fn cached() -> (TempDir, Cache) {
        let tmp = TempDir::new().expect("tempdir");
        let cache = cache_in(&tmp, 100);
        (tmp, cache)
    }

    fn entry(formatted: &str) -> CacheEntry {
        CacheEntry {
            // The rule must be a registered slug, because `RuleId`
            // deserializes through the registry and an unknown slug
            // fails the entry's round-trip.
            diagnostics: vec![Diagnostic {
                rule: AlignEquals::SLUG,
                ..format_diagnostic(range(0, 1))
            }],
            notebook: None,
            rewrite: Rewrite::text(formatted.to_owned()),
            text: None,
            unstable: None,
        }
    }

    /// Writes a generation directory beside the cache's own, holding one
    /// entry-shaped file.
    fn generation_beside(cache: &Cache, name: &str) -> std::path::PathBuf {
        let dir = cache.store.path.join(format!(
            "prose-{}",
            &blake3::hash(name.as_bytes()).to_hex()[..GENERATION_LEN]
        ));
        fs_err::create_dir_all(&dir).expect("creates");
        fs_err::write(dir.join(MARKER), SIGNATURE).expect("marker");
        fs_err::write(dir.join("a".repeat(64)), b"an earlier build's entry").expect("writes");
        dir
    }

    /// Writes `entry` under `key` the way the run path does, borrowing
    /// the diagnostics and rewrite.
    fn insert(cache: &Cache, key: &CacheKey, entry: &CacheEntry) {
        cache.insert(
            key,
            &CacheEntryRef {
                diagnostics: &entry.diagnostics,
                notebook: entry.notebook.as_ref().map(|cells| NotebookCellsRef {
                    code: &cells.code,
                    index: cells.index.as_ref(),
                }),
                rewrite: &entry.rewrite,
                text: entry.text.as_ref(),
                unstable: entry.unstable.as_deref(),
            },
        );
    }

    #[test]
    fn only_owned_generations_and_known_files_are_swept() {
        let (_tmp, cache) = cached();
        let other = generation_beside(&cache, "earlier");
        let legacy = generation_beside(&cache, "legacy");
        fs_err::remove_file(legacy.join(MARKER)).expect("unmark");
        let foreign = generation_beside(&cache, "foreign");
        fs_err::write(foreign.join(MARKER), "somebody else").expect("different signature");
        let flat = cache.store.path.join("b".repeat(64));
        fs_err::write(&flat, "unrelated").expect("flat file");

        let mut preserved = vec![
            flat,
            legacy.join("a".repeat(64)),
            foreign.join("a".repeat(64)),
        ];
        for dir in [&cache.root.path, &other, &cache.store.path] {
            for name in [
                "notes",
                "notes.tmp",
                ".prose-0.tmp",
                "own-output.bak",
                &"D".repeat(64),
                &"a".repeat(63),
            ] {
                let path = dir.join(name);
                fs_err::write(&path, "unrelated").expect("unrelated");
                preserved.push(path);
            }
            let directory = dir.join("c".repeat(64));
            fs_err::create_dir(&directory).expect("nested");
            let nested = directory.join("unrelated.py");
            fs_err::write(&nested, "unrelated").expect("nested file");
            preserved.push(nested);
        }
        for dir in [&other, &legacy, &foreign] {
            age(dir);
        }
        let orphan = cache.root.path.join(".prose-0123456789abcdef.tmp");
        fs_err::write(&orphan, b"partial").expect("orphan");
        cache.record_own_output(&key(b"data", CONFIG_A, rules()));
        cache.close();
        assert_eq!(cache.info().entries, 1);
        assert_eq!(cache.compact().entries, 1);
        assert_eq!(cache.clean().expect("clean").entries, 2);
        assert!(!orphan.exists());
        for path in preserved {
            assert!(path.is_file(), "sweep removed {}", path.display());
        }
        assert_eq!(cache.clean().expect("second sweep").entries, 0);
    }

    #[test]
    fn an_abandoned_staging_directory_is_swept_once_idle() {
        let (_tmp, cache) = cached();
        let staged = |nonce: char, files: &[&str]| {
            let name = format!(".prose-{}.tmp", String::from(nonce).repeat(16));
            let dir = cache.store.path.join(name);
            fs_err::create_dir(&dir).expect("staging");
            for file in files {
                fs_err::write(dir.join(file), SIGNATURE).expect("writes");
            }
            dir
        };
        let bare = staged('1', &[]);
        let marked = staged('2', &[MARKER]);
        let occupied = staged('3', &[MARKER, "notes"]);
        let live = staged('4', &[MARKER]);
        for dir in [&bare, &marked, &occupied] {
            age(dir);
        }
        cache.clean().expect("clean");
        assert!(!bare.exists());
        assert!(!marked.exists());
        assert!(occupied.join(MARKER).is_file() && occupied.join("notes").is_file());
        assert!(live.join(MARKER).is_file());
    }

    #[test]
    fn two_cleanups_at_once_both_sweep_idle_staging_directories() {
        let (_tmp, cache) = cached();
        let staged: Vec<_> = (0..1000)
            .map(|n| {
                let dir = cache.store.path.join(format!(".prose-{n:016x}.tmp"));
                fs_err::create_dir(&dir).expect("staging");
                fs_err::write(dir.join(MARKER), SIGNATURE).expect("marker");
                age(&dir);
                dir
            })
            .collect();
        let start = Barrier::new(2);
        let clean = || {
            start.wait();
            cache.clean()
        };
        std::thread::scope(|scope| {
            let other = scope.spawn(clean);
            clean().expect("cleans");
            other.join().expect("joins").expect("cleans beside");
        });
        assert!(staged.iter().all(|dir| !dir.exists()));
    }

    #[test]
    fn a_preexisting_directory_cannot_be_adopted() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join(format!("prose-{}", generation()));
        fs_err::create_dir(&root).expect("dir");
        let file = root.join("a".repeat(64));
        fs_err::write(&file, "mine").expect("file");
        assert!(Cache::open_in(tmp.path().into()).is_err());
        assert!(!root.join(MARKER).exists());
        assert_eq!(fs_err::read(file).expect("file"), b"mine");
    }

    #[test]
    fn an_empty_unmarked_generation_is_published_over() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path().join(format!("prose-{}", generation()));
        fs_err::create_dir(&root).expect("dir");
        Cache::open_in(tmp.path().into()).expect("opens the cache");
        assert_eq!(fs_err::read(root.join(MARKER)).expect("marker"), SIGNATURE);
    }

    #[test]
    fn a_filesystem_without_locks_is_no_lock_failure() {
        assert!(locked(Err(io::ErrorKind::Unsupported.into())).is_ok());
        #[cfg(unix)]
        for errno in [
            rustix::io::Errno::NOLCK,
            rustix::io::Errno::NOSYS,
            rustix::io::Errno::NOTSUP,
        ] {
            let error = io::Error::from_raw_os_error(errno.raw_os_error());
            assert!(locked(Err(error)).is_ok(), "{errno:?}");
        }
        assert!(locked(Err(io::ErrorKind::Interrupted.into())).is_err());
    }

    #[test]
    fn only_an_exclusive_lock_holds_the_marker_open_for_writing() {
        let (_tmp, cache) = cached();
        let resize = |exclusive| {
            ownership(&cache.root, exclusive, LOCK_WAIT)
                .expect("locks the marker")
                .set_len(SIGNATURE.len() as u64)
        };
        assert!(resize(true).is_ok());
        assert!(resize(false).is_err());
    }

    #[test]
    fn a_filesystem_root_is_refused() {
        let error = Cache::open_in(std::path::MAIN_SEPARATOR_STR.into()).expect_err("a root");
        assert!(error.to_string().contains("unsafe cache root"), "{error}");
    }

    #[test]
    fn a_marker_of_the_right_length_and_wrong_contents_is_refused() {
        let (tmp, cache) = cached();
        let marker = cache.root.path.join(MARKER);
        let mut wrong = SIGNATURE.to_vec();
        wrong[0] ^= 1;
        fs_err::write(marker, wrong).expect("marker");
        let error = Cache::open_in(tmp.path().join("cache")).expect_err("another marker");
        assert!(
            error.to_string().contains("unrecognized cache marker"),
            "{error}"
        );
    }

    #[test]
    fn a_lock_wait_that_runs_out_leaves_the_run_uncached() {
        let (_tmp, cache) = cached();
        let key = key(b"x = 1\n", CONFIG_A, rules());
        insert(&cache, &key, &entry("x = 1\n"));
        let holder = ownership(&cache.root, true, LOCK_WAIT).expect("holds the lock");
        assert!(cache.lookup(&key).is_none());
        drop(holder);
        assert!(cache.lookup(&key).is_none(), "the run reads again");
        assert!(cache.path_for(&key).is_file());
        ownership(&cache.root, true, LOCK_WAIT).expect("the late lock releases");
    }

    #[test]
    fn an_eviction_pass_leaves_a_held_generation_without_waiting() {
        let (_tmp, cache) = cached();
        let held = generation_beside(&cache, "earlier");
        age(&held);
        let dir = Directory::open(held.clone()).expect("opens");
        let _holder = ownership(&dir, true, LOCK_WAIT).expect("holds the lock");
        let started = Instant::now();
        assert_eq!(cache.compact().locked, [held]);
        assert!(started.elapsed() < LOCK_WAIT);
    }

    #[test]
    fn clean_reports_a_locked_generation_and_clears_the_rest() {
        let (_tmp, cache) = cached();
        insert(
            &cache,
            &key(b"x = 1\n", CONFIG_A, rules()),
            &entry("x = 1\n"),
        );
        let held = generation_beside(&cache, "earlier");
        let dir = Directory::open(held.clone()).expect("opens");
        let _holder = ownership(&dir, true, LOCK_WAIT).expect("holds the lock");
        let started = Instant::now();
        let report = cache.clean().expect("cleans");
        assert_eq!(report.entries, 1);
        assert_eq!(report.locked, [held]);
        assert!(started.elapsed() >= LOCK_WAIT);
    }

    #[test]
    fn concurrent_first_opens_all_find_the_marker() {
        let tmp = TempDir::new().expect("tempdir");
        for round in 0..64 {
            let store = tmp.path().join(round.to_string());
            let start = std::sync::Barrier::new(8);
            std::thread::scope(|scope| {
                let opens: Vec<_> = (0..8)
                    .map(|_| {
                        scope.spawn(|| {
                            start.wait();
                            Cache::open_in(store.clone()).map(drop)
                        })
                    })
                    .collect();
                for open in opens {
                    open.join().expect("thread").expect("opens the cache");
                }
            });
            let names = Directory::open(store)
                .expect("store")
                .names()
                .expect("names");
            assert_eq!(names, [format!("prose-{}", generation())]);
        }
    }

    #[test]
    fn an_invalidated_marker_disables_an_open_generation() {
        let (_tmp, cache) = cached();
        let key = key(b"source", CONFIG_A, rules());
        insert(&cache, &key, &entry("output"));
        fs_err::write(cache.root.path.join(MARKER), b"prose-cache-v1\nextra").expect("invalidate");
        assert!(cache.lookup(&key).is_none());
        assert_eq!(cache.info().entries, 0);
        assert_eq!(cache.clean().expect("clean").entries, 0);
        assert_eq!(cache.with_max_size_mib(0).compact().entries, 0);
    }

    #[cfg(unix)]
    #[test]
    fn root_and_child_links_are_never_followed() {
        use std::os::unix::fs::symlink;
        let (tmp, cache) = cached();
        let link = tmp.path().join("link");
        symlink(&cache.store.path, &link).expect("root link");
        assert!(Cache::open_in(link.join("")).is_err());
        assert!(Cache::open_in(link).is_err());
        assert!(Cache::open_in(PathBuf::from("/")).is_err());
        assert!(Cache::open_in(dirs::home_dir().expect("home")).is_err());
        let external = tmp.path().join("external");
        fs_err::create_dir(&external).expect("external");
        fs_err::write(external.join(MARKER), SIGNATURE).expect("marker");
        let data = external.join("f".repeat(64));
        fs_err::write(&data, "untouched").expect("seed");
        symlink(&external, cache.store.path.join("prose-1234567890abcdef")).expect("dir link");
        let marked = generation_beside(&cache, "marked");
        fs_err::remove_file(marked.join(MARKER)).expect("unmark");
        symlink(external.join(MARKER), marked.join(MARKER)).expect("marker link");
        age(&external);
        age(&marked);
        let key = key(b"source", CONFIG_A, rules());
        let links = [
            cache.path_for(&key),
            cache.root.path.join(LEDGER),
            cache.root.path.join(".prose-0123456789abcdef.tmp"),
        ];
        for link in &links {
            symlink(&data, link).expect("symlink");
        }
        insert(&cache, &key, &entry("output"));
        cache.record_own_output(&key);
        cache.close();
        assert!(!cache.inserted());
        assert!(cache.lookup(&key).is_none());
        assert!(!cache.owns_output(&key));
        assert_eq!(cache.info().entries, 0);
        assert_eq!(cache.compact().entries, 0);
        assert_eq!(cache.clean().expect("clean").entries, 0);
        assert!(links.iter().all(|link| link.is_symlink()));
        assert_eq!(fs_err::read(&data).expect("target"), b"untouched");
    }

    #[test]
    fn ledger_rotation_keeps_all_concurrent_runs_on_the_new_file() {
        use rayon::prelude::*;
        let (_tmp, cache) = cached();
        let ledger = cache.root.path.join(LEDGER);
        fs_err::write(&ledger, vec![0; LEDGER_LIMIT as usize]).expect("fill ledger");
        let old = File::open(&ledger).expect("old ledger");
        let keys: Vec<_> = (0..128_u32)
            .map(|i| key(&i.to_le_bytes(), CONFIG_A, rules()))
            .collect();
        keys.par_chunks(16).for_each(|marked| {
            let run = Cache::in_store(cache.store.path.clone());
            marked.par_iter().for_each(|k| run.record_own_output(k));
            run.close();
        });
        assert_eq!(old.metadata().expect("metadata").len(), LEDGER_LIMIT);
        assert_eq!(fs_err::metadata(&ledger).expect("new file").len(), 128 * 32);
        assert!(keys.iter().all(|k| cache.owns_output(k)));
    }

    #[test]
    fn failed_publication_leaves_the_previous_file_and_no_temporary() {
        let (_tmp, cache) = cached();
        let file = cache.root.path.join(LEDGER);
        fs_err::write(&file, "previous").expect("previous");
        let result: io::Result<()> = cache.root.replace(LEDGER, |mut tmp| {
            tmp.write_all(b"partial")?;
            Err(io::Error::other("interrupted"))
        });
        assert!(result.is_err());
        assert_eq!(fs_err::read(&file).expect("previous"), b"previous");
        assert_eq!(cache.root.names().expect("names").len(), 2);
    }

    #[test]
    fn clean_clears_every_entry_and_returns_report() {
        let (_tmp, cache) = cached();
        let key = key(b"x = 1\n", CONFIG_A, rules());
        insert(&cache, &key, &entry("y = 1\n"));
        let report = cache.clean().expect("cleans");
        assert_eq!(report.entries, 1);
        assert!(report.bytes > 0);
        assert!(cache.lookup(&key).is_none());
    }

    #[test]
    fn clean_returns_zeros_on_empty_cache() {
        let (_tmp, cache) = cached();
        assert_eq!(cache.clean().expect("cleans"), CleanReport::default());
    }

    #[test]
    fn clean_reports_the_bytes_allocated_to_what_it_removes() {
        let (_tmp, cache) = cached();
        let sparse = key(b"x = 1\n", CONFIG_A, rules());
        sparse_entry(&cache, &sparse);
        let allocated = stat_of(&cache, &sparse).allocated;

        let report = cache.clean().expect("cleans");

        assert_eq!((report.entries, report.bytes), (1, allocated));
    }

    /// Seals an entry, which a sweep counts and removes without opening.
    #[cfg(unix)]
    #[test]
    fn clean_opens_no_entry() {
        let (_tmp, cache) = cached();
        let sealed = key(b"x = 1\n", CONFIG_A, rules());
        insert(&cache, &sealed, &entry("x = 1\n"));
        let path = cache.path_for(&sealed);
        seal(&path);

        assert_eq!(cache.clean().expect("cleans").entries, 1);
        assert!(!path.exists());
    }

    #[test]
    fn compact_evicts_below_the_low_water_mark() {
        let (_tmp, cache) = cached();
        for i in 0..10 {
            insert(
                &cache,
                &key(format!("x = {i}\n").as_bytes(), CONFIG_A, rules()),
                &entry("a = 1\n"),
            );
        }

        let capped = Cache {
            max_entries: 5,
            ..cache
        };
        capped.compact();

        // A pass that stopped at the cap would leave five, putting the
        // next insert back over it.
        assert_eq!(capped.info().entries, 4);
    }

    #[test]
    fn compact_evicts_until_under_cap() {
        let (_tmp, cache) = cached();
        insert(
            &cache,
            &key(b"x = 1\n", CONFIG_A, rules()),
            &entry("a = 1\n"),
        );
        insert(
            &cache,
            &key(b"y = 2\n", CONFIG_A, rules()),
            &entry("b = 2\n"),
        );

        let tightened = Cache {
            max_size_bytes: 0,
            ..cache
        };
        let report = tightened.compact();

        assert_eq!(report.entries, 2);
        assert!(report.bytes > 0);
        assert_eq!(tightened.info().entries, 0);
    }

    #[test]
    fn compact_holds_a_generation_touched_inside_the_grace_window() {
        let (_tmp, cache) = cached();
        let live = generation_beside(&cache, "live");

        let report = cache.compact();

        assert_eq!(report.entries, 0);
        assert!(live.exists());
    }

    #[test]
    fn compact_holds_one_entry_at_the_smallest_cap() {
        let (_tmp, cache) = cached();
        let key_old = key(b"x = 1\n", CONFIG_A, rules());
        let key_new = key(b"y = 2\n", CONFIG_A, rules());
        insert(&cache, &key_old, &entry("a = 1\n"));
        insert(&cache, &key_new, &entry("b = 2\n"));
        age(&cache.path_for(&key_old));

        let capped = Cache {
            max_entries: 1,
            ..cache
        };
        let report = capped.compact();

        assert_eq!(report.entries, 1);
        assert!(capped.lookup(&key_old).is_none());
        assert!(capped.lookup(&key_new).is_some());
    }

    #[test]
    fn compact_prunes_a_generation_past_the_grace_window() {
        let (_tmp, cache) = cached();
        let dead = generation_beside(&cache, "dead");
        age(&dead);

        let report = cache.compact();

        assert_eq!(report.entries, 1);
        assert!(!dead.exists());
    }

    #[test]
    fn compact_leaves_an_entry_directly_in_the_store() {
        let (_tmp, cache) = cached();
        let flat = cache.store.path.join("a".repeat(64));
        fs_err::write(&flat, b"a pre-generation entry").expect("writes");

        let report = cache.compact();

        assert_eq!(report.entries, 0);
        assert!(flat.exists());
    }

    #[test]
    fn compact_returns_zeros_when_under_cap() {
        let (_tmp, cache) = cached();
        let key = key(b"x = 1\n", CONFIG_A, rules());
        insert(&cache, &key, &entry("y = 1\n"));
        assert_eq!(cache.compact(), CleanReport::default());
    }

    #[test]
    fn info_and_compact_leave_the_own_output_ledger_alone() {
        let (_tmp, cache) = cached();
        let key = key(b"x = 1\n", CONFIG_A, rules());
        cache.record_own_output(&key);
        cache.close();

        assert_eq!(cache.info().entries, 0);
        assert_eq!(cache.compact(), CleanReport::default());
        assert!(cache.owns_output(&key));
    }

    #[test]
    fn info_counts_entries_across_generations() {
        let (_tmp, cache) = cached();
        insert(
            &cache,
            &key(b"x = 1\n", CONFIG_A, rules()),
            &entry("a = 1\n"),
        );
        generation_beside(&cache, "older");

        assert_eq!(cache.info().entries, 2);
    }

    #[test]
    fn info_counts_entries_and_byte_total() {
        let (_tmp, cache) = cached();
        insert(
            &cache,
            &key(b"x = 1\n", CONFIG_A, rules()),
            &entry("y = 1\n"),
        );
        insert(
            &cache,
            &key(b"x = 2\n", CONFIG_A, rules()),
            &entry("y = 2\n"),
        );
        let info = cache.info();
        assert_eq!(info.entries, 2);
        assert!(info.bytes > 0);
        assert!(info.oldest_mtime.is_some());
        assert!(info.newest_mtime.is_some());
    }

    #[test]
    fn info_reports_the_allocated_bytes_and_both_end_times() {
        let (_tmp, cache) = cached();
        let fresh = key(b"x = 1\n", CONFIG_A, rules());
        let stale = key(b"x = 2\n", CONFIG_A, rules());
        sparse_entry(&cache, &fresh);
        age(&sparse_entry(&cache, &stale));
        let [fresh, stale] = [fresh, stale].map(|key| stat_of(&cache, &key));

        let info = cache.info();

        assert_eq!(info.bytes, fresh.allocated + stale.allocated);
        assert_eq!(info.oldest_mtime, Some(stale.modified));
        assert_eq!(info.newest_mtime, Some(fresh.modified));
    }

    #[test]
    fn info_reports_zeros_on_empty_cache() {
        let (_tmp, cache) = cached();
        let info = cache.info();
        assert_eq!(info.entries, 0);
        assert_eq!(info.bytes, 0);
        assert!(info.oldest_mtime.is_none());
        assert!(info.newest_mtime.is_none());
    }

    #[test]
    fn info_skips_tmp_sidecars() {
        let (_tmp, cache) = cached();
        fs_err::write(cache.root.path.join("orphan.123.tmp"), b"in flight").expect("writes");
        let info = cache.info();
        assert_eq!(info.entries, 0);
        assert_eq!(info.bytes, 0);
    }

    #[test]
    fn insert_holds_an_over_cap_entry_until_compact_runs() {
        let tmp = TempDir::new().expect("tempdir");
        let cache = cache_in(&tmp, 0);
        let key = key(b"x = 1\n", CONFIG_A, rules());

        insert(&cache, &key, &entry("y = 1\n"));

        assert!(cache.lookup(&key).is_some());
        cache.compact();
        assert!(cache.lookup(&key).is_none());
    }

    #[test]
    fn insert_leaves_no_tmp_sidecar_on_success() {
        let (_tmp, cache) = cached();
        let key = key(b"x = 1\n", CONFIG_A, rules());
        insert(&cache, &key, &entry("y = 1\n"));
        let tmp_count = fs_err::read_dir(&cache.root.path)
            .expect("read_dir")
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "tmp"))
            .count();
        assert_eq!(tmp_count, 0);
    }

    #[rstest]
    #[case::the_entry(entry("y = 1\n"))]
    #[case::a_notebook_rewrite(CacheEntry {
        diagnostics: Vec::new(),
        notebook: Some(NotebookCells {
            code: "x = 1\n".to_owned(),
            index: None,
        }),
        rewrite: Rewrite::notebook(
            vec!["x = 1\n".to_owned()],
            vec!["x  = 1\n".to_owned()],
            "{}\n".to_owned(),
        ),
        text: None,
        unstable: None,
    })]
    #[case::a_rendered_text_block(CacheEntry {
        text: Some(RenderedText::new(b"warning: a report\n", true)),
        ..entry("y = 1\n")
    })]
    #[case::a_settle_report(CacheEntry {
        unstable: Some(Box::new(UnstableRewrite {
            config_toml: CONFIG_A.to_owned(),
            first: "yy = 1\n".to_owned(),
            rules: vec![AlignEquals::SLUG],
            second: "yyy = 1\n".to_owned(),
        })),
        ..entry("yy = 1\n")
    })]
    #[case::a_skipped_rewrite(CacheEntry {
        diagnostics: Vec::new(),
        notebook: None,
        rewrite: Rewrite::Skipped,
        text: None,
        unstable: None,
    })]
    fn insert_then_lookup_round_trips(#[case] original: CacheEntry) {
        let (_tmp, cache) = cached();
        let key = key(b"x = 1\n", CONFIG_A, rules());
        insert(&cache, &key, &original);
        assert_eq!(cache.lookup(&key).expect("hit"), original);
    }

    #[rstest]
    #[case::a_corrupt_entry(Some(b"not postcard bytes".as_slice()))]
    #[case::a_missing_entry(None)]
    fn lookup_returns_none_for(#[case] written: Option<&[u8]>) {
        let (_tmp, cache) = cached();
        let key = key(b"x = 1\n", CONFIG_A, rules());
        if let Some(bytes) = written {
            fs_err::write(cache.path_for(&key), bytes).expect("writes");
        }
        assert!(cache.lookup(&key).is_none());
    }

    #[test]
    fn own_output_marker_round_trips_across_instances() {
        let (tmp, cache) = cached();
        let marked = key(b"y = 1\n", CONFIG_A, rules());
        let unmarked = key(b"z = 2\n", CONFIG_A, rules());
        cache.record_own_output(&marked);
        cache.close();

        let reopened = cache_in(&tmp, 100);

        assert!(reopened.owns_output(&marked));
        assert!(!reopened.owns_output(&unmarked));
    }

    #[test]
    fn owns_output_sees_markers_recorded_before_close() {
        let (_tmp, cache) = cached();
        let marked = key(b"y = 1\n", CONFIG_A, rules());
        let unmarked = key(b"z = 2\n", CONFIG_A, rules());
        cache.record_own_output(&marked);

        assert!(!cache.root.path.join(LEDGER).exists());
        assert!(cache.owns_output(&marked));
        assert!(!cache.owns_output(&unmarked));
    }

    #[test]
    fn compact_evicts_a_sparse_entry_by_size_of_and_leaves_sizes_within_cap() {
        let tmp = TempDir::new().expect("tempdir");
        let cache = cache_in(&tmp, 1);
        let kept = key(b"kept\n", CONFIG_A, rules());
        let sparse = key(b"sparse\n", CONFIG_A, rules());
        insert(&cache, &kept, &entry("kept\n"));
        let sparse_path = sparse_entry(&cache, &sparse);
        age(&sparse_path);
        let expected_bytes = size_of(&cache, &sparse).bytes;

        let report = cache.compact();

        assert_eq!(report.entries, 1);
        assert_eq!(report.bytes, expected_bytes);
        assert!(!sparse_path.exists());
        assert!(cache.lookup(&kept).is_some());
        #[cfg(unix)]
        {
            let (_, sizes) = cache.read::<Sizes>(SIZES).expect("a record");
            assert_eq!(sizes.len(), 1);
            assert!(sizes.values().map(|size| size.bytes).sum::<u64>() <= cache.max_size_bytes);
        }
    }

    /// Places something other than an entry under an entry's name, each link
    /// reaching a file past the size cap.
    #[cfg(unix)]
    #[rstest]
    #[case::a_directory(|_: &Path, name: &Path| fs_err::create_dir(name))]
    #[case::a_fifo(|_: &Path, name: &Path| {
        std::process::Command::new("mkfifo")
            .arg(name)
            .status()
            .map(|status| assert!(status.success()))
    })]
    #[case::a_second_link(|file: &Path, name: &Path| fs_err::hard_link(file, name))]
    #[case::a_symbolic_link(|file: &Path, name: &Path| fs_err::os::unix::fs::symlink(file, name))]
    fn what_is_no_entry_is_neither_counted_nor_evicted(
        #[case] place: fn(&Path, &Path) -> io::Result<()>,
    ) {
        let tmp = TempDir::new().expect("tempdir");
        let cache = cache_in(&tmp, 1).with_max_entries(1);
        let kept = key(b"x = 1\n", CONFIG_A, rules());
        insert(&cache, &kept, &entry("x = 1\n"));
        let before = cache.info();
        let file = tmp.path().join("outside");
        fs_err::write(&file, vec![0; OVER_A_MIB]).expect("writes");
        let placed = cache.path_for(&key(b"y = 2\n", CONFIG_A, rules()));
        place(&file, &placed).expect("places");

        assert_eq!(cache.info(), before);
        assert_eq!(cache.compact(), CleanReport::default());
        assert!(fs_err::symlink_metadata(placed).is_ok());
        assert!(cache.lookup(&kept).is_some());
    }

    /// Gives a sized entry a second link, which its inode does not show, so
    /// that only the metadata an eviction reads refuses it.
    #[cfg(unix)]
    #[test]
    fn a_sized_entry_given_a_second_link_is_not_evicted() {
        let tmp = TempDir::new().expect("tempdir");
        let cache = cache_in(&tmp, 0);
        let shared = key(b"x = 1\n", CONFIG_A, rules());
        insert(&cache, &shared, &entry("x = 1\n"));
        let path = cache.path_for(&shared);
        fs_err::hard_link(&path, tmp.path().join("outside")).expect("links the entry");

        assert_eq!(cache.compact(), CleanReport::default());
        assert!(path.exists());
    }

    /// Grows an entry once `measure` has read its metadata, so that only an
    /// eviction reading it again reports the greater size.
    #[cfg(unix)]
    #[test]
    fn an_eviction_reads_measured_metadata_once() {
        let tmp = TempDir::new().expect("tempdir");
        let grown = key(b"x = 1\n", CONFIG_A, rules());
        insert(&cache_in(&tmp, 0), &grown, &entry("x = 1\n"));
        let cache = cache_in(&tmp, 0);
        let bytes = size_of(&cache, &grown).bytes;
        let mut entries = cache.measure(&Sizes::default()).expect("measures");
        fs_err::write(cache.path_for(&grown), vec![0; OVER_A_MIB]).expect("grows the entry");

        let mut report = CleanReport::default();
        cache.evict(&mut entries, &mut report);

        assert_eq!((report.entries, report.bytes), (1, bytes));
    }

    /// Removes an entry once `measure` has read its metadata, so that the
    /// eviction's own removal of it fails.
    #[cfg(unix)]
    #[test]
    fn an_entry_an_eviction_fails_to_remove_stays_in_the_record() {
        let tmp = TempDir::new().expect("tempdir");
        let gone = key(b"x = 1\n", CONFIG_A, rules());
        insert(&cache_in(&tmp, 0), &gone, &entry("x = 1\n"));
        let cache = cache_in(&tmp, 0);
        let mut entries = cache.measure(&Sizes::default()).expect("measures");
        fs_err::remove_file(cache.path_for(&gone)).expect("removes the file");

        let mut report = CleanReport::default();
        cache.evict(&mut entries, &mut report);

        assert_eq!(report, CleanReport::default());
        assert_eq!(entries.len(), 1);
    }

    /// Takes every permission from an entry, which only a pass opening it
    /// needs.
    #[cfg(unix)]
    #[test]
    fn a_report_and_an_eviction_open_no_entry() {
        let tmp = TempDir::new().expect("tempdir");
        let cache = cache_in(&tmp, 0);
        let sealed = key(b"x = 1\n", CONFIG_A, rules());
        insert(&cache, &sealed, &entry("x = 1\n"));
        let path = cache.path_for(&sealed);
        seal(&path);

        assert_eq!(cache.info().entries, 1);
        assert_eq!(cache.compact().entries, 1);
        assert!(!path.exists());
    }

    /// Records sizes past the size cap for a directory whose measured total
    /// fits it and whose entries number exactly the entry cap, so that a pass
    /// evicting on the recorded total alone removes one.
    #[cfg(unix)]
    #[test]
    fn compact_saturates_recorded_totals_and_updates_stale_sizes_in_place() {
        let tmp = TempDir::new().expect("tempdir");
        let cache = cache_in(&tmp, 1);
        let first = key(b"a = 1\n", CONFIG_A, rules());
        let second = key(b"b = 2\n", CONFIG_A, rules());
        insert(&cache, &first, &entry("a = 1\n"));
        insert(&cache, &second, &entry("b = 2\n"));
        let actual: Sizes = [&first, &second]
            .into_iter()
            .map(|k| (k.0.into(), size_of(&cache, k)))
            .collect();
        let inflated: Sizes = actual
            .iter()
            .map(|(&k, &size)| {
                (
                    k,
                    Size {
                        bytes: u64::MAX,
                        ..size
                    },
                )
            })
            .collect();
        cache
            .write(SIZES, &inflated)
            .expect("writes inflated sizes");

        let reopened = cache_in(&tmp, 1).with_max_entries(2);
        let report = reopened.compact();

        assert_eq!(report, CleanReport::default());
        let (_, recorded) = reopened.read::<Sizes>(SIZES).expect("a record");
        assert_eq!(recorded, actual);
    }

    #[cfg(unix)]
    #[test]
    fn measure_prefers_a_fresh_recorded_entry_over_a_stale_inserted_one() {
        let (_tmp, cache) = cached();
        let shared = key(b"x = 1\n", CONFIG_A, rules());
        insert(&cache, &shared, &entry("x = 1\n"));
        let current = size_of(&cache, &shared);
        let mut recorded = Sizes::default();
        recorded.insert(
            shared.0.into(),
            Size {
                bytes: 12_345,
                inode: current.inode,
            },
        );
        cache.inserted.lock().expect("inserted mutex").insert(
            shared.0.into(),
            Size {
                bytes: 99_999,
                inode: current.inode.wrapping_add(1),
            },
        );

        let measured = cache.measure(&recorded).expect("measures");

        assert_eq!(occupied(&measured), 12_345);
    }

    /// Grows a sized entry in place, which a run never does to a file it
    /// publishes, so that only a pass reading its metadata again finds the
    /// directory past its cap.
    #[cfg(unix)]
    #[rstest]
    #[case::this_run_inserted(false)]
    #[case::an_earlier_run_recorded(true)]
    fn a_pass_within_both_caps_reads_no_sized_entry(#[case] recorded: bool) {
        let tmp = TempDir::new().expect("tempdir");
        let first = cache_in(&tmp, 1);
        let sized = key(b"x = 1\n", CONFIG_A, rules());
        insert(&first, &sized, &entry("x = 1\n"));
        let closing = if recorded {
            first.close();
            cache_in(&tmp, 1)
        } else {
            first
        };
        fs_err::write(closing.path_for(&sized), vec![0; OVER_A_MIB]).expect("grows the entry");
        insert(
            &closing,
            &key(b"y = 2\n", CONFIG_A, rules()),
            &entry("y = 2\n"),
        );

        closing.close();

        assert_eq!(closing.info().entries, 2);
    }

    /// Has another process leave an entry past the size cap without closing
    /// its run, then asserts the next run to close evicts for it.
    #[rstest]
    #[case::a_new_entry(b"z = 3\n")]
    #[case::one_over_an_entry_an_earlier_run_recorded(b"x = 1\n")]
    #[case::one_over_an_entry_this_run_inserted(b"y = 2\n")]
    fn a_closing_run_counts_what_another_process_wrote(#[case] source: &[u8]) {
        let tmp = TempDir::new().expect("tempdir");
        let earlier = cache_in(&tmp, 1);
        insert(
            &earlier,
            &key(b"x = 1\n", CONFIG_A, rules()),
            &entry("x = 1\n"),
        );
        earlier.close();
        let closing = cache_in(&tmp, 1);
        insert(
            &closing,
            &key(b"y = 2\n", CONFIG_A, rules()),
            &entry("y = 2\n"),
        );
        insert(
            &cache_in(&tmp, 1),
            &key(source, CONFIG_A, rules()),
            &entry(&"z".repeat(OVER_A_MIB)),
        );
        assert!(closing.info().bytes > closing.max_size_bytes);

        closing.close();

        assert!(closing.info().bytes <= closing.max_size_bytes);
    }

    #[test]
    fn runs_closing_at_once_hold_the_entry_cap() {
        let tmp = TempDir::new().expect("tempdir");
        let start = Barrier::new(4);
        std::thread::scope(|scope| {
            for run in 0..4_u32 {
                let (tmp, start) = (&tmp, &start);
                scope.spawn(move || {
                    let cache = cache_in(tmp, 100).with_max_entries(8);
                    start.wait();
                    for slot in 0..8_u32 {
                        let source = format!("x = {run}{slot}\n");
                        insert(
                            &cache,
                            &key(source.as_bytes(), CONFIG_A, rules()),
                            &entry(&source),
                        );
                    }
                    cache.close();
                });
            }
        });
        assert!(cache_in(&tmp, 100).info().entries <= 8);
    }

    #[cfg(unix)]
    #[test]
    fn a_damaged_size_record_is_measured_and_written_again() {
        let (_tmp, cache) = cached();
        insert(
            &cache,
            &key(b"x = 1\n", CONFIG_A, rules()),
            &entry("x = 1\n"),
        );
        let record = cache.root.path.join(SIZES);
        fs_err::write(&record, [0xff; 9]).expect("damages the record");

        cache.close();

        let (_, sizes) = cache.read::<Sizes>(SIZES).expect("a record");
        assert_eq!(sizes.len(), 1);
        assert!(sizes.values().map(|size| size.bytes).sum::<u64>() >= cache.info().bytes);
    }

    #[test]
    fn a_closed_run_leaves_only_names_a_sweep_removes() {
        let (_tmp, cache) = cached();
        let key = key(b"x = 1\n", CONFIG_A, rules());
        insert(&cache, &key, &entry("x = 1\n"));
        cache.record_own_output(&key);
        cache.close();
        let names = cache.root.names().expect("names");
        assert_eq!(names.iter().any(|name| name == SIZES), cfg!(unix));
        assert!(names.iter().all(|name| name == MARKER || recognized(name)));

        // The report counts the entry and the ledger.
        assert_eq!(cache.clean().expect("cleans").entries, 2);

        assert_eq!(cache.root.names().expect("names"), [MARKER]);
    }

    #[test]
    fn markers_take_no_lock_until_the_run_closes() {
        let (_tmp, cache) = cached();
        let ledger = cache.root.path.join(LEDGER);
        let holder = ownership(&cache.root, true, LOCK_WAIT).expect("holds the lock");
        for n in 0..3_u32 {
            cache.record_own_output(&key(&n.to_le_bytes(), CONFIG_A, rules()));
        }
        assert!(!ledger.exists());
        drop(holder);

        cache.close();

        assert_eq!(fs_err::metadata(&ledger).expect("ledger").len(), 3 * 32);
    }

    /// Closes a run of `recorded` markers over a ledger of `held` bytes,
    /// where `SLOTS` markers fill one.
    #[rstest]
    #[case::the_last_free_slots((SLOTS - 2) * 32, 2, SLOTS)]
    #[case::one_past_the_last_slot((SLOTS - 1) * 32, 2, 2)]
    #[case::a_torn_ledger(33, 2, 2)]
    #[case::more_than_one_ledger_holds(0, SLOTS + 1, SLOTS)]
    fn a_batch_lands_whole_or_starts_a_new_ledger(
        #[case] held: usize,
        #[case] recorded: usize,
        #[case] slots: usize,
    ) {
        let (_tmp, cache) = cached();
        let ledger = cache.root.path.join(LEDGER);
        fs_err::write(&ledger, vec![0; held]).expect("fills the ledger");
        let keys: Vec<_> = (0..recorded)
            .map(|n| key(&n.to_le_bytes(), CONFIG_A, rules()))
            .collect();
        keys.iter().for_each(|key| cache.record_own_output(key));

        cache.close();

        let bytes = fs_err::read(&ledger).expect("ledger");
        assert_eq!(bytes.len(), slots * 32);
        assert!(bytes.ends_with(keys[recorded - 1].0.as_bytes()));
    }
}
