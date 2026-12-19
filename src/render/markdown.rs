//! GitHub-flavoured Markdown frontend, meant for PR comments.

use super::{Budget, RenderOptions, clip, clip_pair, plural, summary_line};
use crate::diff::{Change, Kind, SheetDiff, SheetStatus, WorkbookDiff};
use std::fmt::Write;

/// GitHub rejects comments above 65536 characters.
const MAX_COMMENT: usize = 60_000;

/// Inline code span, fenced with more backticks than the text contains.
fn code(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let (mut longest, mut run) = (0, 0);
    for ch in s.chars() {
        run = if ch == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    if longest == 0 {
        return format!("`{s}`");
    }
    let fence = "`".repeat(longest + 1);
    format!("{fence} {s} {fence}")
}

/// Code span inside a table cell, where `|` must be escaped.
fn tcode(s: &str) -> String {
    code(&s.replace('|', "\\|"))
}

fn icon(k: Kind) -> &'static str {
    match k {
        Kind::Added => "➕",
        Kind::Removed => "➖",
        Kind::Modified => "✏️",
    }
}

fn change_item(c: &Change, max: usize) -> String {
    let mut item = format!("- {} {}", icon(c.kind), c.what);
    if !c.key.is_empty() {
        let _ = write!(item, " {}", code(&c.key));
    }
    match (&c.old, &c.new) {
        (Some(o), Some(n)) => {
            let (o, n) = clip_pair(o, n, max);
            let _ = write!(item, ": {} → {}", code(&o), code(&n));
        }
        (Some(v), None) | (None, Some(v)) => {
            let _ = write!(item, ": {}", code(&clip(v, 0, max)));
        }
        (None, None) => {}
    }
    if let Some(n) = &c.note {
        let _ = write!(item, " — ⚠️ _{}_", esc(n));
    }
    item
}

fn sheet_summary(s: &SheetDiff) -> String {
    let mut parts = Vec::new();
    if !s.cells.is_empty() {
        parts.push(plural(s.cells.len(), "cell"));
    }
    if !s.lines.is_empty() {
        parts.push(plural(s.lines.len(), "row/column block"));
    }
    let styled: usize = s.styles.iter().map(|x| x.cells).sum();
    if styled > 0 {
        parts.push(format!("{styled} formatted"));
    }
    if !s.layout.is_empty() {
        parts.push(format!("{} layout", s.layout.len()));
    }
    let status = match s.status {
        SheetStatus::Added => " (sheet added)".to_string(),
        SheetStatus::Removed => " (sheet removed)".to_string(),
        SheetStatus::Renamed => format!(" (renamed from <i>{}</i>)", esc(s.old_name.as_deref().unwrap_or("?"))),
        SheetStatus::Modified => String::new(),
    };
    format!("<b>{}</b>{status} — {}", esc(&s.name), if parts.is_empty() { "no content changes".into() } else { parts.join(", ") })
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn render_once(d: &WorkbookDiff, o: &RenderOptions, max_changes: usize) -> String {
    let mut out = String::new();
    let title = match (d.old.strip_prefix("a/"), d.new.strip_prefix("b/")) {
        (Some(a), Some(b)) if a == b => code(a),
        _ if d.old == d.new => code(&d.new),
        _ => format!("{} → {}", code(&d.old), code(&d.new)),
    };
    let _ = writeln!(out, "### 📊 Spreadsheet diff: {title}\n");
    let _ = writeln!(out, "**{}**", summary_line(&d.summary));
    if o.stat {
        return out;
    }
    if !d.workbook.is_empty() {
        let _ = writeln!(out, "\n**Workbook**\n");
        for c in &d.workbook {
            let _ = writeln!(out, "{}", change_item(c, o.max_cell_chars));
        }
    }

    for s in &d.sheets {
        let _ = writeln!(out, "\n<details open>\n<summary>{}</summary>\n", sheet_summary(s));
        let mut budget = Budget::new(max_changes);

        let mut structure = Vec::new();
        for (label, list) in [
            ("Rows deleted (old numbering)", &s.rows_deleted),
            ("Rows inserted", &s.rows_inserted),
            ("Columns deleted (old lettering)", &s.cols_deleted),
            ("Columns inserted", &s.cols_inserted),
        ] {
            if !list.is_empty() {
                structure.push(format!("{label}: {}", code(&list.join(", "))));
            }
        }
        if !structure.is_empty() {
            let _ = writeln!(out, "{}\n", structure.join(" · "));
        }

        if !s.lines.is_empty() || !s.cells.is_empty() {
            let _ = writeln!(out, "| | Cell | Before | After |\n|:-:|:--|:--|:--|");
            for l in &s.lines {
                if !budget.take() {
                    continue;
                }
                let cells: Vec<String> =
                    l.cells.iter().map(|c| format!("{} {}", c.addr, tcode(&clip(&c.value, 0, o.max_cell_chars)))).collect();
                let body = cells.join("<br>");
                let (before, after) = if l.kind == Kind::Removed { (body, String::new()) } else { (String::new(), body) };
                let _ = writeln!(out, "| {} | {} {} | {before} | {after} |", icon(l.kind), l.axis, l.label);
            }
            for c in &s.cells {
                if !budget.take() {
                    continue;
                }
                let addr = match &c.old_addr {
                    Some(old) => format!("{} <sub>was {old}</sub>", tcode(&c.addr)),
                    None => tcode(&c.addr),
                };
                let alone = |v: &Option<String>| v.as_deref().map(|v| clip(v, 0, o.max_cell_chars)).unwrap_or_default();
                let (old, new) = match (&c.old, &c.new) {
                    (Some(a), Some(b)) => clip_pair(a, b, o.max_cell_chars),
                    (a, b) => (alone(a), alone(b)),
                };
                let note = c.note.as_ref().map(|n| format!("<br>⚠️ <i>{}</i>", esc(n))).unwrap_or_default();
                let _ = writeln!(out, "| {} | {addr} | {} | {}{note} |", icon(c.kind), tcode(&old), tcode(&new));
            }
            out.push('\n');
        }

        if !s.styles.is_empty() {
            let _ = writeln!(out, "**Formatting**\n\n| Range | Change |\n|:--|:--|");
            for st in &s.styles {
                if !budget.take() {
                    continue;
                }
                let mut ranges = st.ranges.iter().take(8).map(|r| tcode(r)).collect::<Vec<_>>().join(", ");
                if st.ranges.len() > 8 {
                    let _ = write!(ranges, ", … ({} cells)", st.cells);
                }
                let props: Vec<String> = st.changes.iter().map(|p| format!("{}: {} → {}", p.prop, tcode(&p.old), tcode(&p.new))).collect();
                let _ = writeln!(out, "| {ranges} | {} |", props.join("<br>"));
            }
            out.push('\n');
        }

        if !s.layout.is_empty() {
            let _ = writeln!(out, "**Layout**\n");
            for c in &s.layout {
                if budget.take() {
                    let _ = writeln!(out, "{}", change_item(c, o.max_cell_chars));
                }
            }
            out.push('\n');
        }
        if budget.hidden > 0 {
            let _ = writeln!(out, "_… {} more changes not shown. Run `xdiffy` locally for the full diff._\n", budget.hidden);
        }
        let _ = writeln!(out, "</details>");
    }
    out
}

pub fn render(d: &WorkbookDiff, o: &RenderOptions) -> String {
    if d.identical {
        return format!("### 📊 Spreadsheet diff: {}\n\nNo visible differences.\n", code(d.new.strip_prefix("b/").unwrap_or(&d.new)));
    }
    // Shrink the per-sheet budget until the comment fits GitHub's size limit.
    let mut budget = o.max_changes;
    loop {
        let s = render_once(d, o, budget);
        if s.len() <= MAX_COMMENT || budget == 1 {
            if s.len() > MAX_COMMENT {
                // Still too long (very many sheets): keep whole sheet sections only.
                let mut cut = MAX_COMMENT;
                while !s.is_char_boundary(cut) {
                    cut -= 1;
                }
                let end = s[..cut].rfind("</details>\n").map(|i| i + "</details>\n".len()).unwrap_or(0);
                let dropped = s[end..].matches("<details open>").count();
                return format!("{}\n_… {dropped} more sheets not shown. Run `xdiffy` locally for the full diff._\n", &s[..end]);
            }
            return s;
        }
        budget = if budget == 0 { 400 } else { (budget / 2).max(1) };
    }
}
