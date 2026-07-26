disk-usage-rust
===============

`disk_usage` walks a filesystem from a starting location and reports the
partition's space and inode usage, the largest directories, and the largest
files.

This is the Rust member of a set of implementations of the same utility:

- [disk_usage_py](https://github.com/josh-paul/disk_usage_py) — Python
- [disk_usage](https://github.com/josh-paul/disk_usage) — Go
- **disk-usage-rust** — this one

The behaviour is meant to match. Where it deliberately differs, the reason is
documented below and at the point of divergence in the source.

Unlike the earlier two, this one is a **library first and a binary second**, so
the scan can be embedded in a tool that needs to answer "what is taking up
space here" without shelling out and parsing text.

Usage
-----

```shell
disk_usage [OPTIONS] <TARGET>

    -f, --files <N>     Number of largest files to report [default: 20]
    -d, --dirs <N>      Number of largest directories to report [default: 10]
    -x, --cross         Descend into other filesystems [default: stay on one]
    -q, --quiet         Suppress the progress line
    -j, --threads <N>   Worker threads [default: 4, see below]
    -h, --help          Print help
```

Exits `0` on a complete scan, `1` when some paths could not be read (the report
still prints, with the unreadable paths listed), and `2` on a usage error.

As a library:

```rust
use disk_usage::{fs_stats, scan, ScanOptions};
use std::path::Path;

let root = Path::new("/var/log");
let stats = fs_stats(root)?;
let report = scan(root, &ScanOptions::default())?;

for file in &report.largest_files {
    println!("{} {}", file.size, file.path.display());
}
```

Build
-----

```shell
cargo build --release
```

What this one fixes
-------------------

Reading the Python and Go implementations side by side surfaced defects in
both. Each is pinned by a test in `tests/conformance.rs`.

**The Go version can silently drop files that belong in the report.** It fills
its 20-slot result array unsorted, then compares each new candidate against the
*last slot* rather than against the smallest retained item. If the largest of
the first 20 files lands in that slot, nothing can displace it and the result
set freezes. Here the retained set is a binary min-heap, so the comparison is
always against the true minimum.

**The Python version sorts its retained list on every file.** Keeping the set
bounded is right; re-sorting per file is not. On a filesystem with 11.5M files
that is 11.5M sorts to produce 20 rows. The heap costs `O(log n)` and only when
an item actually qualifies.

**Starting from `/` on macOS breaks both, in opposite directions.** APFS volume
groups present a firmlinked directory such as `/Users` and its backing path
`/System/Volumes/Data/Users` as the same inode reached two ways, reporting the
same device. Neither path heuristics nor `st_dev` comparison can separate them.

- **Python** uses `os.path.ismount()`, which returns `False` for both, so it
  descends both and **counts everything twice**.
- **Go** enumerates real mount points via gosigar, so it skips
  `/System/Volumes/Data` — and therefore **omits the entire user data volume**,
  reporting only the sealed ~10GB system volume. *(Reasoned from its source;
  not run against `/` here.)*
- **This version** descends both and de-duplicates directories by
  `(device, inode)`, which is the only thing that can see the aliasing. The
  same mechanism counts a hard-linked file once rather than once per link.

Strict single-mount semantics — what all three were reaching for — are correct
on Linux, where every mount has its own `st_dev`. On macOS they produce the Go
behaviour, which is almost certainly not what anyone wants from `disk_usage /`.

**Neither reports unreadable paths.** A permission-denied subtree silently
truncates the answer, which is the difference between "nothing large is in
there" and "I could not look". Errors are collected, listed, and reflected in
the exit status.

This matters more on macOS than it sounds. Scanning a home directory from a
terminal without Full Disk Access produces output like:

```
140 paths could not be read and are not represented above:
  /Users/josh/.Trash: Operation not permitted (os error 1)
  /Users/josh/Pictures/Photos Library.photoslibrary: Operation not permitted (os error 1)
  /Users/josh/Library/Mail: Operation not permitted (os error 1)
  ... and 130 more
```

Note `Operation not permitted` (EPERM), not `Permission denied` (EACCES):
that is **TCC**, macOS's privacy layer, not POSIX permissions. The directories
it guards — photo libraries, Mail, Messages — are frequently among the largest
a user has. An implementation that swallows those errors reports confidently
while omitting hundreds of gigabytes. Grant the terminal Full Disk Access in
System Settings → Privacy & Security to see them, or read the skipped list and
know what the number excludes.

**Symlink accounting is inconsistent in Go.** It excludes symlinks from the
file count but still adds their size to the directory total. Here they are
excluded from both.

**Byte formatting overflows past ~999TB in Python.** `to_human_readable`
indexes a five-element unit table by `log(size)`, so a large enough value
raises `IndexError`. The unit table here runs to exabytes and the index is
clamped.

Known divergences between implementations
-----------------------------------------

These are behavioural differences that were found by comparing outputs, not
bugs in any single implementation. They are recorded because the whole point of
maintaining the same utility in several languages is that the outputs should be
comparable, and these are the places where they are not.

| | Python | Go | Rust |
|---|---|---|---|
| symlinks | counted | excluded from count, size still added to directory | excluded from both |
| hard links | counted once per link | counted once per link | counted once per inode (agrees with `du`) |
| free space | `f_bavail` | `f_bfree` (includes superuser-reserved) | `f_bavail` |
| directory count | only directories containing files | every directory | every directory |
| top-N algorithm | sort per file | guard then sort, with the freezing defect | bounded min-heap |
| unreadable paths | ignored | ignored | reported, exit 1 |
| skipped filesystems | not reported | not reported | listed, with `--cross` hint |
| directory sizes | exclusive | exclusive | exclusive |

Scale of the hard-link divergence, measured on one real home directory:
**727,634 entries** were additional links to inodes already counted — Cargo
hard-links every artifact between `target/debug/` and `target/debug/deps/`, and
Homebrew and `node_modules` do the same. The Python and Go implementations
count all 727,634 again. `du` does not, and neither does this.

Note the Go README describes its directory totals as "cumulative". They are
exclusive — the files directly inside a directory, with no rollup from
subdirectories. All three implementations behave the same way; only the
documentation differs.

Open question: APFS inode totals
--------------------------------

On macOS, `statvfs` reports total and free inodes that are synthetic — APFS
allocates inodes dynamically, so the figures are derived rather than fixed.

Comparing this implementation against the Python one revealed that they
**disagree on those figures on a Data volume while agreeing exactly on `/`**,
and the disagreement is stable rather than a sampling artifact:

```
path: ~/src/github.com/letta-ai/letta-code   (five consecutive calls each)
rustix::fs::statvfs   f_files 1549294272   f_ffree 1543448904   used 5845368
python os.statvfs     f_files 5844270415   f_ffree 5838425240   used 5845175
```

Both agree on **used** inodes, and on `/` both match `df -i` exactly. Only the
synthetic total and free figures differ, by a factor of roughly 3.8.

The cause has not been established, so nothing here is worked around: the
output format is unchanged, and the figures are reported as the platform
supplies them. Treat used-inode counts as meaningful on APFS and the
total/free figures as advisory. Contributions that identify the cause are
welcome.

Unverified curiosity: does `du -x` stop at a volume-group boundary?
------------------------------------------------------------------

`du -x` is documented as "stay on one filesystem", implemented as a device
comparison. Since `/` and `/System/Volumes/Data` share an `st_dev` on an APFS
volume group, `du -x /` should fail to stop at that boundary — the same defect
this tool's `one_filesystem` check has, for the same reason.

If so, `du` gets the right answer anyway, by accident. Its hard-link
de-duplication is keyed on `(dev, ino)`, and a firmlinked file has identical
`dev` and `ino` under both paths, so machinery written for hard links in the
1970s silently absorbs a filesystem feature from 2019. It would traverse
everything twice and still print a correct total.

Not confirmed — `du -x /` is a multi-minute run and has not been done here.
Recorded as a curiosity worth checking sometime, because if it holds it is a
nice artifact of how long a good primitive survives.

Rejected optimisation: de-duplicating before the stat
-----------------------------------------------------

`readdir` returns more than a name. A `struct dirent` also carries `d_type`
(file / directory / symlink) and `d_ino` (the inode number). That makes an
optimisation look obvious: check `d_ino` against the already-seen set *before*
paying for a stat, and skip the syscall entirely for entries that turn out to
be additional hard links. On a tree where 86% of one directory is hard-linked,
that sounds like a large win.

**It is unsound on macOS, and it fails in exactly the case this tool exists to
handle.**

On the sealed System volume, a firmlinked directory's entry carries a
*synthetic* inode number that has nothing to do with the object it names. Only
`stat` resolves it. Run `cargo run --example dirent_ino_check -- /` and see:

```
/Users         d_ino 1152921500312571374   stat ino 18488
/Applications  d_ino 1152921500311879701   stat ino 18492
/private       d_ino 1152921500312571455   stat ino 17512
/opt           d_ino 1152921500312571454   stat ino 18497
/Volumes       d_ino 1152921500312571375   stat ino 18498
```

Those `d_ino` values sit around 2^60. The real inode for `/Users` is 18488 —
the same number `/System/Volumes/Data/Users` reports, which is the entire basis
for de-duplicating them.

So an implementation trusting `d_ino` would see two distinct objects where
there is one, and **the double-counting bug would return** — quietly, presented
as a performance improvement, with every test still passing, because no test in
this repo crosses a firmlink boundary.

Since you would have to stat to confirm the inode anyway, the optimisation
saves nothing. It is recorded here so it does not get proposed again.

**`d_type`, by contrast, is reliable** — it agreed with `stat` on every entry
sampled across both the System and Data volumes, and `std`'s
`DirEntry::file_type()` already uses it, falling back to a stat only when the
filesystem reports `DT_UNKNOWN`.

Progress
--------

A scan of a large tree takes minutes, and a tool that prints nothing for
minutes is indistinguishable from a hung one. The Python implementation shows a
spinner; this shows real counters:

```
  scanning: 1,204,388 files in 118,004 dirs, 612.4GB (depth 7)
```

Three deliberate differences from the Python spinner:

- **It goes to stderr, and only when stderr is a terminal.** Redirect or pipe
  the report and there is no carriage-return noise in it. The Python version
  writes its spinner to stdout, which contaminates a redirected report.
- **Nothing is drawn for the first 300ms.** A scan that finishes quickly should
  print nothing at all; flashing a counter for a fifth of a second is noise,
  and the first sample is uninformative anyway.
- **It is throttled by wall clock, not by a file counter.** The Python version
  ticks every 5000 files, which couples update rate to filesystem speed. Time
  throttling looks the same on a slow network mount and a warm local SSD.

Progress is reported **from inside the worker threads**, once per 4,096-entry
stat batch and again when a directory finishes. Reporting only between BFS
levels — the obvious implementation — leaves the counter frozen for as long as
a level takes, and a level containing a Rust `target/debug/deps` takes minutes.
That is exactly when a user needs to see movement.

Workers use `try_lock` on the display: if another thread is already drawing,
the sample is dropped rather than queued. A worker must never block on a
terminal.

The figures shown are approximate and pre-de-duplication; only the final
report is authoritative.

As a library, `scan_with_progress` takes a callback and prints nothing itself,
so an embedding tool decides whether and how progress is surfaced.

Performance, and a wrong turn kept on the record
-----------------------------------------------

The dominant cost in this workload is **how many times the kernel has to search
a directory**, not how much data is asked for or how many threads are running.
A `stat` returns size, mtime, nlink, dev and inode in one call; the expense is
finding the thing you named.

```
lstat("/Users/josh/src/.../deps/libfoo.rlib")
    → 10 directory lookups, the last inside a 995,542-entry B-tree

statat(dirfd, "libfoo.rlib")
    → 1
```

Decomposing a ~995,000-entry `target/debug/deps`:

```
readdir only (ls -f)                                       25.17s
readdir + 1M stats, fts(3) relative paths, du, 1 thread    35.26s
readdir + 1M stats, full paths, this tool, 4 threads       96.75s
```

`du` did a million stats in roughly ten seconds on **one** thread; this tool
took roughly seventy on **four**. Not APFS pathology, not I/O latency, not lock
contention — `du` reads the same directory on the same kernel and does not
suffer. Switching to `statat` against a directory descriptor took the same
tree, same four threads, measured back to back, from **96.75s to 10.51s — 9.2x**.

### The wrong turn

Before that was found, considerable effort went into tuning thread count. The
table below is **obsolete**. It is kept because it is a clean example of
optimising the wrong layer: it measures the scaling of work that should not
have existed, which is exactly why adding threads bought so little.

Warm `/System/Library` (287,089 files), 18-core M5 Max, **pre-`statat`**:

| threads | wall | kernel CPU |
|---|---|---|
| 1 | 6.91s | 4.05s |
| 2 | 3.79s | 5.29s |
| 4 | 2.44s | 7.39s |
| 8 | 2.42s | 15.89s |
| 18 | 2.36s | 33.95s |

The conclusion drawn at the time — "scaling stops at 4, everything past it is
lock contention" — described a real symptom of a cause that had not been found.
The threads were contending over redundant path resolution. Remove the
redundancy and the shape changes entirely.

### What the default is, and why it is not trustworthy

**The default of 4 was derived from that obsolete model and has not been
re-established.** One clean post-fix sample suggested 8 beats 4 (8.29s against
10.51s) with a better CPU ratio, but repeated sweeps could not be reproduced:
on a machine in real use, cache state moved by far more than the effect being
measured — identical configurations varied by more than 20x across the session.

There are also two genuinely different regimes. Warm, the walk is CPU-bound.
Cold, it is bound by I/O latency: a ~300GB cold tree measured **545.90s wall
against 31s of total CPU**, idle 94% of the time waiting on dependent random
reads. NVMe supplies bandwidth and IOPS but cannot shorten a dependent chain.

So: benchmark on an idle machine before trusting any number here. `-j` exists
for exactly that.

Design notes
------------

**Stats resolve against a directory descriptor.** Each directory is opened
once, and every entry is stat'd with `statat(dirfd, name, SYMLINK_NOFOLLOW)`.
This is the single largest performance factor in the tool — see the threads
section above for the measurement. `std::fs::DirEntry::metadata()` cannot do
this: `DirEntry` stores the full path and `lstat`s it, and `read_dir` keeps its
descriptor private. Plain relative paths would not work either, since they
resolve against the process-global cwd, which cannot be correct for several
threads sitting in different directories at once.

**readdir is sequential, stat is not.** A directory stream has one position, so
enumeration cannot be parallelised. Stat calls can be. Entries are collected in
batches of `STAT_CHUNK` (4,096) and stat'd in parallel, which is what stops a
million-entry directory from pinning the walk to one thread. Batching rather
than collecting the whole listing keeps the buffered names bounded.

**Parallel by level, merged in bounded chunks.** The walk is breadth-first,
with each level's directories read in parallel and results merged serially in a
deterministic order. The serial merge keeps the de-duplication sets lock-free
and makes output identical from run to run, which matters for a tool whose main
use is comparison against its own earlier output. Merging happens every
`MERGE_CHUNK` (2,048) directories rather than once per level, so peak memory
tracks the chunk size instead of the widest level in the tree.

**Paths are built only for candidates — with one exception.** A file's
`PathBuf` is constructed only if it could actually enter the result set.
**Hard-linked files are the exception**: their path is built unconditionally,
because de-duplication is global and can only be resolved in the serial merge.
On a hard-link-dense tree that is the dominant allocation — measured at ~858k
paths and ~172MB, roughly 60% of peak RSS, of which about 85% is discarded once
the entry proves to be a duplicate link. Fixable by gating path construction on
a size threshold covering both categories; not yet done.

**Still not done.** Enumeration of one enormous directory remains
single-threaded, because `readdir` offers no parallelism. A level containing
such a directory finishes only when that enumeration does — though its stats
now proceed in parallel alongside it.

License
-------

Apache-2.0, matching the sibling implementations.
