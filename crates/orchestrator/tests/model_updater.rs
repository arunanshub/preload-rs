#![forbid(unsafe_code)]

use config::Config;
use orchestrator::{
    ModelUpdater,
    domain::MapSegment,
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
        ObservationEvent::ObsEnd {
            time: 0,
            scan_id: 1,
            warnings: Vec::new(),
        },
    ];

    let delta = updater.apply(&mut stores, &observation, &policy).unwrap();

    assert_eq!(delta.new_exes.len(), 1, "delta: {:?}", delta);
    assert_eq!(delta.new_maps.len(), 1, "delta: {:?}", delta);
    assert_eq!(stores.exes.iter().count(), 1);
    assert_eq!(stores.maps.iter().count(), 1);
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
) {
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
    updater.apply(stores, &observation, policy).unwrap();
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

#[test]
fn edges_outlive_a_day_without_use() {
    let config = Config::default();
    let policy = DefaultAdmissionPolicy::new(&config);
    let mut updater = DefaultModelUpdater::new(&config);
    let mut stores = Stores::default();
    let apps = ["/usr/bin/mail", "/usr/bin/editor"];
    let minsize = config.model.minsize;

    scan(&mut updater, &mut stores, &policy, minsize, 9 * HOUR, &apps);
    for hour in 10..=(9 + 25) {
        scan(
            &mut updater,
            &mut stores,
            &policy,
            minsize,
            hour * HOUR,
            &[],
        );
    }

    assert_eq!(stores.markov.iter().count(), 1, "edge pruned within a day");
}
