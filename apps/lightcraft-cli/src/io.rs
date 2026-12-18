//! The two streams a command writes to, so `run` can be called with any writers and a test reads
//! what a command printed.

use std::io::Write;

/// Standard output and standard error of one run.
pub struct Io<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
    /// The first stdout failure other than a closed pipe. `run` reports it and exits 1, so a
    /// result that never reached the reader is not a success.
    pub failure: Option<std::io::Error>,
    /// The reader has gone (a closed pipe, `| head`): not a failure, but nothing more is worth running.
    pub closed: bool,
}

impl Io<'_> {
    /// A line on stdout, written and flushed: every result goes through here, so the text and JSON
    /// outputs share one policy. A closed pipe sets [`Io::closed`] and is not an error; any other
    /// write or flush error is kept for `run` to report.
    pub fn line(&mut self, s: &str) {
        let written = self.out.write_all(s.as_bytes()).and_then(|()| self.out.write_all(b"\n")).and_then(|()| self.out.flush());
        if let Err(e) = written {
            if e.kind() == std::io::ErrorKind::BrokenPipe {
                self.closed = true;
            } else if self.failure.is_none() {
                self.failure = Some(e);
            }
        }
    }

    /// True once a line could not be written: the commands that print one line per step stop there.
    pub fn stopped(&self) -> bool {
        self.closed || self.failure.is_some()
    }
}

/// `println!` to the run's stdout.
macro_rules! outln {
    ($io:expr) => {{ $io.line("") }};
    ($io:expr, $($arg:tt)*) => {{ $io.line(&format!($($arg)*)) }};
}

/// `eprintln!` to the run's stderr.
macro_rules! errln {
    ($io:expr, $($arg:tt)*) => {{ let _ = writeln!($io.err, $($arg)*); }};
}
