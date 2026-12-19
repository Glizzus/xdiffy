//! Runs the workbook corpus in tests/corpus (see tests/corpus/README.md).
//!
//! For every case: the text diff must contain / not contain the strings the
//! case declares, must equal the golden `expected.txt`, and a set of
//! invariants must hold. Set XDIFFY_BLESS=1 to (re)write the golden files.

use serde_json::Value;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use xdiffy::diff::{Options, WorkbookDiff, diff};
use xdiffy::model::Workbook;
use xdiffy::render::{self, RenderOptions, show};

fn corpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus")
}

fn options(args: &[String]) -> Options {
    let mut o = Options::default();
    for a in args {
        match a.as_str() {
            "--no-style" => o.styles = false,
            "--no-layout" => o.layout = false,
            "--content-only" => (o.styles, o.layout) = (false, false),
            "--cached-values" => o.cached_values = true,
            "--no-align" => o.align = false,
            s if s.starts_with("--sheet=") => o.sheets.push(s["--sheet=".len()..].to_string()),
            other => panic!("corpus case uses unsupported arg {other}"),
        }
    }
    o
}

fn text(d: &WorkbookDiff) -> String {
    render::text::render(d, &RenderOptions::default())
}

/// Checks that hold for any pair of workbooks, whatever changed.
fn invariants(a: &Workbook, b: &Workbook, d: &WorkbookDiff, opt: &Options, problems: &mut Vec<String>) {
    for (label, w) in [("old", a), ("new", b)] {
        let same = diff(w, w, "x", "x", opt);
        if !same.identical {
            problems.push(format!("{label} differs from itself:\n{}", text(&same)));
        }
        let so = show::ShowOptions { styles: true, layout: true, cached_values: false, sheets: vec![] };
        let dump = show::text(w, &so);
        if !w.sheets.is_empty() && !dump.contains("== sheet: ") {
            problems.push(format!("`show` of {label} lists no sheet"));
        }
        if serde_json::from_str::<Value>(&show::json(w, &so)).is_err() {
            problems.push(format!("`show --format json` of {label} is not valid JSON"));
        }
    }

    // The reverse diff must mirror the forward one. (Modified-cell counts are
    // exempt: a range grows when a row is inserted inside it but not when one
    // is appended after it, so formula edits are legitimately asymmetric.)
    let rev = diff(b, a, "new.xlsx", "old.xlsx", opt);
    let (s, r) = (&d.summary, &rev.summary);
    let mirrored = [
        ("identical", d.identical as usize, rev.identical as usize),
        ("sheets added/removed", s.sheets_added, r.sheets_removed),
        ("sheets removed/added", s.sheets_removed, r.sheets_added),
        ("sheets renamed", s.sheets_renamed, r.sheets_renamed),
        ("cells added/removed", s.cells_added, r.cells_removed),
        ("cells removed/added", s.cells_removed, r.cells_added),
        ("rows inserted/deleted", s.rows_inserted, r.rows_deleted),
        ("rows deleted/inserted", s.rows_deleted, r.rows_inserted),
        ("columns inserted/deleted", s.cols_inserted, r.cols_deleted),
        ("columns deleted/inserted", s.cols_deleted, r.cols_inserted),
        ("formatted cells", s.style_cells, r.style_cells),
    ];
    for (what, fwd, back) in mirrored {
        if fwd != back {
            problems.push(format!("reverse diff is not a mirror image: {what}: {fwd} forward vs {back} reversed"));
        }
    }

    // Every frontend renders, and the summary agrees with the listed changes.
    let json: Value = match serde_json::from_str(&render::json(d)) {
        Ok(v) => v,
        Err(e) => return problems.push(format!("JSON output does not parse: {e}")),
    };
    let listed: usize = d.sheets.iter().map(|s| s.cells.len() + s.lines.iter().map(|l| l.cells.len()).sum::<usize>()).sum();
    if listed != s.cells_added + s.cells_removed + s.cells_modified {
        problems.push(format!("summary counts {} cells but {listed} are listed", s.cells_added + s.cells_removed + s.cells_modified));
    }
    if json["identical"].as_bool() != Some(d.identical) {
        problems.push("JSON `identical` disagrees with the diff".into());
    }
    let md = render::markdown::render(d, &RenderOptions { max_changes: 150, ..Default::default() });
    if !md.starts_with("### ") || md.len() > 65_536 {
        problems.push("markdown output is malformed or too long for a GitHub comment".into());
    }
    if md.matches("<details open>").count() != md.matches("</details>").count() {
        problems.push("markdown output has unbalanced <details>".into());
    }
    let has_changes = text(d).lines().skip(3).any(|l| !l.trim().is_empty());
    if d.identical == has_changes {
        problems.push(format!("`identical` is {} but the text output says otherwise", d.identical));
    }
}

#[test]
fn corpus_cases() {
    let bless = std::env::var_os("XDIFFY_BLESS").is_some();
    let filter = std::env::var("XDIFFY_CASE").unwrap_or_default();
    let mut dirs: Vec<PathBuf> =
        std::fs::read_dir(corpus().join("cases")).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    assert!(dirs.len() >= 100, "corpus looks incomplete: {} cases", dirs.len());

    let mut report = String::new();
    let mut failed = 0;
    for dir in &dirs {
        let name = dir.file_name().unwrap().to_string_lossy().into_owned();
        if !name.contains(&filter) {
            continue;
        }
        let meta: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("case.json")).unwrap()).unwrap();
        let strings =
            |key: &str| -> Vec<String> { meta[key].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect() };
        let opt = options(&strings("args"));
        // Read the pair the way the CLI does, and each file on its own: both must give the same workbooks.
        let bytes = |f: &str| std::fs::read(dir.join(f)).unwrap();
        let (old_bytes, new_bytes) = (bytes("old.xlsx"), bytes("new.xlsx"));
        let (a, b) = xdiffy::xlsx::read_pair(&old_bytes, &new_bytes);
        let (a, b) = (a.unwrap_or_else(|e| panic!("{name}/old.xlsx: {e}")), b.unwrap_or_else(|e| panic!("{name}/new.xlsx: {e}")));
        for (label, paired, alone) in [("old", &a, &old_bytes), ("new", &b, &new_bytes)] {
            let alone = xdiffy::xlsx::read(alone).unwrap_or_else(|e| panic!("{name}/{label}.xlsx: {e}"));
            assert!(format!("{paired:?}") == format!("{alone:?}"), "{name}: {label}.xlsx reads differently as half of a pair");
        }
        let d = diff(&a, &b, "old.xlsx", "new.xlsx", &opt);
        let out = text(&d);

        let mut problems: Vec<String> = Vec::new();
        for s in strings("expect") {
            if !out.contains(&s) {
                problems.push(format!("expected to find: {s}"));
            }
        }
        for s in strings("absent") {
            if out.contains(&s) {
                problems.push(format!("expected NOT to find: {s}"));
            }
        }
        // A known bug must still reproduce; once it stops, the marker has to go.
        if let Some(why) = meta["known_bug"].as_str() {
            if problems.is_empty() {
                failed += 1;
                let _ = writeln!(report, "\n=== {name}: marked known_bug ({why}) but now passes: remove the marker in generate.py");
            }
            continue;
        }
        invariants(&a, &b, &d, &opt, &mut problems);

        let golden = dir.join("expected.txt");
        if bless {
            if problems.is_empty() {
                std::fs::write(&golden, &out).unwrap();
            }
        } else {
            match std::fs::read_to_string(&golden) {
                Ok(want) if want == out => {}
                Ok(_) => problems.push("output differs from expected.txt (review, then re-bless with XDIFFY_BLESS=1)".into()),
                Err(_) => problems.push("no expected.txt (run with XDIFFY_BLESS=1)".into()),
            }
        }
        if !problems.is_empty() {
            failed += 1;
            let _ = writeln!(report, "\n=== {name}: {}", meta["description"].as_str().unwrap_or(""));
            for p in &problems {
                let _ = writeln!(report, "  ✗ {p}");
            }
            let _ = writeln!(report, "  --- actual output ---\n{}", out.lines().map(|l| format!("  | {l}")).collect::<Vec<_>>().join("\n"));
        }
    }
    assert!(failed == 0, "{failed} of {} corpus cases failed:\n{report}", dirs.len());
}

#[test]
fn invalid_files_fail_cleanly() {
    let dir = corpus().join("invalid");
    let manifest: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("expected-errors.json")).unwrap()).unwrap();
    let cases = manifest.as_object().unwrap();
    assert!(cases.len() >= 5);
    for (file, want) in cases {
        let bytes = std::fs::read(dir.join(file)).unwrap();
        match xdiffy::xlsx::read(&bytes) {
            Ok(_) => panic!("{file}: expected an error, but it was read as a workbook"),
            Err(e) => assert!(e.to_string().contains(want.as_str().unwrap()), "{file}: error {e:?} does not mention {want}"),
        }
    }
}
