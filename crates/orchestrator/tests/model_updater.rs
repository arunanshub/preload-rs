#![forbid(unsafe_code)]

use config::Config;
use orchestrator::{
    ModelDelta, ModelUpdater,
    domain::{ExeKey, HourOfWeek, MapKey, MapSegment, TouchedBlocks},
    observation::{DefaultAdmissionPolicy, DefaultModelUpdater, ObservationEvent},
    stores::Stores,
};
use std::path::PathBuf;

#[test]
fn admits_exe_and_maps() {
    let config = Config::default();
    let policy = DefaultAdmissionPolicy::new(&config);
    let mut updater = DefaultModelUpdater::new(&config);
    let mut stores = Stores::default();

    let exe_path = PathBuf::from("/usr/bin/app");
    let map_path = PathBuf::from("/usr/lib/libfoo.so");
    let map = MapSegment::new(map_path, 0, config.model.minsize, 0);

    let observation = vec![
        ObservationEvent::ObsBegin {
            time: 0,
            scan_id: 1,
        },
        ObservationEvent::ExeSeen {
            path: exe_path.clone(),
            pid: 1,
        },
        ObservationEvent::MapSeen {
            exe_path: exe_path.clone(),
            map,
        },
        // Outside the default map prefixes: the exe is admitted without it.
        ObservationEvent::MapSeen {
            exe_path: exe_path.clone(),
            map: MapSegment::new("/tmp/scratch.so", 0, 4096, 0),
        },
        ObservationEvent::ObsEnd {
            time: 0,
            scan_id: 1,
            warnings: Vec::new(),
        },
    ];

    let delta = updater.apply(&mut stores, &observation, &policy).unwrap();

    assert_eq!(delta.new_exes.len(), 1, "delta: {:?}", delta);
    assert_eq!(delta.new_maps.len(), 1, "delta: {:?}", delta);
    assert_eq!(delta.partial_exes, delta.new_exes, "a map was left out");
    assert_eq!(stores.exes.iter().count(), 1);
    assert_eq!(stores.maps.iter().count(), 1);
}

// Each sample sees what an app touched since it started, and different
// processes of an app touch different parts. preload must keep every block
// any sample saw, or it would prefetch less than the app needs; and it must
// learn nothing about maps it doesn't track.
#[test]
fn touched_blocks_from_every_sample_add_up_for_tracked_maps_only() {
    let config = Config::default();
    let policy = DefaultAdmissionPolicy::new(&config);
    let mut updater = DefaultModelUpdater::new(&config);
    let mut stores = Stores::default();
    let exe = PathBuf::from("/usr/bin/app");
    let lib = MapSegment::new("/usr/lib/libfoo.so", 0, config.model.minsize, 0);
    let blocks = |runs: &[(u64, u64)]| TouchedBlocks::from_runs(runs, lib.length).unwrap();
    let sample = |time, touched: Vec<ObservationEvent>| {
        let mut events = vec![
            ObservationEvent::ObsBegin {
                time,
                scan_id: time,
            },
            ObservationEvent::ExeSeen {
                path: exe.clone(),
                pid: 1,
            },
            ObservationEvent::MapSeen {
                exe_path: exe.clone(),
                map: lib.clone(),
            },
        ];
        events.extend(touched);
        events.push(ObservationEvent::ObsEnd {
            time,
            scan_id: time,
            warnings: Vec::new(),
        });
        events
    };
    let touched = |key: MapKey, runs: &[(u64, u64)]| ObservationEvent::MapTouched {
        map: key,
        blocks: blocks(runs),
    };

    updater
        .apply(&mut stores, &sample(0, vec![]), &policy)
        .unwrap();
    let lib_id = stores.maps.id_by_key(&lib.key()).unwrap();
    assert_eq!(
        stores.maps.get(lib_id).unwrap().touched,
        None,
        "a map no sample has covered is unknown, not untouched"
    );

    let untracked = MapKey::new("/tmp/scratch.so", 0, 4096);
    updater
        .apply(
            &mut stores,
            &sample(
                20,
                vec![
                    touched(lib.key(), &[(0, 2)]),
                    touched(untracked.clone(), &[(0, 1)]),
                ],
            ),
            &policy,
        )
        .unwrap();
    updater
        .apply(
            &mut stores,
            &sample(40, vec![touched(lib.key(), &[(1, 1), (5, 1)])]),
            &policy,
        )
        .unwrap();

    assert_eq!(
        stores.maps.get(lib_id).unwrap().touched,
        Some(blocks(&[(0, 2), (5, 1)])),
        "every block seen in either sample should be kept"
    );
    assert_eq!(
        stores.maps.id_by_key(&untracked),
        None,
        "touched blocks must not add a map"
    );
}

const HOUR: u64 = 3600;

/// Feed one scan in which exactly the exes in `running` are alive.
fn scan(
    updater: &mut DefaultModelUpdater,
    stores: &mut Stores,
    policy: &DefaultAdmissionPolicy,
    minsize: u64,
    time: u64,
    running: &[&str],
) -> ModelDelta {
    let mut observation = vec![ObservationEvent::ObsBegin {
        time,
        scan_id: time,
    }];
    for (pid, exe) in running.iter().enumerate() {
        let path = PathBuf::from(exe);
        observation.push(ObservationEvent::ExeSeen {
            path: path.clone(),
            pid: pid as u32 + 1,
        });
        observation.push(ObservationEvent::MapSeen {
            exe_path: path,
            map: MapSegment::new(format!("{exe}.so"), 0, minsize, time),
        });
    }
    observation.push(ObservationEvent::ObsEnd {
        time,
        scan_id: time,
        warnings: Vec::new(),
    });
    updater.apply(stores, &observation, policy).unwrap()
}

#[test]
fn learned_transitions_survive_a_night() {
    let config = Config::default();
    let policy = DefaultAdmissionPolicy::new(&config);
    let mut updater = DefaultModelUpdater::new(&config);
    let mut stores = Stores::default();
    let apps = ["/usr/bin/mail", "/usr/bin/editor"];
    let minsize = config.model.minsize;
    let mut at = |hour: u64, running: &[&str], stores: &mut Stores| {
        scan(&mut updater, stores, &policy, minsize, hour * HOUR, running);
    };
    let both_to_neither = |stores: &Stores| {
        let (_, edge) = stores.markov.iter().next().expect("edge between the apps");
        edge.transition_prob[3][0]
    };

    // A working day, scanned hourly: both apps run from 09:00 to 17:00.
    for hour in 9..17 {
        at(hour, &apps, &mut stores);
    }
    at(17, &[], &mut stores);
    let learned = both_to_neither(&stores);
    assert!(learned > 0.0);

    // Next morning both start again. What was learned about evenings must survive.
    for hour in 18..33 {
        at(hour, &[], &mut stores);
    }
    at(33, &apps, &mut stores);
    let after_night = both_to_neither(&stores);
    assert!(
        after_night >= 0.5 * learned,
        "learned {learned}, after one night {after_night}"
    );
}

/// Edges carry what preload learned about a pair of apps, so they must outlive
/// the gaps between uses of a daily app. They are dropped only once one of the
/// pair has been gone longer than the active window (a week by default), which
/// keeps the number of edges bounded.
#[test]
fn edges_outlive_a_day_without_use_but_not_the_active_window() {
    let config = Config::default();
    let policy = DefaultAdmissionPolicy::new(&config);
    let mut updater = DefaultModelUpdater::new(&config);
    let mut stores = Stores::default();
    let minsize = config.model.minsize;
    let mail = "/usr/bin/mail";
    let editor = "/usr/bin/editor";

    // The editor keeps running all along; the mail client runs once.
    scan(
        &mut updater,
        &mut stores,
        &policy,
        minsize,
        9 * HOUR,
        &[mail, editor],
    );
    for hour in 10..=(9 + 25) {
        scan(
            &mut updater,
            &mut stores,
            &policy,
            minsize,
            hour * HOUR,
            &[editor],
        );
    }
    assert_eq!(stores.markov.iter().count(), 1, "edge pruned within a day");

    let window_hours = config.model.active_window.as_secs() / HOUR;
    let after_window = (9 + window_hours + 1) * HOUR;
    scan(
        &mut updater,
        &mut stores,
        &policy,
        minsize,
        after_window,
        &[editor],
    );
    assert_eq!(
        stores.markov.iter().count(),
        0,
        "edge kept after the mail client left the active window"
    );
}

/// The predictor's correlation weighs how long each exe and each pair has run.
/// Each scan credits the time since the previous scan to the exes running now,
/// and reports which exes stopped.
#[test]
fn running_time_accrues_to_running_exes_and_pairs() {
    let config = Config::default();
    let policy = DefaultAdmissionPolicy::new(&config);
    let mut updater = DefaultModelUpdater::new(&config);
    let mut stores = Stores::default();
    let minsize = config.model.minsize;
    let mail = "/usr/bin/mail";
    let editor = "/usr/bin/editor";

    scan(
        &mut updater,
        &mut stores,
        &policy,
        minsize,
        0,
        &[mail, editor],
    );
    scan(
        &mut updater,
        &mut stores,
        &policy,
        minsize,
        10,
        &[mail, editor],
    );
    let delta = scan(&mut updater, &mut stores, &policy, minsize, 30, &[mail]);
    assert_eq!(delta.stopped_now, vec![ExeKey::new(editor)]);
    assert!(delta.running_now.is_empty(), "delta: {delta:?}");

    let running_time = |path: &str| {
        let (_, exe) = stores
            .exes
            .iter()
            .find(|(_, exe)| exe.key.path() == std::path::Path::new(path))
            .expect("exe admitted");
        exe.total_running_time
    };
    assert_eq!(running_time(mail), 30);
    assert_eq!(running_time(editor), 10);
    let (_, edge) = stores.markov.iter().next().expect("edge between the apps");
    assert_eq!(edge.both_running_time, 10);
    assert_eq!(stores.last_accounting_time, 30);
}

// The time-of-day prior divides launches by scans in each hour of the week,
// so both must be counted in the hour the scanner reported and fade at the
// same rate as the rest of the model. An app already running when preload
// first sees it did not start then, and counting it would teach preload that
// every app starts at the hour preload was installed.
#[test]
fn scans_and_launches_count_in_their_local_hour_and_fade() {
    let mut config = Config::default();
    config.model.half_life = Some(std::time::Duration::from_secs(HOUR));
    let policy = DefaultAdmissionPolicy::new(&config);
    let mut updater = DefaultModelUpdater::new(&config);
    let mut stores = Stores::default();
    let mail = PathBuf::from("/usr/bin/mail");
    let monday_9 = HourOfWeek::new(9).unwrap();
    let monday_10 = HourOfWeek::new(10).unwrap();
    let mut scan_in = |time: u64, hour: HourOfWeek, mail_runs: bool, stores: &mut Stores| {
        let mut observation = vec![ObservationEvent::ObsBegin {
            time,
            scan_id: time,
        }];
        if mail_runs {
            observation.push(ObservationEvent::ExeSeen {
                path: mail.clone(),
                pid: 1,
            });
            observation.push(ObservationEvent::MapSeen {
                exe_path: mail.clone(),
                map: MapSegment::new("/usr/lib/mail.so", 0, config.model.minsize, time),
            });
        }
        observation.push(ObservationEvent::LocalHour { hour });
        observation.push(ObservationEvent::ObsEnd {
            time,
            scan_id: time,
            warnings: Vec::new(),
        });
        updater.apply(stores, &observation, &policy).unwrap();
    };
    let launches = |stores: &Stores| {
        let (_, exe) = stores.exes.iter().next().expect("mail admitted");
        exe.launches_by_hour.clone()
    };

    // Mail is running when preload starts, stops, and starts again.
    scan_in(0, monday_9, true, &mut stores);
    assert!(
        launches(&stores).is_empty(),
        "an app running at its first scan did not start then"
    );
    scan_in(20, monday_9, false, &mut stores);
    scan_in(40, monday_9, true, &mut stores);
    assert_eq!(stores.local_hour, Some(monday_9));
    assert_eq!(launches(&stores).get(monday_9), 1.0, "mail started at 9");

    let fade_20s = 0.5f32.powf(20.0 / 3600.0);
    let scans_at_9 = (1.0 * fade_20s + 1.0) * fade_20s + 1.0;
    assert!(
        (stores.scans_by_hour.get(monday_9) - scans_at_9).abs() < 1e-5,
        "three scans at 9, the older ones faded: {} != {scans_at_9}",
        stores.scans_by_hour.get(monday_9)
    );

    // One half-life later, in the next hour.
    scan_in(40 + HOUR, monday_10, false, &mut stores);
    assert_eq!(stores.local_hour, Some(monday_10));
    assert!(
        (stores.scans_by_hour.get(monday_9) - scans_at_9 / 2.0).abs() < 1e-5,
        "the scans at 9 should have halved"
    );
    assert_eq!(stores.scans_by_hour.get(monday_10), 1.0);
    assert!(
        (launches(&stores).get(monday_9) - 0.5).abs() < 1e-5,
        "the launch at 9 should have halved, got {}",
        launches(&stores).get(monday_9)
    );
    assert_eq!(
        launches(&stores).get(monday_10),
        0.0,
        "mail did not start at 10"
    );
}
