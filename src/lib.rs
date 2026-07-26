//! Walk a filesystem from a starting location and report pertinent usage
//! data: partition space, inode usage, the largest directories, and the
//! largest files.
//!
//! This is the Rust member of a set of implementations of the same utility
//! ([Python][py], [Go][go]). The behaviour is meant to be the same; where it
//! deliberately differs, the reason is documented at the point of divergence
//! and summarised in the README.
//!
//! It is a library first and a binary second, so the scan can be embedded in
//! a larger tool that needs to answer "what is taking up space here" without
//! shelling out and parsing text.
//!
//! ```no_run
//! use disk_usage::{fs_stats, scan, ScanOptions};
//! use std::path::Path;
//!
//! let root = Path::new(".");
//! let stats = fs_stats(root)?;
//! let report = scan(root, &ScanOptions::default())?;
//! println!("{} files, largest is {:?}", report.file_count, report.largest_files.first());
//! # Ok::<(), std::io::Error>(())
//! ```
//!
//! [py]: https://github.com/josh-paul/disk_usage_py
//! [go]: https://github.com/josh-paul/disk_usage

pub mod format;
pub mod fsinfo;
pub mod topn;
pub mod walk;

pub use format::{human_bytes, human_time, report};
pub use fsinfo::{fs_stats, percent, FsStats};
pub use topn::TopN;
pub use walk::{
    scan, scan_with_progress, DirTotal, FileEntry, Progress, ScanOptions, ScanReport, WalkError,
};
