//! Tests of the command-line surface: exit codes, formats, git modes.

use rust_xlsxwriter::Workbook;
use std::path::PathBuf;
use std::process::{Command, Output};

fn fixture(name: &str, b2: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("xdiffy-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let mut wb = Workbook::new();
    let ws = wb.add_worksheet();
    ws.write(0, 0, "Name").unwrap();
    ws.write(1, 1, b2).unwrap();
    wb.save(&path).unwrap();
    path
}

fn xdiffy(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_xdiffy")).args(args).env_remove("NO_COLOR").output().unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn exit_codes() {
    let a = fixture("exit_a.xlsx", "{{ a }}");
    let b = fixture("exit_b.xlsx", "{{ b }}");
    let (a, b) = (a.to_str().unwrap(), b.to_str().unwrap());
    assert_eq!(xdiffy(&[a, b]).status.code(), Some(0));
    assert_eq!(xdiffy(&[a, b, "--exit-code"]).status.code(), Some(1));
    assert_eq!(xdiffy(&[a, a, "--exit-code"]).status.code(), Some(0));
    let quiet = xdiffy(&["-q", a, b]);
    assert_eq!(quiet.status.code(), Some(1));
    assert!(quiet.stdout.is_empty());
    let missing = xdiffy(&[a, "/no/such/file.xlsx"]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("/no/such/file.xlsx"));
    assert_eq!(xdiffy(&[a]).status.code(), Some(2));
    assert_eq!(xdiffy(&["--bogus", a, b]).status.code(), Some(2));
    // A --sheet typo must not pass as "no differences".
    let typo = xdiffy(&[a, b, "--sheet", "Nope", "--exit-code"]);
    assert_eq!(typo.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&typo.stderr).contains("no sheet named 'Nope' (sheets: Sheet1)"));
    assert_eq!(xdiffy(&[a, b, "--sheet", "Sheet1", "--exit-code"]).status.code(), Some(1));
}

#[test]
fn formats_and_piped_output_has_no_colour() {
    let a = fixture("fmt_a.xlsx", "{{ a }}");
    let b = fixture("fmt_b.xlsx", "{{ b }}");
    let (a, b) = (a.to_str().unwrap(), b.to_str().unwrap());
    let text = stdout(&xdiffy(&["diff", a, b]));
    assert!(text.contains("~ B2: \"{{ a }}\" → \"{{ b }}\""), "{text}");
    assert!(!text.contains('\x1b'));
    assert!(stdout(&xdiffy(&[a, b, "--color=always"])).contains('\x1b'));

    let json: serde_json::Value = serde_json::from_str(&stdout(&xdiffy(&[a, b, "-f", "json"]))).unwrap();
    assert_eq!(json["sheets"][0]["cells"][0]["new"], "\"{{ b }}\"");
    assert!(json.get("placeholders").is_none());

    let md = stdout(&xdiffy(&[a, b, "--format", "markdown", "--label", "templates/x.xlsx"]));
    assert!(md.starts_with("### 📊 Spreadsheet diff: `templates/x.xlsx`"), "{md}");
    assert!(stdout(&xdiffy(&[a, b, "--stat"])).lines().count() <= 4);
}

#[test]
fn dev_null_and_git_external_diff_arguments() {
    let a = fixture("git_a.xlsx", "{{ a }}");
    let b = fixture("git_b.xlsx", "{{ b }}");
    let (a, b) = (a.to_str().unwrap(), b.to_str().unwrap());
    let added = stdout(&xdiffy(&["/dev/null", b]));
    assert!(added.contains("(sheet added)"), "{added}");

    let out = xdiffy(&["templates/x.xlsx", a, "abc123", "100644", b, "def456", "100644"]);
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(text.starts_with("--- a/templates/x.xlsx\n+++ b/templates/x.xlsx\n"), "{text}");
}

#[test]
fn show() {
    let a = fixture("show_a.xlsx", "{{ customer.name }");
    let a = a.to_str().unwrap();
    let shown = stdout(&xdiffy(&["show", a]));
    assert!(shown.contains("== sheet: Sheet1 (A1:B2) ==") && shown.contains("B2: \"{{ customer.name }\""), "{shown}");
    let json: serde_json::Value = serde_json::from_str(&stdout(&xdiffy(&["show", a, "-f", "json"]))).unwrap();
    assert_eq!(json["sheets"][0]["cells"][0]["addr"], "A1");
}

/// One side of a corpus case, as a path.
fn corpus_file(case: &str, side: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/cases").join(case).join(side).to_str().unwrap().to_string()
}

#[test]
fn documents_are_diffed_like_workbooks() {
    let (a, b) = (corpus_file("docx-content-word-replaced", "old.docx"), corpus_file("docx-content-word-replaced", "new.docx"));
    let (a, b) = (a.as_str(), b.as_str());
    let out = xdiffy(&[a, b]);
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(text.contains("paragraphs: 1 changed") && text.contains("@@ body › 2 Timeline @@"), "{text}");
    assert!(text.contains("~ ¶7: The deadline for the first milestone is [-Friday-]{+Monday+} 14 March."), "{text}");
    assert!(!text.contains('\x1b'));
    assert!(stdout(&xdiffy(&[a, b, "--color=always"])).contains('\x1b'));
    assert_eq!(xdiffy(&[a, b, "--exit-code"]).status.code(), Some(1));
    assert_eq!(xdiffy(&[a, a, "--exit-code"]).status.code(), Some(0));
    assert_eq!(stdout(&xdiffy(&[a, a])).lines().nth(2), Some("no differences"));

    let json: serde_json::Value = serde_json::from_str(&stdout(&xdiffy(&[a, b, "-f", "json"]))).unwrap();
    assert_eq!(json["identical"], false);
    assert_eq!(json["summary"]["paragraphs_changed"], 1);
    assert_eq!(json["hunks"][0]["changes"][0]["addr"], "¶7");
    assert_eq!(json["hunks"][0]["changes"][0]["segments"][1]["text"], "Friday");

    let md = stdout(&xdiffy(&[a, b, "-f", "markdown"]));
    assert!(md.starts_with("### 📄 Document diff:") && md.contains("<del>Friday</del><ins>Monday</ins>"), "{md}");

    // git's added-file and external-diff conventions.
    let added = stdout(&xdiffy(&["/dev/null", b]));
    assert!(added.contains("@@ body (added) @@"), "{added}");
    let git = stdout(&xdiffy(&["docs/plan.docx", a, "abc123", "100644", b, "def456", "100644"]));
    assert!(git.starts_with("--- a/docs/plan.docx\n+++ b/docs/plan.docx\nparagraphs: 1 changed\n"), "{git}");
}

#[test]
fn the_kind_of_file_is_decided_by_its_contents() {
    let dir = std::env::temp_dir().join(format!("xdiffy-cli-kind-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let doc = corpus_file("docx-content-word-replaced", "old.docx");
    // A document under a workbook's name (and with no extension at all) is still read as a document.
    for name in ["misnamed.xlsx", "blob"] {
        let path = dir.join(name);
        std::fs::copy(&doc, &path).unwrap();
        let shown = stdout(&xdiffy(&["show", path.to_str().unwrap()]));
        assert!(shown.starts_with("== body ==\n¶1: Migration Plan"), "{shown}");
    }
    // Something that is not an archive at all is judged by its name.
    let junk = dir.join("junk.docx");
    std::fs::write(&junk, b"not a zip").unwrap();
    let out = xdiffy(&["show", junk.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not a valid docx"));

    let book = fixture("kind.xlsx", "x");
    let mixed = xdiffy(&[&doc, book.to_str().unwrap()]);
    assert_eq!(mixed.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&mixed.stderr).contains("cannot compare a document with a workbook"));
    let sheet = xdiffy(&[&doc, &doc, "--sheet", "Sheet1"]);
    assert_eq!(sheet.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&sheet.stderr).contains("--sheet applies to workbooks"));
}

#[test]
fn show_document() {
    let doc = corpus_file("docx-scenario-contract-revision", "new.docx");
    let shown = stdout(&xdiffy(&["show", &doc]));
    for want in [
        "== body ==",
        "¶7: #. Quarterly security review of the platform.",
        "    \"4,950\": bold",
        "  R3C2: 1 working day",
        "== header ==",
        "# Dana Reviewer on \"90 days\"",
    ] {
        assert!(shown.contains(want), "missing {want:?} in:\n{shown}");
    }
    let json: serde_json::Value = serde_json::from_str(&stdout(&xdiffy(&["show", &doc, "-f", "json"]))).unwrap();
    assert_eq!(json["stories"][0]["name"], "body");
}
