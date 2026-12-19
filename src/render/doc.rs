//! Frontends for document diffs and single-document views. They mirror the
//! workbook frontends: same header, same markers, same options.

use super::show::ShowOptions;
use super::{RenderOptions, clip};
use crate::diff::doc::{DocChange, DocDiff, DocKind, DocSummary, Hunk, Item};
use crate::doc_model::{Block, CharFmt, Document, List, ParaFmt, Paragraph, Tracked};
use crate::model::quote;
use crate::textdiff::{Op, Segment};
use serde_json::{Value as J, json};
use std::fmt::Write;

fn tracked(t: &Tracked) -> String {
    let mut parts = Vec::new();
    for (n, one, many) in [
        (t.insertions, "insertion", "insertions"),
        (t.deletions, "deletion", "deletions"),
        (t.moves, "move", "moves"),
        (t.formatting, "formatting change", "formatting changes"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {}", if n == 1 { one } else { many }));
        }
    }
    if parts.is_empty() { "0".into() } else { format!("{} ({})", t.total(), parts.join(", ")) }
}

/// One-line human summary, e.g. `paragraphs: 2 changed, 1 added · formatting: 1 change`.
pub fn summary_line(s: &DocSummary) -> String {
    let mut parts: Vec<String> = Vec::new();
    let listed = |label: &str, counts: &[(usize, &str)], parts: &mut Vec<String>| {
        let v: Vec<String> = counts.iter().filter(|(n, _)| *n > 0).map(|(n, w)| format!("{n} {w}")).collect();
        if !v.is_empty() {
            parts.push(format!("{label}: {}", v.join(", ")));
        }
    };
    let signed = |label: &str, plus: usize, minus: usize, parts: &mut Vec<String>| {
        let v: Vec<String> = [(plus, '+'), (minus, '-')].iter().filter(|(n, _)| *n > 0).map(|(n, sign)| format!("{sign}{n}")).collect();
        if !v.is_empty() {
            parts.push(format!("{label}: {}", v.join(" ")));
        }
    };
    let counted = |label: &str, n: usize, parts: &mut Vec<String>| {
        if n > 0 {
            parts.push(format!("{label}: {n} change{}", if n == 1 { "" } else { "s" }));
        }
    };
    listed(
        "paragraphs",
        &[
            (s.paragraphs_changed, "changed"),
            (s.paragraphs_added, "added"),
            (s.paragraphs_removed, "removed"),
            (s.paragraphs_moved, "moved"),
        ],
        &mut parts,
    );
    listed("tables", &[(s.tables_added, "added"), (s.tables_removed, "removed"), (s.tables_moved, "moved")], &mut parts);
    listed("table cells", &[(s.cells_changed, "changed")], &mut parts);
    signed("table rows", s.rows_added, s.rows_removed, &mut parts);
    signed("table columns", s.columns_added, s.columns_removed, &mut parts);
    listed("images", &[(s.images_changed, "changed"), (s.images_added, "added"), (s.images_removed, "removed")], &mut parts);
    counted("formatting", s.format_changes, &mut parts);
    counted("styles", s.style_changes, &mut parts);
    counted("page setup", s.page_changes, &mut parts);
    if parts.is_empty() {
        parts.push("no differences".into());
    }
    if s.tracked_old.total() + s.tracked_new.total() > 0 {
        parts.push(if s.tracked_old == s.tracked_new {
            format!("tracked changes pending: {}", tracked(&s.tracked_new))
        } else {
            format!("tracked changes pending: {} → {}", tracked(&s.tracked_old), tracked(&s.tracked_new))
        });
    }
    parts.join(" · ")
}

/// Line breaks and tabs inside a paragraph, spelled out so one paragraph stays one line.
fn flat(s: &str) -> String {
    s.replace('\n', "\\n").replace('\t', "\\t")
}

/// The first `n` characters, not ending inside a word when a blank is near.
fn head(s: &str, n: usize) -> &str {
    let cut = s.char_indices().nth(n).map_or(s.len(), |c| c.0);
    match s[..cut].rfind(char::is_whitespace) {
        Some(at) if cut < s.len() && cut - at <= 12 => &s[..at],
        _ => &s[..cut],
    }
}

fn tail(s: &str, n: usize) -> &str {
    let total = s.chars().count();
    let cut = s.char_indices().nth(total.saturating_sub(n)).map_or(s.len(), |c| c.0);
    match s[cut..].find(char::is_whitespace) {
        Some(at) if cut > 0 && at <= 12 => &s[cut + at + 1..],
        _ => &s[cut..],
    }
}

/// A word-level diff on one line. Unchanged text far from any change is
/// elided; `max` is the same budget that clips cell values.
fn inline(segments: &[Segment], max: usize, wrap: &dyn Fn(Op, &str) -> String) -> String {
    let context = max / 4;
    let mut out = String::new();
    for (k, s) in segments.iter().enumerate() {
        if s.op != Op::Equal {
            out.push_str(&wrap(s.op, &s.text));
            continue;
        }
        let (first, last) = (k == 0, k + 1 == segments.len());
        let n = s.text.chars().count();
        let text = if max == 0 || n <= context || (!first && !last && n <= 2 * context + 8) {
            s.text.clone()
        } else if first {
            format!("…{}", tail(&s.text, context))
        } else if last {
            format!("{}…", head(&s.text, context))
        } else {
            format!("{} … {}", head(&s.text, context), tail(&s.text, context))
        };
        out.push_str(&wrap(Op::Equal, &text));
    }
    out
}

fn props(c: &DocChange) -> String {
    c.props
        .iter()
        .map(|p| if c.item == Item::Page { format!("{} → {}", p.old, p.new) } else { format!("{} {} → {}", p.prop, p.old, p.new) })
        .collect::<Vec<_>>()
        .join("; ")
}

fn marker(k: DocKind) -> &'static str {
    match k {
        DocKind::Added => "+",
        DocKind::Removed => "-",
        DocKind::Modified | DocKind::Format => "~",
        DocKind::Moved => ">",
    }
}

struct Pen {
    on: bool,
}

impl Pen {
    fn paint(&self, code: &str, s: &str) -> String {
        if self.on { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
    }
}

fn change_text(pen: &Pen, c: &DocChange, max: usize) -> String {
    let code = match c.kind {
        DocKind::Added => "32",
        DocKind::Removed => "31",
        DocKind::Modified | DocKind::Format => "33",
        DocKind::Moved => "36",
    };
    let m = marker(c.kind);
    let was = || c.old_addr.as_deref().unwrap_or("?");
    match c.kind {
        DocKind::Format => {
            let what = c.quote.as_ref().map(|q| format!(" {}", quote(q))).unwrap_or_default();
            pen.paint(code, &format!("{m} format {}{what}: {}", c.addr, props(c)))
        }
        DocKind::Modified if !c.segments.is_empty() => {
            let body = inline(&c.segments, max, &|op, text| match op {
                Op::Equal => flat(text),
                Op::Delete => pen.paint("31", &format!("[-{}-]", flat(text))),
                Op::Insert => pen.paint("32", &format!("{{+{}+}}", flat(text))),
            });
            format!("{} {body}", pen.paint(code, &format!("{m} {}:", c.addr)))
        }
        DocKind::Modified => {
            let what = c.quote.as_ref().map(|q| format!(" {}", quote(q))).unwrap_or_default();
            pen.paint(code, &format!("{m} {}{what}: {}", c.addr, props(c)))
        }
        _ => {
            let text = c.text.as_deref().unwrap_or("");
            let mut lines = text.split('\n');
            let first = if c.item == Item::Table {
                lines.next().unwrap_or("").to_string()
            } else if text.is_empty() {
                "(empty paragraph)".to_string()
            } else {
                clip(&flat(text), 0, max)
            };
            let from = if c.kind == DocKind::Moved { format!(" (moved from {})", was()) } else { String::new() };
            let mut s = format!("{m} {}{from}: {first}", c.addr);
            if c.item == Item::Table {
                for row in lines {
                    let _ = write!(s, "\n    {}", clip(row, 0, max));
                }
            }
            pen.paint(code, &s)
        }
    }
}

pub fn text(d: &DocDiff, o: &RenderOptions) -> String {
    let pen = Pen { on: o.color };
    let mut out = String::new();
    let _ = writeln!(out, "{}", pen.paint("1", &format!("--- {}", d.old)));
    let _ = writeln!(out, "{}", pen.paint("1", &format!("+++ {}", d.new)));
    let _ = writeln!(out, "{}", summary_line(&d.summary));
    if o.stat {
        for h in &d.hunks {
            let _ = writeln!(out, "  {}: {} change{}", h.title(), h.changes.len(), if h.changes.len() == 1 { "" } else { "s" });
        }
        return out;
    }
    for h in &d.hunks {
        let _ = writeln!(out, "\n{}", pen.paint("1;36", &format!("@@ {} @@", h.title())));
        let shown = if o.max_changes == 0 { h.changes.len() } else { o.max_changes.min(h.changes.len()) };
        for c in &h.changes[..shown] {
            let _ = writeln!(out, "{}", change_text(&pen, c, o.max_cell_chars));
        }
        if shown < h.changes.len() {
            let _ = writeln!(out, "  … {} more changes not shown (raise --max-changes)", h.changes.len() - shown);
        }
    }
    out
}

pub fn json(d: &DocDiff) -> String {
    serde_json::to_string_pretty(d).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
}

// ---------------------------------------------------------------------------
// Markdown

/// GitHub rejects comments above 65536 characters.
const MAX_COMMENT: usize = 60_000;

/// Text that must come out as itself in GitHub Markdown.
fn md(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in flat(s).chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\\' | '`' | '*' | '_' | '[' | ']' | '~' | '|' | '#' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out
}

fn code(s: &str) -> String {
    let s = flat(s);
    if s.is_empty() {
        return "` `".into();
    }
    let longest = s.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    if longest == 0 {
        return format!("`{s}`");
    }
    let fence = "`".repeat(longest + 1);
    format!("{fence} {s} {fence}")
}

fn change_markdown(c: &DocChange, max: usize) -> String {
    let icon = match c.kind {
        DocKind::Added => "➕",
        DocKind::Removed => "➖",
        DocKind::Modified => "✏️",
        DocKind::Moved => "🔀",
        DocKind::Format => "🎨",
    };
    let listed = || {
        c.props
            .iter()
            .map(|p| {
                if c.item == Item::Page {
                    format!("{} → {}", code(&p.old), code(&p.new))
                } else {
                    format!("{} {} → {}", p.prop, code(&p.old), code(&p.new))
                }
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let what = c.quote.as_ref().map(|q| format!(" “{}”", md(q))).unwrap_or_default();
    let body = match c.kind {
        DocKind::Format => format!("formatting{what}: {}", listed()),
        DocKind::Modified if !c.segments.is_empty() => inline(&c.segments, max, &|op, text| match op {
            Op::Equal => md(text),
            Op::Delete => format!("<del>{}</del>", md(text)),
            Op::Insert => format!("<ins>{}</ins>", md(text)),
        }),
        DocKind::Modified => format!("{}{}", what.trim_start(), if what.is_empty() { listed() } else { format!(": {}", listed()) }),
        _ => {
            let text = c.text.as_deref().unwrap_or("");
            let from =
                if c.kind == DocKind::Moved { format!("(moved from {}) ", c.old_addr.as_deref().unwrap_or("?")) } else { String::new() };
            if c.item == Item::Table {
                let mut lines = text.split('\n');
                let mut s = format!("{from}{}", md(lines.next().unwrap_or("")));
                for row in lines {
                    let _ = write!(s, "<br>{}", md(&clip(row, 0, max)));
                }
                s
            } else {
                format!("{from}{}", if text.is_empty() { "_(empty paragraph)_".to_string() } else { md(&clip(text, 0, max)) })
            }
        }
    };
    format!("- {icon} **{}**: {body}", md(&c.addr))
}

fn hunk_title(h: &Hunk) -> String {
    let n = h.changes.len();
    format!("<b>{}</b> — {n} change{}", md(&h.title()), if n == 1 { "" } else { "s" })
}

fn doc_title(d: &DocDiff) -> String {
    match (d.old.strip_prefix("a/"), d.new.strip_prefix("b/")) {
        (Some(a), Some(b)) if a == b => code(a),
        _ if d.old == d.new => code(&d.new),
        _ => format!("{} → {}", code(&d.old), code(&d.new)),
    }
}

fn markdown_once(d: &DocDiff, o: &RenderOptions, max_changes: usize) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "### 📄 Document diff: {}\n", doc_title(d));
    let _ = writeln!(out, "**{}**", summary_line(&d.summary));
    if o.stat {
        return out;
    }
    for h in &d.hunks {
        let _ = writeln!(out, "\n<details open>\n<summary>{}</summary>\n", hunk_title(h));
        let shown = if max_changes == 0 { h.changes.len() } else { max_changes.min(h.changes.len()) };
        for c in &h.changes[..shown] {
            let _ = writeln!(out, "{}", change_markdown(c, o.max_cell_chars));
        }
        if shown < h.changes.len() {
            let _ = writeln!(out, "\n_… {} more changes not shown. Run `xdiffy` locally for the full diff._", h.changes.len() - shown);
        }
        let _ = writeln!(out, "\n</details>");
    }
    out
}

pub fn markdown(d: &DocDiff, o: &RenderOptions) -> String {
    if d.identical {
        let name = code(d.new.strip_prefix("b/").unwrap_or(&d.new));
        let pending = summary_line(&d.summary);
        let note = pending.strip_prefix("no differences · ").map(|p| format!("\n_{p}_\n")).unwrap_or_default();
        return format!("### 📄 Document diff: {name}\n\nNo visible differences.\n{note}");
    }
    // Shrink the per-section budget until the comment fits GitHub's size limit.
    let mut budget = o.max_changes;
    loop {
        let s = markdown_once(d, o, budget);
        if s.len() <= MAX_COMMENT {
            return s;
        }
        if budget == 1 {
            // Still too long (very many sections): keep whole sections only.
            let mut cut = MAX_COMMENT;
            while !s.is_char_boundary(cut) {
                cut -= 1;
            }
            let end = s[..cut].rfind("</details>\n").map(|i| i + "</details>\n".len()).unwrap_or(0);
            let dropped = s[end..].matches("<details open>").count();
            return format!("{}\n_… {dropped} more sections not shown. Run `xdiffy` locally for the full diff._\n", &s[..end]);
        }
        budget = if budget == 0 { 400 } else { (budget / 2).max(1) };
    }
}

// ---------------------------------------------------------------------------
// Single-document views

/// What the style a paragraph uses prescribes, to tell direct formatting from it.
fn style_base<'a>(doc: &'a Document, p: &Paragraph) -> (Option<&'a CharFmt>, Option<&'a ParaFmt>) {
    let def = doc.styles.get(&p.props.style.to_lowercase()).or_else(|| doc.styles.get(crate::docx::DEFAULTS));
    (def.map(|d| &*d.chars), def.map(|d| &d.para))
}

fn paragraph_brief(doc: &Document, p: &Paragraph) -> String {
    let mut parts = Vec::new();
    if !p.props.style.is_empty() && !p.props.style.eq_ignore_ascii_case("normal") {
        parts.push(format!("style={}", p.props.style));
    }
    let (_, base) = style_base(doc, p);
    let direct = p.props.fmt.brief(base.unwrap_or(&ParaFmt::default()));
    if !direct.is_empty() {
        parts.push(direct);
    }
    parts.join(", ")
}

/// Stretches of a paragraph formatted differently from its style: (text, how).
fn span_briefs(doc: &Document, p: &Paragraph) -> Vec<(String, String)> {
    let (base, _) = style_base(doc, p);
    let fallback = CharFmt::default();
    let base = base.unwrap_or(&fallback);
    p.spans
        .iter()
        .filter(|s| !p.text[s.start..s.end].trim().is_empty())
        .map(|s| (p.text[s.start..s.end].to_string(), s.fmt.brief(base)))
        .filter(|(_, how)| !how.is_empty())
        .collect()
}

fn paragraph_lines(doc: &Document, p: &Paragraph, addr: &str, indent: &str, o: &ShowOptions, out: &mut String) {
    let _ = write!(out, "{indent}{addr}:");
    if !(p.text.is_empty() && p.list.is_none()) {
        let _ = write!(out, " {}{}", List::marker(p.list), flat(&p.text));
    }
    if o.styles {
        let brief = paragraph_brief(doc, p);
        if !brief.is_empty() {
            let _ = write!(out, "  {{{brief}}}");
        }
    }
    out.push('\n');
    if o.styles {
        for (text, how) in span_briefs(doc, p) {
            let _ = writeln!(out, "{indent}    {}: {how}", quote(&text));
        }
    }
}

pub fn show_text(doc: &Document, o: &ShowOptions) -> String {
    let mut out = String::new();
    for story in &doc.stories {
        let _ = writeln!(out, "== {} ==", story.name);
        let (mut paragraphs, mut tables, mut images) = (0, 0, 0);
        for (k, b) in story.blocks.iter().enumerate() {
            if let Some((_, title)) = story.sections.iter().find(|(at, _)| *at == k).filter(|_| story.name == "comments") {
                let _ = writeln!(out, "# {title}");
            }
            match b {
                Block::Paragraph(p) => {
                    paragraphs += 1;
                    paragraph_lines(doc, p, &format!("¶{paragraphs}"), "", o, &mut out);
                }
                Block::Table(t) => {
                    tables += 1;
                    let count = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
                    let _ = writeln!(out, "table {tables}: {} × {}", count(t.rows.len(), "row"), count(t.columns(), "column"));
                    for (r, row) in t.rows.iter().enumerate() {
                        for cell in row {
                            let addr = format!("R{}C{}", r + 1, cell.col + 1);
                            let lines = cell.paragraphs.len() - cell.paragraphs.iter().rev().take_while(|p| p.text.is_empty()).count();
                            for p in &cell.paragraphs[..lines.max(1).min(cell.paragraphs.len())] {
                                paragraph_lines(doc, p, &addr, "  ", o, &mut out);
                            }
                        }
                    }
                }
                Block::Image(i) => {
                    images += 1;
                    let _ = writeln!(out, "image {images}: {}", i.describe());
                }
            }
        }
        out.push('\n');
    }
    if o.styles && !doc.stories.is_empty() {
        let fallback = CharFmt::default();
        let defaults = doc.styles.get(crate::docx::DEFAULTS);
        for (key, s) in doc.styles.iter() {
            if key == crate::docx::DEFAULTS {
                continue;
            }
            let parent = s.parent.as_ref().and_then(|p| doc.styles.get(p)).or(defaults);
            let mut brief = s.chars.brief(parent.map(|p| &*p.chars).unwrap_or(&fallback));
            if s.paragraph {
                let para = s.para.brief(parent.map(|p| &p.para).unwrap_or(&ParaFmt::default()));
                brief = [brief, para].into_iter().filter(|b| !b.is_empty()).collect::<Vec<_>>().join(", ");
            }
            let based = s.parent.as_ref().and_then(|p| doc.styles.get(p)).map(|p| format!(" (based on {})", p.name)).unwrap_or_default();
            let _ = writeln!(out, "# style {}{based}: {}", s.name, if brief.is_empty() { "as inherited" } else { &brief });
        }
    }
    if o.layout {
        for (k, v) in &doc.page {
            let _ = writeln!(out, "# {k}: {v}");
        }
    }
    if doc.tracked.total() > 0 {
        let _ = writeln!(out, "# tracked changes pending: {}", tracked(&doc.tracked));
    }
    out
}

pub fn show_json(doc: &Document, o: &ShowOptions) -> String {
    let paragraph = |p: &Paragraph, addr: String| -> J {
        let mut m = serde_json::Map::new();
        m.insert("type".into(), json!("paragraph"));
        m.insert("addr".into(), json!(addr));
        m.insert("text".into(), json!(p.text));
        if let Some(l) = p.list {
            m.insert("list".into(), json!(List::describe(Some(l))));
        }
        if o.styles {
            m.insert("style".into(), json!(p.props.style));
            let brief = paragraph_brief(doc, p);
            if !brief.is_empty() {
                m.insert("format".into(), json!(brief));
            }
            let spans: Vec<J> = span_briefs(doc, p).into_iter().map(|(text, how)| json!({"text": text, "format": how})).collect();
            if !spans.is_empty() {
                m.insert("spans".into(), J::Array(spans));
            }
        }
        J::Object(m)
    };
    let stories: Vec<J> = doc
        .stories
        .iter()
        .map(|story| {
            let (mut paragraphs, mut tables, mut images) = (0, 0, 0);
            let blocks: Vec<J> = story
                .blocks
                .iter()
                .map(|b| match b {
                    Block::Paragraph(p) => {
                        paragraphs += 1;
                        paragraph(p, format!("¶{paragraphs}"))
                    }
                    Block::Table(t) => {
                        tables += 1;
                        let cells: Vec<J> = t
                            .rows
                            .iter()
                            .enumerate()
                            .flat_map(|(r, row)| row.iter().map(move |c| json!({"addr": format!("R{}C{}", r + 1, c.col + 1), "span": c.span, "text": c.text()})))
                            .collect();
                        json!({"type": "table", "addr": format!("table {tables}"), "rows": t.rows.len(), "columns": t.columns(), "cells": cells})
                    }
                    Block::Image(i) => {
                        images += 1;
                        json!({"type": "image", "addr": format!("image {images}"), "sha256": i.sha256, "bytes": i.bytes, "kind": i.kind,
                               "alt": i.alt, "size": i.size(), "placement": i.placement})
                    }
                })
                .collect();
            json!({"name": story.name, "blocks": blocks})
        })
        .collect();
    let page: serde_json::Map<String, J> =
        if o.layout { doc.page.iter().map(|(k, v)| (k.clone(), json!(v))).collect() } else { Default::default() };
    serde_json::to_string_pretty(&json!({ "stories": stories, "page": page, "tracked_changes": doc.tracked })).unwrap_or_default()
}
