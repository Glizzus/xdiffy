//! Single-workbook views: a stable, line-oriented dump (also usable as a git
//! `textconv` driver).

use crate::a1::{cell_name, col_name};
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
    for (what, value) in [
        ("freeze panes", s.freeze.clone()),
        ("tab color", s.tab_color.clone()),
        ("sheet protection", s.protected.then(|| "protected".to_string())),
        ("autofilter", s.auto_filter.map(|r| r.to_string())),
        ("page setup", s.page_setup.clone()),
    ] {
        v.extend(value.map(|value| (what.to_string(), value)));
    }
    v.extend(s.merges.iter().map(|r| ("merge".into(), r.to_string())));
    for c in &s.cols {
        let label = if c.min == c.max { col_name(c.min) } else { format!("{}:{}", col_name(c.min), col_name(c.max)) };
        v.extend(c.width.map(|w| (format!("column width {label}"), dim_str(w))));
        v.extend(c.hidden.then(|| (format!("column {label}"), "hidden".into())));
    }
    for (r, p) in &s.rows {
        v.extend(p.height.map(|h| (format!("row height {r}"), dim_str(h))));
        v.extend(p.hidden.then(|| (format!("row {r}"), "hidden".into())));
    }
    v.extend(s.cond_formats.iter().map(|r| (format!("conditional format {}", r.sqref), r.describe())));
    v.extend(s.validations.iter().map(|r| (format!("validation {}", r.sqref), r.describe())));
    v.extend(s.hyperlinks.iter().map(|(r, t)| (format!("hyperlink {r}"), t.clone())));
    v.extend(s.comments.iter().map(|(p, t)| (format!("comment {}", cell_name(p.0, p.1)), quote(t))));
    v.extend(s.tables.iter().map(|(n, r)| (format!("table {n}"), r.to_string())));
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

/// The cells worth a line, as (address, literal content, style description).
fn shown_cells<'a>(
    wb: &'a Workbook,
    s: &'a Sheet,
    o: &'a ShowOptions,
    briefs: &'a [String],
) -> impl Iterator<Item = (String, String, &'a str)> {
    s.cells.iter().filter_map(move |c| {
        let lit = cell_literal(c, wb, o.cached_values);
        let style = briefs.get(c.style as usize).map(String::as_str).unwrap_or("");
        (!lit.is_empty() || !style.is_empty()).then(|| (cell_name(c.row, c.col), lit, style))
    })
}

pub fn text(wb: &Workbook, o: &ShowOptions) -> String {
    let mut out = String::new();
    let briefs = style_briefs(wb, o);
    for s in wanted(wb, o) {
        let used = s.used_range().map(|r| r.to_string()).unwrap_or_else(|| "empty".into());
        let state = if s.state == "visible" || s.state.is_empty() { String::new() } else { format!(" [{}]", s.state) };
        let _ = writeln!(out, "== sheet: {}{state} ({used}) ==", s.name);
        for (addr, lit, style) in shown_cells(wb, s, o, &briefs) {
            let _ = write!(out, "{addr}: {lit}");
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
            let cells: Vec<J> = shown_cells(wb, s, o, &briefs)
                .map(|(addr, lit, style)| {
                    let mut m = serde_json::Map::new();
                    m.insert("addr".into(), json!(addr));
                    if !lit.is_empty() {
                        m.insert("value".into(), json!(lit));
                    }
                    if !style.is_empty() {
                        m.insert("format".into(), json!(style));
                    }
                    J::Object(m)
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
