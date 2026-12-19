#![forbid(unsafe_code)]

use config::Config;
use orchestrator::domain::{
    ExeKey, HOURS_PER_WEEK, HourCounts, HourOfWeek, MapSegment, MarkovState,
};
use orchestrator::prediction::{MarkovPredictor, Predictor, launch_probability};
use orchestrator::stores::{EdgeKey, Stores};
use std::path::PathBuf;
use std::time::Duration;

/// An idle exe's score is the chance that the running exe's state ends within
/// one cycle, times the chance that the idle exe starts when it does, whether
/// alone or alongside: (1 - e^(-cycle / time_to_leave)) * (P(A) + P(Both)).
#[test]
fn predictor_scores_non_running_exe_from_edge() {
    let mut config = Config::default();
    config.model.use_correlation = false;
    config.model.cycle = Duration::from_secs(20);

    let mut stores = Stores::default();
    let exe_a = stores.ensure_exe(ExeKey::new(PathBuf::from("/usr/bin/a")));
    let exe_b = stores.ensure_exe(ExeKey::new(PathBuf::from("/usr/bin/b")));

    stores.model_time = 10;
    stores.exes.get_mut(exe_a).unwrap().running = false;
    stores.exes.get_mut(exe_b).unwrap().running = true;

    let now = stores.model_time;
    stores.ensure_markov_edge(exe_a, exe_b, now, MarkovState::BOnly);
    let edge_key = EdgeKey::new(exe_a, exe_b);
    let edge = stores.markov.get_mut(edge_key).unwrap();
    let b_only = MarkovState::BOnly.index();
    edge.time_to_leave[b_only] = 10.0;
    edge.transition_prob[b_only][MarkovState::AOnly.index()] = 0.3;
    edge.transition_prob[b_only][MarkovState::Both.index()] = 0.2;

    let map_id = stores.ensure_map(MapSegment::new("/usr/lib/libfoo.so", 0, 2048, now));
    stores.attach_map(exe_a, map_id);

    let predictor = MarkovPredictor::new(&config);
    let prediction = predictor.predict(&stores);

    // The cycle is two mean dwell times long; A starts from half of B's exits.
    let expected = (1.0 - (-2.0f32).exp()) * 0.5;
    let a_score = prediction.exe_scores.get(&exe_a).copied().unwrap();
    let b_score = prediction.exe_scores.get(&exe_b).copied().unwrap();

    assert!(
        (a_score - expected).abs() < 1e-5,
        "a: {a_score} != {expected}"
    );
    assert_eq!(b_score, 0.0, "a running exe needs no prefetch");

    let map_score = prediction.map_scores.get(&map_id).copied().unwrap();
    assert!((map_score - a_score).abs() < 1e-6);
}

/// An exe that usually follows several apps is needed if any one of them
/// leads to it, so the evidence of its edges combines as independent chances:
/// 1 - (1 - p1)(1 - p2).
#[test]
fn predictor_combines_every_running_exe_that_leads_to_an_idle_one() {
    let mut config = Config::default();
    config.model.use_correlation = false;
    config.model.cycle = Duration::from_secs(10);

    let mut stores = Stores::default();
    let editor = stores.ensure_exe(ExeKey::new(PathBuf::from("/usr/bin/editor")));
    let shell = stores.ensure_exe(ExeKey::new(PathBuf::from("/usr/bin/shell")));
    let compiler = stores.ensure_exe(ExeKey::new(PathBuf::from("/usr/bin/compiler")));
    stores.model_time = 10;
    stores.exes.get_mut(editor).unwrap().running = true;
    stores.exes.get_mut(shell).unwrap().running = true;
    stores.exes.get_mut(compiler).unwrap().running = false;

    // The idle compiler is the second exe of both edges, so this covers the
    // branch that scores an edge's `b` side.
    assert_eq!(EdgeKey::new(editor, compiler).b(), compiler);
    assert_eq!(EdgeKey::new(shell, compiler).b(), compiler);

    let a_only = MarkovState::AOnly.index();
    for (leader, p_compiler_starts) in [(editor, 0.5), (shell, 1.0)] {
        stores.ensure_markov_edge(leader, compiler, 10, MarkovState::AOnly);
        let edge = stores
            .markov
            .get_mut(EdgeKey::new(leader, compiler))
            .unwrap();
        edge.time_to_leave[a_only] = 10.0;
        edge.transition_prob[a_only][MarkovState::BOnly.index()] = p_compiler_starts;
    }

    let prediction = MarkovPredictor::new(&config).predict(&stores);

    let p_exit = 1.0 - (-1.0f32).exp();
    let expected = 1.0 - (1.0 - 0.5 * p_exit) * (1.0 - p_exit);
    let score = prediction.exe_scores[&compiler];
    assert!((score - expected).abs() < 1e-5, "{score} != {expected}");
}

/// With `use_correlation`, an edge counts only as much as the two exes' running
/// times are correlated (the phi coefficient of the thesis, section 4.3), so a
/// pair that merely happens to run on the same machine predicts little.
#[test]
fn predictor_scales_edges_by_running_time_correlation() {
    let mut config = Config::default();
    config.model.use_correlation = true;
    config.model.cycle = Duration::from_secs(10);

    let mut stores = Stores::default();
    let exe_a = stores.ensure_exe(ExeKey::new(PathBuf::from("/usr/bin/a")));
    let exe_b = stores.ensure_exe(ExeKey::new(PathBuf::from("/usr/bin/b")));
    stores.model_time = 100;
    let a = stores.exes.get_mut(exe_a).unwrap();
    a.running = false;
    a.total_running_time = 40;
    let b = stores.exes.get_mut(exe_b).unwrap();
    b.running = true;
    b.total_running_time = 50;

    stores.ensure_markov_edge(exe_a, exe_b, 100, MarkovState::BOnly);
    let edge = stores.markov.get_mut(EdgeKey::new(exe_a, exe_b)).unwrap();
    edge.both_running_time = 30;
    let b_only = MarkovState::BOnly.index();
    edge.time_to_leave[b_only] = 10.0;
    edge.transition_prob[b_only][MarkovState::AOnly.index()] = 1.0;

    let prediction = MarkovPredictor::new(&config).predict(&stores);

    // (100*30 - 40*50) / sqrt(40*50*60*50) = 1000 / 2449.49
    let correlation = 0.408_248_3;
    let expected = (1.0 - (-1.0f32).exp()) * correlation;
    let score = prediction.exe_scores[&exe_a];
    assert!((score - expected).abs() < 1e-5, "{score} != {expected}");
}

/// Corrupt persisted Markov data (NaN time_to_leave/transition_prob) must not
/// leak NaN into the scores, which would later panic the planner's sort.
#[test]
fn predictor_scores_stay_finite_with_nan_edge_data() {
    let mut config = Config::default();
    config.model.use_correlation = true;
    config.model.cycle = Duration::from_secs(1);

    let mut stores = Stores::default();
    let exe_a = stores.ensure_exe(ExeKey::new(PathBuf::from("/usr/bin/a")));
    let exe_b = stores.ensure_exe(ExeKey::new(PathBuf::from("/usr/bin/b")));

    stores.model_time = 10;
    stores.exes.get_mut(exe_a).unwrap().running = false;
    stores.exes.get_mut(exe_b).unwrap().running = false;
    stores.exes.get_mut(exe_a).unwrap().total_running_time = 5;
    stores.exes.get_mut(exe_b).unwrap().total_running_time = 5;

    let now = stores.model_time;
    stores.ensure_markov_edge(exe_a, exe_b, now, MarkovState::Neither);
    let edge_key = EdgeKey::new(exe_a, exe_b);
    let edge = stores.markov.get_mut(edge_key).unwrap();
    edge.time_to_leave = [f32::NAN; 4];
    edge.transition_prob = [[f32::NAN; 4]; 4];

    let map_id = stores.ensure_map(MapSegment::new("/usr/lib/libfoo.so", 0, 2048, now));
    stores.attach_map(exe_a, map_id);

    let predictor = MarkovPredictor::new(&config);
    let prediction = predictor.predict(&stores);

    for score in prediction.exe_scores.values() {
        assert!(score.is_finite());
        assert!((0.0..=1.0).contains(score));
    }
    for score in prediction.map_scores.values() {
        assert!(score.is_finite());
        assert!((0.0..=1.0).contains(score));
    }
}

/// An app that starts at the same hour every week is needed then even when no
/// running app leads to it, and an app that both a running app and the hour
/// point to is needed if either is right: 1 - (1 - p_markov)(1 - p_hour).
/// With `use_time_of_day` off, the hour counts for nothing.
#[test]
fn the_hour_of_the_week_adds_to_what_running_apps_suggest() {
    let mut config = Config::default();
    config.model.use_correlation = false;
    config.model.cycle = Duration::from_secs(20);

    let mut stores = Stores::default();
    let mail = stores.ensure_exe(ExeKey::new("/usr/bin/mail"));
    let browser = stores.ensure_exe(ExeKey::new("/usr/bin/browser"));
    let chat = stores.ensure_exe(ExeKey::new("/usr/bin/chat"));
    stores.model_time = 10;
    stores.exes.get_mut(browser).unwrap().running = true;

    // The browser leads to mail as in the first test.
    stores.ensure_markov_edge(mail, browser, 10, MarkovState::BOnly);
    let edge = stores.markov.get_mut(EdgeKey::new(mail, browser)).unwrap();
    let b_only = MarkovState::BOnly.index();
    edge.time_to_leave[b_only] = 10.0;
    edge.transition_prob[b_only][MarkovState::AOnly.index()] = 0.5;
    let p_markov = (1.0 - (-2.0f32).exp()) * 0.5;

    // Ten weeks of scans, and every app started on each Monday at 9.
    let monday_9 = HourOfWeek::new(9).unwrap();
    stores.local_hour = Some(monday_9);
    stores.scans_by_hour = HourCounts::from_array([1800.0; HOURS_PER_WEEK]);
    for exe in [mail, browser, chat] {
        stores
            .exes
            .get_mut(exe)
            .unwrap()
            .launches_by_hour
            .add(monday_9, 10.0);
    }
    let p_hour = launch_probability(
        &stores.exes.get(chat).unwrap().launches_by_hour,
        &stores.scans_by_hour,
        monday_9,
    );
    assert!(p_hour > 0.0);

    let scores = MarkovPredictor::new(&config).predict(&stores).exe_scores;
    assert!(
        (scores[&chat] - p_hour).abs() < 1e-6,
        "chat has only the hour for it: {} != {p_hour}",
        scores[&chat]
    );
    let both = 1.0 - (1.0 - p_markov) * (1.0 - p_hour);
    assert!(
        (scores[&mail] - both).abs() < 1e-6,
        "mail has the browser and the hour for it: {} != {both}",
        scores[&mail]
    );
    assert_eq!(scores[&browser], 0.0, "a running app needs no prefetch");

    config.model.use_time_of_day = false;
    let scores = MarkovPredictor::new(&config).predict(&stores).exe_scores;
    assert_eq!(scores[&chat], 0.0, "with use_time_of_day off");
    assert!(
        (scores[&mail] - p_markov).abs() < 1e-6,
        "with use_time_of_day off"
    );
}
