#![forbid(unsafe_code)]

use crate::clock::Clock;
use crate::prefetch::{PrefetchPlan, PrefetchReport};
use crate::stores::Stores;
use async_trait::async_trait;
use futures::stream::{self, StreamExt};
use nix::fcntl::PosixFadviseAdvice;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::warn;

#[async_trait]
pub trait Prefetcher: Send + Sync {
    /// Execute the prefetch plan (side effects only).
    async fn execute(&self, plan: &PrefetchPlan, stores: &Stores) -> PrefetchReport;
}

#[derive(Debug, Default)]
pub struct NoopPrefetcher;

#[async_trait]
impl Prefetcher for NoopPrefetcher {
    async fn execute(&self, _plan: &PrefetchPlan, _stores: &Stores) -> PrefetchReport {
        PrefetchReport::default()
    }
}

/// Prefetches with `posix_fadvise(POSIX_FADV_WILLNEED)`, optionally paced so
/// that its reads don't slow down an app that starts at the same time.
#[derive(Clone)]
pub struct PosixFadvisePrefetcher {
    concurrency: usize,
    pacing: Option<Pacing>,
}

/// How fast a paced prefetcher may read from disk, and for how long.
#[derive(Clone)]
pub struct Pacing {
    /// Bytes per second, shared by all workers. Only bytes that are not in the
    /// page cache count: advising cached pages costs no I/O.
    pub rate: u64,
    /// How long after a plan starts the prefetcher may start new reads. Maps
    /// it has not finished by then are left to the next plan, which is fresher.
    pub window: Duration,
    /// Where time comes from, so tests don't wait.
    pub clock: Arc<dyn Clock>,
}

/// What became of one map of a plan.
enum Outcome {
    Read,
    /// The plan's window ended before the whole map was advised.
    Deferred,
}

impl PosixFadvisePrefetcher {
    /// A prefetcher that advises the whole plan at once, with up to
    /// `concurrency` maps in flight.
    pub fn new(concurrency: usize) -> Self {
        Self {
            concurrency,
            pacing: None,
        }
    }

    /// Pace the reads as `pacing` says.
    pub fn paced(mut self, pacing: Pacing) -> Self {
        self.pacing = Some(pacing);
        self
    }

    /// Advise the `(offset, length)` ranges of the file at `path`.
    async fn prefetch(
        path: PathBuf,
        ranges: Vec<(i64, i64)>,
        pacer: Option<&Pacer>,
    ) -> io::Result<Outcome> {
        let file = Arc::new(blocking(move || crate::files::open_quietly(&path)).await?);
        let Some(pacer) = pacer else {
            blocking(move || {
                ranges
                    .into_iter()
                    .try_for_each(|(offset, length)| advise(&file, offset, length))
            })
            .await?;
            return Ok(Outcome::Read);
        };
        let batches = ranges
            .into_iter()
            .flat_map(|(offset, length)| chunks(offset, length, PACED_BATCH));
        for (batch_offset, batch_length) in batches {
            let batch_file = Arc::clone(&file);
            let cost =
                blocking(move || Ok(uncached_bytes(&batch_file, batch_offset, batch_length)))
                    .await?;
            let Some(start_at) = pacer.reserve(pacer.clock.now(), cost) else {
                return Ok(Outcome::Deferred);
            };
            let wait = start_at.saturating_duration_since(pacer.clock.now());
            if !wait.is_zero() {
                pacer.clock.sleep(wait).await;
            }
            let batch_file = Arc::clone(&file);
            blocking(move || advise(&batch_file, batch_offset, batch_length)).await?;
        }
        Ok(Outcome::Read)
    }
}

/// Run blocking file I/O off the async workers.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|err| Err(io::Error::other(err)))
}

fn advise(file: &File, offset: i64, length: i64) -> io::Result<()> {
    for (chunk_offset, chunk_length) in chunks(offset, length, WILLNEED_CHUNK) {
        nix::fcntl::posix_fadvise(
            file,
            chunk_offset,
            chunk_length,
            PosixFadviseAdvice::POSIX_FADV_WILLNEED,
        )
        .map_err(io::Error::other)?;
    }
    Ok(())
}

/// The bytes of a range that are not in the page cache, which a WILLNEED on
/// it would read. Without `cachestat(2)` (before Linux 6.5) every byte counts.
fn uncached_bytes(file: &File, offset: i64, length: i64) -> u64 {
    let (Ok(offset), Ok(length)) = (u64::try_from(offset), u64::try_from(length)) else {
        return 0;
    };
    match cachestat::cachestat(file, offset, length) {
        Ok(stat) => length.saturating_sub(stat.cache.saturating_mul(procfs::page_size())),
        Err(_) => length,
    }
}

/// Bytes advised per paced step. Each step waits for its share of the rate,
/// so this sets how evenly the reads are spread: 2 MiB at 20 MiB/s is a step
/// every 100 ms.
const PACED_BATCH: i64 = 2 << 20;

/// Hands out start times so that reads keep to a rate, and refuses any start
/// after the plan's window.
struct Pacer {
    rate: u64,
    deadline: Instant,
    clock: Arc<dyn Clock>,
    /// When the reads granted so far are done at the rate.
    next: Mutex<Instant>,
}

impl Pacer {
    fn new(pacing: &Pacing) -> Self {
        let now = pacing.clock.now();
        Self {
            rate: pacing.rate.max(1),
            deadline: now + pacing.window,
            clock: Arc::clone(&pacing.clock),
            next: Mutex::new(now),
        }
    }

    /// When a read of `bytes` may start, or `None` if that is past the
    /// window. A read that is refused costs nothing.
    fn reserve(&self, now: Instant, bytes: u64) -> Option<Instant> {
        let mut next = self.next.lock().unwrap_or_else(|e| e.into_inner());
        let start_at = (*next).max(now);
        if start_at > self.deadline {
            return None;
        }
        *next = start_at + Duration::from_secs_f64(bytes as f64 / self.rate as f64);
        Some(start_at)
    }
}

/// Largest range passed to a single `POSIX_FADV_WILLNEED` call.
///
/// The kernel reads at most `max(bdi->io_pages, ra->ra_pages)` pages per
/// WILLNEED request (`force_page_cache_ra()` in `mm/readahead.c`), i.e. the
/// larger of the device's maximum I/O size and its readahead window. Anything
/// beyond that is silently ignored, so advising a whole 300 MiB map in one call
/// reads only its first few MiB. 128 KiB is the kernel's default readahead
/// window, so chunks of this size are read in full on common devices.
const WILLNEED_CHUNK: i64 = 128 * 1024;

/// Split `[offset, offset + length)` into consecutive ranges of at most
/// `size` bytes. A non-positive `length` yields the range unchanged
/// (`posix_fadvise` treats a length of 0 as "to the end of the file").
fn chunks(offset: i64, length: i64, size: i64) -> impl Iterator<Item = (i64, i64)> {
    let end = offset.saturating_add(length.max(0));
    let mut next = Some(offset);
    std::iter::from_fn(move || {
        let start = next?;
        if length <= 0 {
            next = None;
            return Some((start, length));
        }
        if start >= end {
            return None;
        }
        let chunk = size.min(end - start);
        next = Some(start + chunk);
        Some((start, chunk))
    })
}

#[async_trait]
impl Prefetcher for PosixFadvisePrefetcher {
    async fn execute(&self, plan: &PrefetchPlan, stores: &Stores) -> PrefetchReport {
        let mut report = PrefetchReport::default();

        let concurrency = self.concurrency.max(1);
        type Task = (crate::domain::MapKey, PathBuf, Vec<(i64, i64)>);
        let tasks: Vec<Task> = plan
            .maps
            .iter()
            .filter_map(|map_id| {
                let map = stores.maps.get(*map_id)?;
                let ranges = map
                    .needed_ranges()
                    .into_iter()
                    .map(|(offset, length)| (offset as i64, length as i64))
                    .collect();
                Some((map.key(), map.path.clone(), ranges))
            })
            .collect();

        let pacer = self.pacing.as_ref().map(Pacer::new);
        let pacer = pacer.as_ref();
        let mut results = stream::iter(tasks)
            .map(|(map_key, path, ranges)| async move {
                (map_key, Self::prefetch(path, ranges, pacer).await)
            })
            // Build the buffer once: rebuilding it per item started up to
            // `concurrency` tasks, kept one result and detached the rest.
            .buffer_unordered(concurrency);

        while let Some((map_key, result)) = results.next().await {
            match result {
                Ok(Outcome::Read) => report.num_maps += 1,
                Ok(Outcome::Deferred) => report.deferred += 1,
                Err(err) => {
                    warn!(?map_key, %err, "prefetch failed");
                    report.failures.push(map_key);
                }
            }
        }

        report.total_bytes = plan.total_bytes;
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::MapSegment;
    use proptest::prelude::*;

    #[tokio::test]
    async fn execute_reports_every_map_at_any_concurrency() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut stores = Stores::default();
        let mut maps = Vec::new();
        for i in 0..10 {
            let path = dir.path().join(format!("file-{i}"));
            std::fs::write(&path, vec![0u8; 8192]).expect("write");
            maps.push(stores.ensure_map(MapSegment::new(path, 0, 8192, 0)));
        }
        let missing = dir.path().join("missing");
        maps.push(stores.ensure_map(MapSegment::new(missing, 0, 8192, 0)));
        let plan = PrefetchPlan {
            maps,
            total_bytes: 11 * 8192,
            budget_bytes: u64::MAX,
        };

        for concurrency in [1, 2, 4, 8] {
            let report = PosixFadvisePrefetcher::new(concurrency)
                .execute(&plan, &stores)
                .await;
            assert_eq!(report.num_maps, 10, "concurrency {concurrency}");
            assert_eq!(report.failures.len(), 1, "concurrency {concurrency}");
        }
    }

    proptest! {
        #[test]
        /// Each chunk must fit the kernel's default readahead window, or the
        /// kernel skips its tail, and chunks must be no smaller than needed,
        /// or a large map costs thousands of extra syscalls.
        fn willneed_chunks_tile_the_range(offset in 0i64..1 << 40, length in 1i64..64 << 20) {
            const DEFAULT_READAHEAD: i64 = 128 * 1024;
            let needed = (length as u64).div_ceil(DEFAULT_READAHEAD as u64) as usize;
            // `take` stops a broken iterator that never ends from filling memory.
            let chunks: Vec<_> = chunks(offset, length, WILLNEED_CHUNK).take(needed + 1).collect();
            prop_assert_eq!(chunks.len(), needed);
            let mut expected_start = offset;
            for (start, len) in &chunks {
                prop_assert_eq!(*start, expected_start);
                prop_assert!(*len > 0 && *len <= DEFAULT_READAHEAD);
                expected_start = start + len;
            }
            prop_assert_eq!(expected_start, offset + length);
        }

        #[test]
        fn willneed_chunks_pass_through_non_positive_lengths(offset in 0i64..1 << 40, length in -16i64..=0) {
            let chunks: Vec<_> = chunks(offset, length, WILLNEED_CHUNK).collect();
            prop_assert_eq!(chunks, vec![(offset, length)]);
        }
    }
}
