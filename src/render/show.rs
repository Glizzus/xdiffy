//! Single-workbook views: a stable, line-oriented dump (also usable as a git
//! `textconv` driver) and the template placeholder inventory.

use crate::a1::{cell_name, col_name};
use crate::diff::placeholders;
use crate::model::{Sheet, Workbook, cell_literal, dim_str, quote};
use serde_json::{Value as J, json};
use std::fmt::Write;

pub struct ShowOptions {
    pub styles: bool,
    pub layout: bool,
    pub cached_values: bool,
    pub sheets: Vec<String>,
}

fn wanted<'a>(wb: &'a Workbook, o: &'a ShowOptions) -> impl Iterator<Item = &'a Sheet> {
    wb.sheets.iter().filter(|s| o.sheets.is_empty() || o.sheets.contains(&s.name))
}

fn layout_lines(s: &Sheet) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = Vec::new();
    if let Some(f) = &s.freeze {
        v.push(("freeze panes".into(), f.clone()));
    }
    if let Some(c) = &s.tab_color {
        v.push(("tab color".into(), c.clone()));
    }
    if s.protected {
        v.push(("sheet protection".into(), "protected".into()));
    }
    if let Some(r) = &s.auto_filter {
        v.push(("autofilter".into(), r.to_string()));
    }
    if let Some(p) = &s.page_setup {
        v.push(("page setup".into(), p.clone()));
    }
    for r in &s.merges {
        v.push(("merge".into(), r.to_string()));
    }
    for c in &s.cols {
        let label = if c.min == c.max { col_name(c.min) } else { format!("{}:{}", col_name(c.min), col_name(c.max)) };
        if let Some(w) = c.width {
            v.push((format!("column width {label}"), dim_str(w)));
        }
        if c.hidden {
            v.push((format!("column {label}"), "hidden".into()));
        }
    }
    for (r, p) in &s.rows {
        if let Some(h) = p.height {
            v.push((format!("row height {r}"), dim_str(h)));
        }
        if p.hidden {
            v.push((format!("row {r}"), "hidden".into()));
        }
    }
    for r in &s.cond_formats {
        v.push((format!("conditional format {}", r.sqref), r.describe()));
    }
    for r in &s.validations {
        v.push((format!("validation {}", r.sqref), r.describe()));
    }
    for (r, t) in &s.hyperlinks {
        v.push((format!("hyperlink {r}"), t.clone()));
    }
    for (p, t) in &s.comments {
        v.push((format!("comment {}", cell_name(p.0, p.1)), quote(t)));
    }
    for (n, r) in &s.tables {
        v.push((format!("table {n}"), r.to_string()));
    }
    v
}

/// Per style index: how it differs from the workbook's default style.
fn style_briefs(wb: &Workbook, o: &ShowOptions) -> Vec<String> {
    if !o.styles {
        return Vec::new();
    }
    let base = wb.style(0);
    wb.styles.iter().map(|s| s.brief(base)).collect()
}

pub fn text(wb: &Workbook, o: &ShowOptions) -> String {
    let mut out = String::new();
    let briefs = style_briefs(wb, o);
    for s in wanted(wb, o) {
        let used = s.used_range().map(|r| r.to_string()).unwrap_or_else(|| "empty".into());
        let state = if s.state == "visible" || s.state.is_empty() { String::new() } else { format!(" [{}]", s.state) };
        let _ = writeln!(out, "== sheet: {}{state} ({used}) ==", s.name);
        for c in &s.cells {
            let lit = cell_literal(c, wb, o.cached_values);
            let style = briefs.get(c.style as usize).map(String::as_str).unwrap_or("");
            if lit.is_empty() && style.is_empty() {
                continue;
            }
            let _ = write!(out, "{}: {lit}", cell_name(c.row, c.col));
            if !style.is_empty() {
                let _ = write!(out, "{}{{{style}}}", if lit.is_empty() { "" } else { "  " });
            }
            out.push('\n');
        }
        if o.layout {
            for (k, v) in layout_lines(s) {
                let _ = writeln!(out, "# {k}: {v}");
            }
        }
        out.push('\n');
    }
    if o.layout && o.sheets.is_empty() {
        for (k, v) in &wb.defined_names {
            let _ = writeln!(out, "# defined name {k}: {v}");
        }
        for (path, (hash, size)) in &wb.parts {
            let _ = writeln!(out, "# embedded {path}: {size} bytes, {hash:016x}");
        }
    }
    out
}

pub fn json(wb: &Workbook, o: &ShowOptions) -> String {
    let briefs = style_briefs(wb, o);
    let sheets: Vec<J> = wanted(wb, o)
        .map(|s| {
            let cells: Vec<J> = s
                .cells
                .iter()
                .filter_map(|c| {
                    let lit = cell_literal(c, wb, o.cached_values);
                    let style = briefs.get(c.style as usize).map(String::as_str).unwrap_or("");
                    if lit.is_empty() && style.is_empty() {
                        return None;
                    }
                    let mut m = serde_json::Map::new();
                    m.insert("addr".into(), json!(cell_name(c.row, c.col)));
                    if !lit.is_empty() {
                        m.insert("value".into(), json!(lit));
                    }
                    if !style.is_empty() {
                        m.insert("format".into(), json!(style));
                    }
                    Some(J::Object(m))
                })
                .collect();
            let layout: Vec<J> =
                if o.layout { layout_lines(s).into_iter().map(|(k, v)| json!({"what": k, "value": v})).collect() } else { vec![] };
            json!({
                "name": s.name,
                "state": s.state,
                "used_range": s.used_range().map(|r| r.to_string()),
                "cells": cells,
                "layout": layout,
            })
        })
        .collect();
    serde_json::to_string_pretty(&json!({ "sheets": sheets, "defined_names": wb.defined_names })).unwrap_or_default()
}

/// Template tag inventory. Returns (output, has_problems).
pub fn placeholder_report(wb: &Workbook, sheets: &[String], as_json: bool) -> (String, bool) {
    let (tags, problems) = placeholders(wb, sheets);
    if as_json {
        let v = json!({
            "placeholders": tags.iter().map(|(t, cells)| json!({"tag": t, "cells": cells})).collect::<Vec<_>>(),
            "problems": problems.iter().map(|(loc, text, p)| json!({"cell": loc, "text": text, "problem": p})).collect::<Vec<_>>(),
        });
        return (serde_json::to_string_pretty(&v).unwrap_or_default(), !problems.is_empty());
    }
    let mut out = String::new();
    for (t, cells) in &tags {
        let _ = writeln!(out, "{t}\t{}", cells.join(", "));
    }
    for (loc, text, p) in &problems {
        let _ = writeln!(out, "! {loc}: {p}: {}", quote(text));
    }
    if tags.is_empty() && problems.is_empty() {
        out.push_str("no template placeholders found\n");
    }
    (out, !problems.is_empty())
}
