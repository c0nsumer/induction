//! A progress line on stderr, for `induction import --progress`.
//!
//! On a terminal, one line is kept up to date in place, with a carriage
//! return. Anything else gets a plain line every 10 seconds, so that a log
//! file stays readable. There's no color, so `NO_COLOR` has nothing to
//! turn off.

use std::io::{IsTerminal, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How often the line is drawn on a terminal.
const TERMINAL_INTERVAL: Duration = Duration::from_millis(250);
/// How often a line is printed when stderr isn't a terminal.
const LOG_INTERVAL: Duration = Duration::from_secs(10);

/// The estimate of the time left waits for this many files, and this long.
const ESTIMATE_AFTER_FILES: u32 = 10;
const ESTIMATE_AFTER: Duration = Duration::from_secs(5);

/// Length of the progress line which is on the terminal now, 0 if none.
/// Held while the line is drawn, and while a log line is written, so that
/// the two don't write over each other.
static LINE: Mutex<usize> = Mutex::new(0);

fn line() -> MutexGuard<'static, usize> {
    LINE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// How far an import is.
#[derive(Debug, Clone, Copy, Default)]
pub struct Snapshot {
    /// Files read, of `total`.
    pub done: u32,
    pub total: u32,
    /// Activities stored, new or in place of what was stored for them.
    pub imported: u32,
    /// Files and tracks which couldn't be read.
    pub failed: u32,
    /// Time since reading started.
    pub elapsed: Duration,
}

/// The progress line, eg: `1234/10000 files (12%), 1100 imported, 3 failed,
/// 2m 05s elapsed, about 14m 50s left`.
pub fn format_line(s: &Snapshot) -> String {
    let percent = match s.total {
        0 => 100,
        total => u64::from(s.done.min(total)) * 100 / u64::from(total),
    };
    let mut line = format!(
        "{}/{} files ({percent}%), {} imported, {} failed, {} elapsed",
        s.done,
        s.total,
        s.imported,
        s.failed,
        format_duration(s.elapsed),
    );

    if s.done >= ESTIMATE_AFTER_FILES && s.elapsed >= ESTIMATE_AFTER && s.done < s.total {
        let left = s.elapsed.as_secs_f64() * f64::from(s.total - s.done) / f64::from(s.done);
        line.push_str(&format!(
            ", about {} left",
            format_duration(Duration::from_secs_f64(left))
        ));
    }
    line
}

/// `45s`, `2m 05s`, or `1h 02m`.
pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
    }
}

/// Show progress on stderr until `stop` gets a message or is dropped, then
/// print where things ended up on a line of its own. `snapshot` is called
/// each time, and must be cheap.
pub fn report(stop: Receiver<()>, snapshot: impl Fn(Duration) -> Snapshot) {
    let started = Instant::now();
    let terminal = std::io::stderr().is_terminal();
    let interval = if terminal {
        TERMINAL_INTERVAL
    } else {
        LOG_INTERVAL
    };

    loop {
        let finished = match stop.recv_timeout(interval) {
            Err(RecvTimeoutError::Timeout) => false,
            Ok(()) | Err(RecvTimeoutError::Disconnected) => true,
        };
        let text = format_line(&snapshot(started.elapsed()));

        let mut on_screen = line();
        let mut stderr = std::io::stderr().lock();
        // Errors writing to stderr are nowhere to be reported.
        let _ = if terminal {
            // Spaces over whatever is left of a longer line before.
            let pad = on_screen.saturating_sub(text.len());
            let end = if finished { "\n" } else { "" };
            *on_screen = if finished { 0 } else { text.len() };
            write!(stderr, "\r{text}{:pad$}{end}", "")
        } else {
            writeln!(stderr, "{text}")
        };
        let _ = stderr.flush();

        if finished {
            return;
        }
    }
}

/// Stderr, for log lines. While a progress line is on the terminal, a log
/// line first clears it, so that it starts on a line of its own. The
/// progress line is drawn again below it next time.
pub struct LogWriter {
    on_screen: MutexGuard<'static, usize>,
}

impl LogWriter {
    pub fn new() -> Self {
        let mut on_screen = line();
        if *on_screen > 0 {
            let _ = write!(std::io::stderr(), "\r{:1$}\r", "", *on_screen);
            *on_screen = 0;
        }
        LogWriter { on_screen }
    }
}

impl Default for LogWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // Held for as long as the log line is written.
        let _ = &self.on_screen;
        std::io::stderr().write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stderr().flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(done: u32, total: u32, secs: u64) -> String {
        format_line(&Snapshot {
            done,
            total,
            imported: done.saturating_sub(1),
            failed: 1,
            elapsed: Duration::from_secs(secs),
        })
    }

    #[test]
    fn test_format_line() {
        assert_eq!(
            at(0, 10_000, 0),
            "0/10000 files (0%), 0 imported, 1 failed, 0s elapsed"
        );
        // Too soon for an estimate.
        assert_eq!(
            at(9, 10_000, 30),
            "9/10000 files (0%), 8 imported, 1 failed, 30s elapsed"
        );
        assert_eq!(
            at(20, 10_000, 4),
            "20/10000 files (0%), 19 imported, 1 failed, 4s elapsed"
        );
        assert_eq!(
            at(1234, 10_000, 125),
            "1234/10000 files (12%), 1233 imported, 1 failed, 2m 05s elapsed, \
             about 14m 47s left"
        );
        // Whole percents, rounded down: 100% is only when it's done.
        assert_eq!(
            at(9_999, 10_000, 600),
            "9999/10000 files (99%), 9998 imported, 1 failed, 10m 00s elapsed, \
             about 0s left"
        );
        assert_eq!(
            at(10_000, 10_000, 601),
            "10000/10000 files (100%), 9999 imported, 1 failed, 10m 01s elapsed"
        );
        assert_eq!(
            at(0, 0, 0),
            "0/0 files (100%), 0 imported, 1 failed, 0s elapsed"
        );
        assert_eq!(
            at(1000, 10_000, 3 * 3600 + 7 * 60),
            "1000/10000 files (10%), 999 imported, 1 failed, 3h 07m elapsed, \
             about 28h 03m left"
        );
    }

    #[test]
    fn test_format_duration() {
        let cases = [
            (0, "0s"),
            (59, "59s"),
            (60, "1m 00s"),
            (61, "1m 01s"),
            (3599, "59m 59s"),
            (3600, "1h 00m"),
            (3661, "1h 01m"),
            (100 * 3600 + 59 * 60 + 59, "100h 59m"),
        ];
        for (secs, expected) in cases {
            assert_eq!(format_duration(Duration::from_secs(secs)), expected);
        }
        assert_eq!(format_duration(Duration::from_millis(1999)), "1s");
    }
}
