//! Runs the workbook and document corpus in tests/corpus (see tests/corpus/README.md).
//!
//! For every case: the text diff must contain / not contain the strings the
//! case declares, must equal the golden `expected.txt`, and a set of
//! invariants must hold. Set XDIFFY_BLESS=1 to (re)write the golden files.

use serde_json::Value;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use xdiffy::diff::doc::{DocDiff, DocSummary};
use xdiffy::diff::{Options, WorkbookDiff, diff};
use xdiffy::doc_model::Document;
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

fn doc_text(d: &DocDiff) -> String {
    render::doc::text(d, &RenderOptions::default())
}

/// The document counterpart of `invariants`.
fn doc_invariants(a: &Document, b: &Document, d: &DocDiff, opt: &Options, problems: &mut Vec<String>) {
    for (label, doc) in [("old", a), ("new", b)] {
        let same = xdiffy::diff::doc::diff(doc, doc, "x", "x", opt);
        if !same.identical {
            problems.push(format!("{label} differs from itself:\n{}", doc_text(&same)));
        }
        let so = show::ShowOptions { styles: true, layout: true, cached_values: false, sheets: vec![] };
        let dump = render::doc::show_text(doc, &so);
        if !doc.stories.is_empty() && !dump.contains("== body ==") {
            problems.push(format!("`show` of {label} lists no body"));
        }
        if serde_json::from_str::<Value>(&render::doc::show_json(doc, &so)).is_err() {
            problems.push(format!("`show --format json` of {label} is not valid JSON"));
        }
    }

    // The reverse diff must mirror the forward one.
    let rev = xdiffy::diff::doc::diff(b, a, "new.docx", "old.docx", opt);
    let (s, r) = (&d.summary, &rev.summary);
    let mirrored = [
        ("identical", d.identical as usize, rev.identical as usize),
        ("paragraphs changed", s.paragraphs_changed, r.paragraphs_changed),
        ("paragraphs added/removed", s.paragraphs_added, r.paragraphs_removed),
        ("paragraphs removed/added", s.paragraphs_removed, r.paragraphs_added),
        // When a paragraph and a table trade places, either may be called the one that moved.
        ("blocks moved", s.paragraphs_moved + s.tables_moved, r.paragraphs_moved + r.tables_moved),
        ("tables added/removed", s.tables_added, r.tables_removed),
        ("tables removed/added", s.tables_removed, r.tables_added),
        ("table cells changed", s.cells_changed, r.cells_changed),
        ("table rows added/removed", s.rows_added, r.rows_removed),
        ("table rows removed/added", s.rows_removed, r.rows_added),
        ("table columns added/removed", s.columns_added, r.columns_removed),
        ("table columns removed/added", s.columns_removed, r.columns_added),
        ("images changed", s.images_changed, r.images_changed),
        ("images added/removed", s.images_added, r.images_removed),
        ("images removed/added", s.images_removed, r.images_added),
        ("formatting changes", s.format_changes, r.format_changes),
        ("style changes", s.style_changes, r.style_changes),
        ("page setup changes", s.page_changes, r.page_changes),
        ("tracked changes, old/new", s.tracked_old.total(), r.tracked_new.total()),
        ("tracked changes, new/old", s.tracked_new.total(), r.tracked_old.total()),
    ];
    for (what, fwd, back) in mirrored {
        if fwd != back {
            problems.push(format!("reverse diff is not a mirror image: {what}: {fwd} forward vs {back} reversed"));
        }
    }

    // The summary agrees with the changes listed, in the model and on the page.
    let mut counted = DocSummary::of(&d.hunks);
    (counted.tracked_old, counted.tracked_new) = (a.tracked, b.tracked);
    if counted != d.summary {
        problems.push(format!("summary {:?} does not match the listed changes {counted:?}", d.summary));
    }
    let listed: usize = d.hunks.iter().map(|h| h.changes.len()).sum();
    let out = doc_text(d);
    let lines = out.lines().skip(3).filter(|l| ["+ ", "- ", "~ ", "> "].iter().any(|m| l.starts_with(m))).count();
    if lines != listed {
        problems.push(format!("{listed} changes are listed but the text output has {lines} change lines"));
    }
    if out.lines().filter(|l| l.starts_with("@@ ")).count() != d.hunks.len() {
        problems.push("the text output does not have one @@ line per hunk".into());
    }

    // Every frontend renders.
    let json: Value = match serde_json::from_str(&render::doc::json(d)) {
        Ok(v) => v,
        Err(e) => return problems.push(format!("JSON output does not parse: {e}")),
    };
    if json["identical"].as_bool() != Some(d.identical) {
        problems.push("JSON `identical` disagrees with the diff".into());
    }
    if json["hunks"].as_array().map(|h| h.iter().map(|x| x["changes"].as_array().map_or(0, Vec::len)).sum::<usize>()) != Some(listed) {
        problems.push("JSON output does not list the same changes".into());
    }
    let md = render::doc::markdown(d, &RenderOptions { max_changes: 150, ..Default::default() });
    if !md.starts_with("### ") || md.len() > 65_536 {
        problems.push("markdown output is malformed or too long for a GitHub comment".into());
    }
    if md.matches("<details open>").count() != md.matches("</details>").count() {
        problems.push("markdown output has unbalanced <details>".into());
    }
    let has_changes = out.lines().skip(3).any(|l| !l.trim().is_empty());
    if d.identical == has_changes {
        problems.push(format!("`identical` is {} but the text output says otherwise", d.identical));
    }
}

/// Diff one document case: the text output, and what is wrong with it besides its content.
fn doc_case(dir: &Path, name: &str, opt: &Options, problems: &mut Vec<String>, check: bool) -> String {
    let read = |f: &str| {
        let bytes = std::fs::read(dir.join(f)).unwrap();
        let doc = xdiffy::docx::read(&bytes).unwrap_or_else(|e| panic!("{name}/{f}: {e}"));
        // What a file holds decides how it is read, and reading is repeatable.
        if !bytes.is_empty() {
            assert!(xdiffy::ooxml::sniff(&bytes) == Some(xdiffy::ooxml::Format::Docx), "{name}/{f} is not recognised as a document");
        }
        assert!(xdiffy::docx::read(&bytes).unwrap() == doc, "{name}/{f} reads differently the second time");
        doc
    };
    let (a, b) = (read("old.docx"), read("new.docx"));
    // Reading the two together shares parts between them, and must not change what is read.
    let (old, new) = (std::fs::read(dir.join("old.docx")).unwrap(), std::fs::read(dir.join("new.docx")).unwrap());
    let (pa, pb) = xdiffy::docx::read_pair(&old, &new);
    assert!(pa.unwrap() == a && pb.unwrap() == b, "{name}: read as a pair differs from read one by one");
    let d = xdiffy::diff::doc::diff(&a, &b, "old.docx", "new.docx", opt);
    if check {
        doc_invariants(&a, &b, &d, opt, problems);
    }
    doc_text(&d)
}

/// Diff one workbook case.
fn workbook_case(dir: &Path, name: &str, opt: &Options, problems: &mut Vec<String>, check: bool) -> String {
    // Read the pair the way the CLI does, and each file on its own: both must give the same workbooks.
    let bytes = |f: &str| std::fs::read(dir.join(f)).unwrap();
    let (old_bytes, new_bytes) = (bytes("old.xlsx"), bytes("new.xlsx"));
    let (a, b) = xdiffy::xlsx::read_pair(&old_bytes, &new_bytes);
    let (a, b) = (a.unwrap_or_else(|e| panic!("{name}/old.xlsx: {e}")), b.unwrap_or_else(|e| panic!("{name}/new.xlsx: {e}")));
    for (label, paired, alone) in [("old", &a, &old_bytes), ("new", &b, &new_bytes)] {
        let alone = xdiffy::xlsx::read(alone).unwrap_or_else(|e| panic!("{name}/{label}.xlsx: {e}"));
        assert!(format!("{paired:?}") == format!("{alone:?}"), "{name}: {label}.xlsx reads differently as half of a pair");
    }
    let d = diff(&a, &b, "old.xlsx", "new.xlsx", opt);
    if check {
        invariants(&a, &b, &d, opt, problems);
    }
    text(&d)
}

#[test]
fn corpus_cases() {
    let bless = std::env::var_os("XDIFFY_BLESS").is_some();
    let filter = std::env::var("XDIFFY_CASE").unwrap_or_default();
    let mut dirs: Vec<PathBuf> =
        std::fs::read_dir(corpus().join("cases")).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_dir()).collect();
    dirs.sort();
    assert!(dirs.len() >= 350, "corpus looks incomplete: {} cases", dirs.len());
    for kind in ["old.xlsx", "old.docx"] {
        let n = dirs.iter().filter(|d| d.join(kind).exists()).count();
        assert!(n >= 100, "corpus looks incomplete: {n} cases with {kind}");
    }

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
        let run = if dir.join("old.docx").exists() { doc_case } else { workbook_case };
        // A known bug must still reproduce; once it stops, the marker has to go.
        let known_bug = meta["known_bug"].as_str();
        let mut invariant_problems: Vec<String> = Vec::new();
        let out = run(dir, &name, &opt, &mut invariant_problems, known_bug.is_none());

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
        if let Some(why) = known_bug {
            if problems.is_empty() {
                failed += 1;
                let _ = writeln!(report, "\n=== {name}: marked known_bug ({why}) but now passes: remove the marker in the generator");
            }
            continue;
        }
        problems.extend(invariant_problems);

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
        // Each file is given to the reader its name asks for.
        let error = if file.ends_with(".docx") {
            xdiffy::docx::read(&bytes).err().map(|e| e.to_string())
        } else {
            xdiffy::xlsx::read(&bytes).err().map(|e| e.to_string())
        };
        match error {
            None => panic!("{file}: expected an error, but it was read"),
            Some(e) => assert!(e.contains(want.as_str().unwrap()), "{file}: error {e:?} does not mention {want}"),
        }
    }
}
