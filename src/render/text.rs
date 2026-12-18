//! Plain-text frontend: terminals, logs, and LLM context windows.

use super::{RenderOptions, clip, clip_pair, common_affixes, summary_line};
use crate::diff::{Change, Kind, SheetDiff, SheetStatus, WorkbookDiff};
use std::fmt::Write;

struct Pen {
    on: bool,
}

impl Pen {
    fn paint(&self, code: &str, s: &str) -> String {
        if self.on { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
    }
    fn kind(&self, k: Kind, s: &str) -> String {
        self.paint(
            match k {
                Kind::Added => "32",
                Kind::Removed => "31",
                Kind::Modified => "33",
            },
            s,
        )
    }
}

fn marker(k: Kind) -> &'static str {
    match k {
        Kind::Added => "+",
        Kind::Removed => "-",
        Kind::Modified => "~",
    }
}

/// Emphasise the part of `s` that differs from `other`.
fn emphasise(pen: &Pen, s: &str, other: &str, code: &str) -> String {
    if !pen.on {
        return s.to_string();
    }
    let (pre, suf) = common_affixes(s, other);
    let mid_end = s.len() - suf;
    if pre >= mid_end {
        return pen.paint(code, s);
    }
    format!("{}{}{}", pen.paint(code, &s[..pre]), pen.paint(&format!("1;4;{code}"), &s[pre..mid_end]), pen.paint(code, &s[mid_end..]))
}

fn change_line(pen: &Pen, c: &Change, max: usize) -> String {
    let head = if c.key.is_empty() { c.what.clone() } else { format!("{} {}", c.what, c.key) };
    let body = match (&c.old, &c.new) {
        (Some(o), Some(n)) => {
            let (o, n) = clip_pair(o, n, max);
            format!(": {o} → {n}")
        }
        (Some(v), None) | (None, Some(v)) => format!(": {}", clip(v, 0, max)),
        (None, None) => String::new(),
    };
    let note = c.note.as_ref().map(|n| format!("  ({n})")).unwrap_or_default();
    pen.kind(c.kind, &format!("{} {head}{body}{note}", marker(c.kind)))
}

fn sheet_title(s: &SheetDiff) -> String {
    match s.status {
        SheetStatus::Added => format!("{} (sheet added)", s.name),
        SheetStatus::Removed => format!("{} (sheet removed)", s.name),
        SheetStatus::Renamed => format!("{} (renamed from {})", s.name, s.old_name.as_deref().unwrap_or("?")),
        SheetStatus::Modified => s.name.clone(),
    }
}

pub fn render(d: &WorkbookDiff, o: &RenderOptions) -> String {
    let pen = Pen { on: o.color };
    let mut out = String::new();
    let _ = writeln!(out, "{}", pen.paint("1", &format!("--- {}", d.old)));
    let _ = writeln!(out, "{}", pen.paint("1", &format!("+++ {}", d.new)));
    let _ = writeln!(out, "{}", summary_line(&d.summary));
    if o.stat {
        for s in &d.sheets {
            let _ = writeln!(
                out,
                "  {}: {} cells, {} rows/cols, {} formatting, {} layout",
                sheet_title(s),
                s.cells.len() + s.lines.iter().map(|l| l.cells.len()).sum::<usize>(),
                s.lines.len(),
                s.styles.iter().map(|x| x.cells).sum::<usize>(),
                s.layout.len()
            );
        }
        return out;
    }
    for w in &d.warnings {
        let _ = writeln!(out, "{}", pen.paint("1;33", &format!("! {w}")));
    }

    if !d.placeholders.added.is_empty() || !d.placeholders.removed.is_empty() {
        let _ = writeln!(out, "\n{}", pen.paint("1;36", "@@ placeholders @@"));
        for (kind, list) in [(Kind::Removed, &d.placeholders.removed), (Kind::Added, &d.placeholders.added)] {
            for p in list {
                let mut cells = p.cells.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
                if p.cells.len() > 6 {
                    let _ = write!(cells, ", … ({} total)", p.cells.len());
                }
                let _ = writeln!(out, "{}", pen.kind(kind, &format!("{} {}  ({cells})", marker(kind), p.tag)));
            }
        }
    }

    if !d.workbook.is_empty() {
        let _ = writeln!(out, "\n{}", pen.paint("1;36", "@@ workbook @@"));
        for c in &d.workbook {
            let _ = writeln!(out, "{}", change_line(&pen, c, o.max_cell_chars));
        }
    }

    for s in &d.sheets {
        let _ = writeln!(out, "\n{}", pen.paint("1;36", &format!("@@ sheet: {} @@", sheet_title(s))));
        let mut budget = if o.max_changes == 0 { usize::MAX } else { o.max_changes };
        let mut hidden = 0usize;
        let mut emit = |out: &mut String, line: String| {
            if budget == 0 {
                hidden += 1;
            } else {
                budget -= 1;
                let _ = writeln!(out, "{line}");
            }
        };

        for (label, list, note) in [
            ("rows deleted", &s.rows_deleted, " (old numbering)"),
            ("rows inserted", &s.rows_inserted, ""),
            ("columns deleted", &s.cols_deleted, " (old lettering)"),
            ("columns inserted", &s.cols_inserted, ""),
        ] {
            if !list.is_empty() {
                let _ = writeln!(out, "  {label}: {}{note}", list.join(", "));
            }
        }

        for l in &s.lines {
            let cells: Vec<String> = l.cells.iter().map(|c| format!("{} {}", c.addr, clip(&c.value, 0, o.max_cell_chars))).collect();
            let line = format!("{} {} {}: {}", marker(l.kind), l.axis, l.label, cells.join(" | "));
            emit(&mut out, pen.kind(l.kind, &line));
        }

        for c in &s.cells {
            let addr = match &c.old_addr {
                Some(old) if c.kind == Kind::Removed => format!("{} (was {old})", c.addr),
                Some(old) => format!("{} (was {old})", c.addr),
                None => c.addr.clone(),
            };
            let m = marker(c.kind);
            let line = match (&c.old, &c.new) {
                // Same text on both sides: the note (inlined) says why it is a change.
                (Some(old), Some(new)) if old == new => {
                    let why = c.note.as_deref().unwrap_or("text unchanged");
                    emit(&mut out, pen.kind(c.kind, &format!("{m} {addr}: {}  ({why})", clip(old, 0, o.max_cell_chars))));
                    continue;
                }
                (Some(old), Some(new)) => {
                    let (old, new) = clip_pair(old, new, o.max_cell_chars);
                    let (eo, en) = (emphasise(&pen, &old, &new, "31"), emphasise(&pen, &new, &old, "32"));
                    if old.chars().count() + new.chars().count() + addr.len() <= 90 {
                        format!("{} {eo} → {en}", pen.kind(c.kind, &format!("{m} {addr}:")))
                    } else {
                        format!(
                            "{}\n    {} {eo}\n    {} {en}",
                            pen.kind(c.kind, &format!("{m} {addr}:")),
                            pen.paint("31", "-"),
                            pen.paint("32", "+")
                        )
                    }
                }
                (Some(v), None) | (None, Some(v)) => pen.kind(c.kind, &format!("{m} {addr}: {}", clip(v, 0, o.max_cell_chars))),
                (None, None) => continue,
            };
            let line = match &c.note {
                Some(n) => format!("{line}\n    {}", pen.paint("33", &format!("^ {n}"))),
                None => line,
            };
            emit(&mut out, line);
        }

        for st in &s.styles {
            let props: Vec<String> = st.changes.iter().map(|p| format!("{} {} → {}", p.prop, p.old, p.new)).collect();
            let mut ranges = st.ranges.iter().take(8).cloned().collect::<Vec<_>>().join(", ");
            if st.ranges.len() > 8 {
                let _ = write!(ranges, ", … ({} cells)", st.cells);
            }
            emit(&mut out, pen.kind(Kind::Modified, &format!("~ format {ranges}: {}", props.join("; "))));
        }

        for c in &s.layout {
            emit(&mut out, change_line(&pen, c, o.max_cell_chars));
        }
        if hidden > 0 {
            let _ = writeln!(out, "  … {hidden} more changes not shown (raise --max-changes)");
        }
    }
    out
}
