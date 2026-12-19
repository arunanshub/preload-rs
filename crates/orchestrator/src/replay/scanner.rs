#![forbid(unsafe_code)]

use super::{TraceReader, TraceWriter};
use crate::error::Error;
use crate::observation::{Observation, Scanner};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufWriter, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use tracing::warn;

/// Open `path` to record a trace, appending a new segment if it exists.
///
/// The file is created readable only by its owner: a trace lists every
/// program the user ran. If an earlier recording was cut off mid-line, as by a
/// full disk, the new segment starts on a line of its own, so that only the
/// cut line is unreadable and not the header after it.
pub fn open_trace(path: &Path) -> Result<TraceWriter<BufWriter<File>>, Error> {
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    if ends_mid_line(&mut file)? {
        file.write_all(b"\n")?;
    }
    TraceWriter::new(BufWriter::new(file))
}

fn ends_mid_line(file: &mut File) -> io::Result<bool> {
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(false);
    }
    let mut last = [0];
    file.read_exact_at(&mut last, len - 1)?;
    Ok(last != *b"\n")
}

/// Passes another scanner's observations through, and records each one.
///
/// Recording never stops the daemon: if a write fails, the scanner logs it
/// once and stops recording.
#[derive(Debug)]
pub struct RecordingScanner<S, W: Write> {
    inner: S,
    writer: Option<TraceWriter<W>>,
}

impl<S, W: Write> RecordingScanner<S, W> {
    pub fn new(inner: S, writer: TraceWriter<W>) -> Self {
        Self {
            inner,
            writer: Some(writer),
        }
    }
}

impl<S: Scanner, W: Write + Send + Sync> Scanner for RecordingScanner<S, W> {
    fn scan(&mut self, time: u64, scan_id: u64) -> Result<Observation, Error> {
        let observation = self.inner.scan(time, scan_id)?;
        if let Some(writer) = &mut self.writer
            && let Err(err) = writer.write(&observation)
        {
            warn!(%err, "stopped recording the trace");
            self.writer = None;
        }
        Ok(observation)
    }
}

/// Plays back the observations of a trace, one per scan, and then returns
/// [`Error::TraceEnded`]. The recorded times and scan ids are kept.
#[derive(Debug)]
pub struct ReplayScanner<R: BufRead> {
    reader: TraceReader<R>,
}

impl<R: BufRead> ReplayScanner<R> {
    pub fn new(input: R) -> Self {
        Self {
            reader: TraceReader::new(input),
        }
    }
}

impl<R: BufRead + Send + Sync> Scanner for ReplayScanner<R> {
    fn scan(&mut self, _time: u64, _scan_id: u64) -> Result<Observation, Error> {
        self.reader.next_observation()?.ok_or(Error::TraceEnded)
    }
}
