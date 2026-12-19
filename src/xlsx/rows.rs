//! Direct scanner for the `<sheetData>` block of a worksheet.
//!
//! It accepts one narrow shape: rows of cells whose only children are a plain
//! `<f>`, `<v>` and `<is><t>` in any order. That is what Excel, LibreOffice,
//! openpyxl and friends write for all but rich inline strings. On anything
//! else (comments, CDATA, unexpected elements or attributes syntax, invalid
//! UTF-8, a mismatched tag) `scan` gives up and returns `None`, and the
//! caller parses the whole part with the general XML parser instead. So the
//! scanner never has to be lenient: whatever it does accept, it reads exactly
//! as the general parser would.

use super::SharedStr;
use super::sheet::{Pending, SharedFormulas, cell_value, row_props};
use crate::formula;
use crate::model::{Cell, RowProps, Value};
use std::borrow::Cow;
use std::collections::BTreeMap;

/// Row data is scanned in parallel, in pieces no smaller than this.
pub(super) const CHUNK_BYTES: usize = 1 << 20;

/// Fewer chunks than this and the rows are scanned in one piece instead.
const MIN_CHUNKS: usize = 4;

pub(super) struct Found {
    /// Byte range of the rows: just after `<sheetData>` up to its end tag.
    pub start: usize,
    pub end: usize,
    pub cells: Vec<Cell>,
    pub rows: BTreeMap<u32, RowProps>,
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

fn local(name: &[u8]) -> &[u8] {
    match name.iter().position(|&b| b == b':') {
        Some(i) => &name[i + 1..],
        None => name,
    }
}

/// How a start tag ended.
#[derive(PartialEq)]
enum Tag {
    Open,
    Empty,
}

struct Cur<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Cur<'a> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(is_ws) {
            self.i += 1;
        }
    }

    /// Consume `lit` if it is next.
    fn eat(&mut self, lit: &[u8]) -> bool {
        let hit = self.b[self.i..].starts_with(lit);
        if hit {
            self.i += lit.len();
        }
        hit
    }

    /// Consume `<{prefix}{name}` if it is next and the name ends there.
    fn eat_start(&mut self, prefix: &[u8], name: &[u8]) -> bool {
        let rest = &self.b[self.i..];
        let len = 1 + prefix.len() + name.len();
        let hit = rest.len() > len
            && rest[0] == b'<'
            && rest[1..].starts_with(prefix)
            && rest[1 + prefix.len()..].starts_with(name)
            && (is_ws(rest[len]) || rest[len] == b'>' || rest[len] == b'/');
        if hit {
            self.i += len;
        }
        hit
    }

    /// Consume `</{prefix}{name}>` if it is next.
    fn eat_end(&mut self, prefix: &[u8], name: &[u8]) -> bool {
        let rest = &self.b[self.i..];
        let len = 3 + prefix.len() + name.len();
        let hit = rest.len() >= len
            && rest[0] == b'<'
            && rest[1] == b'/'
            && rest[2..].starts_with(prefix)
            && rest[2 + prefix.len()..].starts_with(name)
            && rest[len - 1] == b'>';
        if hit {
            self.i += len;
        }
        hit
    }

    /// The attributes of a start tag whose name was just consumed, through
    /// its `>` or `/>`. Only `name="value"` / `name='value'` is accepted.
    #[inline]
    fn attrs(&mut self, mut each: impl FnMut(&'a [u8], &'a [u8])) -> Option<Tag> {
        let b = self.b;
        let mut i = self.i;
        loop {
            let at = i;
            while is_ws(*b.get(i)?) {
                i += 1;
            }
            match b[i] {
                b'>' => {
                    self.i = i + 1;
                    return Some(Tag::Open);
                }
                b'/' => {
                    self.i = i + 2;
                    return (b.get(i + 1) == Some(&b'>')).then_some(Tag::Empty);
                }
                _ if i == at => return None, // attributes must be separated by whitespace
                _ => {}
            }
            let start = i;
            loop {
                match *b.get(i)? {
                    b'=' => break,
                    b'>' | b'/' | b'<' | b'"' | b'\'' | b' ' | b'\t' | b'\r' | b'\n' => return None,
                    _ => i += 1,
                }
            }
            let name = &b[start..i];
            let quote = *b.get(i + 1)?;
            if name.is_empty() || !matches!(quote, b'"' | b'\'') {
                return None;
            }
            i += 2;
            let value_start = i;
            loop {
                match *b.get(i)? {
                    q if q == quote => break,
                    b'<' => return None,
                    _ => i += 1,
                }
            }
            each(name, &b[value_start..i]);
            i += 1;
        }
    }

    /// Character data up to the next tag, decoded as the general parser decodes text.
    #[inline]
    fn text(&mut self) -> Option<Cow<'a, str>> {
        let b = self.b;
        let (start, mut i) = (self.i, self.i);
        let mut entity = false;
        loop {
            match *b.get(i)? {
                b'<' => break,
                c => entity |= c == b'&',
            }
            i += 1;
        }
        self.i = i;
        let raw = std::str::from_utf8(&b[start..i]).ok()?;
        if !entity {
            return Some(Cow::Borrowed(raw));
        }
        Some(quick_xml::escape::unescape(raw).unwrap_or(Cow::Borrowed(raw)))
    }
}

/// An attribute value as text; `None` if it needs unescaping (not worth handling here).
fn plain(value: &[u8]) -> Option<&str> {
    if value.contains(&b'&') { None } else { std::str::from_utf8(value).ok() }
}

/// Find `<sheetData>`: the offset just past its start tag, and the namespace
/// prefix (with colon) its elements use.
fn sheet_data(xml: &[u8]) -> Option<(usize, &[u8])> {
    let mut c = Cur { b: xml, i: 0 };
    if c.eat(b"<?xml") {
        c.i += xml[c.i..].windows(2).position(|w| w == b"?>")? + 2;
    }
    loop {
        c.i += xml[c.i..].iter().position(|&b| b == b'<')?;
        match *xml.get(c.i + 1)? {
            b'!' | b'?' => return None,
            b'/' => c.i += xml[c.i..].iter().position(|&b| b == b'>')? + 1,
            _ => {
                let start = c.i + 1;
                c.i = start;
                while !matches!(c.peek()?, b'>' | b'/') && !is_ws(xml[c.i]) {
                    c.i += 1;
                }
                let name = &xml[start..c.i];
                let tag = c.attrs(|_, _| {})?;
                match local(name) {
                    // A stray row or cell up here would change what the rows below mean.
                    b"row" | b"c" => return None,
                    b"sheetData" if tag == Tag::Open => return Some((c.i, &name[..name.len() - b"sheetData".len()])),
                    b"sheetData" => return None,
                    _ => {}
                }
            }
        }
    }
}

/// The text of one child of a cell, once seen.
type Text<'a> = Option<Cow<'a, str>>;

/// A cell whose shared formula was not defined earlier in its chunk.
struct Deferred {
    cell: usize,
    si: u32,
    /// Whether the cell stays even if the formula never resolves.
    keep: bool,
}

#[derive(Default)]
struct Chunk {
    cells: Vec<Cell>,
    rows: Vec<(u32, RowProps)>,
    shared: SharedFormulas,
    deferred: Vec<Deferred>,
    /// Cells are in strictly increasing (row, col) order.
    sorted: bool,
    /// Where the scan stopped.
    end: usize,
}

/// Scan rows from `from`. With `limit`, stop exactly there (the start of the
/// next chunk); without, stop at the `</sheetData>` end tag. `first` is false
/// for chunks that do not know the number of the row before them.
fn scan_chunk(xml: &[u8], from: usize, limit: Option<usize>, first: bool, prefix: &[u8], sst: &[SharedStr]) -> Option<Chunk> {
    let mut c = Cur { b: xml, i: from };
    // Room for the densest plausible rows: unused capacity is never touched, growing is a copy.
    let est = (limit.unwrap_or(xml.len()) - from) / 16;
    let mut out = Chunk { cells: Vec::with_capacity(est), sorted: true, ..Default::default() };
    let mut cur_row: Option<u32> = first.then_some(0);
    let mut last_key = (0u32, 0u32);
    loop {
        c.skip_ws();
        if limit.is_some_and(|l| c.i >= l) {
            return (Some(c.i) == limit).then_some(Chunk { end: c.i, ..out });
        }
        if !c.eat_start(prefix, b"row") {
            let end = c.i;
            return (limit.is_none() && c.eat_end(prefix, b"sheetData")).then_some(Chunk { end, ..out });
        }
        // <row>: attributes are looked up by local name, first match wins.
        let (mut r, mut hidden, mut custom, mut ht) = (None, None, None, None);
        let mut bad = false;
        let tag = c.attrs(|name, value| {
            let slot = match local(name) {
                b"r" => &mut r,
                b"hidden" => &mut hidden,
                b"customHeight" => &mut custom,
                b"ht" => &mut ht,
                _ => return,
            };
            if slot.is_none() {
                *slot = Some(value);
                bad |= plain(value).is_none();
            }
        })?;
        if bad {
            return None;
        }
        let get = |name: &[u8]| -> Option<Cow<str>> {
            let slot = match name {
                b"r" => r,
                b"hidden" => hidden,
                b"customHeight" => custom,
                b"ht" => ht,
                _ => None,
            };
            slot.and_then(plain).map(Cow::Borrowed)
        };
        // Without a usable `r` the row follows the previous one, which another chunk may hold.
        let numbered = get(b"r").and_then(|v| v.trim().parse::<u32>().ok()).is_some_and(|n| (1..=crate::a1::MAX_ROW).contains(&n));
        let (row, props) = row_props(get, if numbered { 0 } else { cur_row? });
        cur_row = Some(row);
        if let Some(props) = props {
            out.rows.push((row, props));
        }
        if tag == Tag::Empty {
            continue;
        }
        let mut next_col = 1u32;
        loop {
            c.skip_ws();
            if !c.eat_start(prefix, b"c") {
                if c.eat_end(prefix, b"row") {
                    break;
                }
                return None;
            }
            let mut p = Pending::new(row, next_col);
            let tag = c.attrs(|name, value| p.attr(name, value))?;
            next_col = p.col + 1;
            let (mut v, mut f, mut is): (Text, Text, Text) = (None, None, None);
            if tag == Tag::Open {
                loop {
                    c.skip_ws();
                    if c.eat_start(prefix, b"v") {
                        if v.is_some() {
                            return None;
                        }
                        v = Some(if c.attrs(|_, _| {})? == Tag::Open {
                            let t = c.text()?;
                            c.eat_end(prefix, b"v").then_some(t)?
                        } else {
                            Cow::Borrowed("")
                        });
                    } else if c.eat_start(prefix, b"f") {
                        if f.is_some() {
                            return None;
                        }
                        let (mut t, mut si) = (None, None);
                        let tag = c.attrs(|name, value| match local(name) {
                            b"t" if t.is_none() => t = Some(value),
                            b"si" if si.is_none() => si = Some(value),
                            _ => {}
                        })?;
                        p.has_f = true;
                        if let Some(t) = t
                            && plain(t)? == "shared"
                        {
                            p.shared_si = match si {
                                Some(si) => plain(si)?.trim().parse().ok(),
                                None => None,
                            };
                        }
                        f = Some(if tag == Tag::Open {
                            let t = c.text()?;
                            c.eat_end(prefix, b"f").then_some(t)?
                        } else {
                            Cow::Borrowed("")
                        });
                    } else if c.eat_start(prefix, b"is") {
                        if is.is_some() {
                            return None;
                        }
                        let mut text = Cow::Borrowed("");
                        if c.attrs(|_, _| {})? == Tag::Open {
                            c.skip_ws();
                            if c.eat_start(prefix, b"t") {
                                if c.attrs(|_, _| {})? == Tag::Open {
                                    text = c.text()?;
                                    if !c.eat_end(prefix, b"t") {
                                        return None;
                                    }
                                }
                                c.skip_ws();
                            }
                            if !c.eat_end(prefix, b"is") {
                                return None;
                            }
                        }
                        is = Some(text);
                    } else if c.eat_end(prefix, b"c") {
                        break;
                    } else {
                        return None;
                    }
                }
            }
            let (value, rich) = cell_value(p.ty, v.as_deref().unwrap_or(""), is.as_deref().unwrap_or(""), None, sst);
            let f = f.as_deref().unwrap_or("");
            let mut unresolved = None;
            let formula: Option<Box<str>> = match (p.has_f, p.shared_si) {
                (false, _) => None,
                (true, Some(si)) if f.is_empty() => match out.shared.get(&si) {
                    Some((mr, mc, text)) => {
                        Some(formula::shift(text, p.row as i64 - *mr as i64, p.col as i64 - *mc as i64).into_boxed_str())
                    }
                    // In the first chunk, an unknown si is simply unknown. Later ones ask the chunks before them.
                    None => {
                        unresolved = (!first).then_some(si);
                        None
                    }
                },
                (true, Some(si)) => {
                    out.shared.insert(si, (p.row, p.col, f.to_string()));
                    Some(f.into())
                }
                (true, None) => (!f.is_empty()).then(|| f.into()),
            };
            let keep = formula.is_some() || value != Value::Empty || p.style != 0;
            if let Some(si) = unresolved {
                out.deferred.push(Deferred { cell: out.cells.len(), si, keep });
            } else if !keep {
                continue;
            }
            let key = (p.row, p.col);
            if key <= last_key {
                out.sorted = false;
            }
            last_key = key;
            out.cells.push(Cell { row: p.row, col: p.col, value, formula, style: p.style, rich });
        }
    }
}

/// Positions at which to cut `xml[start..end]` into at most `max_chunks` chunks of
/// `chunk_bytes` or more, each at a `<row`.
fn cut_points(xml: &[u8], start: usize, end: usize, prefix: &[u8], chunk_bytes: usize, max_chunks: usize) -> Vec<usize> {
    let pieces = ((end - start) / chunk_bytes.max(1)).clamp(1, max_chunks.max(1));
    // Stitching the chunks back together has a cost that two or three do not repay.
    if pieces < MIN_CHUNKS {
        return Vec::new();
    }
    let mut needle = b"<".to_vec();
    needle.extend_from_slice(prefix);
    needle.extend_from_slice(b"row");
    let mut cuts = Vec::new();
    for k in 1..pieces {
        let mut at = start + (end - start) / pieces * k;
        // The next row start at or after `at`.
        let found = loop {
            let Some(off) = xml[at..end].windows(needle.len()).position(|w| w == needle) else { break None };
            at += off;
            match xml.get(at + needle.len()) {
                Some(&b) if is_ws(b) || b == b'>' || b == b'/' => break Some(at),
                _ => at += 1,
            }
        };
        match found {
            Some(at) if cuts.last().is_none_or(|&last| at > last) && at > start => cuts.push(at),
            Some(_) => {}
            None => break,
        }
    }
    cuts
}

/// Scan the rows of a worksheet part. `None`: not the simple shape, use the general parser.
pub(super) fn scan(xml: &[u8], sst: &[SharedStr], chunk_bytes: usize, max_chunks: usize) -> Option<Found> {
    let (start, prefix) = sheet_data(xml)?;

    // Guess where the rows end, to cut them into chunks. The scan itself
    // decides where they really end; a wrong guess only costs a rescan.
    let mut close = b"</".to_vec();
    close.extend_from_slice(prefix);
    close.extend_from_slice(b"sheetData>");
    let guess = if xml.len() - start > chunk_bytes.saturating_mul(2) {
        xml.windows(close.len()).rposition(|w| w == close).filter(|&e| e > start)
    } else {
        None
    };
    let cuts = guess.map(|end| cut_points(xml, start, end, prefix, chunk_bytes, max_chunks)).unwrap_or_default();

    let chunks: Option<Vec<Chunk>> = if cuts.is_empty() {
        None
    } else {
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..cuts.len())
                .map(|k| {
                    let (from, limit) = (cuts[k], cuts.get(k + 1).copied());
                    scope.spawn(move || scan_chunk(xml, from, limit, false, prefix, sst))
                })
                .collect();
            let head = scan_chunk(xml, start, Some(cuts[0]), true, prefix, sst);
            let rest: Option<Vec<Chunk>> = handles.into_iter().map(|h| h.join().ok().flatten()).collect();
            Some(std::iter::once(head?).chain(rest?).collect())
        })
    };
    // In one piece when it is small, or when cutting it up did not work out
    // (say, a row without a number at the head of a chunk).
    let chunks = match chunks {
        Some(chunks) => chunks,
        None => vec![scan_chunk(xml, start, None, true, prefix, sst)?],
    };
    let end = chunks.last()?.end;

    let mut found = Found { start, end, cells: Vec::new(), rows: BTreeMap::new() };
    let mut sorted = true;
    let mut shared = SharedFormulas::new();
    let single = chunks.len() == 1;
    if !single {
        found.cells.reserve_exact(chunks.iter().map(|c| c.cells.len()).sum());
    }
    for mut chunk in chunks {
        // Shared formulas whose master sits in an earlier chunk.
        let mut dropped = false;
        for d in &chunk.deferred {
            let cell = &mut chunk.cells[d.cell];
            if let Some((mr, mc, text)) = shared.get(&d.si) {
                cell.formula = Some(formula::shift(text, cell.row as i64 - *mr as i64, cell.col as i64 - *mc as i64).into_boxed_str());
            } else if !d.keep {
                // Mark for removal: such a cell holds nothing.
                cell.row = 0;
                dropped = true;
            }
        }
        if dropped {
            chunk.cells.retain(|c| c.row != 0);
            chunk.sorted = chunk.cells.is_sorted_by(|x, y| (x.row, x.col) < (y.row, y.col));
        }
        shared.extend(chunk.shared);
        sorted &= chunk.sorted
            && match (found.cells.last(), chunk.cells.first()) {
                (Some(x), Some(y)) => (x.row, x.col) < (y.row, y.col),
                _ => true,
            };
        found.rows.extend(chunk.rows);
        if single {
            found.cells = chunk.cells;
        } else {
            found.cells.append(&mut chunk.cells);
        }
    }
    if !sorted {
        found.cells.sort_by_key(|c| (c.row, c.col));
        found.cells.dedup_by_key(|c| (c.row, c.col));
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::super::sheet::{parse_chunked, parse_general};
    use super::super::{Pkg, Zip, read_part};
    use super::*;
    use crate::model::Sheet;
    use std::io::Cursor;
    use std::path::Path;
    use std::sync::Arc;

    /// Every worksheet part in the test corpus.
    fn corpus_sheets() -> Vec<Vec<u8>> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus");
        let mut files = Vec::new();
        for dir in std::fs::read_dir(root.join("cases")).unwrap() {
            let dir = dir.unwrap().path();
            files.extend([dir.join("old.xlsx"), dir.join("new.xlsx")]);
        }
        files.extend(std::fs::read_dir(root.join("invalid")).unwrap().map(|e| e.unwrap().path()));
        files.sort();
        let mut sheets = Vec::new();
        for file in files {
            let Ok(bytes) = std::fs::read(&file) else { continue };
            let Ok(zip) = Zip::new(Cursor::new(&bytes[..])) else { continue };
            let names: Vec<String> =
                zip.file_names().filter(|n| n.contains("worksheets/") && n.ends_with(".xml")).map(String::from).collect();
            let mut pkg = Pkg { zip, bytes: &bytes, cache: None };
            sheets.extend(names.iter().filter_map(|n| read_part(&mut pkg, n)).map(|x| x.to_vec()));
        }
        sheets
    }

    fn sst() -> Vec<SharedStr> {
        (0..40).map(|i| (Arc::from(format!("shared {i}").as_str()), if i % 7 == 3 { 9 } else { 0 })).collect()
    }

    /// The parse result in comparable form.
    fn outcome(xml: &[u8], chunk_bytes: Option<usize>) -> String {
        let mut sheet = Sheet { name: "S".into(), state: "visible".into(), ..Default::default() };
        let links = [("rId1".to_string(), "https://example.com/".to_string())];
        let r = match chunk_bytes {
            Some(n) => parse_chunked(xml, &sst(), &[], &links, &mut sheet, n, 7),
            None => parse_general(xml, &sst(), &[], &links, &mut sheet),
        };
        match r {
            Ok(()) => format!("{sheet:?}"),
            Err(e) => format!("error: {e}"),
        }
    }

    fn agrees(xml: &[u8]) {
        let want = outcome(xml, None);
        for chunk_bytes in [usize::MAX, 0, 150] {
            let got = outcome(xml, Some(chunk_bytes));
            assert!(
                got == want,
                "chunk size {chunk_bytes}\n--- xml\n{}\n--- general\n{want}\n--- scanned\n{got}",
                String::from_utf8_lossy(xml)
            );
        }
    }

    #[test]
    fn corpus_sheets_scan_like_the_general_parser() {
        let sheets = corpus_sheets();
        assert!(sheets.len() > 300, "corpus looks incomplete: {} sheets", sheets.len());
        let mut scanned = 0;
        for xml in &sheets {
            agrees(xml);
            scanned += scan(xml, &sst(), 0, 7).is_some() as usize;
        }
        // The scanner must actually be in use, not just falling back.
        assert!(scanned * 10 > sheets.len() * 8, "only {scanned} of {} sheets took the fast path", sheets.len());
    }

    #[test]
    fn mutated_sheets_scan_like_the_general_parser() {
        let sheets = corpus_sheets();
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % bound.max(1) as u64) as usize
        };
        let snippets: &[&[u8]] = &[
            b"<row>",
            b"</row>",
            b"<row r=\"3\">",
            b"<row r=\"2\" hidden=\"1\"/>",
            b"<row ht=\"30\" customHeight=\"true\">",
            b"<c r=\"B2\" t=\"s\">",
            b"<c>",
            b"</c>",
            b"<c s=\"4\"/>",
            b"<c r=\"A1\" t=\"inlineStr\">",
            b"<c t=\"b\">",
            b"<c t=\"e\">",
            b"<c t=\"str\">",
            b"<v>",
            b"</v>",
            b"<v>7</v>",
            b"<v />",
            b"<f>A1+1</f>",
            b"<f t=\"shared\" si=\"0\" ref=\"A1:A9\">B1*2</f>",
            b"<f t=\"shared\" si=\"0\"/>",
            b"<is><t>x</t></is>",
            b"<is><r><rPr><b/></rPr><t>y</t></r></is>",
            b"<t xml:space=\"preserve\"> z </t>",
            b"<is/>",
            b"<t/>",
            b"<!--c-->",
            b"<![CDATA[q]]>",
            b"&amp;",
            b"&bogus;",
            b"&#10;",
            b"_x000A_",
            b" ",
            b"\n",
            b"<sheetData>",
            b"</sheetData>",
            b"\xff",
        ];
        for round in 0..6000 {
            let mut xml = sheets[next(sheets.len())].clone();
            // Mutate inside the rows most of the time; that is where the scanner works.
            let lo = xml.windows(10).position(|w| w == b"<sheetData").unwrap_or(0);
            for _ in 0..1 + next(3) {
                let at = if round % 4 == 0 { next(xml.len()) } else { lo + next(xml.len() - lo) };
                match next(5) {
                    0 => {
                        let end = (at + 1 + next(12)).min(xml.len());
                        xml.drain(at..end);
                    }
                    1 => {
                        let from = next(xml.len());
                        let piece = xml[from..(from + 1 + next(60)).min(xml.len())].to_vec();
                        xml.splice(at..at, piece);
                    }
                    2 if at < xml.len() => xml[at] = b"<>/\"'= &;:x0"[next(12)],
                    _ => {
                        let piece = snippets[next(snippets.len())];
                        xml.splice(at..at, piece.iter().copied());
                    }
                }
            }
            agrees(&xml);
        }
    }

    #[test]
    fn chunks_share_formulas_and_row_numbers() {
        let mut xml = String::from("<worksheet><sheetData>");
        for r in 1..=60 {
            // Row numbers are left out now and then; shared formulas run down columns B and C.
            xml.push_str(&if r % 9 == 0 { "<row>".to_string() } else { format!("<row r=\"{r}\">") });
            xml.push_str(&format!("<c r=\"A{r}\"><v>{r}</v></c>"));
            match r {
                1 => xml.push_str("<c r=\"B1\"><f t=\"shared\" si=\"0\" ref=\"B1:B60\">A1*2</f><v>2</v></c>"),
                30 => xml.push_str(
                    "<c r=\"B30\"><f t=\"shared\" si=\"0\" ref=\"B30:B60\">A30*3</f></c><c r=\"C30\"><f t=\"shared\" si=\"5\"/></c>",
                ),
                _ => xml.push_str(&format!("<c r=\"B{r}\"><f t=\"shared\" si=\"0\"/></c><c r=\"C{r}\"><f t=\"shared\" si=\"1\"/></c>")),
            }
            xml.push_str("</row>");
        }
        xml.push_str("</sheetData><mergeCells><mergeCell ref=\"A1:B1\"/></mergeCells></worksheet>");
        agrees(xml.as_bytes());
        let found = scan(xml.as_bytes(), &[], 150, 7).unwrap();
        assert_eq!(found.cells.len(), 120);
        assert_eq!(found.cells.iter().find(|c| (c.row, c.col) == (29, 2)).unwrap().formula.as_deref(), Some("A29*2"));
        assert_eq!(found.cells.iter().find(|c| (c.row, c.col) == (45, 2)).unwrap().formula.as_deref(), Some("A45*3"));

        // Rows out of order across chunks are sorted like anywhere else.
        let rows: Vec<String> = (1..=40)
            .rev()
            .map(|r| format!("<row r=\"{r}\"><c r=\"A{r}\" t=\"inlineStr\"><is><t>r{r} &amp; co</t></is></c></row>"))
            .collect();
        agrees(
            format!(
                "<x:worksheet>\n <x:sheetData>{}</x:sheetData></x:worksheet>",
                rows.join("\n").replace("<", "<x:").replace("<x:/", "</x:")
            )
            .as_bytes(),
        );
    }
}
