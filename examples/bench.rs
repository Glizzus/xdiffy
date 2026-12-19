//! In-process benchmark: `cargo run --release --example bench [REPS] [OLD NEW | large]`.
//!
//! Without files it runs every pair of the test corpus (with the options its
//! case.json asks for) and reports the average time per pair spent reading,
//! diffing and rendering. `large` runs one generated pair of big workbooks
//! instead. Set XDIFFY_BENCH_TOP=N to list the N slowest cases.
//!
//! For CI (see .github/workflows/bench.yml): XDIFFY_BENCH_CORPUS points at a
//! corpus other than this checkout's, and XDIFFY_BENCH_OUT names a file to
//! write the timings to, as JSON in microseconds.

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
    let root = match std::env::var_os("XDIFFY_BENCH_CORPUS") {
        Some(dir) => Path::new(&dir).join("cases"),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/cases"),
    };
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

/// One workbook of the generated pair: three sheets of text, numbers and a
/// formula per row. The new one has a row inserted and a cell edited now and then.
fn large_workbook(new: bool) -> Vec<u8> {
    const ROWS: u32 = 12_000;
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move |bound: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % bound
    };
    let mut book = rust_xlsxwriter::Workbook::new();
    for s in 0..3 {
        let sheet = book.add_worksheet();
        let mut at = 0u32;
        for r in 0..ROWS {
            if new && s == 0 && r == ROWS / 3 {
                sheet.write(at, 0, "inserted").unwrap();
                at += 1;
            }
            sheet.write(at, 0, format!("key-{s}-{r}")).unwrap();
            for c in 1..9u16 {
                // Drawn for both files alike, so they differ only where edited below.
                let (kind, n) = (next(10), next(5000));
                if new && c == 3 && r % 499 == 0 {
                    sheet.write(at, c, "EDITED").unwrap();
                } else if kind < 3 {
                    sheet.write(at, c, format!("text {n}")).unwrap();
                } else {
                    sheet.write(at, c, n as f64 / 8.0).unwrap();
                }
            }
            sheet.write_formula(at, 9, format!("=SUM(B{0}:I{0})", at + 1).as_str()).unwrap();
            at += 1;
        }
    }
    book.save_to_buffer().unwrap()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let reps: u32 = args.next().and_then(|s| s.parse().ok()).unwrap_or(50);
    let mut pairs = match (args.next(), args.next()) {
        (Some(a), None) if a == "large" => {
            vec![Pair { name: a, old: large_workbook(false), new: large_workbook(true), opt: Options::default(), spent: Duration::ZERO }]
        }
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
    if let Some(path) = std::env::var_os("XDIFFY_BENCH_OUT") {
        let us = |d: Duration| (d / n).as_secs_f64() * 1e6;
        let json =
            serde_json::json!({ "read": us(t_read), "diff": us(t_diff), "render": us(t_render), "total": us(t_read + t_diff + t_render) });
        std::fs::write(path, json.to_string()).unwrap();
    }
    if let Some(top) = std::env::var("XDIFFY_BENCH_TOP").ok().and_then(|s| s.parse::<usize>().ok()) {
        pairs.sort_by_key(|p| std::cmp::Reverse(p.spent));
        for p in pairs.iter().take(top) {
            println!("{:>10.1?}  {}", p.spent / reps, p.name);
        }
    }
}
