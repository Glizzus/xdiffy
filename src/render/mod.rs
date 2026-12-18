//! Output frontends. Every frontend consumes the same `WorkbookDiff`.

pub mod markdown;
pub mod show;
pub mod text;

use crate::diff::{Summary, WorkbookDiff};

#[derive(Clone, Debug)]
pub struct RenderOptions {
    pub color: bool,
    /// Max change lines per sheet section (0 = unlimited).
    pub max_changes: usize,
    /// Max characters shown per cell value (0 = unlimited).
    pub max_cell_chars: usize,
    /// Only the header and summary.
    pub stat: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        RenderOptions { color: false, max_changes: 0, max_cell_chars: 200, stat: false }
    }
}

pub fn json(d: &WorkbookDiff) -> String {
    serde_json::to_string_pretty(d).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// One-line human summary, e.g. `1 sheet modified · cells: 3 changed, 1 added`.
pub fn summary_line(s: &Summary) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut sheets = Vec::new();
    for (n, w) in [(s.sheets_modified, "modified"), (s.sheets_added, "added"), (s.sheets_removed, "removed"), (s.sheets_renamed, "renamed")]
    {
        if n > 0 {
            sheets.push(format!("{n} {w}"));
        }
    }
    if !sheets.is_empty() {
        let total = s.sheets_modified + s.sheets_added + s.sheets_removed + s.sheets_renamed;
        parts.push(format!("{}: {}", if total == 1 { "sheet" } else { "sheets" }, sheets.join(", ")));
    }
    let mut cells = Vec::new();
    for (n, w) in [(s.cells_modified, "changed"), (s.cells_added, "added"), (s.cells_removed, "removed")] {
        if n > 0 {
            cells.push(format!("{n} {w}"));
        }
    }
    if !cells.is_empty() {
        parts.push(format!("cells: {}", cells.join(", ")));
    }
    let pm = |label: &str, plus: usize, minus: usize, parts: &mut Vec<String>| {
        if plus + minus > 0 {
            let mut v = Vec::new();
            if plus > 0 {
                v.push(format!("+{plus}"));
            }
            if minus > 0 {
                v.push(format!("-{minus}"));
            }
            parts.push(format!("{label}: {}", v.join(" ")));
        }
    };
    pm("rows", s.rows_inserted, s.rows_deleted, &mut parts);
    pm("columns", s.cols_inserted, s.cols_deleted, &mut parts);
    if s.style_cells > 0 {
        parts.push(format!("formatting: {}", plural(s.style_cells, "cell")));
    }
    if s.layout_changes > 0 {
        parts.push(format!("layout: {}", plural(s.layout_changes, "change")));
    }
    if s.workbook_changes > 0 {
        parts.push(format!("workbook: {}", plural(s.workbook_changes, "change")));
    }
    pm("placeholders", s.placeholders_added, s.placeholders_removed, &mut parts);
    if parts.is_empty() { "no differences".into() } else { parts.join(" · ") }
}

/// Clip `s` to `max` chars starting at char `start`, marking cuts with `…`.
pub fn clip(s: &str, start: usize, max: usize) -> String {
    let n = s.chars().count();
    if max == 0 || n <= max {
        return s.to_string();
    }
    let start = start.min(n.saturating_sub(max));
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(s.chars().skip(start).take(max));
    if start + max < n {
        out.push('…');
    }
    out
}

/// Clip an old/new pair around the first point where they differ.
pub fn clip_pair(old: &str, new: &str, max: usize) -> (String, String) {
    if max == 0 || (old.chars().count() <= max && new.chars().count() <= max) {
        return (old.to_string(), new.to_string());
    }
    let common = old.chars().zip(new.chars()).take_while(|(a, b)| a == b).count();
    let start = common.saturating_sub(max / 4);
    let cut = |s: &str| {
        let n = s.chars().count();
        let mut out = String::new();
        if start > 0 {
            out.push('…');
        }
        out.extend(s.chars().skip(start).take(max));
        if start + max < n {
            out.push('…');
        }
        out
    };
    (cut(old), cut(new))
}

/// (common prefix, common suffix) lengths in bytes, on char boundaries.
pub fn common_affixes(a: &str, b: &str) -> (usize, usize) {
    let pre: usize = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum();
    let (ra, rb) = (&a[pre..], &b[pre..]);
    let suf: usize = ra.chars().rev().zip(rb.chars().rev()).take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum();
    (pre, suf)
}
