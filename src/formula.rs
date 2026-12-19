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
    /// `A:C`
    Cols,
    /// `1:5`
    Rows,
}

impl Kind {
    /// The axis of each of a reference's two parts.
    fn axes(self) -> [Axis; 2] {
        match self {
            Kind::Cell => [Axis::Col, Axis::Row],
            Kind::Cols => [Axis::Col, Axis::Col],
            Kind::Rows => [Axis::Row, Axis::Row],
        }
    }
}

/// A column or row index as written, and whether it is absolute (`$`).
type Part = (u32, bool);

#[derive(Debug, Clone, Copy)]
struct Ref<'a> {
    kind: Kind,
    /// `A1`: its column, then its row. A whole-column / whole-row span: its two endpoints.
    parts: [Part; 2],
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
fn unquote_sheet(s: &str) -> String {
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

/// The column letters or row digits at `i`, with their `$` if any, and where they end.
fn part_at(b: &[u8], mut i: usize, axis: Axis) -> Option<(Part, usize)> {
    // First digit, radix, value of the first digit, most digits, largest index.
    let (zero, radix, low, len, max) = match axis {
        Axis::Col => (b'A', 26, 1, 3, MAX_COL),
        Axis::Row => (b'0', 10, 0, 8, MAX_ROW),
    };
    let abs = b.get(i) == Some(&b'$');
    i += abs as usize;
    let start = i;
    let mut v = 0u32;
    while i < b.len() && b[i].wrapping_sub(zero) < radix && i - start <= len {
        v = v * radix as u32 + (b[i] - zero) as u32 + low;
        i += 1;
    }
    (i > start && i - start <= len && (1..=max).contains(&v)).then_some(((v, abs), i))
}

/// A reference starting at `start`: `A1`, `$A$1`, `A:C`, `$1:$5`.
fn try_ref(b: &[u8], start: usize) -> Option<(Ref<'static>, usize)> {
    let col = part_at(b, start, Axis::Col);
    if let Some((col, i)) = col
        && let Some((row, end)) = part_at(b, i, Axis::Row)
    {
        return ends_ref(b.get(end)).then_some((Ref { kind: Kind::Cell, parts: [col, row], sheet: None }, end));
    }
    let (kind, axis, (first, i)) = match col {
        Some(col) => (Kind::Cols, Axis::Col, col),
        None => (Kind::Rows, Axis::Row, part_at(b, start, Axis::Row)?),
    };
    if b.get(i) != Some(&b':') {
        return None;
    }
    // `A:C`, but not the start of `A:C5`: a digit does not end a reference.
    let (last, end) = part_at(b, i + 1, axis)?;
    ends_ref(b.get(end)).then_some((Ref { kind, parts: [first, last], sheet: None }, end))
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

fn write_ref(out: &mut String, r: &Ref) {
    for (i, ((index, abs), axis)) in r.parts.into_iter().zip(r.kind.axes()).enumerate() {
        if i == 1 && r.kind != Kind::Cell {
            out.push(':');
        }
        if abs {
            out.push('$');
        }
        out.push_str(&if axis == Axis::Col { col_name(index) } else { index.to_string() });
    }
}

/// Shift relative references by (dr, dc). Used to expand shared formulas.
pub fn shift(f: &str, dr: i64, dc: i64) -> String {
    if dr == 0 && dc == 0 {
        return f.to_string();
    }
    let mut out = String::with_capacity(f.len() + 4);
    for t in scan(f) {
        match t {
            Tok::Text(s) => out.push_str(s),
            Tok::Ref(mut r) => {
                let mut inside = true;
                for (part, axis) in r.parts.iter_mut().zip(r.kind.axes()) {
                    let (d, max) = if axis == Axis::Col { (dc, MAX_COL) } else { (dr, MAX_ROW) };
                    let moved = if part.1 { part.0 as i64 } else { part.0 as i64 + d };
                    inside &= (1..=max as i64).contains(&moved);
                    part.0 = moved as u32;
                }
                if inside {
                    write_ref(&mut out, &r);
                } else {
                    out.push_str("#REF!");
                }
            }
        }
    }
    out
}

/// The first and the last index of `lo..=hi` that survive, mapped.
fn alive(map: RefMap, sheet: Option<&str>, axis: Axis, lo: u32, hi: u32) -> Option<(u32, u32)> {
    Some(((lo..=hi).find_map(|i| map(sheet, axis, i))?, (lo..=hi).rev().find_map(|i| map(sheet, axis, i))?))
}

/// The far corner of the range (`A1:B9`) that the cell reference `r` opens, given the tokens after it.
fn range_end<'a>(r: &Ref, rest: &[Tok<'a>]) -> Option<Ref<'a>> {
    match rest {
        [Tok::Text(":"), Tok::Ref(e), ..] if e.kind == Kind::Cell && e.parts[0].0 >= r.parts[0].0 && e.parts[1].0 >= r.parts[1].0 => {
            Some(*e)
        }
        _ => None,
    }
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
                let axes = r.kind.axes();
                if r.kind != Kind::Cell {
                    let (a, z) = (r.parts[0].0, r.parts[1].0);
                    (r.parts[0].0, r.parts[1].0) = alive(map, sheet, axes[0], a.min(z), a.max(z))?;
                } else if let Some(mut e) = range_end(&r, &toks[i + 1..]) {
                    // `A1:B9` is a range: its corners shrink inwards past deleted lines.
                    for k in 0..2 {
                        (r.parts[k].0, e.parts[k].0) = alive(map, sheet, axes[k], r.parts[k].0, e.parts[k].0)?;
                    }
                    write_ref(&mut out, &r);
                    out.push(':');
                    r = e;
                    i += 2;
                } else {
                    for k in 0..2 {
                        r.parts[k].0 = map(sheet, axes[k], r.parts[k].0)?;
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
        [fwd, back].into_iter().all(|map| alive(map, sheet, axis, lo, hi).is_none_or(|(a, z)| lo <= a.min(z) && a.max(z) <= hi))
    };
    let toks = scan(f);
    let mut i = 0;
    while i < toks.len() {
        if let Tok::Ref(r) = &toks[i] {
            let sheet_name = r.sheet.map(unquote_sheet);
            let sheet = sheet_name.as_deref();
            let (axes, [a, z]) = (r.kind.axes(), r.parts.map(|p| p.0));
            let ok = if r.kind != Kind::Cell {
                span_ok(sheet, axes[0], a.min(z), a.max(z))
            } else if let Some(e) = range_end(r, &toks[i + 1..]) {
                i += 2;
                span_ok(sheet, Axis::Col, a, e.parts[0].0) && span_ok(sheet, Axis::Row, z, e.parts[1].0)
            } else {
                fwd(sheet, Axis::Col, a) == Some(a) && fwd(sheet, Axis::Row, z) == Some(z)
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
