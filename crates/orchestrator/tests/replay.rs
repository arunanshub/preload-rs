#![forbid(unsafe_code)]

use config::Config;
use orchestrator::domain::{HourOfWeek, MapKey, MapSegment, MemStat, TOUCH_BLOCK, TouchedBlocks};
use orchestrator::error::Error;
use orchestrator::observation::{Observation, ObservationEvent, ScanWarning, Scanner};
use orchestrator::replay::{
    RecordingScanner, ReplayReport, SimulatedCache, TraceReader, TraceWriter, open_trace, replay,
};
use orchestrator::{HitRateTotals, PrefetchPlan, Prefetcher, ResidencyProbe, Stores};
use proptest::prelude::*;
use std::io::{self, Cursor, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const MEM: MemStat = MemStat {
    total: 1 << 30,
    free: 1 << 29,
    cached: 1 << 28,
    available: 1 << 29,
    pagein: 7,
    pageout: 3,
};

/// A map: file, offset, length.
type Map<'a> = (&'a str, u64, u64);

/// An observation shaped as `ProcfsScanner` makes it: each process is an exe,
/// a pid and its maps.
fn scan(time: u64, scan_id: u64, procs: &[(&str, u32, &[Map])]) -> Observation {
    let mut events = vec![ObservationEvent::ObsBegin { time, scan_id }];
    for (exe, pid, maps) in procs {
        events.push(ObservationEvent::ExeSeen {
            path: exe.into(),
            pid: *pid,
        });
        for (path, offset, length) in maps.iter() {
            events.push(ObservationEvent::MapSeen {
                exe_path: exe.into(),
                map: MapSegment::new(path, *offset, *length, time),
            });
        }
    }
    events.push(ObservationEvent::MemStat { mem: MEM });
    events.push(ObservationEvent::ObsEnd {
        time,
        scan_id,
        warnings: Vec::new(),
    });
    events
}

/// Every observation in a trace. A reader that never reports the end fails
/// instead of looping: each observation takes at least a line, and the trace
/// has fewer lines than bytes.
fn read_all(trace: &[u8]) -> Result<Vec<Observation>, Error> {
    let mut reader = TraceReader::new(trace);
    let mut observations = Vec::new();
    for _ in 0..=trace.len() {
        match reader.next_observation()? {
            Some(observation) => observations.push(observation),
            None => return Ok(observations),
        }
    }
    panic!("the reader read more observations than the trace has lines");
}

/// The `type` of each line of a trace.
fn line_types(trace: &[u8]) -> Vec<String> {
    String::from_utf8(trace.to_vec())
        .unwrap()
        .lines()
        .map(|line| {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            value["type"].as_str().unwrap().to_owned()
        })
        .collect()
}

/// Generates observations shaped as the scanner makes them, from a few exes
/// and files so that sets of maps repeat across processes and scans.
fn observations() -> impl Strategy<Value = Vec<Observation>> {
    let map = (0..4usize, 0..3u64, 1..40u64).prop_map(|(file, offset, length)| {
        (format!("/lib/{file}.so"), offset * 4096, length * 4096)
    });
    // Blocks some process touched in one of its maps: the map is picked by
    // index, and blocks past its end are dropped.
    let touched = (any::<usize>(), prop::collection::btree_set(0..3u64, 0..3));
    let proc = (
        0..3usize,
        any::<u32>(),
        prop::collection::vec(map, 0..4),
        prop::collection::vec(touched, 0..3),
    );
    let warning = (any::<u32>(), "[a-z ]{0,8}")
        .prop_map(|(pid, reason)| ScanWarning::MapScanFailed { pid, reason });
    let mem =
        (any::<u64>(), any::<u64>(), any::<i64>()).prop_map(|(total, free, pagein)| MemStat {
            total,
            free,
            cached: free / 2,
            available: free,
            pagein,
            pageout: -pagein / 2,
        });
    let one = (
        any::<u64>(),
        any::<u64>(),
        prop::collection::vec(proc, 0..4),
        prop::option::of(mem),
        prop::option::of(0..168usize),
        prop::collection::vec(warning, 0..2),
    )
        .prop_map(|(time, scan_id, procs, mem, hour, warnings)| {
            let mut events = vec![ObservationEvent::ObsBegin { time, scan_id }];
            for (exe, pid, maps, touched) in procs {
                let exe = PathBuf::from(format!("/bin/{exe}"));
                events.push(ObservationEvent::ExeSeen {
                    path: exe.clone(),
                    pid,
                });
                for (path, offset, length) in &maps {
                    events.push(ObservationEvent::MapSeen {
                        exe_path: exe.clone(),
                        map: MapSegment::new(path, *offset, *length, time),
                    });
                }
                for (index, blocks) in touched {
                    if maps.is_empty() {
                        break;
                    }
                    let (path, offset, length) = &maps[index % maps.len()];
                    let mut touched = TouchedBlocks::default();
                    for block in blocks
                        .into_iter()
                        .filter(|block| block * TOUCH_BLOCK < *length)
                    {
                        touched.insert(block);
                    }
                    events.push(ObservationEvent::MapTouched {
                        map: MapKey::new(path, *offset, *length),
                        blocks: touched,
                    });
                }
            }
            if let Some(mem) = mem {
                events.push(ObservationEvent::MemStat { mem });
            }
            if let Some(hour) = hour.and_then(HourOfWeek::new) {
                events.push(ObservationEvent::LocalHour { hour });
            }
            events.push(ObservationEvent::ObsEnd {
                time,
                scan_id,
                warnings,
            });
            events
        });
    prop::collection::vec(one, 0..6)
}

proptest! {
    // A replay is only worth trusting if it sees exactly what the daemon saw,
    // including after the daemon restarts and appends a new segment whose map
    // ids start again from zero.
    #[test]
    fn a_trace_plays_back_the_observations_it_recorded(
        observations in observations(),
        split in 0..7usize,
    ) {
        let split = split.min(observations.len());
        let mut trace = Vec::new();
        for segment in [&observations[..split], &observations[split..]] {
            let mut writer = TraceWriter::new(&mut trace).unwrap();
            for observation in segment {
                writer.write(observation).unwrap();
            }
        }

        prop_assert_eq!(read_all(&trace).unwrap(), observations);
    }
}

// A scan lists tens of thousands of maps that rarely change, so a trace that
// wrote them all every scan would grow by gigabytes a day.
#[test]
fn each_set_of_maps_is_written_once_per_segment() {
    let maps: &[_] = &[("/usr/bin/vim", 0, 4096), ("/lib/libc.so", 0, 8192)];
    let mut trace = Vec::new();
    for _segment in 0..2 {
        let mut writer = TraceWriter::new(&mut trace).unwrap();
        for scan_id in 1..=3 {
            // Two vims with the same maps share one set.
            let observation = scan(
                scan_id * 20,
                scan_id,
                &[("/usr/bin/vim", 7, maps), ("/usr/bin/vim", 8, maps)],
            );
            writer.write(&observation).unwrap();
        }
    }

    assert_eq!(
        line_types(&trace),
        [
            "header", "maps", "scan", "scan", "scan", "header", "maps", "scan", "scan", "scan"
        ],
        "each segment should write its one set of maps once"
    );
}

// A trace that the writer would mangle silently would replay a different
// history from the one the daemon saw.
#[test]
fn the_writer_refuses_observations_it_could_not_replay() {
    let begin = ObservationEvent::ObsBegin {
        time: 20,
        scan_id: 1,
    };
    let end = ObservationEvent::ObsEnd {
        time: 20,
        scan_id: 1,
        warnings: Vec::new(),
    };
    let exe = ObservationEvent::ExeSeen {
        path: "/usr/bin/vim".into(),
        pid: 7,
    };
    let map = |exe: &str, time| ObservationEvent::MapSeen {
        exe_path: exe.into(),
        map: MapSegment::new("/lib/libc.so", 0, 4096, time),
    };
    let mem = ObservationEvent::MemStat { mem: MEM };
    let hour = ObservationEvent::LocalHour {
        hour: HourOfWeek::new(9).unwrap(),
    };
    let touched = |offset| ObservationEvent::MapTouched {
        map: MapKey::new("/lib/libc.so", offset, 4096),
        blocks: TouchedBlocks::default(),
    };
    let cases = [
        ("no ObsBegin event", vec![end.clone()]),
        ("no ObsEnd event", vec![begin.clone()]),
        (
            "two ObsBegin events",
            vec![begin.clone(), begin.clone(), end.clone()],
        ),
        (
            "two ObsEnd events",
            vec![begin.clone(), end.clone(), end.clone()],
        ),
        (
            "two MemStat events",
            vec![begin.clone(), mem.clone(), mem, end.clone()],
        ),
        (
            "two LocalHour events",
            vec![begin.clone(), hour.clone(), hour, end.clone()],
        ),
        (
            "ObsEnd does not match ObsBegin",
            vec![
                begin.clone(),
                ObservationEvent::ObsEnd {
                    time: 40,
                    scan_id: 1,
                    warnings: Vec::new(),
                },
            ],
        ),
        (
            "ObsEnd does not match ObsBegin",
            vec![
                begin.clone(),
                ObservationEvent::ObsEnd {
                    time: 20,
                    scan_id: 2,
                    warnings: Vec::new(),
                },
            ],
        ),
        (
            "a map before any exe",
            vec![begin.clone(), map("/usr/bin/vim", 20), end.clone()],
        ),
        (
            "a map of an exe other than the last one seen",
            vec![
                begin.clone(),
                exe.clone(),
                map("/usr/bin/less", 20),
                end.clone(),
            ],
        ),
        (
            "a map not stamped with the scan time",
            vec![
                begin.clone(),
                exe.clone(),
                map("/usr/bin/vim", 0),
                end.clone(),
            ],
        ),
        (
            "a touched map before any exe",
            vec![begin.clone(), touched(0), end.clone()],
        ),
        (
            "a touched map its process did not map",
            vec![
                begin.clone(),
                exe.clone(),
                map("/usr/bin/vim", 20),
                touched(4096),
                end.clone(),
            ],
        ),
        (
            "a map after a touched map",
            vec![
                begin.clone(),
                exe,
                map("/usr/bin/vim", 20),
                touched(0),
                map("/usr/bin/vim", 20),
                end,
            ],
        ),
    ];

    for (reason, observation) in cases {
        let mut trace = Vec::new();
        let mut writer = TraceWriter::new(&mut trace).unwrap();
        let err = writer.write(&observation).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("invalid trace: cannot record an observation with {reason}"),
            "for {observation:?}"
        );
        assert_eq!(
            line_types(&trace),
            ["header"],
            "nothing should be written for {observation:?}"
        );
    }
}

// A trace from another tool or a later version, or one cut or edited by hand,
// must fail loudly rather than replay a history that never happened.
#[test]
fn the_reader_rejects_a_trace_it_cannot_replay_exactly() {
    let header = r#"{"type":"header","format":"preload-rs trace","version":1}"#;
    let maps = r#"{"type":"maps","id":0,"maps":[]}"#;
    let vim_maps =
        r#"{"type":"maps","id":0,"maps":[{"path":"/usr/bin/vim","offset":0,"length":65536}]}"#;
    let scan = r#"{"type":"scan","time":20,"scan_id":1,"procs":[{"exe":"/usr/bin/vim","pid":7,"maps":0}],"mem":null,"warnings":[]}"#;
    let cases = [
        (
            format!("{maps}\n{scan}\n"),
            "invalid trace: line 1: the trace does not start with a header",
        ),
        (
            r#"{"type":"header","format":"preload-rs trace","version":4}"#.to_owned(),
            r#"invalid trace: line 1: unsupported trace format "preload-rs trace" version 4"#,
        ),
        (
            r#"{"type":"header","format":"other","version":1}"#.to_owned(),
            r#"invalid trace: line 1: unsupported trace format "other" version 1"#,
        ),
        (
            format!("{header}\n{scan}\n"),
            "invalid trace: line 2: no maps with id 0",
        ),
        // A new segment's ids are its own: the old segment's set is gone.
        (
            format!("{header}\n{maps}\n{header}\n{scan}\n"),
            "invalid trace: line 4: no maps with id 0",
        ),
        // A run of blocks longer than its map would make the reader allocate
        // whatever the trace asks for.
        (
            format!(
                "{header}\n{vim_maps}\n{}\n",
                r#"{"type":"scan","time":20,"scan_id":1,"procs":[{"exe":"/usr/bin/vim","pid":7,"maps":0,"touched":[{"path":"/usr/bin/vim","offset":0,"length":65536,"blocks":[[0,2]]}]}],"mem":null,"warnings":[]}"#
            ),
            r#"invalid trace: line 3: touched blocks that do not fit "/usr/bin/vim" at offset 0"#,
        ),
        // Found by fuzzing the reader: a map far longer than any preload
        // samples made a 400-byte trace allocate terabytes for its bitmap.
        (
            format!(
                "{header}\n{}\n{}\n",
                r#"{"type":"maps","id":0,"maps":[{"path":"/x","offset":0,"length":18446744073709551615}]}"#,
                r#"{"type":"scan","time":20,"scan_id":1,"procs":[{"exe":"/x","pid":7,"maps":0,"touched":[{"path":"/x","offset":0,"length":18446744073709551615,"blocks":[[0,1]]}]}],"mem":null,"warnings":[]}"#
            ),
            r#"invalid trace: line 3: touched blocks that do not fit "/x" at offset 0"#,
        ),
        // Found by the trace_reader fuzz target: blocks of a map the process
        // does not map would be applied to whichever app does map it.
        (
            format!(
                "{header}\n{vim_maps}\n{}\n",
                r#"{"type":"scan","time":20,"scan_id":1,"procs":[{"exe":"/usr/bin/vim","pid":7,"maps":0,"touched":[{"path":"/usr/lib/libc.so.6","offset":0,"length":65536,"blocks":[[0,1]]}]}],"mem":null,"warnings":[]}"#
            ),
            r#"invalid trace: line 3: touched blocks of "/usr/lib/libc.so.6" at offset 0, which "/usr/bin/vim" does not map"#,
        ),
        (
            format!(
                "{header}\n{maps}\n{}\n",
                r#"{"type":"scan","time":20,"scan_id":1,"procs":[],"mem":null,"hour":168,"warnings":[]}"#
            ),
            "invalid trace: line 3: no hour 168 in a week",
        ),
    ];

    for (trace, message) in cases {
        let err = read_all(trace.as_bytes()).unwrap_err();
        assert_eq!(err.to_string(), message, "for trace {trace:?}");
    }

    let truncated = format!("{header}\n{}", &scan[..30]);
    let err = read_all(truncated.as_bytes()).unwrap_err();
    assert!(
        err.to_string()
            .starts_with("invalid trace: line 2: unreadable line: "),
        "a cut line should be unreadable, got {err}"
    );

    // Blank lines, such as a trailing newline added by an editor, are not
    // errors.
    let observations = read_all(format!("\n{header}\n\n{maps}\n{scan}\n\n").as_bytes()).unwrap();
    assert_eq!(observations.len(), 1);
}

// The trace lists every program the user ran, and a daemon restart must not
// lose what was recorded before it, even if the last recording was cut off
// mid-line by a full disk.
#[test]
fn a_trace_file_is_private_and_each_recording_appends_a_segment() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("trace.jsonl");
    let first = scan(20, 1, &[("/usr/bin/vim", 7, &[("/lib/libc.so", 0, 4096)])]);
    let second = scan(40, 1, &[("/usr/bin/less", 9, &[("/lib/libm.so", 0, 4096)])]);

    open_trace(&path).unwrap().write(&first).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    file.write_all(br#"{"type":"sc"#).unwrap();
    open_trace(&path).unwrap().write(&second).unwrap();

    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(
        mode & 0o777,
        0o600,
        "the trace should be readable only by its owner"
    );
    let trace = std::fs::read_to_string(&path).unwrap();
    let err = read_all(trace.as_bytes()).unwrap_err();
    assert!(
        err.to_string()
            .starts_with("invalid trace: line 4: unreadable line: "),
        "the cut line should be named, got {err}"
    );
    let mut lines: Vec<&str> = trace.lines().collect();
    assert_eq!(
        lines.remove(3),
        r#"{"type":"sc"#,
        "the new segment should start on a line of its own"
    );
    let repaired = lines.join("\n");
    assert_eq!(read_all(repaired.as_bytes()).unwrap(), vec![first, second]);
}

/// Plays back fixed observations.
struct FixedScanner(Vec<Observation>);

impl Scanner for FixedScanner {
    fn scan(&mut self, _time: u64, _scan_id: u64) -> Result<Observation, Error> {
        Ok(self.0.remove(0))
    }
}

/// Accepts writes until they would pass its budget, then fails them. Clones
/// share the bytes written and the budget.
#[derive(Clone, Default)]
struct LimitedWriter(Arc<Mutex<(Vec<u8>, usize)>>);

impl LimitedWriter {
    fn set_budget(&self, budget: usize) {
        self.0.lock().unwrap().1 = budget;
    }

    fn written(&self) -> Vec<u8> {
        self.0.lock().unwrap().0.clone()
    }
}

impl Write for LimitedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut state = self.0.lock().unwrap();
        let (written, budget) = &mut *state;
        if written.len() + buf.len() > *budget {
            return Err(io::Error::other("disk full"));
        }
        written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// A full disk must not stop the daemon: it keeps scanning and prefetching,
// and only the recording ends.
#[test]
fn recording_stops_after_a_failed_write_and_scanning_goes_on() {
    let small = scan(20, 1, &[("/usr/bin/vim", 7, &[])]);
    let large = scan(40, 2, &[("/usr/bin/vim", 7, &[("/lib/libc.so", 0, 4096)])]);
    let after = scan(60, 3, &[("/usr/bin/vim", 7, &[])]);
    // What the header and the first scan take, with no room for the second.
    let mut expected = Vec::new();
    TraceWriter::new(&mut expected)
        .unwrap()
        .write(&small)
        .unwrap();
    let out = LimitedWriter::default();
    out.set_budget(expected.len() + 10);

    let scanner = FixedScanner(vec![small.clone(), large.clone(), after.clone()]);
    let mut recording = RecordingScanner::new(scanner, TraceWriter::new(out.clone()).unwrap());
    assert_eq!(recording.scan(0, 0).unwrap(), small);
    assert_eq!(
        recording.scan(0, 0).unwrap(),
        large,
        "a failed write should not lose the scan"
    );
    // The third scan would fit, but the recording has stopped: a trace with a
    // gap would replay a history that never happened.
    out.set_budget(usize::MAX);
    assert_eq!(recording.scan(0, 0).unwrap(), after);

    assert_eq!(
        String::from_utf8(out.written()).unwrap(),
        String::from_utf8(expected).unwrap(),
        "only the scan before the failure should be recorded"
    );
}

// A replay scores launches against the last plan, so the cache must hold
// exactly what that plan reads (the touched parts of a map, or all of it) and
// forget earlier plans, and the prefetch report must say what was planned.
#[tokio::test]
async fn the_simulated_cache_holds_exactly_the_last_plan() {
    let mut stores = Stores::default();
    let vim = stores.ensure_map(MapSegment::new("/usr/bin/vim", 0, 4096, 0));
    let libc = stores.ensure_map(MapSegment::new("/lib/libc.so", 4096, 8192, 0));
    // Two more maps of libc: one overlapping the first, one after a gap.
    let libc_head = stores.ensure_map(MapSegment::new("/lib/libc.so", 0, 8192, 0));
    let libc_tail = stores.ensure_map(MapSegment::new("/lib/libc.so", 16384, 4096, 0));
    let mut chrome = MapSegment::new("/opt/chrome", 1 << 20, 4 * TOUCH_BLOCK, 0);
    chrome.touched = TouchedBlocks::from_runs(&[(1, 2)], 4 * TOUCH_BLOCK);
    let chrome = stores.ensure_map(chrome);
    let cache = SimulatedCache::default();

    let report = cache
        .execute(
            &PrefetchPlan {
                maps: vec![vim, libc, libc_head, libc_tail, chrome],
                total_bytes: 12288 + 2 * TOUCH_BLOCK,
                budget_bytes: 1 << 20,
            },
            &stores,
        )
        .await;
    assert_eq!(
        (report.num_maps, report.total_bytes),
        (5, 12288 + 2 * TOUCH_BLOCK)
    );
    assert!(report.failures.is_empty());
    assert_eq!(
        cache
            .resident_bytes(
                "/lib/libc.so".as_ref(),
                &[(4096, 8192), (8192, 8192), (12288, 4096), (0, 20480)]
            )
            .unwrap(),
        vec![8192, 4096, 0, 16384],
        "a range should count the bytes of it the plan covered: overlapping maps \
         once, and the gap between maps not at all"
    );
    let base = 1 << 20;
    assert_eq!(
        cache
            .resident_bytes(
                "/opt/chrome".as_ref(),
                &[
                    (base, 4 * TOUCH_BLOCK),
                    (base + TOUCH_BLOCK, 2 * TOUCH_BLOCK)
                ]
            )
            .unwrap(),
        vec![2 * TOUCH_BLOCK, 2 * TOUCH_BLOCK],
        "only the touched blocks of a map should be resident"
    );

    cache
        .execute(
            &PrefetchPlan {
                maps: vec![vim],
                total_bytes: 4096,
                budget_bytes: 1 << 20,
            },
            &stores,
        )
        .await;
    assert_eq!(
        cache
            .resident_bytes("/lib/libc.so".as_ref(), &[(4096, 8192)])
            .unwrap(),
        vec![0],
        "a map left out of the last plan should not be resident"
    );
    assert_eq!(
        cache
            .resident_bytes("/usr/bin/vim".as_ref(), &[(0, 4096)])
            .unwrap(),
        vec![4096]
    );
}

/// A trace of scans 20 s apart in which each named exe runs in the scans
/// marked `x` in its pattern, which repeats. Each exe maps 1 MiB of itself.
fn usage_trace(scans: u64, apps: &[(&str, &str)]) -> Vec<u8> {
    let mut trace = Vec::new();
    let mut writer = TraceWriter::new(&mut trace).unwrap();
    for scan_id in 1..=scans {
        let mut procs: Vec<(&str, u32, Vec<Map>)> = Vec::new();
        for (pid, (exe, pattern)) in apps.iter().enumerate() {
            let slot = (scan_id - 1) as usize % pattern.len();
            if pattern.as_bytes()[slot] == b'x' {
                procs.push((exe, pid as u32 + 1, vec![(exe, 0, 1 << 20)]));
            }
        }
        let procs: Vec<(&str, u32, &[Map])> = procs
            .iter()
            .map(|(exe, pid, maps)| (*exe, *pid, maps.as_slice()))
            .collect();
        writer.write(&scan(scan_id * 20, scan_id, &procs)).unwrap();
    }
    trace
}

fn replay_config() -> Config {
    let mut config = Config::default();
    config.model.minsize = 1;
    // The replay must turn these back on: without them it measures nothing.
    config.system.doscan = false;
    config.system.dopredict = false;
    config.system.measure_hit_rate = false;
    config
}

// Replays compare predictors and settings on real usage, so the score must
// come from what the model predicted: an editor that the user opens right
// after a shell is learned and preloaded, one opened on its own is not.
#[tokio::test]
async fn a_replay_scores_each_launch_by_what_the_model_predicted() {
    // Over 10 rounds: the shell starts, the editor joins it, both quit.
    let after_shell = usage_trace(
        40,
        &[("/usr/bin/shell", "xx--"), ("/usr/bin/editor", "-x--")],
    );
    let report = replay(replay_config(), Cursor::new(after_shell))
        .await
        .unwrap();
    assert_eq!(
        report,
        ReplayReport {
            scans: 40,
            hit_rate: HitRateTotals {
                // The first start of each app is not scored: the model had
                // not seen it yet.
                launches: 18,
                mapped_bytes: 18 << 20,
                // All but the first relaunch of each, before the pattern had
                // repeated.
                resident_bytes: 16 << 20,
            },
        },
    );

    let alone = usage_trace(40, &[("/usr/bin/editor", "-x--")]);
    let report = replay(replay_config(), Cursor::new(alone)).await.unwrap();
    assert_eq!(
        report.hit_rate,
        HitRateTotals {
            launches: 9,
            mapped_bytes: 9 << 20,
            resident_bytes: 0,
        },
        "with nothing to correlate it with, the editor should never be predicted"
    );
}
