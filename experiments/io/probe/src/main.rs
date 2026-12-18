//! Drives preload-rs's real components against the live system for experiments.
use config::Config;
use orchestrator::observation::{AdmissionPolicy, DefaultAdmissionPolicy, DefaultModelUpdater, ModelUpdater, ObservationEvent, ProcfsScanner, Scanner};
use orchestrator::prediction::{MarkovPredictor, Predictor, Prediction};
use orchestrator::prefetch::{GreedyPrefetchPlanner, PosixFadvisePrefetcher, PrefetchPlan, PrefetchPlanner, Prefetcher};
use orchestrator::{MapSegment, MemStat, Stores};
use std::time::Instant;

fn permissive() -> Config {
    let mut c = Config::default();
    c.system.exeprefix = vec!["/".into()];
    c.system.mapprefix = vec!["/".into()];
    c
}

fn meminfo() -> (MemStat, u64) {
    let s = std::fs::read_to_string("/proc/meminfo").unwrap();
    let g = |k: &str| s.lines().find(|l| l.starts_with(k)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok()).unwrap_or(0u64);
    (MemStat { total: g("MemTotal:"), free: g("MemFree:"), cached: g("Cached:"), pagein: 0, pageout: 0 }, g("MemAvailable:"))
}

fn scan_into(stores: &mut Stores, cfg: &Config, t: u64) -> Vec<ObservationEvent> {
    let obs = ProcfsScanner.scan(t, t + 1).unwrap();
    let mut upd = DefaultModelUpdater::new(cfg);
    let pol = DefaultAdmissionPolicy::new(cfg);
    upd.apply(stores, &obs, &pol as &dyn AdmissionPolicy).unwrap();
    obs
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        // learn SUBSTR OUT: what the real scanner+updater learns for exes whose path contains SUBSTR
        Some("learn") => {
            let (needle, out) = (&args[2], &args[3]);
            for (label, cfg) in [("default-config", Config::default()), ("permissive", permissive())] {
                let mut st = Stores::default();
                let obs = scan_into(&mut st, &cfg, 0);
                let seen = obs.iter().filter(|e| matches!(e, ObservationEvent::ExeSeen { path, .. } if path.to_string_lossy().contains(needle.as_str()))).count();
                let mut lines = Vec::new();
                let (mut n, mut bytes, mut biggest) = (0, 0u64, 0u64);
                for (id, exe) in st.exes.iter() {
                    if !exe.key.path().to_string_lossy().contains(needle.as_str()) { continue; }
                    for m in st.exe_maps.maps_for_exe(id) {
                        let m = st.maps.get(m).unwrap();
                        n += 1; bytes += m.length; biggest = biggest.max(m.length);
                        lines.push(format!("{} {} {}", m.path.display(), m.offset, m.length));
                    }
                }
                lines.sort(); lines.dedup();
                println!("{label}: processes_seen={seen} admitted_exes={} maps={n} map_bytes={:.1}MiB largest_map={:.1}MiB",
                    st.exes.iter().filter(|(_, e)| e.key.path().to_string_lossy().contains(needle.as_str())).count(),
                    bytes as f64 / 1048576.0, biggest as f64 / 1048576.0);
                if label == "permissive" { std::fs::write(out, lines.join("\n") + "\n").unwrap(); }
            }
        }
        // prefetch MAPLIST: run the real PosixFadvisePrefetcher over "path off len" lines
        Some("prefetch") => {
            let mut st = Stores::default();
            let mut ids = Vec::new(); let mut total = 0;
            for l in std::fs::read_to_string(&args[2]).unwrap().lines() {
                let p: Vec<&str> = l.rsplitn(3, ' ').collect();
                if p.len() < 3 { continue; }
                let (Ok(len), Ok(off)) = (p[0].parse::<u64>(), p[1].parse::<u64>()) else { continue };
                total += len;
                ids.push(st.ensure_map(MapSegment::new(p[2], off, len, 0)));
            }
            let plan = PrefetchPlan { maps: ids, total_bytes: total, budget_bytes: u64::MAX };
            let reps: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1);
            let pf = PosixFadvisePrefetcher::new(std::env::var("CONC").ok().and_then(|v| v.parse().ok()).unwrap_or(4));
            for _ in 0..reps {
                let t = Instant::now();
                let r = pf.execute(&plan, &st).await;
                println!("prefetch maps={} failures={} planned={:.1}MiB elapsed={:?}", r.num_maps, r.failures.len(), total as f64 / 1048576.0, t.elapsed());
            }
        }
        // budget: the default planner budget for the current /proc/meminfo
        Some("budget") => {
            let (mem, avail) = meminfo();
            let planner = GreedyPrefetchPlanner::new(&Config::default());
            let plan = planner.plan(&Prediction::default(), &Stores::default(), &mem);
            println!("MemTotal={}MiB MemFree={}MiB Cached={}MiB MemAvailable={}MiB -> default budget={}MiB",
                mem.total / 1024, mem.free / 1024, mem.cached / 1024, avail / 1024, plan.budget_bytes >> 20);
        }
        // cycle N: CPU cost of N real scan+update+predict+plan cycles on this machine
        Some("cycle") => {
            let n: u64 = args[2].parse().unwrap();
            let cfg = permissive();
            let mut st = Stores::default();
            let pred = MarkovPredictor::new(&cfg);
            let planner = GreedyPrefetchPlanner::new(&cfg);
            let (mut ts, mut tp) = (0f64, 0f64);
            for i in 0..n {
                let a = Instant::now(); scan_into(&mut st, &cfg, i * 20); ts += a.elapsed().as_secs_f64();
                let b = Instant::now(); let p = pred.predict(&st); let (mem, _) = meminfo(); let _ = planner.plan(&p, &st, &mem); tp += b.elapsed().as_secs_f64();
            }
            println!("procs={} exes={} maps={} edges={} scan+update={:.1}ms/cycle predict+plan={:.2}ms/cycle",
                std::fs::read_dir("/proc").unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().parse::<u32>().is_ok()).count(),
                st.exes.iter().count(), st.maps.iter().count(), st.markov.iter().count(), ts * 1e3 / n as f64, tp * 1e3 / n as f64);
        }
        // upgrade N: a python process maps /usr/lib/exp-upgrade/libfoo.so.1.<v>; each round "upgrades" the
        // library (old file deleted, new version installed), relaunches, rescans. Default config.
        Some("upgrade") => {
            let rounds: u32 = args[2].parse().unwrap();
            let cfg = Config::default();
            let mut st = Stores::default();
            let dir = std::path::Path::new("/usr/lib/exp-upgrade");
            std::fs::create_dir_all(dir).unwrap();
            for v in 0..rounds {
                let lib = dir.join(format!("libfoo.so.1.{v}"));
                std::fs::write(&lib, vec![7u8; 4 << 20]).unwrap();
                if v > 0 { let _ = std::fs::remove_file(dir.join(format!("libfoo.so.1.{}", v - 1))); }
                let mut child = std::process::Command::new("/usr/local/bin/python3")
                    .arg("-c").arg(format!("import mmap,time; f=open('{}','rb'); m=mmap.mmap(f.fileno(),0,prot=mmap.PROT_READ); time.sleep(30)", lib.display()))
                    .spawn().unwrap();
                std::thread::sleep(std::time::Duration::from_millis(700));
                scan_into(&mut st, &cfg, (v as u64 + 1) * 20);
                child.kill().ok(); child.wait().ok();
                scan_into(&mut st, &cfg, (v as u64 + 1) * 20 + 10);
                let foo: Vec<_> = st.maps.iter().filter(|(_, m)| m.path.starts_with(dir)).map(|(_, m)| m.path.clone()).collect();
                let missing = foo.iter().filter(|p| !p.exists()).count();
                println!("round {v}: total_maps={} libfoo_maps_in_model={} of_which_deleted_on_disk={missing}", st.maps.iter().count(), foo.len());
            }
            let ids: Vec<_> = st.maps.iter().map(|(id, _)| id).collect();
            let plan = PrefetchPlan { maps: ids, total_bytes: 0, budget_bytes: u64::MAX };
            let r = PosixFadvisePrefetcher::new(1).execute(&plan, &st).await;
            println!("prefetch of whole model: ok={} failures={}", r.num_maps, r.failures.len());
            std::fs::remove_dir_all(dir).ok();
        }
        // realbudget: budget computed from the MemStat that the real ProcfsScanner emits
        Some("realbudget") => {
            let obs = ProcfsScanner.scan(0, 1).unwrap();
            let mem = obs.iter().find_map(|e| if let ObservationEvent::MemStat { mem } = e { Some(*mem) } else { None }).unwrap();
            let plan = GreedyPrefetchPlanner::new(&Config::default()).plan(&Prediction::default(), &Stores::default(), &mem);
            println!("scanner MemStat: total={} free={} cached={} (planner treats these as kB) -> budget_bytes={} (= {:.1} TiB)",
                mem.total, mem.free, mem.cached, plan.budget_bytes, plan.budget_bytes as f64 / (1u64 << 40) as f64);
        }
        _ => eprintln!("usage: probe learn SUBSTR OUT | prefetch MAPLIST [REPS] | budget | cycle N"),
    }
}
