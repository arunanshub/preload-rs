//! preload-rs offline replay simulator.
//!
//! Usage (from experiments/sim):
//!   nice -n 19 cargo run --release -j 2 -- all          # everything below
//!   nice -n 19 cargo run --release -j 2 -- matrix [--scenario desktop] [--seeds 1,2,3] [--days 28] [--warmup 3]
//!   nice -n 19 cargo run --release -j 2 -- bench        # predictor/updater CPU scaling
//!   nice -n 19 cargo run --release -j 2 -- apps         # print the scenario's app table
//!
//! Output: markdown tables on stdout and in results/.

mod baselines;
mod fixed;
mod replay;
mod rng;
mod scenarios;
mod workload;

use baselines::*;
use config::{Config, MemoryPolicy};
use fixed::{FixedUpdater, Rule};
use orchestrator::domain::{ExeKey, MarkovEdge, MarkovState, MemStat};
use orchestrator::observation::{DefaultModelUpdater, ModelUpdater};
use orchestrator::prediction::MarkovPredictor;
use orchestrator::stores::EdgeKey;
use replay::*;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use workload::{DAY_SECS, MB, Tag, Trace};

const HOUR: u64 = 3600;
const FOREVER: u64 = 100 * 365 * DAY_SECS;
const BUDGETS: [u64; 3] = [256 << 20, 1 << 30, UNLIMITED];

#[derive(Clone)]
struct UpdaterVariant {
    label: &'static str,
    window: u64,
    decay: Option<f32>,
    half_life: Option<u64>,
    /// None = real DefaultModelUpdater; Some = what-if training rule.
    rule: Option<Rule>,
    with_baselines: bool,
    key: bool,
}

fn hl(secs: u64) -> f32 {
    2f32.ln() / secs as f32
}

fn variants() -> Vec<UpdaterVariant> {
    let v = |label, window, decay, half_life, rule, with_baselines, key| UpdaterVariant {
        label,
        window,
        decay,
        half_life,
        rule,
        with_baselines,
        key,
    };
    let wk = 168 * HOUR;
    vec![
        v("w=6h decay=0.01/s (DEFAULT)", 6 * HOUR, Some(0.01), None, None, true, true),
        v("w=24h decay=0.01/s", 24 * HOUR, Some(0.01), None, None, false, false),
        v("w=7d decay=0.01/s", 7 * DAY_SECS, Some(0.01), None, None, false, false),
        v("w=inf decay=0.01/s", FOREVER, Some(0.01), None, None, false, true),
        v("w=6h hl=168h", 6 * HOUR, None, Some(wk), None, false, false),
        v("w=7d hl=168h", 7 * DAY_SECS, None, Some(wk), None, false, false),
        v("w=inf hl=1h", FOREVER, None, Some(HOUR), None, false, false),
        v("w=inf hl=24h", FOREVER, None, Some(24 * HOUR), None, false, false),
        v("w=inf hl=168h (thesis)", FOREVER, None, Some(wk), None, false, true),
        v("WHATIF row-local w=inf decay=0.01/s", FOREVER, Some(0.01), None, Some(Rule::RowLocalFading { decay: 0.01 }), false, false),
        v("WHATIF row-local w=inf hl=168h", FOREVER, None, Some(wk), Some(Rule::RowLocalFading { decay: hl(wk) }), false, true),
        v("WHATIF counting w=6h", 6 * HOUR, None, None, Some(Rule::Counting), false, true),
        v("WHATIF counting w=inf", FOREVER, None, None, Some(Rule::Counting), false, true),
    ]
}

fn make_updater(v: &UpdaterVariant) -> Box<dyn ModelUpdater> {
    let cfg = model_config(v, true);
    match v.rule {
        None => Box::new(DefaultModelUpdater::new(&cfg)),
        Some(rule) => Box::new(FixedUpdater::new(&cfg, rule)),
    }
}

fn model_config(v: &UpdaterVariant, use_corr: bool) -> Config {
    let mut c = Config::default();
    c.model.active_window = Duration::from_secs(v.window);
    c.model.use_correlation = use_corr;
    match (v.decay, v.half_life) {
        (_, Some(h)) => c.model.half_life = Some(Duration::from_secs(h)),
        (Some(d), None) => c.model.decay = d,
        _ => {}
    }
    c
}

fn plan_cfgs() -> Vec<PlanCfg> {
    let mut v = Vec::new();
    for mode in Mode::ALL {
        for b in BUDGETS {
            v.push(PlanCfg { budget_bytes: b, mode });
        }
    }
    v
}

fn oracle_launches(trace: &Trace) -> Arc<Vec<Vec<ExeKey>>> {
    Arc::new(
        trace
            .starts
            .iter()
            .map(|s| s.iter().map(|(ai, _)| ExeKey::new(trace.apps[*ai].exe.clone())).collect())
            .collect(),
    )
}

fn entries_for(v: &UpdaterVariant, trace: &Trace) -> Vec<Entry> {
    let mk = |corr| MarkovPredictor::new(&model_config(v, corr));
    let mut e = vec![
        Entry { label: format!("markov corr=on  [{}]", v.label), predictor: Box::new(mk(true)) },
        Entry { label: format!("markov corr=off [{}]", v.label), predictor: Box::new(mk(false)) },
        Entry {
            label: format!("blend markov+tod [{}]", v.label),
            predictor: Box::new(Blend { markov: mk(true), priors: vec![TimeOfDay::new(trace.cycle, false)] }),
        },
        Entry {
            label: format!("blend markov+tod+how [{}]", v.label),
            predictor: Box::new(Blend {
                markov: mk(true),
                priors: vec![TimeOfDay::new(trace.cycle, false), TimeOfDay::new(trace.cycle, true)],
            }),
        },
    ];
    if v.with_baselines {
        let c = trace.cycle;
        e.push(Entry { label: "baseline naive (all maps)".into(), predictor: Box::new(Naive) });
        e.push(Entry {
            label: "baseline frequency (hl=7d)".into(),
            predictor: Box::new(Frequency::new(7.0 * DAY_SECS as f64, c)),
        });
        e.push(Entry { label: "baseline recency (MRU)".into(), predictor: Box::new(Recency) });
        e.push(Entry { label: "baseline time-of-day (24 buckets)".into(), predictor: Box::new(TimeOfDay::new(c, false)) });
        e.push(Entry { label: "baseline hour-of-week (168 buckets)".into(), predictor: Box::new(TimeOfDay::new(c, true)) });
        e.push(Entry {
            label: "oracle (next-cycle launches)".into(),
            predictor: Box::new(Oracle { cycle: c, launches: oracle_launches(trace) }),
        });
    }
    e
}

#[derive(Clone)]
struct Args {
    cmd: String,
    scenario: String,
    seeds: Vec<u64>,
    days: u32,
    warmup: u32,
    threads: usize,
    all_variants: bool,
}

fn parse_args() -> Args {
    let mut a = Args { cmd: "all".into(), scenario: "desktop".into(), seeds: vec![1, 2, 3], days: 28, warmup: 3, threads: 2, all_variants: true };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        match x.as_str() {
            "--scenario" => a.scenario = it.next().unwrap(),
            "--seeds" => a.seeds = it.next().unwrap().split(',').map(|s| s.parse().unwrap()).collect(),
            "--days" => a.days = it.next().unwrap().parse().unwrap(),
            "--warmup" => a.warmup = it.next().unwrap().parse().unwrap(),
            "--threads" => a.threads = it.next().unwrap().parse().unwrap(),
            "--key-variants" => a.all_variants = false,
            c if !c.starts_with("--") => a.cmd = c.into(),
            o => panic!("unknown arg {o}"),
        }
    }
    a
}

fn main() {
    let args = parse_args();
    std::fs::create_dir_all("results").unwrap();
    match args.cmd.as_str() {
        "apps" => print!("{}", apps_table(&args)),
        "matrix" => {
            let md = matrix(&args, &args.scenario);
            write_out(&format!("results/{}.md", args.scenario), &md);
        }
        "bench" => write_out("results/bench.md", &bench()),
        "budget" => write_out("results/budget.md", &budget_table()),
        "probe" => write_out("results/probe.md", &probe()),
        "all" => {
            write_out("results/budget.md", &budget_table());
            write_out("results/apps.md", &apps_table(&args));
            write_out("results/probe.md", &probe());
            for sc in scenarios::NAMES {
                let mut a = Args { all_variants: *sc == "desktop", ..args.clone() };
                if *sc != "desktop" {
                    a.seeds.truncate(2);
                }
                let md = matrix(&a, sc);
                write_out(&format!("results/{sc}.md"), &md);
            }
            write_out("results/bench.md", &bench());
        }
        c => panic!("unknown command {c}"),
    }
}

fn write_out(path: &str, s: &str) {
    println!("{s}");
    std::fs::write(path, s).unwrap();
    eprintln!("wrote {path}");
}

fn apps_table(args: &Args) -> String {
    let sc = scenarios::by_name(&args.scenario, args.days).unwrap();
    let tr = workload::generate(&sc, args.seeds[0]);
    let mut s = String::new();
    let _ = writeln!(s, "### Apps in scenario `{}` (seed {}, {} days)\n", sc.name, args.seeds[0], sc.days);
    let _ = writeln!(s, "| app | kind | exe | maps | MiB mapped | launches |");
    let _ = writeln!(s, "|---|---|---|---:|---:|---:|");
    for (i, a) in tr.apps.iter().enumerate() {
        let _ = writeln!(
            s,
            "| {} | {} | `{}` | {} | {:.0} | {} |",
            a.name,
            a.kind,
            a.exe.display(),
            a.maps.len(),
            a.bytes as f64 / MB,
            tr.intervals[i].len()
        );
    }
    let _ = writeln!(
        s,
        "\nTotal distinct map segments: {}, total distinct mapped bytes: {:.0} MiB. Ticks: {} ({}s cycle).",
        tr.maps.len(),
        tr.total_map_bytes() as f64 / MB,
        tr.ticks,
        tr.cycle
    );
    s
}

// ---------------------------------------------------------------------------
// Experiment matrix
// ---------------------------------------------------------------------------

type RunKey = (u64, usize); // (seed, variant index)

fn matrix(args: &Args, scenario: &str) -> String {
    let vars: Vec<UpdaterVariant> = variants().into_iter().filter(|v| args.all_variants || v.key).collect();
    let pcs = plan_cfgs();
    let traces: BTreeMap<u64, Arc<Trace>> = args
        .seeds
        .iter()
        .map(|&seed| (seed, Arc::new(workload::generate(&scenarios::by_name(scenario, args.days).unwrap(), seed))))
        .collect();

    let jobs: Mutex<Vec<RunKey>> =
        Mutex::new(args.seeds.iter().flat_map(|&s| (0..vars.len()).map(move |v| (s, v))).rev().collect());
    let results: Mutex<BTreeMap<RunKey, replay::Result>> = Mutex::new(BTreeMap::new());
    let t0 = std::time::Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..args.threads {
            scope.spawn(|| {
                loop {
                    let Some((seed, vi)) = jobs.lock().unwrap().pop() else { break };
                    let tr = &traces[&seed];
                    let v = &vars[vi];
                    let entries = entries_for(v, tr);
                    let opts = ReplayOpts {
                        warmup_ticks: args.warmup as u64 * DAY_SECS / tr.cycle,
                        max_ticks: None,
                        plan_sample_every: 15,
                        plan_cfgs: pcs.clone(),
                    };
                    let r = replay::run(tr, &model_config(v, true), Some(make_updater(v)), &entries, &opts);
                    eprintln!("[{scenario}] seed {seed} {:<40} done at {:.0?}", v.label, t0.elapsed());
                    results.lock().unwrap().insert((seed, vi), r);
                }
            });
        }
    });
    let results = results.into_inner().unwrap();
    report(args, scenario, &vars, &pcs, &traces, &results)
}

/// Collect a metric across seeds for (variant, entry label).
fn across<F: Fn(&replay::Result) -> f64>(
    results: &BTreeMap<RunKey, replay::Result>,
    vi: usize,
    f: F,
) -> Vec<f64> {
    results.iter().filter(|((_, v), _)| *v == vi).map(|(_, r)| f(r)).collect()
}

fn fmt_pct(xs: &[f64]) -> String {
    fmt_stat(xs, 100.0, 1, "")
}

fn fmt_stat(xs: &[f64], scale: f64, prec: usize, unit: &str) -> String {
    let xs: Vec<f64> = xs.iter().copied().filter(|x| x.is_finite()).map(|x| x * scale).collect();
    if xs.is_empty() {
        return "n/a".into();
    }
    let mean = xs.iter().sum::<f64>() / xs.len() as f64;
    let lo = xs.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if xs.len() > 1 && hi - lo >= 0.05 * scale.max(1.0) / 100.0 {
        format!("{mean:.prec$}{unit} ({lo:.prec$}–{hi:.prec$})")
    } else {
        format!("{mean:.prec$}{unit}")
    }
}

fn row_labels(vars: &[UpdaterVariant], results: &BTreeMap<RunKey, replay::Result>) -> Vec<(usize, String)> {
    let mut rows = Vec::new();
    for (vi, _) in vars.iter().enumerate() {
        if let Some((_, r)) = results.iter().find(|((_, v), _)| *v == vi) {
            // keep insertion order of entries: baselines last
            let mut labels: Vec<String> = r.by_tag.keys().map(|(l, _)| l.clone()).collect();
            labels.dedup();
            let mut seen = Vec::new();
            for l in labels {
                if !seen.contains(&l) {
                    seen.push(l);
                }
            }
            for l in seen {
                rows.push((vi, l));
            }
        }
    }
    // Order: markov corr=on, corr=off, blend per variant; baselines at end.
    rows.sort_by_key(|(vi, l)| {
        let base = l.starts_with("baseline") || l.starts_with("oracle");
        let k = if l.starts_with("markov corr=on") {
            0
        } else if l.starts_with("markov corr=off") {
            1
        } else if l.starts_with("blend markov+tod [") {
            2
        } else if l.starts_with("blend") {
            3
        } else {
            4
        };
        (base, k, *vi, l.clone())
    });
    rows
}

fn report(
    args: &Args,
    scenario: &str,
    vars: &[UpdaterVariant],
    pcs: &[PlanCfg],
    traces: &BTreeMap<u64, Arc<Trace>>,
    results: &BTreeMap<RunKey, replay::Result>,
) -> String {
    let mut s = String::new();
    let tr0 = traces.values().next().unwrap();
    let _ = writeln!(s, "## Scenario `{scenario}`\n");
    let _ = writeln!(
        s,
        "{} days, cycle {}s, warmup {} days (not scored), seeds {:?}. {} apps, {} map segments, {:.0} MiB total mapped. \
         Cells are mean over seeds, (min–max) when they differ.\n",
        args.days,
        tr0.cycle,
        args.warmup,
        args.seeds,
        tr0.apps.len(),
        tr0.maps.len(),
        tr0.total_map_bytes() as f64 / MB
    );
    let scored: Vec<f64> = results.iter().filter(|((_, v), _)| *v == 0).map(|(_, r)| r.scored_launches as f64).collect();
    let unknown: Vec<f64> = results.iter().filter(|((_, v), _)| *v == 0).map(|(_, r)| r.unknown_launches as f64).collect();
    let inadm: Vec<f64> = results.iter().filter(|((_, v), _)| *v == 0).map(|(_, r)| r.inadmissible_launches as f64).collect();
    let _ = writeln!(
        s,
        "Scored launches per seed: {} (plus {} first-ever launches of an app, unscored, and {} launches of apps the default \
         admission policy rejects — flatpak/AppImage/too small — unscored).\n",
        fmt_stat(&scored, 1.0, 0, ""),
        fmt_stat(&unknown, 1.0, 0, ""),
        fmt_stat(&inadm, 1.0, 0, "")
    );

    let rows = row_labels(vars, results);
    let mut tag_counts: BTreeMap<Tag, Vec<f64>> = BTreeMap::new();
    for ((_, v), r) in results {
        if *v == 0 {
            for t in Tag::ALL {
                let n = r.tag(&rows[0].1, pcs[0], t).launches as f64;
                tag_counts.entry(t).or_default().push(n);
            }
        }
    }
    let _ = write!(s, "Scored launches by pattern:");
    for (t, v) in &tag_counts {
        let _ = write!(s, " {}={}", t.name(), fmt_stat(v, 1.0, 0, ""));
    }
    let _ = writeln!(s, "\n");

    for budget in BUDGETS {
        for mode in Mode::ALL {
            if budget == UNLIMITED && mode == Mode::Shipped {
                let _ = writeln!(
                    s,
                    "### Budget unlimited, {}\n\nEvery predictor: 100% hit / coverage, plan = every known map ({} MiB avg). Not shown.\n",
                    mode.name(),
                    fmt_stat(&across(results, 0, |r| r.avg_plan_bytes(&rows[0].1, PlanCfg { budget_bytes: budget, mode }) / MB), 1.0, 0, "")
                );
                continue;
            }
            let pc = PlanCfg { budget_bytes: budget, mode };
            let _ = writeln!(s, "### Budget {}, {}\n", budget_label(budget), mode.name());
            let _ = writeln!(s, "| predictor [updater variant] | launch hit % | cold hit % | byte cov % | cold-byte cov % | avg plan MiB |");
            let _ = writeln!(s, "|---|---:|---:|---:|---:|---:|");
            for (vi, label) in &rows {
                let hit = across(results, *vi, |r| r.total(label, pc).hit_rate());
                let chit = across(results, *vi, |r| r.total(label, pc).cold_hit_rate());
                let cov = across(results, *vi, |r| r.total(label, pc).byte_cov());
                let cold = across(results, *vi, |r| r.total(label, pc).cold_cov());
                let pb = across(results, *vi, |r| r.avg_plan_bytes(label, pc) / MB);
                // In the cold-only mode resident maps are never planned, so
                // all-maps hit/coverage are not meaningful.
                let na = mode == Mode::NonZeroCold;
                let _ = writeln!(
                    s,
                    "| {label} | {} | {} | {} | {} | {} |",
                    if na { "—".into() } else { fmt_pct(&hit) },
                    fmt_pct(&chit),
                    if na { "—".into() } else { fmt_pct(&cov) },
                    fmt_pct(&cold),
                    fmt_stat(&pb, 1.0, 0, "")
                );
            }
            let _ = writeln!(s);
        }
    }

    // Per-pattern breakdown.
    for budget in [256u64 << 20, 1 << 30] {
        for mode in [Mode::Shipped, Mode::NonZeroCold] {
            let pc = PlanCfg { budget_bytes: budget, mode };
            let cold_only = mode == Mode::NonZeroCold;
            let _ = writeln!(
                s,
                "### Per-pattern @ {}, {} — {}\n",
                budget_label(budget),
                mode.name(),
                if cold_only { "cold hit % / cold-byte cov %" } else { "launch hit % / cold-byte cov %" }
            );
            let _ = write!(s, "| predictor [variant] |");
            for t in Tag::ALL.iter().filter(|t| **t != Tag::AlwaysOn) {
                let _ = write!(s, " {} |", t.name());
            }
            let _ = writeln!(s);
            let _ = writeln!(s, "|---|---:|---:|---:|---:|---:|");
            for (vi, label) in &rows {
                if label.starts_with("markov corr=off") || label.starts_with("baseline naive") {
                    continue;
                }
                let _ = write!(s, "| {label} |");
                for t in Tag::ALL.iter().filter(|t| **t != Tag::AlwaysOn) {
                    let cold = across(results, *vi, |r| r.tag(label, pc, *t).cold_cov());
                    let hit = if cold_only {
                        across(results, *vi, |r| r.tag(label, pc, *t).cold_hit_rate())
                    } else {
                        across(results, *vi, |r| r.tag(label, pc, *t).hit_rate())
                    };
                    let _ = write!(s, " {} / {} |", fmt_stat(&hit, 100.0, 0, ""), fmt_stat(&cold, 100.0, 0, ""));
                }
                let _ = writeln!(s);
            }
            let _ = writeln!(s);
        }
    }

    // Per-app table for a few focus apps.
    let focus: &[&str] = match scenario {
        "habit-shift" => &["steam", "game-cyberpunk", "game-baldursgate3", "thunderbird", "gnome-terminal"],
        _ => &["thunderbird", "keepassxc", "deja-dup", "spotify", "gnome-terminal", "chromium", "zoom", "nautilus"],
    };
    let pc = PlanCfg { budget_bytes: 1 << 30, mode: Mode::NonZeroCold };
    let _ = writeln!(s, "### Per-app cold-byte coverage % @ 1 GiB, {} — (n) = launches after warmup in the first seed\n", pc.mode.name());
    let _ = write!(s, "| predictor [variant] |");
    let app_ix: Vec<usize> = focus.iter().filter_map(|n| tr0.apps.iter().position(|a| a.name == *n)).collect();
    for &ai in &app_ix {
        let n = tr0.intervals[ai].iter().filter(|iv| iv.start >= args.warmup as u64 * DAY_SECS / tr0.cycle).count();
        let _ = write!(s, " {} ({}) |", tr0.apps[ai].name, n);
    }
    let _ = writeln!(s);
    let _ = writeln!(s, "|---|{}", "---:|".repeat(app_ix.len()));
    for (vi, label) in &rows {
        if label.starts_with("markov corr=off") || label.starts_with("baseline naive") {
            continue;
        }
        let _ = write!(s, "| {label} |");
        for &ai in &app_ix {
            let c = across(results, *vi, |r| r.app(label, pc, ai).cold_cov());
            let _ = write!(s, " {} |", fmt_stat(&c, 100.0, 0, ""));
        }
        let _ = writeln!(s);
    }
    let _ = writeln!(s);

    // CPU per tick & model size.
    let _ = writeln!(s, "### Model size and CPU per tick (thread CPU time, release build, nice 19)\n");
    let _ = writeln!(s, "| updater variant | edges at end | updater µs/tick | markov predict µs/call (corr on) |");
    let _ = writeln!(s, "|---|---:|---:|---:|");
    for (vi, v) in vars.iter().enumerate() {
        let edges = across(results, vi, |r| r.edges_end as f64);
        let upd = across(results, vi, |r| r.updater_ns.0 as f64 / r.updater_ns.1.max(1) as f64 / 1000.0);
        let label = format!("markov corr=on  [{}]", v.label);
        let pred = across(results, vi, |r| r.avg_predict_us(&label));
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} |",
            v.label,
            fmt_stat(&edges, 1.0, 0, ""),
            fmt_stat(&upd, 1.0, 0, ""),
            fmt_stat(&pred, 1.0, 0, "")
        );
    }
    let _ = writeln!(s);

    // CSV dump.
    let mut csv = String::from("scenario,seed,variant,predictor,budget,mode,tag,launches,hits,cov_sum,cold_launches,cold_hits,cold_cov_sum\n");
    for ((seed, vi), r) in results {
        for ((label, pc), tags) in &r.by_tag {
            for (t, a) in tags {
                let _ = writeln!(
                    csv,
                    "{scenario},{seed},{},{},{},{:?},{},{},{},{:.4},{},{},{:.4}",
                    vars[*vi].label,
                    label.replace(',', ";"),
                    pc.budget_bytes,
                    pc.mode,
                    t.name(),
                    a.launches,
                    a.hits,
                    a.cov,
                    a.cold_launches,
                    a.cold_hits,
                    a.cold_cov
                );
            }
        }
    }
    std::fs::write(format!("results/{scenario}.csv"), csv).unwrap();
    s
}

// ---------------------------------------------------------------------------
// Budget table (weakness #2)
// ---------------------------------------------------------------------------

fn budget_table() -> String {
    let gib = 1024 * 1024; // kB
    let states = [
        ("fresh boot: 16 GiB, 12 GiB free, 2 GiB cached", MemStat { total: 16 * gib, free: 12 * gib, cached: 2 * gib, pagein: 0, pageout: 0 }),
        ("steady state: 16 GiB, 1 GiB free, 10 GiB cached", MemStat { total: 16 * gib, free: gib, cached: 10 * gib, pagein: 0, pageout: 0 }),
        ("full cache: 16 GiB, 300 MiB free, 12 GiB cached", MemStat { total: 16 * gib, free: 300 * 1024, cached: 12 * gib, pagein: 0, pageout: 0 }),
        ("8 GiB laptop: 400 MiB free, 4 GiB cached", MemStat { total: 8 * gib, free: 400 * 1024, cached: 4 * gib, pagein: 0, pageout: 0 }),
        ("64 GiB workstation: 8 GiB free, 40 GiB cached", MemStat { total: 64 * gib, free: 8 * gib, cached: 40 * gib, pagein: 0, pageout: 0 }),
    ];
    let policies = [
        ("preload-rs default (-10, 50, 0)", MemoryPolicy::default()),
        ("thesis default (-10, 100, 30)", MemoryPolicy { memtotal: -10, memfree: 100, memcached: 30 }),
    ];
    let mut s = String::from("### Planner budget per memory state (GreedyPrefetchPlanner::plan budget_bytes)\n\n| memory state |");
    for (n, _) in &policies {
        let _ = write!(s, " {n} |");
    }
    s.push_str("\n|---|---:|---:|\n");
    for (name, m) in &states {
        let _ = write!(s, "| {name} |");
        for (_, p) in &policies {
            let b = default_budget_bytes(*p, *m);
            let _ = write!(s, " {:.0} MiB |", b as f64 / MB);
        }
        s.push('\n');
    }
    s
}

// ---------------------------------------------------------------------------
// CPU scaling bench
// ---------------------------------------------------------------------------

fn bench() -> String {
    let mut s = String::from(
        "### CPU per tick vs. number of tracked exes (all exes active; thread CPU time)\n\n\
         Each exe launches ~24x/day for ~30 min, so all are seen within a few hours; \
         active_window=∞ so edges = n(n-1)/2. Measured over ticks after the first 2 h.\n\n\
         | exes | edges | maps | updater ms/tick | predict ms/call corr=on | predict ms/call corr=off | edge memory (lower bound) |\n\
         |---:|---:|---:|---:|---:|---:|---:|\n",
    );
    for n in [50usize, 200, 1000] {
        let mut sc = scenarios::scaling(n, 1);
        for a in sc.apps.iter_mut() {
            a.patterns = vec![workload::Pattern::Random {
                per_day: 24.0,
                from_h: 0.0,
                to_h: 24.0,
                days: workload::Days::All,
                dur: 1800.0,
                spread: 1.5,
                tag: Tag::Noise,
            }];
        }
        let tr = workload::generate(&sc, 7);
        let v = UpdaterVariant { label: "bench", window: FOREVER, decay: Some(0.01), half_life: None, rule: None, with_baselines: false, key: true };
        let entries = vec![
            Entry { label: "on".into(), predictor: Box::new(MarkovPredictor::new(&model_config(&v, true))) },
            Entry { label: "off".into(), predictor: Box::new(MarkovPredictor::new(&model_config(&v, false))) },
        ];
        let warm = 2 * HOUR / tr.cycle;
        let max_ticks = match n {
            1000 => warm + 120,
            200 => warm + 600,
            _ => warm + 1500,
        };
        // Updater timing only over measured ticks: run twice (warm-only and full) and subtract.
        let opts = |mt| ReplayOpts {
            warmup_ticks: warm,
            max_ticks: Some(mt),
            plan_sample_every: 1,
            plan_cfgs: vec![PlanCfg { budget_bytes: 1 << 30, mode: Mode::Shipped }],
        };
        let r_warm = replay::run(&tr, &model_config(&v, true), None, &[], &opts(warm));
        let r = replay::run(&tr, &model_config(&v, true), None, &entries, &opts(max_ticks));
        let upd_ms = (r.updater_ns.0 - r_warm.updater_ns.0) as f64 / (r.updater_ns.1 - r_warm.updater_ns.1) as f64 / 1e6;
        let edge_bytes = std::mem::size_of::<MarkovEdge>() + std::mem::size_of::<EdgeKey>() + 1;
        let _ = writeln!(
            s,
            "| {n} | {} | {} | {upd_ms:.2} | {:.2} | {:.2} | {:.1} MiB |",
            r.edges_end,
            r.maps_end,
            r.avg_predict_us("on") / 1000.0,
            r.avg_predict_us("off") / 1000.0,
            (r.edges_end * edge_bytes) as f64 / MB
        );
        eprintln!("bench n={n} done");
    }
    s
}

// ---------------------------------------------------------------------------
// Probe: what MarkovEdge::update_state does to a single edge
// ---------------------------------------------------------------------------

fn fmt_row(r: &[f32; 4]) -> String {
    format!("[{:.3}, {:.3}, {:.3}, {:.3}]", r[0], r[1], r[2], r[3])
}

fn probe() -> String {
    use MarkovState::*;
    let mut s = String::from(
        "### Probe: one Markov edge (A = daily app, B = always-off) through `MarkovEdge::update_state`\n\n\
         Sequence per day: A starts at 09:00, stops at 17:00 (Neither -> AOnly -> Neither). \
         Shown: transition_prob row for `Neither` (index 0) and P(A starts within one 20s cycle | Neither) \
         = (1-exp(-20/tt[Neither])) * (tp[Neither][AOnly] + tp[Neither][Both]) as computed by MarkovPredictor::p_needed.\n\n\
         | decay | after day | tp[Neither] row | tt[Neither] s | tp[AOnly] row | P(A starts next cycle \\| Neither) |\n|---|---:|---|---:|---|---:|\n",
    );
    for (name, decay) in [("0.01/s (default)", 0.01f32), ("hl=168h", hl(168 * HOUR as u64))] {
        let mut e = MarkovEdge::new(Neither, 0);
        for day in 1..=7u64 {
            let start = (day - 1) * DAY_SECS + 9 * HOUR;
            let stop = (day - 1) * DAY_SECS + 17 * HOUR;
            e.update_state(AOnly, start, decay);
            e.update_state(Neither, stop, decay);
            if day == 1 || day == 3 || day == 7 {
                let tt = e.time_to_leave[0];
                let p = if tt > 0.0 { (1.0 - (-20.0 / tt).exp()) * (e.transition_prob[0][1] + e.transition_prob[0][3]) } else { 0.0 };
                let _ = writeln!(
                    s,
                    "| {name} | {day} | {} | {:.0} | {} | {:.2e} |",
                    fmt_row(&e.transition_prob[0]),
                    tt,
                    fmt_row(&e.transition_prob[1]),
                    p
                );
            }
        }
    }
    s.push_str(
        "\nWith the default decay (half-life ln2/0.01 = 69 s) the Neither->AOnly probability learned at 09:00 is \
         overwritten 8 h later when the edge leaves AOnly: update_state decays *every* row, not just the row of \
         the state being left (domain/markov.rs:82-90), and with a 69 s half-life an 8 h dwell makes the mixing factor ~0.\n",
    );
    s
}
