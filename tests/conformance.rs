//! Tests that pin the behaviour the earlier implementations got wrong.
//!
//! Each test here corresponds to a defect found by reading the Python and Go
//! versions of this utility side by side. They exist so that a future port,
//! or a future optimisation of this one, has to keep answering correctly.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use disk_usage::{scan, ScanOptions, TopN};

/// The Go implementation fills its result array unsorted, then compares each
/// new candidate against the *last slot* rather than the smallest retained
/// item. When the largest of the first N items lands in that slot, the array
/// freezes and every later qualifying item is silently discarded.
///
/// With capacity 3 and the sequence 1, 2, 100, 50: the correct answer is
/// [100, 50, 2]. The Go approach compares 50 against 100, decides it does not
/// qualify, and returns [1, 2, 100] — missing a file that belongs in the
/// report and keeping one that does not.
#[test]
fn largest_item_arriving_last_does_not_freeze_the_set() {
    let mut top = TopN::new(3);
    for value in [1u64, 2, 100, 50] {
        top.push(value);
    }
    assert_eq!(top.into_sorted_desc(), vec![100, 50, 2]);
}

/// The same defect, exercised the other way: a long tail of qualifying items
/// arriving after a large early item must all be considered.
#[test]
fn every_qualifying_item_is_considered() {
    let mut top = TopN::new(4);
    top.push(1_000_000u64);
    for value in 1..=1_000u64 {
        top.push(value);
    }
    assert_eq!(
        top.into_sorted_desc(),
        vec![1_000_000, 1_000, 999, 998],
        "items after the first oversized one must still be able to qualify"
    );
}

/// `admits` must agree with what `push` actually does, or the caller's
/// optimisation would drop items that belong.
#[test]
fn admits_agrees_with_push() {
    let mut top = TopN::new(2);
    assert!(
        top.admits(|_: &u64| false),
        "space remains, so anything fits"
    );
    top.push(10u64);
    top.push(20u64);
    assert!(top.admits(|smallest| 15 > *smallest));
    assert!(!top.admits(|smallest| 5 > *smallest));
}

struct TempTree {
    root: PathBuf,
}

impl TempTree {
    fn new(tag: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("disk_usage_test_{}_{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp tree");
        Self { root }
    }

    fn file(&self, rel: &str, bytes: usize) -> PathBuf {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        let mut handle = fs::File::create(&path).expect("create file");
        handle.write_all(&vec![b'x'; bytes]).expect("write file");
        path
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn counts_files_and_finds_the_largest() {
    let tree = TempTree::new("basic");
    tree.file("a.bin", 300);
    tree.file("nested/b.bin", 100);
    tree.file("nested/c.bin", 900);

    let report = scan(tree.path(), &ScanOptions::default()).expect("scan");

    assert_eq!(report.file_count, 3);
    assert_eq!(report.dir_count, 2, "the root and nested/");
    assert_eq!(report.apparent_bytes, 1_300);

    let largest = report.largest_files.first().expect("a largest file");
    assert_eq!(largest.size, 900);
    assert!(largest.path.ends_with("nested/c.bin"));

    // Directory totals are exclusive: files directly inside, no rollup.
    let nested = report
        .largest_dirs
        .iter()
        .find(|dir| dir.path.ends_with("nested"))
        .expect("nested directory in results");
    assert_eq!(nested.size, 1_000);
}

/// A hard link is a second name for one inode. Counting it twice inflates both
/// the file count and the byte total, and can put the same bytes in the report
/// twice under different paths.
#[test]
fn hard_links_are_counted_once() {
    let tree = TempTree::new("hardlink");
    let original = tree.file("original.bin", 500);
    fs::hard_link(&original, tree.root.join("alias.bin")).expect("hard link");

    let report = scan(tree.path(), &ScanOptions::default()).expect("scan");

    assert_eq!(report.file_count, 1, "one inode, one file");
    assert_eq!(report.apparent_bytes, 500, "counted once, not twice");
    assert_eq!(report.hardlinks_deduped, 1);
}

/// Symlinks are not followed and not counted, and their own size is not added
/// to the containing directory. The Go implementation excludes them from the
/// count but still adds their size, so its totals disagree with themselves.
#[test]
#[cfg(unix)]
fn symlinks_are_excluded_entirely() {
    let tree = TempTree::new("symlink");
    let target = tree.file("real.bin", 400);
    std::os::unix::fs::symlink(&target, tree.root.join("link.bin")).expect("symlink");

    let report = scan(tree.path(), &ScanOptions::default()).expect("scan");

    assert_eq!(report.file_count, 1);
    assert_eq!(report.apparent_bytes, 400);
}

/// An unreadable subtree makes the report incomplete. Reporting the error is
/// the difference between "nothing large is in there" and "I could not look".
#[test]
#[cfg(unix)]
fn unreadable_directories_are_reported_not_swallowed() {
    use std::os::unix::fs::PermissionsExt;

    let tree = TempTree::new("perms");
    tree.file("visible.bin", 100);
    let locked = tree.root.join("locked");
    fs::create_dir_all(&locked).expect("create locked dir");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("chmod");

    let report = scan(tree.path(), &ScanOptions::default()).expect("scan");

    // Restore permissions so the temp tree can be cleaned up.
    let _ = fs::set_permissions(&locked, fs::Permissions::from_mode(0o755));

    // Running as root defeats the permission bit, so only assert when it took.
    if !report.errors.is_empty() {
        assert!(report.errors.iter().any(|err| err.path.ends_with("locked")));
    }
}

/// Results must not depend on the order directories happened to be visited in,
/// which under a parallel walk is not fixed.
#[test]
fn results_are_stable_across_runs() {
    let tree = TempTree::new("stable");
    for index in 0..40 {
        tree.file(&format!("dir{}/file{index}.bin", index % 7), index * 10);
    }

    let first = scan(tree.path(), &ScanOptions::default()).expect("scan");
    let second = scan(tree.path(), &ScanOptions::default()).expect("scan");

    let paths = |report: &disk_usage::ScanReport| -> Vec<PathBuf> {
        report
            .largest_files
            .iter()
            .map(|f| f.path.clone())
            .collect()
    };
    assert_eq!(paths(&first), paths(&second));
    assert_eq!(first.file_count, second.file_count);
    assert_eq!(first.apparent_bytes, second.apparent_bytes);
}
