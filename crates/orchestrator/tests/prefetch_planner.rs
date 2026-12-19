#![forbid(unsafe_code)]

use config::{Config, MemoryPolicy, SortStrategy};
use orchestrator::domain::{MapSegment, MemStat, TOUCH_BLOCK, TouchedBlocks};
use orchestrator::prediction::Prediction;
use orchestrator::prefetch::GreedyPrefetchPlanner;
use orchestrator::prefetch::PrefetchPlanner;
use orchestrator::stores::Stores;
use std::os::linux::fs::MetadataExt;
use tempfile::tempdir;

#[test]
fn planner_selects_maps_within_budget() {
    let mut config = Config::default();
    config.model.memory = MemoryPolicy {
        memtotal: 0,
        memfree: 100,
        memcached: 0,
        memavailable: 0,
    };
    config.system.sortstrategy = SortStrategy::None;

    let planner = GreedyPrefetchPlanner::new(&config);
    let mut stores = Stores::default();

    let map_a = stores.ensure_map(MapSegment::new("/a", 0, 2048, 0));
    let map_b = stores.ensure_map(MapSegment::new("/b", 0, 2048, 0));
    let map_c = stores.ensure_map(MapSegment::new("/c", 0, 1024, 0));

    let mut prediction = Prediction::default();
    prediction.map_scores.insert(map_a, 0.9);
    prediction.map_scores.insert(map_b, 0.8);
    prediction.map_scores.insert(map_c, 0.7);

    let mem = MemStat {
        total: 0,
        free: 3,
        cached: 0,
        available: 0,
        pagein: 0,
        pageout: 0,
    };

    let plan = planner.plan(&prediction, &stores, &mem);

    assert_eq!(plan.maps.len(), 2);
    assert!(plan.maps.contains(&map_a));
    assert!(plan.maps.contains(&map_c));
    assert!(!plan.maps.contains(&map_b));
    assert_eq!(plan.total_bytes, 2048 + 1024);
    assert_eq!(plan.budget_bytes, 3 * 1024);
}

// Apps map far more than they read: Chromium touched 126 MiB of its
// 295 MiB binary. Charging the budget for only what apps touched lets the
// same memory hold more apps, and a map they touched none of costs nothing.
#[test]
fn the_budget_pays_only_for_the_blocks_apps_touched() {
    const KIB: u64 = 1024;
    let mut config = Config::default();
    config.model.memory = MemoryPolicy {
        memtotal: 0,
        memfree: 100,
        memcached: 0,
        memavailable: 0,
    };
    config.system.sortstrategy = SortStrategy::None;
    let planner = GreedyPrefetchPlanner::new(&config);
    let mut stores = Stores::default();

    let mut big = MapSegment::new("/big", 0, 1024 * KIB, 0);
    big.touched = TouchedBlocks::from_runs(&[(0, 1), (15, 1)], big.length);
    let big = stores.ensure_map(big);
    let unknown = stores.ensure_map(MapSegment::new("/unknown", 0, 512 * KIB, 0));
    let mut idle = MapSegment::new("/idle", 0, 1024 * KIB, 0);
    idle.touched = Some(TouchedBlocks::default());
    let idle = stores.ensure_map(idle);

    let mut prediction = Prediction::default();
    prediction.map_scores.insert(idle, 0.95);
    prediction.map_scores.insert(big, 0.9);
    prediction.map_scores.insert(unknown, 0.8);
    let mem = MemStat {
        total: 0,
        free: 700,
        cached: 0,
        available: 0,
        pagein: 0,
        pageout: 0,
    };

    let plan = planner.plan(&prediction, &stores, &mem);

    assert_eq!(
        plan.maps,
        vec![big, unknown],
        "the 1 MiB map costs its two touched blocks, so the unsampled map fits beside it; \
         the map nobody touched is left out"
    );
    assert_eq!(plan.total_bytes, 2 * TOUCH_BLOCK + 512 * KIB);
}

#[test]
fn planner_sorts_by_block_with_score_tiebreak() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.bin");
    std::fs::write(&path, vec![0u8; 16 * 1024]).unwrap();

    let mut config = Config::default();
    config.model.memory = MemoryPolicy {
        memtotal: 0,
        memfree: 100,
        memcached: 0,
        memavailable: 0,
    };
    config.system.sortstrategy = SortStrategy::Block;

    let planner = GreedyPrefetchPlanner::new(&config);
    let mut stores = Stores::default();

    let map_a = stores.ensure_map(MapSegment::new(&path, 8192, 1024, 0));
    let map_b = stores.ensure_map(MapSegment::new(&path, 0, 1024, 0));
    let map_c = stores.ensure_map(MapSegment::new(&path, 4096, 1024, 0));

    let mut prediction = Prediction::default();
    prediction.map_scores.insert(map_a, 1.0);
    prediction.map_scores.insert(map_b, 1.0);
    prediction.map_scores.insert(map_c, 1.0);

    let mem = MemStat {
        total: 0,
        free: 64,
        cached: 0,
        available: 0,
        pagein: 0,
        pageout: 0,
    };

    let plan = planner.plan(&prediction, &stores, &mem);

    assert_eq!(plan.maps, vec![map_b, map_c, map_a]);
}

/// Regression test for https://github.com/arunanshub/preload-rs/issues/233.
///
/// When some selected maps have no sort key (their backing file is gone, so
/// `fs::metadata` fails) while others do, the old comparator mixed key-based
/// and index-based tie-breaks per pair, violating transitivity and making
/// `sort_by` panic with "user-provided comparison function does not correctly
/// implement a total order".
#[test]
fn planner_sort_survives_maps_with_missing_files() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("data.bin");
    std::fs::write(&path, vec![0u8; 1024 * 1024]).unwrap();

    let mut config = Config::default();
    config.model.memory = MemoryPolicy {
        memtotal: 0,
        memfree: 100,
        memcached: 0,
        memavailable: 0,
    };
    config.system.sortstrategy = SortStrategy::Block;

    let planner = GreedyPrefetchPlanner::new(&config);
    let mut stores = Stores::default();

    let mut prediction = Prediction::default();
    let count = 64u64;
    for i in 0..count {
        // Every third map points at a file that does not exist (no sort key);
        // the rest use decreasing offsets so key order opposes insertion order.
        let map_id = if i % 3 == 0 {
            stores.ensure_map(MapSegment::new(format!("/nonexistent/{i}"), 0, 1024, 0))
        } else {
            stores.ensure_map(MapSegment::new(&path, (count - i) * 4096, 1024, 0))
        };
        prediction.map_scores.insert(map_id, 1.0);
    }

    let mem = MemStat {
        total: 0,
        free: 1024 * 1024,
        cached: 0,
        available: 0,
        pagein: 0,
        pageout: 0,
    };

    let plan = planner.plan(&prediction, &stores, &mem);
    assert_eq!(plan.maps.len(), count as usize);
}

/// NaN scores must not panic the planner's sorts either.
#[test]
fn planner_sort_survives_nan_scores() {
    let mut config = Config::default();
    config.model.memory = MemoryPolicy {
        memtotal: 0,
        memfree: 100,
        memcached: 0,
        memavailable: 0,
    };
    config.system.sortstrategy = SortStrategy::Path;

    let planner = GreedyPrefetchPlanner::new(&config);
    let mut stores = Stores::default();

    let mut prediction = Prediction::default();
    for i in 0..64 {
        let map_id = stores.ensure_map(MapSegment::new(format!("/map/{i}"), 0, 1024, 0));
        let score = match i % 3 {
            0 => f32::NAN,
            1 => 1.0,
            _ => 0.5,
        };
        prediction.map_scores.insert(map_id, score);
    }

    let mem = MemStat {
        total: 0,
        free: 1024 * 1024,
        cached: 0,
        available: 0,
        pagein: 0,
        pageout: 0,
    };

    let plan = planner.plan(&prediction, &stores, &mem);
    // NaN-scored maps (every third one) are dropped rather than planned.
    assert_eq!(plan.maps.len(), 64 - 64usize.div_ceil(3));
}

#[test]
fn planner_sorts_by_inode_with_score_tiebreak() {
    let dir = tempdir().unwrap();
    let path_a = dir.path().join("a.bin");
    let path_b = dir.path().join("b.bin");
    std::fs::write(&path_a, vec![0u8; 4096]).unwrap();
    std::fs::write(&path_b, vec![1u8; 4096]).unwrap();

    let inode_a = std::fs::metadata(&path_a).unwrap().st_ino();
    let inode_b = std::fs::metadata(&path_b).unwrap().st_ino();

    let mut config = Config::default();
    config.model.memory = MemoryPolicy {
        memtotal: 0,
        memfree: 100,
        memcached: 0,
        memavailable: 0,
    };
    config.system.sortstrategy = SortStrategy::Inode;

    let planner = GreedyPrefetchPlanner::new(&config);
    let mut stores = Stores::default();

    // The map in the file with the lower inode sits further into its file, so
    // an order by offset or block would put it second.
    let (low_path, high_path) = if inode_a < inode_b {
        (&path_a, &path_b)
    } else {
        (&path_b, &path_a)
    };
    let low = stores.ensure_map(MapSegment::new(low_path, 8192, 1024, 0));
    let high = stores.ensure_map(MapSegment::new(high_path, 0, 1024, 0));

    let mut prediction = Prediction::default();
    prediction.map_scores.insert(low, 1.0);
    prediction.map_scores.insert(high, 1.0);

    let mem = MemStat {
        total: 0,
        free: 64,
        cached: 0,
        available: 0,
        pagein: 0,
        pageout: 0,
    };

    let plan = planner.plan(&prediction, &stores, &mem);

    assert_eq!(plan.maps, vec![low, high]);
}

/// The budget is a weighted sum of the memory figures, as in the thesis:
/// max(0, total*memtotal + free*memfree + available*memavailable) + cached*memcached,
/// with each weight a percentage. A wrong term would prefetch too much and push
/// the user's own data out of the page cache, or too little to help.
#[test]
fn budget_weighs_each_memory_figure() {
    let mem = MemStat {
        total: 1000,
        free: 100,
        cached: 300,
        available: 500,
        pagein: 0,
        pageout: 0,
    };
    let budget_kib = |memtotal, memfree, memavailable, memcached| {
        let mut config = Config::default();
        config.model.memory = MemoryPolicy {
            memtotal,
            memfree,
            memcached,
            memavailable,
        };
        let planner = GreedyPrefetchPlanner::new(&config);
        let plan = planner.plan(&Prediction::default(), &Stores::default(), &mem);
        plan.budget_bytes / 1024
    };

    // -100 + 50 + 100 = 50, plus 30 from the page cache.
    assert_eq!(budget_kib(-10, 50, 20, 10), 80);
    // A negative sum is floored at zero before the page cache is added.
    assert_eq!(budget_kib(-50, 0, 0, 10), 30);
}

#[test]
fn default_budget_counts_reclaimable_page_cache() {
    // Measured on a 16 GiB machine after its page cache filled with reclaimable
    // data: little free memory, but almost all of it available.
    const GIB_IN_KIB: u64 = 1024 * 1024;
    let mem = MemStat {
        total: 16 * GIB_IN_KIB,
        free: 2 * GIB_IN_KIB,
        cached: 12 * GIB_IN_KIB,
        available: 15 * GIB_IN_KIB,
        pagein: 0,
        pageout: 0,
    };

    let planner = GreedyPrefetchPlanner::new(&Config::default());
    let mut stores = Stores::default();
    let mut prediction = Prediction::default();
    let map_id = stores.ensure_map(MapSegment::new("/usr/lib/libbig.so", 0, 300 << 20, 0));
    prediction.map_scores.insert(map_id, 0.5);

    let plan = planner.plan(&prediction, &stores, &mem);

    // -10% of total + 50% of available = 5.9 GiB.
    let expected_kib = (16 * GIB_IN_KIB) as i64 * -10 / 100 + (15 * GIB_IN_KIB) as i64 * 50 / 100;
    assert_eq!(plan.budget_bytes, expected_kib as u64 * 1024);
    assert_eq!(plan.maps, vec![map_id]);
}

#[test]
fn planner_skips_maps_with_no_predicted_need() {
    let mut config = Config::default();
    config.system.sortstrategy = SortStrategy::None;
    let planner = GreedyPrefetchPlanner::new(&config);
    let mut stores = Stores::default();
    let mut prediction = Prediction::default();

    let needed = stores.ensure_map(MapSegment::new("/usr/lib/needed.so", 0, 4096, 0));
    let unneeded = stores.ensure_map(MapSegment::new("/usr/lib/unneeded.so", 0, 4096, 0));
    let invalid = stores.ensure_map(MapSegment::new("/usr/lib/invalid.so", 0, 4096, 0));
    prediction.map_scores.insert(needed, 0.2);
    prediction.map_scores.insert(unneeded, 0.0);
    prediction.map_scores.insert(invalid, f32::NAN);

    let mem = MemStat {
        total: 1 << 20,
        free: 1 << 20,
        cached: 0,
        available: 1 << 20,
        pagein: 0,
        pageout: 0,
    };
    let plan = planner.plan(&prediction, &stores, &mem);

    assert_eq!(plan.maps, vec![needed]);
    assert_eq!(plan.total_bytes, 4096);
}
