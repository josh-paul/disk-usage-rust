//! Partition-level space and inode accounting.

use std::io;
use std::path::Path;

/// Space and inode usage for the filesystem containing a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FsStats {
    /// Total size of the filesystem, in bytes.
    pub total: u64,
    /// Bytes available to an unprivileged process (`f_bavail`).
    ///
    /// Note this is deliberately *not* `f_bfree`, which includes blocks
    /// reserved for the superuser. The Go implementation of this utility uses
    /// `f_bfree` and therefore reports a slightly larger free figure than the
    /// Python one on the same filesystem. `f_bavail` is what you can actually
    /// write to, so it is the honest number.
    pub free: u64,
    /// Bytes in use, including superuser-reserved blocks (`f_blocks - f_bfree`).
    pub used: u64,
    pub inodes_total: u64,
    pub inodes_free: u64,
    pub inodes_used: u64,
}

impl FsStats {
    /// Percentage of the filesystem that is available, 0.0 to 100.0.
    pub fn percent_free(&self) -> f64 {
        percent(self.free, self.total)
    }

    /// Percentage of inodes that are free, 0.0 to 100.0.
    pub fn percent_inodes_free(&self) -> f64 {
        percent(self.inodes_free, self.inodes_total)
    }
}

/// `part` as a percentage of `whole`. Returns 0.0 when `whole` is zero rather
/// than a NaN, so callers never have to special-case an empty filesystem.
pub fn percent(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        return 0.0;
    }
    (part as f64) * 100.0 / (whole as f64)
}

/// Read space and inode usage for the filesystem containing `path`.
pub fn fs_stats(path: &Path) -> io::Result<FsStats> {
    let stat = rustix::fs::statvfs(path).map_err(io::Error::from)?;

    let frsize = stat.f_frsize as u64;
    let blocks = stat.f_blocks as u64;
    let bfree = stat.f_bfree as u64;
    let bavail = stat.f_bavail as u64;
    let files = stat.f_files as u64;
    let ffree = stat.f_ffree as u64;

    Ok(FsStats {
        total: blocks.saturating_mul(frsize),
        free: bavail.saturating_mul(frsize),
        used: blocks.saturating_sub(bfree).saturating_mul(frsize),
        inodes_total: files,
        inodes_free: ffree,
        inodes_used: files.saturating_sub(ffree),
    })
}

#[cfg(test)]
mod tests {
    use super::{fs_stats, percent};
    use std::path::Path;

    #[test]
    fn percent_of_zero_is_zero_not_nan() {
        assert_eq!(percent(0, 0), 0.0);
        assert_eq!(percent(5, 0), 0.0);
    }

    #[test]
    fn percent_is_a_plain_ratio() {
        assert!((percent(25, 100) - 25.0).abs() < f64::EPSILON);
    }

    #[test]
    fn reads_the_current_filesystem() {
        let stats = fs_stats(Path::new(".")).expect("statvfs on cwd should succeed");
        assert!(stats.total > 0, "a mounted filesystem has a nonzero size");
        assert!(stats.free <= stats.total);
        assert!(stats.percent_free() >= 0.0 && stats.percent_free() <= 100.0);
    }
}
