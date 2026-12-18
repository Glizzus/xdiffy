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
    assert_eq!(json["placeholders"]["added"][0]["tag"], "{{ b }}");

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
fn show_and_placeholders() {
    let a = fixture("show_a.xlsx", "{{ customer.name }");
    let a = a.to_str().unwrap();
    let shown = stdout(&xdiffy(&["show", a]));
    assert!(shown.contains("== sheet: Sheet1 (A1:B2) ==") && shown.contains("B2: \"{{ customer.name }\""), "{shown}");
    let ph = xdiffy(&["placeholders", a, "--exit-code"]);
    assert_eq!(ph.status.code(), Some(1));
    assert!(stdout(&ph).contains("! Sheet1!B2"));
    let json: serde_json::Value = serde_json::from_str(&stdout(&xdiffy(&["show", a, "-f", "json"]))).unwrap();
    assert_eq!(json["sheets"][0]["cells"][0]["addr"], "A1");
}
