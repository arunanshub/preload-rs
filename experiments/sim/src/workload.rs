//! Synthetic desktop workload: scenario description (apps, shared library
//! tiers, usage patterns) and a deterministic trace generator.
//!
//! A scenario is a list of shared-file "tiers" and apps. Each app maps the
//! files of the tiers it uses plus its own private files, and is launched by
//! one or more usage `Pattern`s. The generator turns that into per-app running
//! intervals on the 20 s tick grid.

use crate::rng::Rng;
use std::collections::HashMap;
use std::path::PathBuf;

pub const MIN: f64 = 60.0;
pub const HOUR: f64 = 3600.0;
pub const DAY_SECS: u64 = 86_400;
pub const MB: f64 = 1_048_576.0;

/// Why an app was launched; used for the per-pattern breakdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Tag {
    AlwaysOn,
    Daily,
    Weekly,
    /// Launched as a follower in a correlated sequence (B after A).
    Correlated,
    /// Launched at random, but is the head of a correlated sequence.
    Leader,
    Noise,
}

impl Tag {
    pub const ALL: [Tag; 6] = [
        Tag::AlwaysOn,
        Tag::Daily,
        Tag::Weekly,
        Tag::Correlated,
        Tag::Leader,
        Tag::Noise,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Tag::AlwaysOn => "always-on",
            Tag::Daily => "daily",
            Tag::Weekly => "weekly",
            Tag::Correlated => "correlated",
            Tag::Leader => "seq-leader",
            Tag::Noise => "noise",
        }
    }
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub enum Days {
    All,
    Weekdays,
    Weekends,
}

impl Days {
    fn contains(self, day: u32) -> bool {
        let wd = day % 7; // day 0 is a Monday
        match self {
            Days::All => true,
            Days::Weekdays => wd < 5,
            Days::Weekends => wd >= 5,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Pattern {
    /// Started at t=0 and never stops.
    AlwaysOn,
    /// Launched once a day around `at` (seconds after midnight).
    Daily {
        at: f64,
        jitter: f64,
        prob: f64,
        days: Days,
        dur: f64,
        spread: f64,
    },
    /// Launched once a week on `weekday` (0 = Monday) around `at`.
    Weekly {
        weekday: u32,
        at: f64,
        jitter: f64,
        prob: f64,
        dur: f64,
        spread: f64,
    },
    /// Launched with probability `prob`, `delay` (exp-distributed mean, plus
    /// `min_delay`) after each launch of `leader`.
    Follows {
        leader: String,
        prob: f64,
        delay: f64,
        min_delay: f64,
        dur: f64,
        spread: f64,
    },
    /// Poisson launches at `per_day` rate inside [from_h, to_h) hours.
    Random {
        per_day: f64,
        from_h: f64,
        to_h: f64,
        days: Days,
        dur: f64,
        spread: f64,
        tag: Tag,
    },
}

#[derive(Debug, Clone)]
pub struct TierSpec {
    pub name: String,
    /// (path, size in MB)
    pub files: Vec<(String, f64)>,
}

#[derive(Debug, Clone)]
pub struct AppSpec {
    pub name: String,
    pub exe: String,
    pub tiers: Vec<String>,
    pub private_mb: f64,
    /// Directory for private files (defaults to /usr/lib/<name>).
    pub private_dir: Option<String>,
    pub patterns: Vec<Pattern>,
    /// Only active (launchable) on days in [first_day, last_day).
    pub first_day: u32,
    pub last_day: u32,
}

#[derive(Debug, Clone)]
pub struct Scenario {
    pub name: String,
    pub days: u32,
    pub cycle: u64,
    pub tiers: Vec<TierSpec>,
    pub apps: Vec<AppSpec>,
}

// ---------------------------------------------------------------------------
// Builder helpers (to make adding a scenario short)
// ---------------------------------------------------------------------------

pub fn tier(name: &str, files: &[(&str, f64)]) -> TierSpec {
    TierSpec {
        name: name.into(),
        files: files.iter().map(|(p, s)| (p.to_string(), *s)).collect(),
    }
}

pub fn app(name: &str, private_mb: f64, tiers: &[&str]) -> AppSpec {
    AppSpec {
        name: name.into(),
        exe: format!("/usr/bin/{name}"),
        tiers: tiers.iter().map(|t| t.to_string()).collect(),
        private_mb,
        private_dir: None,
        patterns: Vec::new(),
        first_day: 0,
        last_day: u32::MAX,
    }
}

impl AppSpec {
    pub fn exe(mut self, exe: &str, private_dir: &str) -> Self {
        self.exe = exe.into();
        self.private_dir = Some(private_dir.into());
        self
    }
    pub fn always_on(mut self) -> Self {
        self.patterns.push(Pattern::AlwaysOn);
        self
    }
    /// Daily at hh:mm, jitter (sd, minutes), probability, days, duration (minutes).
    pub fn daily(mut self, hh: u32, mm: u32, jitter_min: f64, prob: f64, days: Days, dur_min: f64) -> Self {
        self.patterns.push(Pattern::Daily {
            at: hh as f64 * HOUR + mm as f64 * MIN,
            jitter: jitter_min * MIN,
            prob,
            days,
            dur: dur_min * MIN,
            spread: 1.3,
        });
        self
    }
    pub fn weekly(mut self, weekday: u32, hh: u32, mm: u32, jitter_min: f64, prob: f64, dur_min: f64) -> Self {
        self.patterns.push(Pattern::Weekly {
            weekday,
            at: hh as f64 * HOUR + mm as f64 * MIN,
            jitter: jitter_min * MIN,
            prob,
            dur: dur_min * MIN,
            spread: 1.3,
        });
        self
    }
    pub fn follows(mut self, leader: &str, prob: f64, delay_min: f64, dur_min: f64) -> Self {
        self.patterns.push(Pattern::Follows {
            leader: leader.into(),
            prob,
            delay: delay_min * MIN,
            min_delay: 20.0,
            dur: dur_min * MIN,
            spread: 1.5,
        });
        self
    }
    pub fn random(mut self, per_day: f64, from_h: f64, to_h: f64, days: Days, dur_min: f64, tag: Tag) -> Self {
        self.patterns.push(Pattern::Random {
            per_day,
            from_h,
            to_h,
            days,
            dur: dur_min * MIN,
            spread: 2.0,
            tag,
        });
        self
    }
    pub fn noise(self, per_day: f64, dur_min: f64) -> Self {
        self.random(per_day, 8.0, 24.0, Days::All, dur_min, Tag::Noise)
    }
    pub fn days(mut self, first: u32, last: u32) -> Self {
        self.first_day = first;
        self.last_day = last;
        self
    }
}

// ---------------------------------------------------------------------------
// Generated trace
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MapDef {
    pub path: PathBuf,
    pub offset: u64,
    pub len: u64,
}

#[derive(Debug, Clone)]
pub struct AppDef {
    pub name: String,
    pub exe: PathBuf,
    pub maps: Vec<usize>,
    pub bytes: u64,
    /// Primary pattern kind (for reporting the app list).
    pub kind: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct Interval {
    pub start: u64,
    pub end: u64, // exclusive, in ticks
    pub tag: Tag,
}

#[derive(Debug)]
pub struct Trace {
    pub cycle: u64,
    pub ticks: u64,
    pub maps: Vec<MapDef>,
    pub apps: Vec<AppDef>,
    pub intervals: Vec<Vec<Interval>>,
    /// Per tick: apps that start running at this tick (with tag).
    pub starts: Vec<Vec<(usize, Tag)>>,
    /// Per tick: apps that are no longer running at this tick.
    pub stops: Vec<Vec<usize>>,
}

impl Trace {
    pub fn total_map_bytes(&self) -> u64 {
        self.maps.iter().map(|m| m.len).sum()
    }
}

fn add_file(maps: &mut Vec<MapDef>, path: &str, mb: f64, rng: &mut Rng) -> Vec<usize> {
    // A file is mapped as 1 (small) or 2 segments (text + rodata/data).
    let bytes = ((mb * MB) as u64).max(4096) / 4096 * 4096;
    let mut out = Vec::new();
    if bytes >= 1 << 20 {
        let text = (bytes as f64 * rng.range(0.55, 0.8)) as u64 / 4096 * 4096;
        out.push(maps.len());
        maps.push(MapDef { path: path.into(), offset: 0, len: text });
        out.push(maps.len());
        maps.push(MapDef { path: path.into(), offset: text + 4096, len: bytes - text });
    } else {
        out.push(maps.len());
        maps.push(MapDef { path: path.into(), offset: 0, len: bytes });
    }
    out
}

pub fn generate(sc: &Scenario, seed: u64) -> Trace {
    let root = Rng::new(seed);
    let mut file_rng = root.fork(1);
    let mut maps: Vec<MapDef> = Vec::new();

    // Shared tiers.
    let mut tier_maps: HashMap<String, Vec<usize>> = HashMap::new();
    for t in &sc.tiers {
        let mut ids = Vec::new();
        for (path, mb) in &t.files {
            ids.extend(add_file(&mut maps, path, *mb, &mut file_rng));
        }
        tier_maps.insert(t.name.clone(), ids);
    }

    // Apps: tiers + private files (binary + private libs + data).
    let mut apps = Vec::new();
    for a in &sc.apps {
        let mut ids: Vec<usize> = Vec::new();
        for t in &a.tiers {
            ids.extend(
                tier_maps
                    .get(t)
                    .unwrap_or_else(|| panic!("unknown tier {t} for {}", a.name)),
            );
        }
        let dir = a
            .private_dir
            .clone()
            .unwrap_or_else(|| format!("/usr/lib/{}", a.name));
        let total = a.private_mb;
        let bin = total * file_rng.range(0.1, 0.3);
        ids.extend(add_file(&mut maps, &a.exe, bin, &mut file_rng));
        let mut rest = total - bin;
        let nlibs = 1 + file_rng.below(4);
        for i in 0..nlibs {
            let share = if i + 1 == nlibs { rest } else { rest * file_rng.range(0.2, 0.6) };
            rest -= share;
            let path = if i == 0 && total > 100.0 {
                format!("{dir}/resources/data{i}.pak")
            } else {
                format!("{dir}/lib{}-private{i}.so", a.name)
            };
            ids.extend(add_file(&mut maps, &path, share, &mut file_rng));
        }
        ids.sort_unstable();
        ids.dedup();
        let bytes = ids.iter().map(|&i| maps[i].len).sum();
        let kind = match a.patterns.first() {
            Some(Pattern::AlwaysOn) => "always-on",
            Some(Pattern::Daily { .. }) => "daily",
            Some(Pattern::Weekly { .. }) => "weekly",
            Some(Pattern::Follows { .. }) => "follower",
            Some(Pattern::Random { tag: Tag::Leader, .. }) => "seq-leader",
            Some(Pattern::Random { .. }) => "noise",
            None => "none",
        };
        apps.push(AppDef { name: a.name.clone(), exe: PathBuf::from(&a.exe), maps: ids, bytes, kind });
    }

    // Sessions in seconds: (start, dur, tag) per app.
    let horizon = sc.days as f64 * DAY_SECS as f64;
    let mut sessions: Vec<Vec<(f64, f64, Tag)>> = vec![Vec::new(); sc.apps.len()];
    let index: HashMap<&str, usize> = sc.apps.iter().enumerate().map(|(i, a)| (a.name.as_str(), i)).collect();

    for (ai, a) in sc.apps.iter().enumerate() {
        let mut rng = root.fork(1000 + ai as u64);
        let in_days = |d: u32| d >= a.first_day && d < a.last_day;
        for p in &a.patterns {
            match p {
                Pattern::AlwaysOn => sessions[ai].push((0.0, horizon + 1.0, Tag::AlwaysOn)),
                Pattern::Daily { at, jitter, prob, days, dur, spread } => {
                    for d in 0..sc.days {
                        if in_days(d) && days.contains(d) && rng.chance(*prob) {
                            let s = d as f64 * DAY_SECS as f64 + rng.normal(*at, *jitter).max(0.0);
                            sessions[ai].push((s, rng.duration(*dur, *spread), Tag::Daily));
                        }
                    }
                }
                Pattern::Weekly { weekday, at, jitter, prob, dur, spread } => {
                    for d in 0..sc.days {
                        if in_days(d) && d % 7 == *weekday && rng.chance(*prob) {
                            let s = d as f64 * DAY_SECS as f64 + rng.normal(*at, *jitter).max(0.0);
                            sessions[ai].push((s, rng.duration(*dur, *spread), Tag::Weekly));
                        }
                    }
                }
                Pattern::Random { per_day, from_h, to_h, days, dur, spread, tag } => {
                    for d in 0..sc.days {
                        if !in_days(d) || !days.contains(d) {
                            continue;
                        }
                        // Poisson process within the window.
                        let win = (to_h - from_h) * HOUR;
                        let rate = per_day / win;
                        let mut t = rng.exp(1.0 / rate);
                        while t < win {
                            let s = d as f64 * DAY_SECS as f64 + from_h * HOUR + t;
                            sessions[ai].push((s, rng.duration(*dur, *spread), *tag));
                            t += rng.exp(1.0 / rate);
                        }
                    }
                }
                Pattern::Follows { .. } => {}
            }
        }
    }
    // Followers, in declaration order (leaders must be declared first).
    for (ai, a) in sc.apps.iter().enumerate() {
        let mut rng = root.fork(5000 + ai as u64);
        for p in &a.patterns {
            if let Pattern::Follows { leader, prob, delay, min_delay, dur, spread } = p {
                let li = *index.get(leader.as_str()).unwrap_or_else(|| panic!("unknown leader {leader}"));
                let leader_starts: Vec<f64> = sessions[li].iter().map(|s| s.0).collect();
                for ls in leader_starts {
                    let day = (ls / DAY_SECS as f64) as u32;
                    if day >= a.first_day && day < a.last_day && rng.chance(*prob) {
                        let s = ls + min_delay + rng.exp(*delay);
                        sessions[ai].push((s, rng.duration(*dur, *spread), Tag::Correlated));
                    }
                }
            }
        }
    }

    // Convert to tick intervals and merge overlaps (an app already running
    // cannot be "launched" again; touching intervals are also merged since
    // the scanner would never observe the gap).
    let c = sc.cycle as f64;
    let ticks = (horizon / c) as u64;
    let mut intervals = Vec::new();
    for s in sessions.iter_mut() {
        s.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut out: Vec<Interval> = Vec::new();
        for &(start, dur, tag) in s.iter() {
            let st = (start / c).ceil() as u64;
            let en = (((start + dur) / c).ceil() as u64).max(st + 1).min(ticks);
            if st >= ticks {
                continue;
            }
            if let Some(last) = out.last_mut()
                && st <= last.end
            {
                last.end = last.end.max(en);
                continue;
            }
            out.push(Interval { start: st, end: en, tag });
        }
        intervals.push(out);
    }

    let mut starts = vec![Vec::new(); ticks as usize];
    let mut stops = vec![Vec::new(); ticks as usize + 1];
    for (ai, ivs) in intervals.iter().enumerate() {
        for iv in ivs {
            starts[iv.start as usize].push((ai, iv.tag));
            stops[iv.end as usize].push(ai);
        }
    }

    Trace {
        cycle: sc.cycle,
        ticks,
        maps,
        apps,
        intervals,
        starts,
        stops,
    }
}
