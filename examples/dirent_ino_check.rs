//! Check whether `d_ino` from `readdir` can be trusted as an object identity.
//!
//! It cannot, on macOS. This example exists so the claim in the README is
//! reproducible rather than asserted, and so anyone proposing to use `d_ino`
//! to skip stat calls can see the counterexample on their own machine in two
//! seconds.
//!
//! ```shell
//! cargo run --example dirent_ino_check -- / /System/Library
//! ```
//!
//! On a Mac this prints every firmlinked directory at `/` — `/Users`,
//! `/Applications`, `/private`, `/opt`, `/Volumes` — each carrying a synthetic
//! `d_ino` around 2^60 that has nothing to do with the inode `stat` returns.

use std::fs;
use std::os::unix::fs::{DirEntryExt, MetadataExt};

fn main() {
    let dirs: Vec<String> = std::env::args().skip(1).collect();
    if dirs.is_empty() {
        eprintln!("usage: dirent_ino_check <DIR>...");
        std::process::exit(2);
    }

    for dir in dirs {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                eprintln!("{dir}: {error}");
                continue;
            }
        };

        let mut total = 0u32;
        let mut ino_agrees = 0u32;
        let mut type_agrees = 0u32;
        let mut mismatches = Vec::new();

        for entry in entries.flatten() {
            let stat = match fs::symlink_metadata(entry.path()) {
                Ok(stat) => stat,
                Err(_) => continue,
            };
            total += 1;

            if entry.ino() == stat.ino() {
                ino_agrees += 1;
            } else {
                mismatches.push((entry.path(), entry.ino(), stat.ino(), stat.dev()));
            }

            if let Ok(kind) = entry.file_type() {
                if kind.is_dir() == stat.is_dir() && kind.is_file() == stat.is_file() {
                    type_agrees += 1;
                }
            }
        }

        println!("{dir}  ({total} entries)");
        println!("  d_type agrees with stat : {type_agrees}/{total}");
        println!("  d_ino  agrees with stat : {ino_agrees}/{total}");
        for (path, dirent_ino, stat_ino, dev) in &mismatches {
            println!(
                "    d_ino {dirent_ino:<22} stat ino {stat_ino:<10} dev {dev:<11} {}",
                path.display()
            );
        }
        println!();
    }
}
