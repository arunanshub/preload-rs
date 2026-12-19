#![forbid(unsafe_code)]

use nix::fcntl::{PosixFadviseAdvice, posix_fadvise};
use orchestrator::clock::Clock;
use orchestrator::domain::{TOUCH_BLOCK, TouchedBlocks};
use orchestrator::prefetch::Pacing;
use orchestrator::{MapSegment, PosixFadvisePrefetcher, PrefetchPlan, Prefetcher, Stores};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::tempdir;

const MIB: u64 = 1 << 20;

#[tokio::test]
async fn prefetcher_reports_failures_for_missing_file() {
    let dir = tempdir().unwrap();
    let missing = dir.path().join("missing.bin");

    let mut stores = Stores::default();
    let segment = MapSegment::new(missing.clone(), 0, 4096, 0);
    let map_key = segment.key();
    let map_id = stores.ensure_map(segment);

    let plan = PrefetchPlan {
        maps: vec![map_id],
        total_bytes: 4096,
        budget_bytes: 4096,
    };

    let prefetcher = PosixFadvisePrefetcher::new(1);
    let report = prefetcher.execute(&plan, &stores).await;

    assert_eq!(report.num_maps, 0);
    assert_eq!(report.total_bytes, 4096);
    assert!(report.failures.contains(&map_key));
}

// The kernel reads at most a few MiB per WILLNEED call and ignores the rest,
// so a map advised in one call was mostly never read.
#[tokio::test]
async fn prefetcher_reads_a_map_spanning_many_readahead_chunks() {
    let dir = tempdir_on_disk();
    // 1 MiB plus a partial chunk, so the last WILLNEED call is shorter.
    let length = MIB + 4096;
    let path = uncached_file(dir.path(), "large.bin", length);

    let mut stores = Stores::default();
    let plan = plan_of(&mut stores, &[(&path, length)]);

    let report = PosixFadvisePrefetcher::new(1).execute(&plan, &stores).await;

    assert_eq!(report.num_maps, 1);
    assert!(report.failures.is_empty());
    // WILLNEED only starts the reads; wait for them to land.
    let file = File::open(&path).unwrap();
    let pages = length.div_ceil(procfs::page_size());
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut cached = 0;
    while Instant::now() < deadline {
        cached = cachestat::cachestat(&file, 0, length).unwrap().cache;
        if cached == pages {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        cached, pages,
        "every page of the map should be read into the cache"
    );
}

// Reading the parts of a map that apps never touch costs disk time and
// evicts other cached data for nothing. Paced or not, a prefetch must read
// the touched blocks and leave the rest of the file alone.
#[tokio::test]
async fn a_prefetch_reads_only_the_blocks_apps_touched() {
    let dir = tempdir_on_disk();
    let page = procfs::page_size();
    for paced_run in [false, true] {
        let path = uncached_file(dir.path(), &format!("app-{paced_run}"), 4 * MIB);
        // A map of the file's middle 2 MiB, of which apps touched blocks 0-1
        // and 20-23.
        let mut map = MapSegment::new(&path, MIB, 2 * MIB, 0);
        map.touched = TouchedBlocks::from_runs(&[(0, 2), (20, 4)], map.length);
        let mut stores = Stores::default();
        let plan = PrefetchPlan {
            maps: vec![stores.ensure_map(map)],
            total_bytes: 6 * TOUCH_BLOCK,
            budget_bytes: u64::MAX,
        };
        let clock = ManualClock::new();
        let prefetcher = if paced_run {
            paced(1, 2, Duration::from_secs(60), &clock)
        } else {
            PosixFadvisePrefetcher::new(1)
        };

        let report = prefetcher.execute(&plan, &stores).await;

        assert_eq!(
            (report.num_maps, report.deferred),
            (1, 0),
            "paced: {paced_run}"
        );
        let file = File::open(&path).unwrap();
        let cached =
            |offset: u64, length: u64| cachestat::cachestat(&file, offset, length).unwrap().cache;
        let touched = [
            (MIB, 2 * TOUCH_BLOCK),
            (MIB + 20 * TOUCH_BLOCK, 4 * TOUCH_BLOCK),
        ];
        let deadline = Instant::now() + Duration::from_secs(10);
        while touched
            .iter()
            .any(|&(offset, length)| cached(offset, length) < length / page)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        for (offset, length) in touched {
            assert_eq!(
                cached(offset, length),
                length / page,
                "the touched blocks at {offset} should be read (paced: {paced_run})"
            );
        }
        for (offset, length) in [
            (0, MIB),
            (MIB + 2 * TOUCH_BLOCK, 18 * TOUCH_BLOCK),
            (MIB + 24 * TOUCH_BLOCK, 8 * TOUCH_BLOCK),
            (3 * MIB, MIB),
        ] {
            assert_eq!(
                cached(offset, length),
                0,
                "nothing at {offset} should be read (paced: {paced_run})"
            );
        }
        if paced_run {
            // At 2 MiB/s the second range starts once the first 128 KiB are
            // paid for, not the 2 MiB of the whole map.
            assert_eq!(
                clock.elapsed(),
                Duration::from_millis(62) + Duration::from_micros(500)
            );
        }
    }
}

/// A clock that moves only when the prefetcher sleeps.
#[derive(Clone)]
struct ManualClock {
    start: Instant,
    elapsed: Arc<Mutex<Duration>>,
}

impl ManualClock {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            elapsed: Arc::default(),
        }
    }

    fn elapsed(&self) -> Duration {
        *self.elapsed.lock().unwrap()
    }
}

#[async_trait::async_trait]
impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.start + self.elapsed()
    }

    async fn sleep(&self, duration: Duration) {
        *self.elapsed.lock().unwrap() += duration;
    }
}

/// A temporary directory under `target/`, which is on disk. `/tmp` may be a
/// tmpfs, whose pages can't be dropped from the cache.
fn tempdir_on_disk() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

/// Write `length` bytes to `dir/name` and drop them from the page cache, so
/// that prefetching them has to read the disk.
fn uncached_file(dir: &Path, name: &str, length: u64) -> PathBuf {
    let path = dir.join(name);
    let mut file = File::create(&path).unwrap();
    file.write_all(&vec![1u8; length as usize]).unwrap();
    // Dirty pages can't be dropped: write them out first.
    file.sync_all().unwrap();
    posix_fadvise(&file, 0, 0, PosixFadviseAdvice::POSIX_FADV_DONTNEED).unwrap();
    path
}

/// A plan of each whole file, in order.
fn plan_of(stores: &mut Stores, files: &[(&Path, u64)]) -> PrefetchPlan {
    let maps = files
        .iter()
        .map(|(path, length)| stores.ensure_map(MapSegment::new(*path, 0, *length, 0)))
        .collect();
    PrefetchPlan {
        maps,
        total_bytes: files.iter().map(|(_, length)| length).sum(),
        budget_bytes: u64::MAX,
    }
}

fn paced(
    concurrency: usize,
    mib_per_sec: u64,
    window: Duration,
    clock: &ManualClock,
) -> PosixFadvisePrefetcher {
    PosixFadvisePrefetcher::new(concurrency).paced(Pacing {
        rate: mib_per_sec * MIB,
        window,
        clock: Arc::new(clock.clone()),
    })
}

// A burst of prefetch reads slows down an app that starts at the same time.
// The rate must hold for all workers together, or raising the concurrency
// would raise it too.
#[tokio::test]
async fn a_paced_prefetch_reads_no_faster_than_its_rate() {
    let dir = tempdir_on_disk();

    for concurrency in [1, 4] {
        // New files each time: pages the last run is still reading can't be
        // dropped from the cache.
        let files: Vec<PathBuf> = (0..4)
            .map(|i| uncached_file(dir.path(), &format!("app-{concurrency}-{i}"), 2 * MIB))
            .collect();
        let mut stores = Stores::default();
        let plan = plan_of(
            &mut stores,
            &files
                .iter()
                .map(|f| (f.as_path(), 2 * MIB))
                .collect::<Vec<_>>(),
        );
        let clock = ManualClock::new();

        let report = paced(concurrency, 2, Duration::from_secs(60), &clock)
            .execute(&plan, &stores)
            .await;

        assert_eq!(
            (report.num_maps, report.deferred),
            (4, 0),
            "concurrency {concurrency}"
        );
        assert!(report.failures.is_empty());
        // 8 MiB at 2 MiB/s: the last 2 MiB start 3 s in.
        assert_eq!(
            clock.elapsed(),
            Duration::from_secs(3),
            "concurrency {concurrency} should not change the pace"
        );
    }
}

// Advising pages that are already cached reads nothing, so it must not use
// up the time a plan has for the pages that are not.
#[tokio::test]
async fn cached_data_does_not_count_against_the_rate() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("cached");
    std::fs::write(&path, vec![1u8; (8 * MIB) as usize]).unwrap();
    let mut stores = Stores::default();
    let plan = plan_of(&mut stores, &[(&path, 8 * MIB)]);
    let clock = ManualClock::new();

    let report = paced(1, 2, Duration::from_secs(60), &clock)
        .execute(&plan, &stores)
        .await;

    assert_eq!((report.num_maps, report.deferred), (1, 0));
    assert_eq!(
        clock.elapsed(),
        Duration::ZERO,
        "a cached file should cost no time"
    );
}

// A plan is ranked by the prediction made when it started. Reads still
// pending a cycle later are better chosen by the next plan, and a prefetch
// that outlasted the cycle would delay the next scan.
#[tokio::test]
async fn a_paced_plan_stops_at_its_window_and_reports_the_rest_deferred() {
    let dir = tempdir_on_disk();
    let first = uncached_file(dir.path(), "first", 4 * MIB);
    let second = uncached_file(dir.path(), "second", 4 * MIB);
    let third = uncached_file(dir.path(), "third", 4 * MIB);
    let mut stores = Stores::default();
    let plan = plan_of(
        &mut stores,
        &[(&first, 4 * MIB), (&second, 4 * MIB), (&third, 4 * MIB)],
    );
    let clock = ManualClock::new();

    // At 2 MiB/s, 2 MiB steps start at 0, 1, 2, 3, ... s. A window of 2.5 s
    // takes the first file and half the second.
    let report = paced(1, 2, Duration::from_millis(2500), &clock)
        .execute(&plan, &stores)
        .await;

    assert_eq!(
        report.num_maps, 1,
        "only the first file should be read in full"
    );
    assert_eq!(
        report.deferred, 2,
        "the second file was cut short and the third not started"
    );
    assert!(report.failures.is_empty());
    assert_eq!(report.total_bytes, 12 * MIB);
    assert_eq!(
        clock.elapsed(),
        Duration::from_secs(2),
        "no step should start after the window"
    );
}
