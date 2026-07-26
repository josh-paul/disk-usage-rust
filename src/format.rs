//! Human-readable formatting and the stdout report.

use chrono::{DateTime, Local};
use std::time::SystemTime;

use crate::fsinfo::{percent, FsStats};
use crate::walk::ScanReport;

const DECIMAL_UNITS: [&str; 7] = ["B", "kB", "MB", "GB", "TB", "PB", "EB"];

/// Render a byte count in decimal units, matching the Python implementation's
/// output (`round(value, 2)` with trailing zeros trimmed to one decimal).
///
/// Unlike that implementation this does not panic past `TB`: the unit table
/// runs to exabytes and the index is clamped, so a filesystem larger than
/// 999 TB formats rather than raising an index error.
pub fn human_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0.0B".to_string();
    }
    let mut offset = 0usize;
    let mut scaled = bytes as f64;
    while scaled >= 1000.0 && offset + 1 < DECIMAL_UNITS.len() {
        scaled /= 1000.0;
        offset += 1;
    }
    format!("{}{}", trim_decimals(scaled), DECIMAL_UNITS[offset])
}

/// Format to at most two decimal places, trimming trailing zeros but always
/// leaving at least one, so `2.0` stays `2.0` and `416.99` stays `416.99`.
fn trim_decimals(value: f64) -> String {
    let mut text = format!("{value:.2}");
    while text.ends_with('0') && !text.ends_with(".0") {
        text.pop();
    }
    text
}

/// Format a modification time as local civil time, or a placeholder when the
/// timestamp could not be read.
pub fn human_time(time: Option<SystemTime>) -> String {
    match time {
        Some(time) => {
            let local: DateTime<Local> = time.into();
            local.format("%Y-%m-%d %H:%M:%S").to_string()
        }
        None => "-".to_string(),
    }
}

/// Build the full stdout report.
pub fn report(stats: &FsStats, scan: &ScanReport) -> String {
    let mut out = String::new();

    out.push_str(&format!(
        "{:.2}% available disk space on {}\n",
        stats.percent_free(),
        scan.root.display()
    ));
    out.push_str(&format!(
        "Total: {}\tUsed: {}\tFree: {}\n\n",
        human_bytes(stats.total),
        human_bytes(stats.used),
        human_bytes(stats.free)
    ));

    out.push_str(&format!(
        "{:.2}% of Total Inodes are free.\n",
        stats.percent_inodes_free()
    ));
    out.push_str(&format!(
        "Total Inodes: {}\tUsed: {}\tFree: {}\n\n",
        stats.inodes_total, stats.inodes_used, stats.inodes_free
    ));

    out.push_str(&format!("Total directory count of {}\n", scan.dir_count));
    out.push_str(&format!(
        "The {} largest directories are:\n\n",
        scan.largest_dirs.len()
    ));
    for dir in &scan.largest_dirs {
        out.push_str(&format!(
            "{:<9}{:>7}  {}\n",
            human_bytes(dir.size),
            format!("{:.2}%", percent(dir.size, stats.used)),
            dir.path.display()
        ));
    }

    out.push_str(&format!("\nTotal file count of {}\n", scan.file_count));
    out.push_str(&format!(
        "The {} largest files are:\n\n",
        scan.largest_files.len()
    ));
    out.push_str(&format!(
        "{:<9}{:<20}{:>7}  File\n",
        "Size", "Modified", "%Used"
    ));
    for file in &scan.largest_files {
        out.push_str(&format!(
            "{:<9}{:<20}{:>7}  {}\n",
            human_bytes(file.size),
            human_time(file.modified),
            format!("{:.2}%", percent(file.size, stats.used)),
            file.path.display()
        ));
    }

    if scan.hardlinks_deduped > 0 {
        out.push_str(&format!(
            "\n{} entries skipped as additional links to already-counted inodes.\n",
            scan.hardlinks_deduped
        ));
    }

    if !scan.skipped_filesystems.is_empty() {
        out.push_str(&format!(
            "\n{} directories were not descended into because they are on a \
             different filesystem:\n",
            scan.skipped_filesystems.len()
        ));
        for path in scan.skipped_filesystems.iter().take(10) {
            out.push_str(&format!("  {}\n", path.display()));
        }
        if scan.skipped_filesystems.len() > 10 {
            out.push_str(&format!(
                "  ... and {} more\n",
                scan.skipped_filesystems.len() - 10
            ));
        }
        out.push_str("  (use --cross to include them)\n");
    }

    if !scan.errors.is_empty() {
        out.push_str(&format!(
            "\n{} paths could not be read and are not represented above:\n",
            scan.errors.len()
        ));
        for err in scan.errors.iter().take(10) {
            out.push_str(&format!("  {}: {}\n", err.path.display(), err.error));
        }
        if scan.errors.len() > 10 {
            out.push_str(&format!("  ... and {} more\n", scan.errors.len() - 10));
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::{human_bytes, human_time, trim_decimals};

    #[test]
    fn matches_the_python_formatting() {
        assert_eq!(human_bytes(0), "0.0B");
        assert_eq!(human_bytes(512), "512.0B");
        assert_eq!(human_bytes(2_000_000_000_000), "2.0TB");
        assert_eq!(human_bytes(416_990_000_000), "416.99GB");
        assert_eq!(human_bytes(1_580_000_000_000), "1.58TB");
    }

    #[test]
    fn does_not_overflow_the_unit_table() {
        // The Python implementation indexes a five-element unit list by
        // log(size), so anything past ~999TB raises IndexError. This clamps.
        let huge = u64::MAX;
        let formatted = human_bytes(huge);
        assert!(formatted.ends_with("EB"), "got {formatted}");
    }

    #[test]
    fn keeps_one_decimal_minimum() {
        assert_eq!(trim_decimals(2.0), "2.0");
        assert_eq!(trim_decimals(2.50), "2.5");
        assert_eq!(trim_decimals(416.99), "416.99");
    }

    #[test]
    fn missing_timestamp_renders_a_placeholder() {
        assert_eq!(human_time(None), "-");
    }
}
