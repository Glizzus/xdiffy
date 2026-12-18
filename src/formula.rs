//! Minimal formula reference scanner.
//!
//! Enough to (a) expand shared formulas by shifting relative references,
//! (b) rewrite references through a row/column mapping the way a spreadsheet
//! app does when rows or columns are inserted or deleted, and (c) reduce a
//! formula to its "shape" for fuzzy row matching.

use crate::a1::{MAX_COL, MAX_ROW, col_name};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// `A1`
    Cell,
    /// `A:C` (stored in `col`/`col2`)
    Cols,
    /// `1:5` (stored in `row`/`row2`)
    Rows,
}

#[derive(Debug, Clone, Copy)]
struct Ref<'a> {
    kind: Kind,
    col: u32,
    row: u32,
    col_abs: bool,
    row_abs: bool,
    /// Second endpoint of a whole-column / whole-row span.
    col2: u32,
    row2: u32,
    abs2: bool,
    /// Sheet qualifier as written (`Sheet1`, `'My Sheet'`), if any.
    sheet: Option<&'a str>,
}

enum Tok<'a> {
    Text(&'a str),
    Ref(Ref<'a>),
}

/// Which axis a mapping request is about.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Axis {
    Row,
    Col,
}

/// Maps an index on `axis` of `sheet` (`None` = the formula's own sheet) to
/// its new position, or `None` if that row/column was deleted.
pub type RefMap<'m> = &'m dyn Fn(Option<&str>, Axis, u32) -> Option<u32>;

/// `'My Sheet'` -> `My Sheet`.
pub fn unquote_sheet(s: &str) -> String {
    match s.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')) {
        Some(inner) => inner.replace("''", "'"),
        None => s.to_string(),
    }
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b >= 0x80
}

fn ends_ref(next: Option<&u8>) -> bool {
    !matches!(next, Some(&n) if is_ident(n) || n == b'(' || n == b'!' || n == b'$')
}

fn col_at(b: &[u8], mut i: usize) -> Option<(u32, bool, usize)> {
    let abs = b.get(i) == Some(&b'$');
    if abs {
        i += 1;
    }
    let start = i;
    let mut col = 0u32;
    while i < b.len() && b[i].is_ascii_uppercase() && i - start < 4 {
        col = col * 26 + (b[i] - b'A') as u32 + 1;
        i += 1;
    }
    (i > start && i - start <= 3 && col <= MAX_COL).then_some((col, abs, i))
}

fn row_at(b: &[u8], mut i: usize) -> Option<(u32, bool, usize)> {
    let abs = b.get(i) == Some(&b'$');
    if abs {
        i += 1;
    }
    let start = i;
    let mut row = 0u32;
    while i < b.len() && b[i].is_ascii_digit() && i - start < 8 {
        row = row * 10 + (b[i] - b'0') as u32;
        i += 1;
    }
    (i > start && (1..=MAX_ROW).contains(&row)).then_some((row, abs, i))
}

/// A reference starting at `start`: `A1`, `$A$1`, `A:C`, `$1:$5`.
fn try_ref(b: &[u8], start: usize) -> Option<(Ref<'static>, usize)> {
    let blank = Ref { kind: Kind::Cell, col: 0, row: 0, col_abs: false, row_abs: false, col2: 0, row2: 0, abs2: false, sheet: None };
    if let Some((col, col_abs, i)) = col_at(b, start) {
        if let Some((row, row_abs, end)) = row_at(b, i) {
            return ends_ref(b.get(end)).then_some((Ref { col, row, col_abs, row_abs, ..blank }, end));
        }
        if b.get(i) == Some(&b':') {
            let (col2, abs2, end) = col_at(b, i + 1)?;
            // `A:C`, but not the start of `A:C5`
            let next = b.get(end);
            if ends_ref(next) && !matches!(next, Some(n) if n.is_ascii_digit()) {
                return Some((Ref { kind: Kind::Cols, col, col_abs, col2, abs2, ..blank }, end));
            }
        }
        return None;
    }
    let (row, row_abs, i) = row_at(b, start)?;
    if b.get(i) != Some(&b':') {
        return None;
    }
    let (row2, abs2, end) = row_at(b, i + 1)?;
    ends_ref(b.get(end)).then_some((Ref { kind: Kind::Rows, row, row_abs, row2, abs2, ..blank }, end))
}

fn scan(f: &str) -> Vec<Tok<'_>> {
    let b = f.as_bytes();
    let mut toks = Vec::new();
    let mut text_start = 0;
    let mut i = 0;
    // Sheet qualifier that applies to the next reference.
    let mut qual: Option<&str> = None;
    while i < b.len() {
        let ch = b[i];
        match ch {
            b'"' | b'\'' => {
                let start = i;
                i += 1;
                while i < b.len() {
                    if b[i] == ch {
                        if b.get(i + 1) == Some(&ch) {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i = (i + 1).min(b.len());
                qual = None;
                if ch == b'\'' && b.get(i) == Some(&b'!') {
                    // An external workbook (`'[1]Sheet'!A1`) is never ours.
                    qual = Some(if f[start..i].contains('[') { "[external]" } else { &f[start..i] });
                    i += 1;
                }
            }
            b'[' => {
                let mut depth = 0;
                while i < b.len() {
                    match b[i] {
                        b'[' => depth += 1,
                        b']' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                i = (i + 1).min(b.len());
                qual = None;
            }
            _ if ch == b'$' || ch.is_ascii_alphanumeric() || ch == b'_' || ch >= 0x80 => {
                let boundary = i == 0 || !(is_ident(b[i - 1]) || b[i - 1] == b'$');
                if let Some((mut r, end)) = try_ref(b, i).filter(|_| boundary) {
                    if text_start < i {
                        toks.push(Tok::Text(&f[text_start..i]));
                    }
                    r.sheet = qual;
                    toks.push(Tok::Ref(r));
                    i = end;
                    text_start = i;
                    // `Sheet!A1:B2`: the qualifier covers both endpoints.
                    if b.get(i) != Some(&b':') {
                        qual = None;
                    }
                } else {
                    let start = i;
                    let external = start > 0 && b[start - 1] == b']';
                    i += 1;
                    while i < b.len() && (is_ident(b[i]) || b[i] == b'$') {
                        i += 1;
                    }
                    qual = None;
                    if b.get(i) == Some(&b'!') {
                        qual = Some(if external { "[external]" } else { &f[start..i] });
                        i += 1;
                    }
                }
            }
            b':' => i += 1,
            _ => {
                qual = None;
                i += 1;
            }
        }
    }
    if text_start < b.len() {
        toks.push(Tok::Text(&f[text_start..]));
    }
    toks
}

fn push_col(out: &mut String, abs: bool, col: u32) {
    if abs {
        out.push('$');
    }
    out.push_str(&col_name(col));
}

fn push_row(out: &mut String, abs: bool, row: u32) {
    if abs {
        out.push('$');
    }
    out.push_str(&row.to_string());
}

fn write_ref(out: &mut String, r: &Ref) {
    match r.kind {
        Kind::Cell => {
            push_col(out, r.col_abs, r.col);
            push_row(out, r.row_abs, r.row);
        }
        Kind::Cols => {
            push_col(out, r.col_abs, r.col);
            out.push(':');
            push_col(out, r.abs2, r.col2);
        }
        Kind::Rows => {
            push_row(out, r.row_abs, r.row);
            out.push(':');
            push_row(out, r.abs2, r.row2);
        }
    }
}

/// Shift relative references by (dr, dc). Used to expand shared formulas.
pub fn shift(f: &str, dr: i64, dc: i64) -> String {
    if dr == 0 && dc == 0 {
        return f.to_string();
    }
    let mv = |v: u32, abs: bool, d: i64, max: u32| -> Option<u32> {
        let n = if abs { v as i64 } else { v as i64 + d };
        (1..=max as i64).contains(&n).then_some(n as u32)
    };
    let mut out = String::with_capacity(f.len() + 4);
    for t in scan(f) {
        match t {
            Tok::Text(s) => out.push_str(s),
            Tok::Ref(mut r) => {
                let moved = match r.kind {
                    Kind::Cell => {
                        mv(r.col, r.col_abs, dc, MAX_COL).zip(mv(r.row, r.row_abs, dr, MAX_ROW)).map(|(c, w)| (r.col, r.row) = (c, w))
                    }
                    Kind::Cols => {
                        mv(r.col, r.col_abs, dc, MAX_COL).zip(mv(r.col2, r.abs2, dc, MAX_COL)).map(|(a, z)| (r.col, r.col2) = (a, z))
                    }
                    Kind::Rows => {
                        mv(r.row, r.row_abs, dr, MAX_ROW).zip(mv(r.row2, r.abs2, dr, MAX_ROW)).map(|(a, z)| (r.row, r.row2) = (a, z))
                    }
                };
                match moved {
                    Some(()) => write_ref(&mut out, &r),
                    None => out.push_str("#REF!"),
                }
            }
        }
    }
    out
}

/// First surviving index in `lo..=hi` (scanning up), mapped.
fn first_alive(map: RefMap, sheet: Option<&str>, axis: Axis, lo: u32, hi: u32) -> Option<u32> {
    (lo..=hi).find_map(|i| map(sheet, axis, i))
}

/// Last surviving index in `lo..=hi` (scanning down), mapped.
fn last_alive(map: RefMap, sheet: Option<&str>, axis: Axis, lo: u32, hi: u32) -> Option<u32> {
    (lo..=hi).rev().find_map(|i| map(sheet, axis, i))
}

/// Rewrite references through a row/column mapping: how a spreadsheet app
/// adjusts a formula when rows/columns are inserted or deleted. Ranges shrink
/// around deleted endpoints. `None` if a referenced cell no longer exists.
pub fn remap(f: &str, map: RefMap) -> Option<String> {
    let toks = scan(f);
    let mut out = String::with_capacity(f.len() + 4);
    let mut i = 0;
    while i < toks.len() {
        match &toks[i] {
            Tok::Text(s) => out.push_str(s),
            Tok::Ref(r) => {
                let mut r = *r;
                let sheet_name = r.sheet.map(unquote_sheet);
                let sheet = sheet_name.as_deref();
                match r.kind {
                    Kind::Cols => {
                        let (lo, hi) = (r.col.min(r.col2), r.col.max(r.col2));
                        (r.col, r.col2) = (first_alive(map, sheet, Axis::Col, lo, hi)?, last_alive(map, sheet, Axis::Col, lo, hi)?);
                    }
                    Kind::Rows => {
                        let (lo, hi) = (r.row.min(r.row2), r.row.max(r.row2));
                        (r.row, r.row2) = (first_alive(map, sheet, Axis::Row, lo, hi)?, last_alive(map, sheet, Axis::Row, lo, hi)?);
                    }
                    Kind::Cell => {
                        // `A1:B9` is a range: its corners shrink inwards past deleted lines.
                        let end = match (toks.get(i + 1), toks.get(i + 2)) {
                            (Some(Tok::Text(":")), Some(Tok::Ref(e))) if e.kind == Kind::Cell && e.row >= r.row && e.col >= r.col => {
                                Some(*e)
                            }
                            _ => None,
                        };
                        if let Some(mut e) = end {
                            r.row = first_alive(map, sheet, Axis::Row, r.row, e.row)?;
                            r.col = first_alive(map, sheet, Axis::Col, r.col, e.col)?;
                            // The start survived, so scanning down from the end terminates there at the latest.
                            let orig = match &toks[i] {
                                Tok::Ref(o) => *o,
                                Tok::Text(_) => unreachable!(),
                            };
                            e.row = last_alive(map, sheet, Axis::Row, orig.row, e.row)?;
                            e.col = last_alive(map, sheet, Axis::Col, orig.col, e.col)?;
                            write_ref(&mut out, &r);
                            out.push(':');
                            write_ref(&mut out, &e);
                            i += 3;
                            continue;
                        }
                        r.row = map(sheet, Axis::Row, r.row)?;
                        r.col = map(sheet, Axis::Col, r.col)?;
                    }
                }
                write_ref(&mut out, &r);
            }
        }
        i += 1;
    }
    Some(out)
}

/// For a formula whose text is identical before and after: does every
/// reference still cover the same cells, give or take inserted/deleted lines?
/// `fwd` maps old -> new, `back` maps new -> old. A lone reference must not
/// have moved; a range may have had lines inserted, deleted or reordered
/// inside it (a row moved within a summed range still sums the same cells).
pub fn covers_same_cells(f: &str, fwd: RefMap, back: RefMap) -> bool {
    // Old lines of lo..=hi that survive land inside lo..=hi, and the new lines
    // lo..=hi that existed before came from inside lo..=hi.
    let span_ok = |sheet: Option<&str>, axis: Axis, lo: u32, hi: u32| -> bool {
        let inside = |v: Option<u32>| v.is_none_or(|v| (lo..=hi).contains(&v));
        inside(first_alive(fwd, sheet, axis, lo, hi))
            && inside(last_alive(fwd, sheet, axis, lo, hi))
            && inside(first_alive(back, sheet, axis, lo, hi))
            && inside(last_alive(back, sheet, axis, lo, hi))
    };
    let toks = scan(f);
    let mut i = 0;
    while i < toks.len() {
        if let Tok::Ref(r) = &toks[i] {
            let sheet_name = r.sheet.map(unquote_sheet);
            let sheet = sheet_name.as_deref();
            let ok = match r.kind {
                Kind::Cols => span_ok(sheet, Axis::Col, r.col.min(r.col2), r.col.max(r.col2)),
                Kind::Rows => span_ok(sheet, Axis::Row, r.row.min(r.row2), r.row.max(r.row2)),
                Kind::Cell => match (toks.get(i + 1), toks.get(i + 2)) {
                    (Some(Tok::Text(":")), Some(Tok::Ref(e))) if e.kind == Kind::Cell && e.row >= r.row && e.col >= r.col => {
                        i += 2;
                        span_ok(sheet, Axis::Row, r.row, e.row) && span_ok(sheet, Axis::Col, r.col, e.col)
                    }
                    _ => fwd(sheet, Axis::Row, r.row) == Some(r.row) && fwd(sheet, Axis::Col, r.col) == Some(r.col),
                },
            };
            if !ok {
                return false;
            }
        }
        i += 1;
    }
    true
}

/// The formula with every reference blanked out: `SUM(§)*§`. Two formulas of
/// the same shape are "the same kind of formula" for row/column matching.
pub fn shape(f: &str) -> String {
    let mut out = String::with_capacity(f.len());
    for t in scan(f) {
        match t {
            Tok::Text(s) => out.push_str(s),
            Tok::Ref(_) => out.push('§'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shifting() {
        assert_eq!(shift("A1+B$2*$C3", 1, 1), "B2+C$2*$C4");
        assert_eq!(shift("SUM(A1:A5)", 2, 0), "SUM(A3:A7)");
        assert_eq!(shift("LOG10(A1)&\"A1\"", 1, 0), "LOG10(A2)&\"A1\"");
        assert_eq!(shift("'My A1'!B2+Q1!C3", 1, 0), "'My A1'!B3+Q1!C4");
        assert_eq!(shift("Table1[A1]+A1", 1, 0), "Table1[A1]+A2");
        assert_eq!(shift("A1", -1, 0), "#REF!");
        assert_eq!(shift("1E5+TAXES2024+A1", 1, 0), "1E5+TAXES2024+A2");
    }

    #[test]
    fn whole_column_and_row_spans() {
        assert_eq!(shift("SUM(A:A)+SUM($B:C)", 0, 1), "SUM(B:B)+SUM($B:D)");
        assert_eq!(shift("SUM(1:1)+SUM($2:3)", 1, 0), "SUM(2:2)+SUM($2:4)");
        assert_eq!(shift("SUM(A:A)", 3, 0), "SUM(A:A)");
        // not spans: a range, a time-like number, a ratio in text
        assert_eq!(shift("SUM(A1:C5)+10", 1, 0), "SUM(A2:C6)+10");
        assert_eq!(shape("SUM(A:A)+B2+3:4"), "SUM(§)+§+§");
    }

    fn insert_row_4(sheet: Option<&str>, axis: Axis, i: u32) -> Option<u32> {
        // On our own sheet and on "Data", old row 4 was deleted and rows below moved up... no:
        // a row was inserted at 4 on our sheet; on "Gone" row 4 was deleted.
        match (sheet, axis) {
            (None, Axis::Row) | (Some("Data"), Axis::Row) => Some(if i >= 4 { i + 1 } else { i }),
            (Some("Gone"), Axis::Row) => match i {
                4 => None,
                i if i > 4 => Some(i - 1),
                i => Some(i),
            },
            _ => Some(i),
        }
    }

    #[test]
    fn remapping() {
        let m: RefMap = &insert_row_4;
        assert_eq!(remap("B7*$C$7+A1", m).unwrap(), "B8*$C$8+A1");
        assert_eq!(remap("SUM(D2:D8)", m).unwrap(), "SUM(D2:D9)");
        // other sheets map through their own shifts; unknown sheets stay put
        assert_eq!(remap("Other!D8+Data!D8+'Data'!$D$3", m).unwrap(), "Other!D8+Data!D9+'Data'!$D$3");
        // the qualifier covers both ends of a range
        assert_eq!(remap("SUM(Other!A1:A7)+SUM(Data!A1:A7)", m).unwrap(), "SUM(Other!A1:A7)+SUM(Data!A1:A8)");
        assert_eq!(remap("[1]Data!A7+'[2]Data'!A7", m).unwrap(), "[1]Data!A7+'[2]Data'!A7");
        // deleted rows: a lone reference dies, a range shrinks
        assert_eq!(remap("Gone!A4", m), None);
        assert_eq!(remap("SUM(Gone!B1:B4)+SUM(Gone!B4:B7)", m).unwrap(), "SUM(Gone!B1:B3)+SUM(Gone!B4:B6)");
        assert_eq!(remap("SUM(Gone!4:4)", m), None);
        assert_eq!(remap("SUM(Data!3:5)", m).unwrap(), "SUM(Data!3:6)");
    }

    #[test]
    fn same_cells_despite_moves() {
        // Row 7 moved to row 5: old 5,6,8 -> new 6,7,8; old 7 gone; new 5 is new.
        let fwd = |_: Option<&str>, axis: Axis, i: u32| match (axis, i) {
            (Axis::Row, 5) => Some(6),
            (Axis::Row, 6) => Some(7),
            (Axis::Row, 7) => None,
            _ => Some(i),
        };
        let back = |_: Option<&str>, axis: Axis, i: u32| match (axis, i) {
            (Axis::Row, 5) => None,
            (Axis::Row, 6) => Some(5),
            (Axis::Row, 7) => Some(6),
            _ => Some(i),
        };
        assert!(covers_same_cells("SUM(D5:D8)", &fwd, &back));
        assert!(covers_same_cells("SUM(D:D)+D9+SUM(4:9)", &fwd, &back));
        assert!(!covers_same_cells("SUM(D5:D6)", &fwd, &back)); // old row 6 is now row 7, outside
        assert!(!covers_same_cells("D5*2", &fwd, &back));
    }

    #[test]
    fn shapes() {
        assert_eq!(shape("SUM(A1:A5)*$B$2"), shape("SUM(A1:A6)*$B$9"));
        assert_ne!(shape("SUM(A1:A5)"), shape("AVERAGE(A1:A5)"));
        assert_eq!(shape("LOG10(B8)&\"B8\""), "LOG10(§)&\"B8\"");
    }
}
