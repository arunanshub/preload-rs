#![forbid(unsafe_code)]

use crate::prefetch::{PrefetchPlan, PrefetchReport};
use crate::stores::Stores;
use async_trait::async_trait;
use futures::stream::{self, StreamExt};
use nix::fcntl::PosixFadviseAdvice;
use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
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

#[derive(Debug, Clone)]
pub struct PosixFadvisePrefetcher {
    concurrency: usize,
}

impl PosixFadvisePrefetcher {
    pub fn new(concurrency: usize) -> Self {
        Self { concurrency }
    }

    fn readahead(path: &std::path::Path, offset: i64, length: i64) -> Result<(), std::io::Error> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NOATIME)
            .open(path)?;
        for (chunk_offset, chunk_length) in willneed_chunks(offset, length) {
            nix::fcntl::posix_fadvise(
                &file,
                chunk_offset,
                chunk_length,
                PosixFadviseAdvice::POSIX_FADV_WILLNEED,
            )
            .map_err(std::io::Error::other)?;
        }
        Ok(())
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
/// [`WILLNEED_CHUNK`] bytes. A non-positive `length` yields the range unchanged
/// (`posix_fadvise` treats a length of 0 as "to the end of the file").
fn willneed_chunks(offset: i64, length: i64) -> impl Iterator<Item = (i64, i64)> {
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
        let chunk = WILLNEED_CHUNK.min(end - start);
        next = Some(start + chunk);
        Some((start, chunk))
    })
}

#[async_trait]
impl Prefetcher for PosixFadvisePrefetcher {
    async fn execute(&self, plan: &PrefetchPlan, stores: &Stores) -> PrefetchReport {
        let mut report = PrefetchReport::default();

        let concurrency = self.concurrency.max(1);
        let tasks: Vec<(crate::domain::MapKey, std::path::PathBuf, i64, i64)> = plan
            .maps
            .iter()
            .filter_map(|map_id| {
                let map = stores.maps.get(*map_id)?;
                Some((
                    map.key(),
                    map.path.clone(),
                    map.offset as i64,
                    map.length as i64,
                ))
            })
            .collect();

        let mut results = stream::iter(tasks)
            .map(|(map_key, path, offset, length)| async move {
                let join =
                    tokio::task::spawn_blocking(move || Self::readahead(&path, offset, length))
                        .await;
                match join {
                    Ok(result) => (map_key, result),
                    Err(err) => {
                        let err = std::io::Error::other(err);
                        (map_key, Err(err))
                    }
                }
            })
            // Build the buffer once: rebuilding it per item started up to
            // `concurrency` tasks, kept one result and detached the rest.
            .buffer_unordered(concurrency);

        while let Some((map_key, result)) = results.next().await {
            match result {
                Ok(()) => report.num_maps += 1,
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
            let chunks: Vec<_> = willneed_chunks(offset, length).take(needed + 1).collect();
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
            let chunks: Vec<_> = willneed_chunks(offset, length).collect();
            prop_assert_eq!(chunks, vec![(offset, length)]);
        }
    }
}
