//! Output frontends. Every frontend consumes the same `WorkbookDiff`.

pub mod doc;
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

/// Lines one sheet section may still show (`--max-changes`), and how many did not fit.
struct Budget {
    left: usize,
    hidden: usize,
}

impl Budget {
    fn new(max_changes: usize) -> Self {
        Budget { left: if max_changes == 0 { usize::MAX } else { max_changes }, hidden: 0 }
    }
    /// Is there room for one more line? Counts it either way.
    fn take(&mut self) -> bool {
        let fits = self.left > 0;
        if fits {
            self.left -= 1;
        } else {
            self.hidden += 1;
        }
        fits
    }
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// One-line human summary, e.g. `1 sheet modified · cells: 3 changed, 1 added`.
pub fn summary_line(s: &Summary) -> String {
    let mut parts: Vec<String> = Vec::new();
    // `label: ` and the non-zero counts, each between its prefix and suffix.
    let mut group = |label: &str, separator: &str, counts: &[(&str, usize, &str)]| {
        let shown: Vec<String> = counts.iter().filter(|c| c.1 > 0).map(|(pre, n, post)| format!("{pre}{n}{post}")).collect();
        if !shown.is_empty() {
            parts.push(format!("{label}: {}", shown.join(separator)));
        }
    };
    let sheets = [
        ("", s.sheets_modified, " modified"),
        ("", s.sheets_added, " added"),
        ("", s.sheets_removed, " removed"),
        ("", s.sheets_renamed, " renamed"),
    ];
    group(if sheets.iter().map(|c| c.1).sum::<usize>() == 1 { "sheet" } else { "sheets" }, ", ", &sheets);
    group("cells", ", ", &[("", s.cells_modified, " changed"), ("", s.cells_added, " added"), ("", s.cells_removed, " removed")]);
    group("rows", " ", &[("+", s.rows_inserted, ""), ("-", s.rows_deleted, "")]);
    group("columns", " ", &[("+", s.cols_inserted, ""), ("-", s.cols_deleted, "")]);
    for (label, n, word) in
        [("formatting", s.style_cells, "cell"), ("layout", s.layout_changes, "change"), ("workbook", s.workbook_changes, "change")]
    {
        if n > 0 {
            parts.push(format!("{label}: {}", plural(n, word)));
        }
    }
    if parts.is_empty() { "no differences".into() } else { parts.join(" · ") }
}

/// `max` chars of `s` (which has `n`) from char `start` on, marking cuts with `…`.
fn cut(s: &str, n: usize, start: usize, max: usize) -> String {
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

/// Clip `s` to `max` chars starting at char `start`, marking cuts with `…`.
pub fn clip(s: &str, start: usize, max: usize) -> String {
    let n = s.chars().count();
    if max == 0 || n <= max { s.to_string() } else { cut(s, n, start.min(n - max), max) }
}

/// Clip an old/new pair around the first point where they differ.
fn clip_pair(old: &str, new: &str, max: usize) -> (String, String) {
    let (n_old, n_new) = (old.chars().count(), new.chars().count());
    if max == 0 || (n_old <= max && n_new <= max) {
        return (old.to_string(), new.to_string());
    }
    let common = old.chars().zip(new.chars()).take_while(|(a, b)| a == b).count();
    let start = common.saturating_sub(max / 4);
    (cut(old, n_old, start, max), cut(new, n_new, start, max))
}

/// (common prefix, common suffix) lengths in bytes, on char boundaries.
fn common_affixes(a: &str, b: &str) -> (usize, usize) {
    let pre: usize = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum();
    let (ra, rb) = (&a[pre..], &b[pre..]);
    let suf: usize = ra.chars().rev().zip(rb.chars().rev()).take_while(|(x, y)| x == y).map(|(x, _)| x.len_utf8()).sum();
    (pre, suf)
}
