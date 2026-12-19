use std::io::{IsTerminal, Write};
use std::process::ExitCode;
use xdiffy::diff::{self, Options};
use xdiffy::model::Workbook;
use xdiffy::ooxml::{Format, sniff};
use xdiffy::render::{self, RenderOptions, show};

const HELP: &str = "\
xdiffy — a semantic, text-first diff for .xlsx workbooks and .docx documents

USAGE:
    xdiffy [diff] [OPTIONS] <OLD> <NEW>     Compare two workbooks or two documents
    xdiffy show [OPTIONS] <FILE>            Dump one file as stable text

    <OLD>/<NEW>/<FILE> may be a path, a git object like HEAD~1:path/to/file.xlsx,
    or /dev/null (an empty file, for added/deleted files).
    The format is told from what the file contains, not from its name.
    Called with git's 7 external-diff arguments, xdiffy acts as GIT_EXTERNAL_DIFF.

OPTIONS:
    -f, --format <text|markdown|json>   Output frontend [default: text]
    -s, --sheet <NAME>                  Only this sheet (repeatable; workbooks)
        --no-style                      Ignore formatting
        --no-layout                     Ignore widths, merges, validations, names, page setup, ...
        --content-only                  Shorthand for --no-style --no-layout
        --cached-values                 Also compare/show cached formula results (workbooks)
        --no-align                      Compare cell-by-cell; don't detect inserted rows/columns
                                        (workbooks)
        --stat                          Summary only
        --max-changes <N>               Max lines per sheet or document section (0 = unlimited)
                                        [default: 0 for text/json, 150 for markdown]
        --max-cell-chars <N>            Clip long cell values and paragraphs (0 = never)
                                        [default: 200]
        --label <NAME>                  Name shown in the header instead of the two paths
        --color <auto|always|never>     [default: auto]
        --exit-code                     Exit 1 if the files differ (like git diff)
    -q, --quiet                         No output; implies --exit-code
    -h, --help                          Show this help
    -V, --version                       Show version

EXIT STATUS:
    0 no differences (or differences without --exit-code), 1 differences, 2 error

GIT INTEGRATION:
    echo '*.xlsx diff=xlsx' >> .gitattributes
    git config diff.xlsx.textconv 'xdiffy show'      # readable `git diff` / `git log -p`
    xdiffy HEAD:template.xlsx template.xlsx          # semantic diff of uncommitted edits
    (the same works for *.docx)
";

#[derive(Default)]
struct Cli {
    command: String,
    files: Vec<String>,
    format: String,
    color: String,
    quiet: bool,
    exit_code: bool,
    max_changes: Option<usize>,
    label: Option<String>,
    render: RenderOptions,
    diff: Options,
}

fn parse_args(args: Vec<String>) -> Result<Cli, String> {
    let mut cli = Cli { format: "text".into(), color: "auto".into(), ..Default::default() };
    let mut it = args.into_iter().peekable();
    if let Some(first) = it.peek()
        && matches!(first.as_str(), "diff" | "show")
    {
        cli.command = it.next().unwrap();
    }
    let mut positional_only = false;
    while let Some(arg) = it.next() {
        if positional_only || !arg.starts_with('-') || arg == "-" {
            cli.files.push(arg);
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let mut value =
            |name: &str| -> Result<String, String> { inline.clone().or_else(|| it.next()).ok_or_else(|| format!("{name} needs a value")) };
        match flag.as_str() {
            "--" => positional_only = true,
            "-h" | "--help" => cli.command = "help".into(),
            "-V" | "--version" => cli.command = "version".into(),
            "-f" | "--format" => {
                cli.format = match value("--format")?.as_str() {
                    "text" | "txt" => "text",
                    "markdown" | "md" | "github" => "markdown",
                    "json" => "json",
                    other => return Err(format!("unknown format '{other}' (expected text, markdown or json)")),
                }
                .into()
            }
            "-s" | "--sheet" => cli.diff.sheets.push(value("--sheet")?),
            "--no-style" | "--no-styles" => cli.diff.styles = false,
            "--no-layout" => cli.diff.layout = false,
            "--content-only" => {
                cli.diff.styles = false;
                cli.diff.layout = false;
            }
            "--cached-values" => cli.diff.cached_values = true,
            "--no-align" => cli.diff.align = false,
            "--stat" => cli.render.stat = true,
            "--max-changes" => cli.max_changes = Some(value("--max-changes")?.parse().map_err(|_| "--max-changes needs a number")?),
            "--max-cell-chars" => {
                cli.render.max_cell_chars = value("--max-cell-chars")?.parse().map_err(|_| "--max-cell-chars needs a number")?
            }
            "--label" => cli.label = Some(value("--label")?),
            "--color" | "--colour" => cli.color = value("--color")?,
            "--exit-code" => cli.exit_code = true,
            "-q" | "--quiet" => {
                cli.quiet = true;
                cli.exit_code = true;
            }
            other => return Err(format!("unknown option '{other}' (see --help)")),
        }
    }
    Ok(cli)
}

/// The bytes of a workbook given as a path, `/dev/null`, or a `REV:path` git object.
fn load_bytes(spec: &str) -> Result<Vec<u8>, String> {
    if spec == "/dev/null" || spec == "nul" || spec == "NUL" {
        return Ok(Vec::new());
    }
    match std::fs::read(spec) {
        Ok(b) => Ok(b),
        Err(e) => {
            let is_git_spec = spec.split_once(':').is_some_and(|(rev, path)| rev.len() > 1 && !path.is_empty());
            if !is_git_spec {
                return Err(format!("{spec}: {e}"));
            }
            let out = std::process::Command::new("git")
                .args(["show", spec])
                .output()
                .map_err(|ge| format!("{spec}: {e}; and could not run git: {ge}"))?;
            if !out.status.success() {
                return Err(format!("{spec}: not a file, and `git show` failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
            }
            Ok(out.stdout)
        }
    }
}

/// Is this a document rather than a workbook? What the archive holds decides;
/// for something that is neither, the name is all there is to go by.
fn is_document(spec: &str, bytes: &[u8]) -> Option<bool> {
    match sniff(bytes) {
        Some(f) => Some(f == Format::Docx),
        None if bytes.is_empty() => None,
        None => {
            let lower = spec.to_ascii_lowercase();
            Some([".docx", ".docm", ".dotx", ".dotm"].iter().any(|ext| lower.ends_with(ext)))
        }
    }
}

/// A --sheet name that matches nothing is almost certainly a typo; failing
/// beats reporting "no differences".
fn check_sheet_names(wanted: &[String], books: &[&Workbook]) -> Result<(), String> {
    for name in wanted {
        if !books.iter().any(|b| b.sheets.iter().any(|s| &s.name == name)) {
            let mut known: Vec<&str> = books.iter().flat_map(|b| b.sheets.iter().map(|s| s.name.as_str())).collect();
            known.sort_unstable();
            known.dedup();
            return Err(format!("no sheet named '{name}' (sheets: {})", known.join(", ")));
        }
    }
    Ok(())
}

fn emit(s: &str) {
    let mut out = std::io::stdout().lock();
    // A closed pipe (e.g. `| head`) is not an error worth reporting.
    let _ = out.write_all(s.as_bytes());
    if !s.ends_with('\n') {
        let _ = out.write_all(b"\n");
    }
    let _ = out.flush();
}

fn run() -> Result<ExitCode, String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();

    // git external diff: path old-file old-hex old-mode new-file new-hex new-mode
    let mut git_label: Option<String> = None;
    if args.len() == 7 && !args.iter().any(|a| a.starts_with('-')) && args[3].chars().all(|c| c.is_ascii_digit() || c == '.') {
        git_label = Some(args[0].clone());
        args = vec![args[1].clone(), args[4].clone()];
    }

    let mut cli = parse_args(args)?;
    match cli.command.as_str() {
        "help" => {
            emit(HELP);
            return Ok(ExitCode::SUCCESS);
        }
        "version" => {
            emit(&format!("xdiffy {}", env!("CARGO_PKG_VERSION")));
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }
    cli.render.color = match cli.color.as_str() {
        "always" => true,
        "never" => false,
        "auto" => std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none(),
        other => return Err(format!("unknown --color value '{other}'")),
    };

    if cli.command == "show" {
        let [file] = cli.files.as_slice() else {
            return Err(format!("`xdiffy {}` takes exactly one file (see --help)", cli.command));
        };
        let bytes = load_bytes(file)?;
        if is_document(file, &bytes) == Some(true) {
            if !cli.diff.sheets.is_empty() {
                return Err("--sheet applies to workbooks, and this is a document".into());
            }
            let doc = xdiffy::docx::read(&bytes).map_err(|e| format!("{file}: {e}"))?;
            let o = show::ShowOptions { styles: cli.diff.styles, layout: cli.diff.layout, cached_values: false, sheets: vec![] };
            emit(&if cli.format == "json" { render::doc::show_json(&doc, &o) } else { render::doc::show_text(&doc, &o) });
            return Ok(ExitCode::SUCCESS);
        }
        let wb = xdiffy::xlsx::read(&bytes).map_err(|e| format!("{file}: {e}"))?;
        check_sheet_names(&cli.diff.sheets, &[&wb])?;
        let o = show::ShowOptions {
            styles: cli.diff.styles,
            layout: cli.diff.layout,
            cached_values: cli.diff.cached_values,
            sheets: cli.diff.sheets.clone(),
        };
        emit(&if cli.format == "json" { show::json(&wb, &o) } else { show::text(&wb, &o) });
        return Ok(ExitCode::SUCCESS);
    }

    let [old, new] = cli.files.as_slice() else {
        if cli.files.is_empty() {
            emit(HELP);
            return Ok(ExitCode::from(2));
        }
        return Err("expected two workbooks to compare: xdiffy <OLD> <NEW> (see --help)".into());
    };

    // Fetch both files, side by side unless they are small local files (a
    // thread would take longer than reading them; `git show` always takes a while).
    let small = |spec: &str| std::fs::metadata(spec).is_ok_and(|m| m.len() < 64 * 1024);
    let (a, b) = if small(old) && small(new) {
        (load_bytes(old), load_bytes(new))
    } else {
        std::thread::scope(|s| {
            let h = s.spawn(|| load_bytes(old));
            let b = load_bytes(new);
            (h.join().unwrap_or_else(|_| Err("reader panicked".into())), b)
        })
    };
    let a = a?;
    let b = match b {
        Ok(b) => b,
        Err(e) => {
            // Problems with the old file are reported first, as if read in order.
            xdiffy::xlsx::read(&a).map_err(|e| format!("{old}: {e}"))?;
            return Err(e);
        }
    };
    let (old_label, new_label) = match git_label.as_ref().or(cli.label.as_ref()) {
        Some(l) => (format!("a/{l}"), format!("b/{l}")),
        None => (old.clone(), new.clone()),
    };

    // An empty side (/dev/null) is whatever the other side is.
    let documents = match (is_document(old, &a), is_document(new, &b)) {
        (Some(x), Some(y)) if x != y => {
            let kind = |doc: bool| if doc { "a document" } else { "a workbook" };
            return Err(format!("cannot compare {} with {}: {old} is {}, {new} is {}", kind(x), kind(y), kind(x), kind(y)));
        }
        (x, y) => x.or(y).unwrap_or(false),
    };
    if documents {
        if !cli.diff.sheets.is_empty() {
            return Err("--sheet applies to workbooks, and these are documents".into());
        }
        let (da, db) = xdiffy::docx::read_pair(&a, &b);
        let da = da.map_err(|e| format!("{old}: {e}"))?;
        let db = db.map_err(|e| format!("{new}: {e}"))?;
        let d = diff::doc::diff(&da, &db, &old_label, &new_label, &cli.diff);
        if !cli.quiet {
            cli.render.max_changes = cli.max_changes.unwrap_or(if cli.format == "markdown" { 150 } else { 0 });
            emit(&match cli.format.as_str() {
                "json" => render::doc::json(&d),
                "markdown" => render::doc::markdown(&d, &cli.render),
                _ => render::doc::text(&d, &cli.render),
            });
        }
        return Ok(if cli.exit_code && !d.identical { ExitCode::from(1) } else { ExitCode::SUCCESS });
    }

    let (wa, wb) = xdiffy::xlsx::read_pair(&a, &b);
    let (wa, wb) = (wa.map_err(|e| format!("{old}: {e}")), wb.map_err(|e| format!("{new}: {e}")));
    let (wa, wb) = (wa?, wb?);
    check_sheet_names(&cli.diff.sheets, &[&wa, &wb])?;
    let d = diff::diff(&wa, &wb, &old_label, &new_label, &cli.diff);

    if !cli.quiet {
        cli.render.max_changes = cli.max_changes.unwrap_or(if cli.format == "markdown" { 150 } else { 0 });
        let out = match cli.format.as_str() {
            "json" => render::json(&d),
            "markdown" => render::markdown::render(&d, &cli.render),
            _ => render::text::render(&d, &cli.render),
        };
        emit(&out);
    }
    let code = if cli.exit_code && !d.identical { ExitCode::from(1) } else { ExitCode::SUCCESS };
    // The process is about to exit: freeing millions of cells one by one would only delay that.
    std::mem::forget((wa, wb, d, a, b));
    Ok(code)
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("xdiffy: {e}");
            ExitCode::from(2)
        }
    }
}
