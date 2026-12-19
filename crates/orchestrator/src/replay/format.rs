#![forbid(unsafe_code)]

//! The trace file: JSON lines that record each scan's observation compactly.
//!
//! A scan lists every map of every running process, which is tens of
//! thousands of events, yet a process's maps rarely change between scans. So
//! each distinct set of maps is written once, as a `maps` line with an id,
//! and a `scan` line names the running processes and the id of each one's
//! maps. Every `header` line starts a new segment whose ids are its own, so a
//! daemon that restarts can append to the same file.
//!
//! A process the scanner sampled for touched pages also lists, under
//! `touched`, the blocks of each map it had touched, as runs of
//! `[first block, count]`. Version 1 traces have no `touched` lists.
//!
//! A scan's `hour` is the hour of the local week when it ran, from 0 for
//! Monday 00:00 to 167 for Sunday 23:00. Traces before version 3 have none.
//!
//! ```text
//! {"type":"header","format":"preload-rs trace","version":3}
//! {"type":"maps","id":0,"maps":[{"path":"/usr/bin/vim","offset":0,"length":4096}]}
//! {"type":"scan","time":20,"scan_id":1,"procs":[{"exe":"/usr/bin/vim","pid":7,"maps":0,"touched":[{"path":"/usr/bin/vim","offset":0,"length":4096,"blocks":[[0,1]]}]}],"mem":null,"hour":33,"warnings":[]}
//! ```

use crate::domain::{HourOfWeek, MapKey, MapSegment, MemStat, TouchedBlocks};
use crate::error::Error;
use crate::observation::{Observation, ObservationEvent, ScanWarning};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;

const FORMAT: &str = "preload-rs trace";
/// The version this build writes. Version 1 lacks touched blocks, and
/// version 2 the local hour.
const VERSION: u32 = 3;
/// The versions this build reads.
const READABLE: std::ops::RangeInclusive<u32> = 1..=VERSION;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Line {
    Header {
        format: String,
        version: u32,
    },
    Maps {
        id: u64,
        maps: Vec<MapRange>,
    },
    Scan {
        time: u64,
        scan_id: u64,
        procs: Vec<Proc>,
        mem: Option<MemStat>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hour: Option<u8>,
        warnings: Vec<ScanWarning>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct MapRange {
    path: PathBuf,
    offset: u64,
    length: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct Proc {
    exe: PathBuf,
    pid: u32,
    maps: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    touched: Vec<TouchedMap>,
}

/// The touched blocks of one map, as runs of `(first block, count)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TouchedMap {
    path: PathBuf,
    offset: u64,
    length: u64,
    blocks: Vec<(u64, u64)>,
}

/// Writes observations to a trace.
#[derive(Debug)]
pub struct TraceWriter<W: Write> {
    out: W,
    /// The id of each set of maps written in this segment.
    map_sets: HashMap<Vec<MapRange>, u64>,
}

impl<W: Write> TraceWriter<W> {
    /// Start a new segment of the trace in `out`.
    pub fn new(mut out: W) -> Result<Self, Error> {
        let mut buf = Vec::new();
        write_line(
            &mut buf,
            &Line::Header {
                format: FORMAT.into(),
                version: VERSION,
            },
        )?;
        out.write_all(&buf)?;
        out.flush()?;
        Ok(Self {
            out,
            map_sets: HashMap::new(),
        })
    }

    /// Append one scan's observation and flush it.
    ///
    /// The scan's lines go out in one write, so a write that fails leaves
    /// none of them in the trace unless the file itself took part of it.
    ///
    /// The observation must be shaped as `ProcfsScanner` produces it: one
    /// `ObsBegin`, then each process's `ExeSeen` followed by its `MapSeen`
    /// events stamped with the scan time and then `MapTouched` events for
    /// some of those maps, at most one `MemStat` and one `LocalHour`, and an
    /// `ObsEnd` with the same time and id. Anything else is an error, since
    /// it could not be replayed exactly.
    pub fn write(&mut self, observation: &Observation) -> Result<(), Error> {
        let mut begin = None;
        let mut end = None;
        let mut procs: Vec<(PathBuf, u32, Vec<MapRange>, Vec<TouchedMap>)> = Vec::new();
        let mut mem = None;
        let mut hour = None;

        for event in observation {
            match event {
                ObservationEvent::ObsBegin { time, scan_id } => {
                    if begin.replace((*time, *scan_id)).is_some() {
                        return Err(unreplayable("two ObsBegin events"));
                    }
                }
                ObservationEvent::ExeSeen { path, pid } => {
                    procs.push((path.clone(), *pid, Vec::new(), Vec::new()));
                }
                ObservationEvent::MapSeen { exe_path, map } => {
                    let Some((exe, _, maps, touched)) = procs.last_mut() else {
                        return Err(unreplayable("a map before any exe"));
                    };
                    if exe != exe_path {
                        return Err(unreplayable("a map of an exe other than the last one seen"));
                    }
                    if !touched.is_empty() {
                        return Err(unreplayable("a map after a touched map"));
                    }
                    if Some(map.update_time) != begin.map(|(time, _)| time) {
                        return Err(unreplayable("a map not stamped with the scan time"));
                    }
                    maps.push(MapRange {
                        path: map.path.clone(),
                        offset: map.offset,
                        length: map.length,
                    });
                }
                ObservationEvent::MapTouched { map, blocks } => {
                    let Some((_, _, maps, touched)) = procs.last_mut() else {
                        return Err(unreplayable("a touched map before any exe"));
                    };
                    if !maps.iter().any(|seen| {
                        (&seen.path, seen.offset, seen.length)
                            == (&map.path, map.offset, map.length)
                    }) {
                        return Err(unreplayable("a touched map its process did not map"));
                    }
                    touched.push(TouchedMap {
                        path: map.path.clone(),
                        offset: map.offset,
                        length: map.length,
                        blocks: blocks.runs(),
                    });
                }
                ObservationEvent::MemStat { mem: stat } => {
                    if mem.replace(*stat).is_some() {
                        return Err(unreplayable("two MemStat events"));
                    }
                }
                ObservationEvent::LocalHour { hour: local } => {
                    if hour.replace(local.index() as u8).is_some() {
                        return Err(unreplayable("two LocalHour events"));
                    }
                }
                ObservationEvent::ObsEnd {
                    time,
                    scan_id,
                    warnings,
                } => {
                    if end.replace((*time, *scan_id, warnings.clone())).is_some() {
                        return Err(unreplayable("two ObsEnd events"));
                    }
                }
            }
        }

        let Some((time, scan_id)) = begin else {
            return Err(unreplayable("no ObsBegin event"));
        };
        let Some((end_time, end_scan_id, warnings)) = end else {
            return Err(unreplayable("no ObsEnd event"));
        };
        if (end_time, end_scan_id) != (time, scan_id) {
            return Err(unreplayable("ObsEnd does not match ObsBegin"));
        }

        let mut buf = Vec::new();
        let mut new_sets = HashMap::new();
        let mut scan_procs = Vec::with_capacity(procs.len());
        for (exe, pid, maps, touched) in procs {
            let known = self.map_sets.get(&maps).or_else(|| new_sets.get(&maps));
            let id = match known {
                Some(id) => *id,
                None => {
                    let id = (self.map_sets.len() + new_sets.len()) as u64;
                    write_line(
                        &mut buf,
                        &Line::Maps {
                            id,
                            maps: maps.clone(),
                        },
                    )?;
                    new_sets.insert(maps, id);
                    id
                }
            };
            scan_procs.push(Proc {
                exe,
                pid,
                maps: id,
                touched,
            });
        }

        write_line(
            &mut buf,
            &Line::Scan {
                time,
                scan_id,
                procs: scan_procs,
                mem,
                hour,
                warnings,
            },
        )?;
        self.out.write_all(&buf)?;
        self.out.flush()?;
        // Only now are the new sets in the trace for later scans to name.
        self.map_sets.extend(new_sets);
        Ok(())
    }
}

/// Reads observations back from a trace.
#[derive(Debug)]
pub struct TraceReader<R: BufRead> {
    input: R,
    /// The maps of each id in the current segment.
    map_sets: HashMap<u64, Vec<MapRange>>,
    in_segment: bool,
    line: String,
    /// The number of the last line read, counted from 1, for errors.
    line_number: u64,
}

impl<R: BufRead> TraceReader<R> {
    pub fn new(input: R) -> Self {
        Self {
            input,
            map_sets: HashMap::new(),
            in_segment: false,
            line: String::new(),
            line_number: 0,
        }
    }

    /// The next scan's observation, or `None` at the end of the trace.
    ///
    /// An error names the line it is about, so that a line cut off by a
    /// failed write can be found and deleted.
    pub fn next_observation(&mut self) -> Result<Option<Observation>, Error> {
        self.read_observation().map_err(|err| match err {
            Error::Trace(what) => Error::Trace(format!("line {}: {what}", self.line_number)),
            err => err,
        })
    }

    fn read_observation(&mut self) -> Result<Option<Observation>, Error> {
        loop {
            self.line.clear();
            if self.input.read_line(&mut self.line)? == 0 {
                return Ok(None);
            }
            self.line_number += 1;
            if self.line.trim().is_empty() {
                continue;
            }
            let line: Line = serde_json::from_str(&self.line)
                .map_err(|err| Error::Trace(format!("unreadable line: {err}")))?;
            match line {
                Line::Header { format, version } => {
                    if format != FORMAT || !READABLE.contains(&version) {
                        return Err(Error::Trace(format!(
                            "unsupported trace format {format:?} version {version}"
                        )));
                    }
                    self.map_sets.clear();
                    self.in_segment = true;
                }
                _ if !self.in_segment => {
                    return Err(Error::Trace(
                        "the trace does not start with a header".into(),
                    ));
                }
                Line::Maps { id, maps } => {
                    self.map_sets.insert(id, maps);
                }
                Line::Scan {
                    time,
                    scan_id,
                    procs,
                    mem,
                    hour,
                    warnings,
                } => {
                    return self
                        .observation(time, scan_id, procs, mem, hour, warnings)
                        .map(Some);
                }
            }
        }
    }

    fn observation(
        &self,
        time: u64,
        scan_id: u64,
        procs: Vec<Proc>,
        mem: Option<MemStat>,
        hour: Option<u8>,
        warnings: Vec<ScanWarning>,
    ) -> Result<Observation, Error> {
        let mut events = vec![ObservationEvent::ObsBegin { time, scan_id }];
        for proc in procs {
            let maps = self
                .map_sets
                .get(&proc.maps)
                .ok_or_else(|| Error::Trace(format!("no maps with id {}", proc.maps)))?;
            events.push(ObservationEvent::ExeSeen {
                path: proc.exe.clone(),
                pid: proc.pid,
            });
            for map in maps {
                events.push(ObservationEvent::MapSeen {
                    exe_path: proc.exe.clone(),
                    map: MapSegment::new(map.path.clone(), map.offset, map.length, time),
                });
            }
            for map in proc.touched {
                // The writer records only maps the process maps, so anything
                // else is a trace no scan produced.
                if !maps.iter().any(|seen| {
                    (&seen.path, seen.offset, seen.length) == (&map.path, map.offset, map.length)
                }) {
                    return Err(Error::Trace(format!(
                        "touched blocks of {:?} at offset {}, which {:?} does not map",
                        map.path, map.offset, proc.exe
                    )));
                }
                let blocks =
                    TouchedBlocks::from_runs(&map.blocks, map.length).ok_or_else(|| {
                        Error::Trace(format!(
                            "touched blocks that do not fit {:?} at offset {}",
                            map.path, map.offset
                        ))
                    })?;
                events.push(ObservationEvent::MapTouched {
                    map: MapKey::new(map.path, map.offset, map.length),
                    blocks,
                });
            }
        }
        if let Some(mem) = mem {
            events.push(ObservationEvent::MemStat { mem });
        }
        if let Some(hour) = hour {
            let hour = HourOfWeek::new(hour.into())
                .ok_or_else(|| Error::Trace(format!("no hour {hour} in a week")))?;
            events.push(ObservationEvent::LocalHour { hour });
        }
        events.push(ObservationEvent::ObsEnd {
            time,
            scan_id,
            warnings,
        });
        Ok(events)
    }
}

fn write_line(buf: &mut Vec<u8>, line: &Line) -> Result<(), Error> {
    serde_json::to_writer(&mut *buf, line).map_err(|err| Error::Trace(err.to_string()))?;
    buf.push(b'\n');
    Ok(())
}

fn unreplayable(what: &str) -> Error {
    Error::Trace(format!("cannot record an observation with {what}"))
}
