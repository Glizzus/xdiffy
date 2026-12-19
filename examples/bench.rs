//! In-process benchmark: `cargo run --release --example bench [REPS] [OLD NEW]`.
//!
//! Without files it runs every pair of the test corpus (with the options its
//! case.json asks for) and reports the average time per pair spent reading,
//! diffing and rendering. Set XDIFFY_BENCH_TOP=N to list the N slowest cases.

use std::path::Path;
use std::time::{Duration, Instant};
use xdiffy::diff::{Options, diff};
use xdiffy::render::{self, RenderOptions};

struct Pair {
    name: String,
    old: Vec<u8>,
    new: Vec<u8>,
    opt: Options,
    spent: Duration,
}

fn corpus() -> Vec<Pair> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/cases");
    let mut dirs: Vec<_> = std::fs::read_dir(root).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    dirs.iter()
        .map(|d| {
            let meta: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(d.join("case.json")).unwrap()).unwrap();
            let mut opt = Options::default();
            for a in meta["args"].as_array().unwrap() {
                match a.as_str().unwrap() {
                    "--no-style" => opt.styles = false,
                    "--no-layout" => opt.layout = false,
                    "--content-only" => (opt.styles, opt.layout) = (false, false),
                    "--cached-values" => opt.cached_values = true,
                    "--no-align" => opt.align = false,
                    s if s.starts_with("--sheet=") => opt.sheets.push(s["--sheet=".len()..].to_string()),
                    other => panic!("unsupported arg {other}"),
                }
            }
            Pair {
                name: d.file_name().unwrap().to_string_lossy().into_owned(),
                old: std::fs::read(d.join("old.xlsx")).unwrap(),
                new: std::fs::read(d.join("new.xlsx")).unwrap(),
                opt,
                spent: Duration::ZERO,
            }
        })
        .collect()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let reps: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(50);
    let mut pairs = match (args.next(), args.next()) {
        (Some(a), Some(b)) => vec![Pair {
            name: a.clone(),
            old: std::fs::read(a).unwrap(),
            new: std::fs::read(b).unwrap(),
            opt: Options::default(),
            spent: Duration::ZERO,
        }],
        _ => corpus(),
    };
    let (mut t_read, mut t_diff, mut t_render) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
    let mut bytes = 0usize;
    for _ in 0..reps {
        for p in &mut pairs {
            let t0 = Instant::now();
            let (wa, wb) = xdiffy::xlsx::read_pair(&p.old, &p.new);
            let (wa, wb) = (wa.unwrap(), wb.unwrap());
            let t1 = Instant::now();
            let d = diff(&wa, &wb, "old.xlsx", "new.xlsx", &p.opt);
            let t2 = Instant::now();
            bytes += render::text::render(&d, &RenderOptions::default()).len();
            bytes += render::markdown::render(&d, &RenderOptions { max_changes: 150, ..Default::default() }).len();
            bytes += render::json(&d).len();
            let t3 = Instant::now();
            t_read += t1 - t0;
            t_diff += t2 - t1;
            t_render += t3 - t2;
            p.spent += t3 - t0;
        }
    }
    let n = reps * pairs.len() as u32;
    println!("{} pairs x {reps} reps ({bytes} bytes rendered)", pairs.len());
    println!("read   {:>10.1?} /pair", t_read / n);
    println!("diff   {:>10.1?} /pair", t_diff / n);
    println!("render {:>10.1?} /pair", t_render / n);
    println!("total  {:>10.1?} /pair", (t_read + t_diff + t_render) / n);
    if let Some(top) = std::env::var("XDIFFY_BENCH_TOP").ok().and_then(|s| s.parse::<usize>().ok()) {
        pairs.sort_by_key(|p| std::cmp::Reverse(p.spent));
        for p in pairs.iter().take(top) {
            println!("{:>10.1?}  {}", p.spent / reps, p.name);
        }
    }
}
