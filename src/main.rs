use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use disk_usage::{
    format::report, fs_stats, human_bytes, scan_with_progress, Progress, ScanOptions,
};

const USAGE: &str = "\
disk_usage - report filesystem usage from a starting location down

USAGE:
    disk_usage [OPTIONS] <TARGET>

ARGS:
    <TARGET>    Directory to start walking from

OPTIONS:
    -f, --files <N>     Number of largest files to report [default: 20]
    -d, --dirs <N>      Number of largest directories to report [default: 10]
    -x, --cross         Descend into other filesystems [default: stay on one]
    -q, --quiet         Suppress the progress line
    -j, --threads <N>   Worker threads [default: 4 - see below]
    -h, --help          Print this message

This workload is bound by filesystem metadata locks, not by CPU or device
bandwidth, so the default thread count is 4 rather than the core count.
Measured on 287,089 files: 4 threads take 2.44s using 7.4s of kernel CPU,
while 18 threads take 2.36s using 34s. More threads buy 3% for 4.6x the heat.

Progress is written to stderr, and only when stderr is a terminal, so the
report on stdout stays clean when redirected or piped.
";

/// How long a scan must run before any progress is shown at all. A scan that
/// finishes quickly should print nothing: flashing a counter for a fifth of a
/// second is noise, and the first sample is always uninformative anyway
/// because almost no work has happened yet.
const PROGRESS_DELAY: Duration = Duration::from_millis(300);

/// Roughly ten updates a second thereafter: fast enough to look alive, slow
/// enough that rendering never competes with the walk for the terminal.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

struct Args {
    target: PathBuf,
    options: ScanOptions,
    quiet: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut options = ScanOptions::default();
    let mut target: Option<PathBuf> = None;
    let mut quiet = false;
    let mut argv = std::env::args_os().skip(1);

    while let Some(arg) = argv.next() {
        let text = arg.to_string_lossy().into_owned();
        match text.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            "-x" | "--cross" => options.one_filesystem = false,
            "-q" | "--quiet" => quiet = true,
            "-j" | "--threads" => options.threads = parse_count(argv.next(), "--threads")?,
            "-f" | "--files" => options.top_files = parse_count(argv.next(), "--files")?,
            "-d" | "--dirs" => options.top_dirs = parse_count(argv.next(), "--dirs")?,
            other if other.starts_with('-') => return Err(format!("unrecognised option: {other}")),
            _ if target.is_none() => target = Some(PathBuf::from(arg)),
            other => return Err(format!("unexpected extra argument: {other}")),
        }
    }

    match target {
        Some(target) => Ok(Args {
            target,
            options,
            quiet,
        }),
        None => Err("you must provide a single location to start from".to_string()),
    }
}

fn parse_count(value: Option<std::ffi::OsString>, flag: &str) -> Result<usize, String> {
    let value = value.ok_or_else(|| format!("{flag} requires a number"))?;
    value
        .to_string_lossy()
        .parse::<usize>()
        .map_err(|_| format!("{flag} requires a number, got {}", value.to_string_lossy()))
}

/// Renders the progress line to stderr, throttled by wall clock.
///
/// Throttling by elapsed time rather than by a file counter (as the Python
/// implementation does, every 5000 files) decouples how often the line updates
/// from how fast the filesystem happens to be. A slow network mount and a warm
/// local SSD both tick at the same visible rate.
struct ProgressState {
    /// Earliest instant at which the next draw may happen. Starts one
    /// `PROGRESS_DELAY` in the future so quick scans never draw at all.
    next_draw: Instant,
    drawn_once: bool,
}

struct ProgressLine {
    enabled: bool,
    state: Mutex<ProgressState>,
}

impl ProgressLine {
    fn new(quiet: bool) -> Self {
        Self {
            // Nothing is written when stderr is redirected, so piping the
            // report or capturing it in CI produces no carriage-return noise.
            enabled: !quiet && std::io::stderr().is_terminal(),
            state: Mutex::new(ProgressState {
                next_draw: Instant::now() + PROGRESS_DELAY,
                drawn_once: false,
            }),
        }
    }

    /// Called concurrently from every worker thread.
    fn update(&self, progress: Progress) {
        if !self.enabled {
            return;
        }
        // `try_lock`, not `lock`: if another worker is already drawing, skip
        // this sample rather than queueing behind it. Workers must never
        // block on the display.
        let Ok(mut state) = self.state.try_lock() else {
            return;
        };
        let now = Instant::now();
        if now < state.next_draw {
            return;
        }
        state.next_draw = now + PROGRESS_INTERVAL;
        state.drawn_once = true;

        let mut stderr = std::io::stderr().lock();
        // \r returns to the start, \x1b[K clears to end of line so a shorter
        // line never leaves fragments of a longer one behind.
        let _ = write!(
            stderr,
            "\r\x1b[K  scanning: {} files in {} dirs, {} (depth {})",
            thousands(progress.files_counted),
            thousands(progress.dirs_visited),
            human_bytes(progress.bytes_counted),
            progress.depth
        );
        let _ = stderr.flush();
    }

    /// Erase the line so the report starts on a clean row.
    fn finish(&self) {
        let drawn_once = self.state.lock().map(|s| s.drawn_once).unwrap_or(false);
        if self.enabled && drawn_once {
            let mut stderr = std::io::stderr().lock();
            let _ = write!(stderr, "\r\x1b[K");
            let _ = stderr.flush();
        }
    }
}

/// Group digits for readability: 11521542 becomes 11,521,542.
fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("error: {message}\n");
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };

    let stats = match fs_stats(&args.target) {
        Ok(stats) => stats,
        Err(error) => {
            eprintln!("error: {}: {error}", args.target.display());
            return ExitCode::FAILURE;
        }
    };

    let progress = ProgressLine::new(args.quiet);
    let scanned = scan_with_progress(&args.target, &args.options, &|p| progress.update(p));
    progress.finish();

    let scanned = match scanned {
        Ok(scanned) => scanned,
        Err(error) => {
            eprintln!("error: {}: {error}", args.target.display());
            return ExitCode::FAILURE;
        }
    };

    // Unreadable paths mean the answer is incomplete. Say so on the report and
    // in the exit status rather than presenting a truncated result as whole.
    let incomplete = !scanned.errors.is_empty();
    print!("{}", report(&stats, &scanned));

    if incomplete {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::thousands;

    #[test]
    fn groups_digits() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(11_521_542), "11,521,542");
    }
}
