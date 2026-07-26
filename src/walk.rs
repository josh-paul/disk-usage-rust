//! Parallel filesystem walk with inode-identity de-duplication.

use rayon::prelude::*;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::Duration;

use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use std::time::SystemTime;

use crate::topn::TopN;

/// One of the largest files found.
#[derive(Debug, Clone)]
pub struct FileEntry {
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub path: PathBuf,
}

// Ordering is by size, with the path as a tiebreak so that results are stable
// across runs regardless of the order directories were visited in.
impl Ord for FileEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.size
            .cmp(&other.size)
            .then_with(|| self.path.cmp(&other.path))
    }
}
impl PartialOrd for FileEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for FileEntry {
    fn eq(&self, other: &Self) -> bool {
        self.size == other.size && self.path == other.path
    }
}
impl Eq for FileEntry {}

/// One of the largest directories found, by the size of the files directly
/// inside it.
#[derive(Debug, Clone)]
pub struct DirTotal {
    pub size: u64,
    pub path: PathBuf,
}

impl Ord for DirTotal {
    fn cmp(&self, other: &Self) -> Ordering {
        self.size
            .cmp(&other.size)
            .then_with(|| self.path.cmp(&other.path))
    }
}
impl PartialOrd for DirTotal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for DirTotal {
    fn eq(&self, other: &Self) -> bool {
        self.size == other.size && self.path == other.path
    }
}
impl Eq for DirTotal {}

/// A path that could not be read. Collected rather than discarded, because a
/// permission-denied subtree silently truncates the answer and the caller
/// deserves to know the report is incomplete.
#[derive(Debug)]
pub struct WalkError {
    pub path: PathBuf,
    pub error: io::Error,
}

/// Knobs for [`scan`].
#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// How many of the largest files to retain.
    pub top_files: usize,
    /// How many of the largest directories to retain.
    pub top_dirs: usize,
    /// Do not descend into directories on a different device than the root.
    ///
    /// `st_dev` comparison is the correct primitive on both Linux and macOS,
    /// though for different reasons that happen to coincide:
    ///
    /// - **Linux** gives every mount a distinct `st_dev`, so this is exactly
    ///   "stay on one mount".
    /// - **macOS** gives every genuinely separate filesystem a distinct
    ///   `st_dev` too, but *synthesises a shared one* for the members of an
    ///   APFS volume group. Measured on this machine: 12 mount entries, 10
    ///   distinct devices, and the only pair sharing a device is `/` and
    ///   `/System/Volumes/Data` — the volume group. So the shared device
    ///   number encodes precisely the semantic wanted: treat the group as one
    ///   filesystem, exclude everything else.
    ///
    /// **Do not "fix" this by consulting the mount table.** From `/` on macOS
    /// that would treat `/System/Volumes/Data` as a boundary and exclude the
    /// entire user data volume — every home directory — reporting only the
    /// sealed ~10GB system volume. The Go implementation of this utility takes
    /// that approach via a mount list, and that is its behaviour.
    ///
    /// The price of admitting the volume group is that firmlinked directories
    /// appear under two paths. That is handled by inode identity, not by path
    /// or mount heuristics, neither of which can see the aliasing at all.
    pub one_filesystem: bool,
    /// Worker threads for reading directories. `0` selects the default.
    ///
    /// The default is deliberately **much lower than the core count**. This
    /// workload is bound by filesystem metadata locks, not by CPU or by device
    /// bandwidth, so past a handful of threads the extra workers spin in the
    /// kernel contending with each other. Measured on an 18-core M5 Max
    /// against `/System/Library` (287,089 files):
    ///
    /// | threads | wall | kernel CPU |
    /// |---|---|---|
    /// | 1 | 6.91s | 4.05s |
    /// | 2 | 3.79s | 5.29s |
    /// | **4** | **2.44s** | **7.39s** |
    /// | 8 | 2.42s | 15.89s |
    /// | 16 | 2.43s | 31.92s |
    /// | 18 | 2.36s | 33.95s |
    ///
    /// Scaling effectively stops at four. Past that, wall-clock gains are
    /// small and inconsistent between runs (0-17% depending on how warm the
    /// metadata cache is) while kernel CPU rises 4-5x every time. That is heat
    /// and battery bought at a terrible exchange rate, so the default trades
    /// the last few percent for a quarter of the system load.
    ///
    /// **Caveat: that table is the warm-cache regime only.** Cold, the walk is
    /// bound by I/O latency rather than by locks — a ~300GB cold tree measured
    /// 545.90s wall against 1.42s user and 29.31s sys, i.e. idle 94% of the
    /// time waiting on dependent random reads. More threads plausibly help
    /// there by keeping more chains in flight. That has not been measured, so
    /// 4 is validated for warm and repeat scans and unvalidated for cold ones.
    ///
    /// **That table predates the switch to `statat` and is obsolete.** It
    /// measured thread scaling while every stat was re-resolving a full path;
    /// resolving against a directory fd instead took the same tree from 96.75s
    /// to 10.51s on the same four threads. The thread work had been
    /// parallelising waste. The default of 4 was chosen from the old model and
    /// has not been re-derived — see the README for why the re-measurement
    /// could not be made to hold still.
    pub threads: usize,
}

/// Threads beyond this contend on filesystem metadata locks rather than doing
/// useful work. See [`ScanOptions::threads`] for the measurements.
pub const DEFAULT_THREADS: usize = 4;

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            top_files: 20,
            top_dirs: 10,
            one_filesystem: true,
            threads: 0,
        }
    }
}

impl ScanOptions {
    /// Resolve `threads`, applying the default and never exceeding the number
    /// of cores actually available.
    fn effective_threads(&self) -> usize {
        let available = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(DEFAULT_THREADS);
        if self.threads == 0 {
            DEFAULT_THREADS.min(available)
        } else {
            self.threads.min(available)
        }
    }
}

/// The result of walking a tree.
#[derive(Debug)]
pub struct ScanReport {
    pub root: PathBuf,
    /// Directories visited, including the root and including empty ones.
    pub dir_count: u64,
    /// Regular files counted. Symlinks are excluded; additional hard links to
    /// an already-counted inode are excluded.
    pub file_count: u64,
    /// Sum of the sizes of every counted file.
    pub apparent_bytes: u64,
    pub largest_files: Vec<FileEntry>,
    pub largest_dirs: Vec<DirTotal>,
    /// Entries skipped because their inode had already been counted.
    pub hardlinks_deduped: u64,
    /// Directories not descended into because they sit on a different
    /// filesystem than the root. Recorded rather than silently dropped: an
    /// unexamined subtree is a hole in the answer, and the reader deserves to
    /// know where the holes are.
    pub skipped_filesystems: Vec<PathBuf>,
    pub errors: Vec<WalkError>,
}

/// A file whose inode may already have been counted elsewhere, so it must be
/// resolved against the global seen-set rather than tallied in a worker.
struct LinkedFile {
    size: u64,
    modified: Option<SystemTime>,
    path: PathBuf,
    dev: u64,
    ino: u64,
}

/// A subdirectory discovered during a read, with the identity needed to decide
/// whether it has already been visited by another path.
struct SubDir {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

/// Everything one worker learned from reading one directory.
struct DirScan {
    path: PathBuf,
    /// Size of singly-linked regular files directly inside this directory.
    exclusive_size: u64,
    file_count: u64,
    top_files: TopN<FileEntry>,
    linked: Vec<LinkedFile>,
    subdirs: Vec<SubDir>,
    errors: Vec<WalkError>,
}

/// Interim state, reported as the walk proceeds.
///
/// A scan of a large filesystem takes minutes, and a tool that prints nothing
/// for minutes is indistinguishable from a hung one. Throttling and formatting
/// belong to the caller, which is the only party that knows whether anyone is
/// watching.
///
/// These figures are **approximate and pre-de-duplication**. They are counted
/// by the worker threads as entries are stat'd, so hard-linked files that will
/// later be collapsed are included here. Only [`ScanReport`] is authoritative.
///
/// Reporting happens *inside* the workers, every [`PROGRESS_EVERY`] entries as
/// well as at each directory boundary. Reporting only at directory boundaries
/// is not enough: a single directory can hold hundreds of thousands of entries
/// and is read by one thread, so the counter would sit frozen for minutes on
/// exactly the trees where progress matters most.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub dirs_visited: u64,
    pub files_counted: u64,
    pub bytes_counted: u64,
    /// Breadth-first depth below the root, starting at 0.
    pub depth: usize,
}

/// How many directory entries a worker processes between progress reports.
pub const PROGRESS_EVERY: u64 = 512;

/// How many directory entries are stat'd in one parallel batch.
///
/// `readdir` on a single directory is inherently sequential, but the `lstat`
/// of each entry is not. Interleaving them in one loop — the obvious shape —
/// means a directory with a million entries is processed by exactly one
/// thread, no matter how many are idle. A Rust `target/debug/deps` really does
/// hold ~995,000 entries in one directory, and that is where this tool spent
/// most of a nine-minute scan.
///
/// So entries are collected in batches and stat'd in parallel. Batching rather
/// than collecting the whole listing keeps the buffered `DirEntry` count
/// bounded; a million of them at once is its own problem.
pub const STAT_CHUNK: usize = 4096;

/// How many directories are scanned in parallel before their results are
/// merged and freed.
///
/// Without this, an entire breadth-first level is materialised before any of
/// it is merged, and a level can hold hundreds of thousands of directories.
/// Each carries its own retained-file paths, every hard-linked file's path,
/// and every subdirectory's path — so peak memory scaled with the widest level
/// in the tree rather than with the answer being produced.
///
/// This is the same failure the Python implementation's `_process_files`
/// guards against at the file level ("by keeping a pruned data set, we do not
/// face the penalties of extremely large ordered data sets in memory"). The
/// bounded top-N here fixes that axis; chunked merging fixes the one above it.
pub const MERGE_CHUNK: usize = 2048;

/// Counters shared across workers so progress can be reported from inside a
/// long-running directory read rather than only between levels.
#[derive(Default)]
struct Counters {
    dirs: AtomicU64,
    files: AtomicU64,
    bytes: AtomicU64,
}

impl Counters {
    fn snapshot(&self, depth: usize) -> Progress {
        Progress {
            dirs_visited: self.dirs.load(AtomicOrdering::Relaxed),
            files_counted: self.files.load(AtomicOrdering::Relaxed),
            bytes_counted: self.bytes.load(AtomicOrdering::Relaxed),
            depth,
        }
    }
}

/// Walk `root` and report usage.
///
/// See [`scan_with_progress`] to observe the walk while it runs.
pub fn scan(root: &Path, options: &ScanOptions) -> io::Result<ScanReport> {
    scan_with_progress(root, options, &|_| {})
}

/// Walk `root`, invoking `on_progress` once per directory visited.
///
/// The walk is breadth-first by level, with each level's directories read in
/// parallel and the results merged in a deterministic order. Merging serially
/// keeps the de-duplication sets lock-free, makes the output identical from
/// run to run, and means progress can be reported without any shared counters
/// or atomics.
///
/// Directories are de-duplicated by `(device, inode)`, never by path. On macOS
/// APFS volume groups a firmlinked directory such as `/Users` and its backing
/// path `/System/Volumes/Data/Users` are the same inode presented twice, and
/// they report the same device, so `ismount`-style path heuristics cannot tell
/// them apart. Inode identity can, which is why both earlier implementations
/// of this utility report every entry twice when started from `/` and this one
/// does not.
pub fn scan_with_progress(
    root: &Path,
    options: &ScanOptions,
    on_progress: &(dyn Fn(Progress) + Sync),
) -> io::Result<ScanReport> {
    let root_meta = fs::symlink_metadata(root)?;
    if !root_meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a directory", root.display()),
        ));
    }
    let root_dev = root_meta.dev();

    let mut seen_dirs: HashSet<(u64, u64)> = HashSet::new();
    seen_dirs.insert((root_meta.dev(), root_meta.ino()));
    let mut seen_files: HashSet<(u64, u64)> = HashSet::new();

    let mut top_files = TopN::new(options.top_files);
    let mut top_dirs = TopN::new(options.top_dirs);
    let mut dir_count = 0u64;
    let mut file_count = 0u64;
    let mut apparent_bytes = 0u64;
    let mut hardlinks_deduped = 0u64;
    let mut errors: Vec<WalkError> = Vec::new();
    let mut skipped_filesystems: Vec<PathBuf> = Vec::new();

    let counters = Counters::default();

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(options.effective_threads())
        .thread_name(|i| format!("disk_usage-{i}"))
        .build()
        .map_err(|error| io::Error::other(error.to_string()))?;

    let mut level: Vec<PathBuf> = vec![root.to_path_buf()];
    let mut depth = 0usize;

    while !level.is_empty() {
        let mut next_level: Vec<PathBuf> = Vec::new();

        // Merge in bounded chunks so peak memory tracks the chunk size, not
        // the width of the level. Chunks are processed in order, so results
        // stay identical to merging the level in one pass.
        for chunk in level.chunks(MERGE_CHUNK) {
            let scans: Vec<DirScan> = pool.install(|| {
                chunk
                    .par_iter()
                    .map(|dir| read_directory(dir, options, &counters, depth, on_progress))
                    .collect()
            });

            for mut scan in scans {
                dir_count += 1;
                errors.append(&mut scan.errors);

                let mut dir_size = scan.exclusive_size;
                file_count += scan.file_count;
                apparent_bytes += scan.exclusive_size;
                top_files.merge(scan.top_files);

                for linked in scan.linked {
                    if seen_files.insert((linked.dev, linked.ino)) {
                        dir_size += linked.size;
                        file_count += 1;
                        apparent_bytes += linked.size;
                        top_files.push(FileEntry {
                            size: linked.size,
                            modified: linked.modified,
                            path: linked.path,
                        });
                    } else {
                        hardlinks_deduped += 1;
                    }
                }

                top_dirs.push(DirTotal {
                    size: dir_size,
                    path: scan.path,
                });

                for sub in scan.subdirs {
                    if options.one_filesystem && sub.dev != root_dev {
                        skipped_filesystems.push(sub.path);
                        continue;
                    }
                    if seen_dirs.insert((sub.dev, sub.ino)) {
                        next_level.push(sub.path);
                    }
                }
            }
        }

        level = next_level;
        depth += 1;
    }

    Ok(ScanReport {
        root: root.to_path_buf(),
        dir_count,
        file_count,
        apparent_bytes,
        largest_files: top_files.into_sorted_desc(),
        largest_dirs: top_dirs.into_sorted_desc(),
        hardlinks_deduped,
        skipped_filesystems,
        errors,
    })
}

/// Read a single directory. Runs on a worker thread and touches no shared
/// state, so nothing here needs a lock.
fn read_directory(
    dir: &Path,
    options: &ScanOptions,
    counters: &Counters,
    depth: usize,
    on_progress: &(dyn Fn(Progress) + Sync),
) -> DirScan {
    let mut scan = DirScan {
        path: dir.to_path_buf(),
        exclusive_size: 0,
        file_count: 0,
        top_files: TopN::new(options.top_files),
        linked: Vec::new(),
        subdirs: Vec::new(),
        errors: Vec::new(),
    };

    // One `open` for the directory, then every stat below is resolved
    // against this descriptor. `du` does the same thing via `fts(3)`, and it
    // is the single largest performance factor in this tool: a full-path
    // `lstat` re-resolves every parent component and then looks the name up in
    // the directory, which in a ~1M-entry directory is the expensive part.
    // Measured on such a directory: 71s of stat time with full paths against
    // ~10s single-threaded for `du` with relative ones.
    let dirfd = match rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(errno) => {
            scan.errors.push(WalkError {
                path: dir.to_path_buf(),
                error: io::Error::from(errno),
            });
            return scan;
        }
    };

    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            scan.errors.push(WalkError {
                path: dir.to_path_buf(),
                error,
            });
            return scan;
        }
    };

    counters.dirs.fetch_add(1, AtomicOrdering::Relaxed);

    // Phase 1 collects names sequentially, because readdir has no parallelism
    // to offer. Phase 2 stats a batch in parallel against the directory fd,
    // because that does. Splitting them is what stops one enormous directory
    // from pinning the whole walk to a single thread.
    let mut pending: Vec<OsString> = Vec::with_capacity(STAT_CHUNK);
    for entry in entries {
        match entry {
            Ok(entry) => pending.push(entry.file_name()),
            Err(error) => scan.errors.push(WalkError {
                path: dir.to_path_buf(),
                error,
            }),
        }
        if pending.len() >= STAT_CHUNK {
            stat_batch(
                &mut scan,
                &dirfd,
                dir,
                &mut pending,
                counters,
                depth,
                on_progress,
            );
        }
    }
    if !pending.is_empty() {
        stat_batch(
            &mut scan,
            &dirfd,
            dir,
            &mut pending,
            counters,
            depth,
            on_progress,
        );
    }

    on_progress(counters.snapshot(depth));
    scan
}

/// Stat a batch of entries in parallel, then fold the results serially.
///
/// The parallel half does metadata only and builds no paths. The serial half
/// decides what to keep and materialises a `PathBuf` solely for entries that
/// earn one, which is what keeps a million-entry directory from producing a
/// million paths.
fn stat_batch(
    scan: &mut DirScan,
    dirfd: &OwnedFd,
    dir: &Path,
    pending: &mut Vec<OsString>,
    counters: &Counters,
    depth: usize,
    on_progress: &(dyn Fn(Progress) + Sync),
) {
    // `SYMLINK_NOFOLLOW` so a symlink reports as a symlink rather than as
    // whatever it points at. Resolving against `dirfd` means the kernel looks
    // up one name instead of re-walking the whole path.
    let stats: Vec<Result<rustix::fs::Stat, rustix::io::Errno>> = pending
        .par_iter()
        .map(|name| rustix::fs::statat(dirfd, name.as_os_str(), AtFlags::SYMLINK_NOFOLLOW))
        .collect();

    for (name, stat) in pending.iter().zip(stats) {
        let stat = match stat {
            Ok(stat) => stat,
            Err(errno) => {
                scan.errors.push(WalkError {
                    path: dir.join(name),
                    error: io::Error::from(errno),
                });
                continue;
            }
        };

        let kind = FileType::from_raw_mode(stat.st_mode as _);
        let dev = stat.st_dev as u64;
        let ino = stat.st_ino;

        if kind == FileType::Directory {
            scan.subdirs.push(SubDir {
                path: dir.join(name),
                dev,
                ino,
            });
            continue;
        }

        // Symlinks are excluded entirely: not counted, and their own size is
        // not added to the directory total. The Go implementation excludes
        // them from the count but still adds their size, which makes its
        // directory totals disagree with its file count.
        if kind != FileType::RegularFile {
            continue;
        }

        let size = stat.st_size as u64;
        let modified = mtime_to_system_time(stat.st_mtime, stat.st_mtime_nsec as u32);
        counters.files.fetch_add(1, AtomicOrdering::Relaxed);
        counters.bytes.fetch_add(size, AtomicOrdering::Relaxed);

        if stat.st_nlink as u64 > 1 {
            // Deferred: another directory may hold a link to this same inode,
            // and only the serial merge can see the whole picture.
            scan.linked.push(LinkedFile {
                size,
                modified,
                path: dir.join(name),
                dev,
                ino,
            });
            continue;
        }

        scan.file_count += 1;
        scan.exclusive_size += size;
        // The path is materialised only for a file that is actually a
        // candidate for the result set.
        if scan.top_files.admits(|smallest| size > smallest.size) {
            scan.top_files.push(FileEntry {
                size,
                modified,
                path: dir.join(name),
            });
        }
    }

    pending.clear();
    on_progress(counters.snapshot(depth));
}

/// Convert a raw mtime into a `SystemTime`, tolerating timestamps before the
/// epoch rather than panicking on them.
fn mtime_to_system_time(secs: i64, nsecs: u32) -> Option<SystemTime> {
    let base = SystemTime::UNIX_EPOCH;
    if secs >= 0 {
        base.checked_add(Duration::new(secs as u64, nsecs))
    } else {
        base.checked_sub(Duration::new(secs.unsigned_abs(), 0))
            .and_then(|t| t.checked_add(Duration::new(0, nsecs)))
    }
}
