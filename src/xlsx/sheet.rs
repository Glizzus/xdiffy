//! Worksheet XML parser.
//!
//! Nearly all of a sheet is its `<sheetData>`: rows of cells. A large one is
//! cut at row boundaries and its pieces are read side by side.

use super::styles::Dxf;
use super::{Error, SharedStr, unescape_xstr};
use crate::a1::{MAX_ROW, Range, parse_cell_bytes};
use crate::formula;
use crate::model::{Cell, ColSpan, RowProps, Rule, Sheet, Value};
use crate::ooxml::xml::{Reader, Tag, fnv, local};
use memchr::memmem;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq)]
enum CellType {
    Number,
    Shared,
    Str,
    Inline,
    Bool,
    Error,
}

/// Row data is read in parallel, in pieces no smaller than this.
const CHUNK_BYTES: usize = 1 << 20;

/// Fewer pieces than this and the rows are read in one instead: stitching
/// them back together has a cost that two or three do not repay.
const MIN_CHUNKS: usize = 4;

/// Shared formulas seen so far: si -> (master row, master col, text).
type SharedFormulas = HashMap<u32, (u32, u32, String)>;

fn number<T: std::str::FromStr>(value: &[u8]) -> Option<T> {
    std::str::from_utf8(value).ok()?.trim().parse().ok()
}

fn truthy(value: &[u8]) -> bool {
    value == b"1" || value.eq_ignore_ascii_case(b"true")
}

/// A cell's value from the text of its `<v>` / `<is>` children, plus the
/// rich-text hash (`inline_rich`: that of an inline string).
#[inline]
fn cell_value(ty: CellType, v: &str, is: &str, inline_rich: u32, sst: &[SharedStr]) -> (Value, u32) {
    let mut rich = 0u32;
    let value = match ty {
        CellType::Shared => match v.trim().parse::<usize>().ok().and_then(|i| sst.get(i)) {
            Some((s, r)) if !s.is_empty() => {
                rich = *r;
                Value::Text(s.clone())
            }
            _ => Value::Empty,
        },
        CellType::Str => {
            if v.is_empty() {
                Value::Empty
            } else {
                Value::Text(Arc::from(unescape_xstr(v).as_ref()))
            }
        }
        CellType::Inline => {
            rich = inline_rich;
            if is.is_empty() { Value::Empty } else { Value::Text(Arc::from(unescape_xstr(is).as_ref())) }
        }
        CellType::Bool => Value::Bool(v.trim() == "1"),
        CellType::Error => Value::Error(Arc::from(v)),
        CellType::Number => {
            let t = v.trim();
            if t.is_empty() {
                Value::Empty
            } else {
                match t.parse::<f64>() {
                    Ok(n) => Value::Number(n),
                    Err(_) => Value::Text(Arc::from(t)),
                }
            }
        }
    };
    (value, rich)
}

/// The text of a string item that was just opened (`<si>`, `<is>`, the
/// `<text>` of a comment): its runs joined, phonetic guides left out. With it
/// a hash of the formatting of its runs, 0 when it has none.
pub(super) fn string_item<'a>(r: &mut Reader<'a>) -> Result<(Cow<'a, str>, u32), String> {
    let depth = r.depth();
    let (mut text, mut rich) = (Cow::Borrowed(""), Vec::new());
    loop {
        let before = r.at;
        let Some((e, open)) = r.child(depth)? else { break };
        match e.local() {
            b"t" if open => {
                let piece = r.text()?;
                if text.is_empty() {
                    text = piece;
                } else {
                    text.to_mut().push_str(&piece);
                }
            }
            b"rPh" if open => r.skip()?,
            b"rPr" if open => {
                r.skip()?;
                rich.extend_from_slice(text.len().to_string().as_bytes());
                rich.extend_from_slice(r.since(before));
            }
            _ => {}
        }
    }
    Ok((text, if rich.is_empty() { 0 } else { (fnv(&rich) as u32).max(1) }))
}

/// The rows of one piece of a sheet.
#[derive(Default)]
struct Rows {
    cells: Vec<Cell>,
    props: Vec<(u32, RowProps)>,
    shared: SharedFormulas,
    /// Cells whose shared formula was not defined earlier in the piece: the
    /// index of the cell, the formula, and whether the cell stays even if the
    /// formula is never found.
    deferred: Vec<(usize, u32, bool)>,
    /// Cells are in strictly increasing (row, col) order.
    sorted: bool,
}

/// Read rows up to the end of `<sheetData>`, or of the input. `first` is
/// false for a piece that does not know the number of the row before it.
fn rows(r: &mut Reader, sst: &[SharedStr], first: bool) -> Result<Rows, String> {
    let mut out = Rows { cells: Vec::with_capacity(r.left() / 16), sorted: true, ..Default::default() };
    let (mut row, mut next_col, mut last_key) = (first.then_some(0u32), 1u32, (0u32, 0u32));
    let depth = r.depth();
    while let Some((e, open)) = r.child(depth)? {
        match e.local() {
            b"row" => {
                let (mut numbered, mut hidden, mut custom, mut height) = (None, false, false, None);
                for (key, value) in e.attrs() {
                    match local(key) {
                        b"r" => numbered = number::<u32>(value).filter(|n| (1..=MAX_ROW).contains(n)),
                        b"hidden" => hidden = truthy(value),
                        b"customHeight" => custom = truthy(value),
                        b"ht" => height = number::<f64>(value),
                        _ => {}
                    }
                }
                // Without a number of its own the row follows the previous one, which another piece may hold.
                let n = match (numbered, row) {
                    (Some(n), _) => n,
                    (None, Some(previous)) => previous.saturating_add(1).min(MAX_ROW),
                    (None, None) => return Err("a row without a number".into()),
                };
                let height = height.filter(|_| custom);
                if hidden || height.is_some() {
                    out.props.push((n, RowProps { height, hidden }));
                }
                (row, next_col) = (Some(n), 1);
            }
            b"c" => {
                let (mut at, mut ty, mut style) = ((row.unwrap_or(0), next_col), CellType::Number, 0u32);
                for (key, value) in e.attrs() {
                    match key {
                        b"r" => at = parse_cell_bytes(value).unwrap_or(at),
                        b"t" => {
                            ty = match value {
                                b"s" => CellType::Shared,
                                b"str" | b"d" => CellType::Str,
                                b"inlineStr" => CellType::Inline,
                                b"b" => CellType::Bool,
                                b"e" => CellType::Error,
                                _ => CellType::Number,
                            }
                        }
                        b"s" => {
                            style = value
                                .iter()
                                .filter(|c| c.is_ascii_digit())
                                .fold(0, |n, c| n.wrapping_mul(10).wrapping_add((c - b'0') as u32))
                        }
                        _ => {}
                    }
                }
                next_col = at.1 + 1;
                let (mut v, mut f, mut is) = (Cow::Borrowed(""), None, (Cow::Borrowed(""), 0));
                let mut shared_si = None;
                let inside = r.depth();
                while open && let Some((t, open)) = r.child(inside)? {
                    match t.local() {
                        b"v" if open => v = r.text()?,
                        b"f" => {
                            if t.attrs().any(|(k, v)| local(k) == b"t" && v == b"shared") {
                                shared_si = t.num::<u32>(b"si");
                            }
                            f = Some(if open { r.text()? } else { Cow::Borrowed("") });
                        }
                        b"is" if open => is = string_item(r)?,
                        _ if open => r.skip()?,
                        _ => {}
                    }
                }
                let (value, rich) = cell_value(ty, &v, &is.0, is.1, sst);
                let mut unresolved = None;
                let formula: Option<Box<str>> = match (f.as_deref(), shared_si) {
                    (None, _) => None,
                    (Some(""), Some(si)) => match out.shared.get(&si) {
                        Some((mr, mc, text)) => Some(formula::shift(text, at.0 as i64 - *mr as i64, at.1 as i64 - *mc as i64).into()),
                        // In the first piece, an unknown si is simply unknown. Later ones ask the pieces before them.
                        None => {
                            unresolved = (!first).then_some(si);
                            None
                        }
                    },
                    (Some(f), Some(si)) => {
                        out.shared.insert(si, (at.0, at.1, f.to_string()));
                        Some(f.into())
                    }
                    (Some(f), None) => (!f.is_empty()).then(|| f.into()),
                };
                let keep = formula.is_some() || value != Value::Empty || style != 0;
                if let Some(si) = unresolved {
                    out.deferred.push((out.cells.len(), si, keep));
                } else if !keep {
                    continue;
                }
                out.sorted &= at > last_key;
                last_key = at;
                out.cells.push(Cell { row: at.0, col: at.1, value, formula, style, rich });
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The rows of `xml[start..end]`, read in at most `max_chunks` pieces of
/// `chunk_bytes` or more, each starting at a `<row`. `None` when that is not
/// worth it or does not work out (say, a piece that starts with a row without
/// a number, or a cut that fell in the middle of something).
fn rows_in_pieces(
    xml: &[u8],
    start: usize,
    end: usize,
    prefix: &[u8],
    sst: &[SharedStr],
    chunk_bytes: usize,
    max_chunks: usize,
) -> Option<Vec<Rows>> {
    let pieces = ((end - start) / chunk_bytes.max(1)).clamp(1, max_chunks.max(1));
    if pieces < MIN_CHUNKS {
        return None;
    }
    let needle = [b"<", prefix, b"row"].concat();
    let mut cuts = vec![start];
    'cut: for k in 1..pieces {
        let mut at = start + (end - start) / pieces * k;
        // The next row start at or after `at`.
        loop {
            let Some(found) = memmem::find(&xml[at..end], &needle) else { break 'cut };
            at += found;
            if matches!(xml[at + needle.len()], b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/') {
                break;
            }
            at += 1;
        }
        if at > *cuts.last()? {
            cuts.push(at);
        }
    }
    cuts.push(end);
    std::thread::scope(|scope| {
        let piece = |k: usize| rows(&mut Reader::new(&xml[cuts[k]..cuts[k + 1]]), sst, k == 0).ok();
        let handles: Vec<_> = (1..cuts.len() - 1).map(|k| scope.spawn(move || piece(k))).collect();
        let head = piece(0);
        let rest: Option<Vec<Rows>> = handles.into_iter().map(|h| h.join().ok().flatten()).collect();
        Some(std::iter::once(head?).chain(rest?).collect())
    })
}

/// Read the rows of the `<sheetData>` element `e`, which was just opened, into `sheet`.
fn sheet_data(
    r: &mut Reader,
    xml: &[u8],
    e: &Tag,
    sst: &[SharedStr],
    sheet: &mut Sheet,
    chunk_bytes: usize,
    max_chunks: usize,
) -> Result<(), String> {
    let (start, prefix) = (r.at, &e.name[..e.name.len() - e.local().len()]);
    // Where the rows seem to end: the reading decides whether they do.
    let end = if xml.len() - start > chunk_bytes.saturating_mul(2) { memmem::rfind(xml, &[b"</", e.name, b">"].concat()) } else { None };
    let pieces = match end
        .filter(|end| *end > start)
        .and_then(|end| Some((end, rows_in_pieces(xml, start, end, prefix, sst, chunk_bytes, max_chunks)?)))
    {
        Some((end, pieces)) => {
            r.at = end;
            pieces
        }
        None => vec![rows(r, sst, true)?],
    };
    let single = pieces.len() == 1;
    let mut sorted = true;
    let mut shared = SharedFormulas::new();
    if !single {
        sheet.cells.reserve_exact(pieces.iter().map(|p| p.cells.len()).sum());
    }
    for mut piece in pieces {
        // Shared formulas whose master sits in an earlier piece.
        let mut dropped = false;
        for &(index, si, keep) in &piece.deferred {
            let cell = &mut piece.cells[index];
            if let Some((mr, mc, text)) = shared.get(&si) {
                cell.formula = Some(formula::shift(text, cell.row as i64 - *mr as i64, cell.col as i64 - *mc as i64).into());
            } else if !keep {
                // Mark for removal: such a cell holds nothing.
                cell.row = 0;
                dropped = true;
            }
        }
        if dropped {
            piece.cells.retain(|c| c.row != 0);
            piece.sorted = piece.cells.is_sorted_by(|x, y| (x.row, x.col) < (y.row, y.col));
        }
        shared.extend(piece.shared);
        sorted &= piece.sorted
            && match (sheet.cells.last(), piece.cells.first()) {
                (Some(x), Some(y)) => (x.row, x.col) < (y.row, y.col),
                _ => true,
            };
        sheet.rows.extend(piece.props);
        if single {
            sheet.cells = piece.cells;
        } else {
            sheet.cells.append(&mut piece.cells);
        }
    }
    if !sorted {
        sheet.cells.sort_by_key(|c| (c.row, c.col));
        sheet.cells.dedup_by_key(|c| (c.row, c.col));
    }
    Ok(())
}

/// Parse a worksheet part into `sheet`. `threads` is how many threads this sheet may keep busy.
pub fn parse(
    xml: &[u8],
    sst: &[SharedStr],
    dxfs: &[Dxf],
    links: &[(String, String)],
    sheet: &mut Sheet,
    threads: usize,
) -> Result<(), Error> {
    Ok(parse_chunked(xml, sst, dxfs, links, sheet, CHUNK_BYTES, threads)?)
}

fn parse_chunked(
    xml: &[u8],
    sst: &[SharedStr],
    dxfs: &[Dxf],
    links: &[(String, String)],
    sheet: &mut Sheet,
    chunk_bytes: usize,
    max_chunks: usize,
) -> Result<(), String> {
    let mut r = Reader::new(xml);
    let mut cf_sqref = String::new();
    while let Some((e, open)) = r.child(0)? {
        let inside = r.depth();
        match e.local() {
            b"sheetData" if open => sheet_data(&mut r, xml, &e, sst, sheet, chunk_bytes, max_chunks)?,
            b"conditionalFormatting" => cf_sqref = e.attr(b"sqref").unwrap_or_default(),
            b"cfRule" => {
                let (mut formulas, mut extra) = (Vec::new(), String::new());
                while open && let Some((t, open)) = r.child(inside)? {
                    match t.local() {
                        b"formula" if open => formulas.push(r.text()?.into_owned()),
                        b"cfvo" | b"color" => cf_detail(&t, &mut extra),
                        b"colorScale" | b"dataBar" | b"iconSet" => {
                            if let Some(set) = t.attr(b"iconSet") {
                                extra.push_str(&format!(" {set}"));
                            }
                        }
                        _ => {}
                    }
                }
                // Everything after the formulas: scale/bar/icon details and the applied format.
                if let Some(d) = e.num::<usize>(b"dxfId").and_then(|i| dxfs.get(i)) {
                    extra.push_str(" → ");
                    extra.push_str(&d.describe());
                }
                sheet.cond_formats.push(Rule { sqref: cf_sqref.clone(), head: cf_head(&e), formulas, tail: extra });
            }
            b"dataValidation" => {
                let mut formulas = [String::new(), String::new()];
                while open && let Some((t, open)) = r.child(inside)? {
                    match t.local() {
                        b"formula1" if open => formulas[0] = r.text()?.into_owned(),
                        b"formula2" if open => formulas[1] = r.text()?.into_owned(),
                        _ => {}
                    }
                }
                let formulas = formulas.into_iter().filter(|f| !f.is_empty()).collect();
                sheet.validations.push(Rule {
                    sqref: e.attr(b"sqref").unwrap_or_default(),
                    head: dv_head(&e),
                    formulas,
                    tail: String::new(),
                });
            }
            other => simple_element(other, &e, sheet, links),
        }
    }
    sheet.merges.sort();
    sheet.cond_formats.sort();
    sheet.validations.sort();
    sheet.hyperlinks.sort();
    Ok(())
}

fn cf_head(e: &Tag) -> String {
    let mut s = e.attr(b"type").unwrap_or_default();
    for key in [&b"operator"[..], b"text", b"timePeriod", b"rank", b"percent", b"bottom", b"aboveAverage"] {
        if let Some(v) = e.attr(key) {
            if key == b"operator" || key == b"text" || key == b"timePeriod" {
                s.push_str(&format!(" {v}"));
            } else {
                s.push_str(&format!(" {}={v}", String::from_utf8_lossy(key)));
            }
        }
    }
    s
}

/// Thresholds and colours of colour scales, data bars and icon sets.
fn cf_detail(e: &Tag, out: &mut String) {
    if e.local() == b"cfvo" {
        out.push(' ');
        out.push_str(&e.attr(b"type").unwrap_or_default());
        if let Some(v) = e.attr(b"val") {
            out.push(':');
            out.push_str(&v);
        }
    } else if let Some(rgb) = e.attr(b"rgb") {
        out.push_str(&format!(" #{}", if rgb.len() == 8 { &rgb[2..] } else { &rgb }));
    } else if let Some(t) = e.attr(b"theme") {
        out.push_str(&format!(" theme{t}"));
    }
}

fn dv_head(e: &Tag) -> String {
    let mut s = e.attr(b"type").unwrap_or_else(|| "any".into());
    if let Some(op) = e.attr(b"operator") {
        s.push(' ');
        s.push_str(&op);
    }
    s
}

/// Elements whose attributes alone carry the information.
fn simple_element(name: &[u8], e: &Tag, sheet: &mut Sheet, links: &[(String, String)]) {
    match name {
        b"col" => {
            let min = e.num(b"min").unwrap_or(1);
            let max = e.num(b"max").unwrap_or(min);
            let hidden = e.flag(b"hidden").unwrap_or(false);
            let width = e.num::<f64>(b"width");
            let custom = e.flag(b"customWidth").unwrap_or(false);
            // Non-custom widths are auto-computed defaults; treat as unset.
            let width = if custom { width } else { None };
            if hidden || width.is_some() {
                sheet.cols.push(ColSpan { min, max, width, hidden });
            }
        }
        b"mergeCell" => {
            if let Some(r) = e.attr(b"ref").and_then(|r| Range::parse(&r)) {
                sheet.merges.push(r);
            }
        }
        b"pane" => {
            if e.attr(b"state").is_some_and(|s| s.starts_with("frozen")) {
                sheet.freeze = e.attr(b"topLeftCell");
            }
        }
        b"tabColor" => {
            sheet.tab_color = e.attr(b"rgb").map(|c| format!("#{}", if c.len() == 8 { &c[2..] } else { &c }));
            if sheet.tab_color.is_none() {
                sheet.tab_color =
                    e.attr(b"theme").map(|t| format!("theme{t}")).or_else(|| e.attr(b"indexed").map(|t| format!("indexed{t}")));
            }
        }
        b"hyperlink" => {
            let Some(range) = e.attr(b"ref").and_then(|r| Range::parse(&r)) else { return };
            let rid = e.attr_q(b"r:id");
            let mut target = rid.and_then(|id| links.iter().find(|(i, _)| *i == id)).map(|(_, t)| t.clone()).unwrap_or_default();
            if let Some(loc) = e.attr(b"location") {
                target.push('#');
                target.push_str(&loc);
            }
            sheet.hyperlinks.push((range, target));
        }
        b"autoFilter" => sheet.auto_filter = e.attr(b"ref").and_then(|r| Range::parse(&r)),
        b"sheetProtection" => sheet.protected = e.flag(b"sheet").unwrap_or(false),
        b"pageSetup" => {
            let mut parts = Vec::new();
            for key in [&b"orientation"[..], b"paperSize", b"scale", b"fitToWidth", b"fitToHeight"] {
                if let Some(v) = e.attr(key)
                    && !(key == b"orientation" && v == "default")
                {
                    parts.push(format!("{}={v}", String::from_utf8_lossy(key)));
                }
            }
            if !parts.is_empty() {
                sheet.page_setup = Some(parts.join(" "));
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_assorted_xml_shapes() {
        // Namespace prefixes, inline strings, shared formulas, cells and rows
        // without `r`, booleans, errors, entities, rich inline text.
        let xml = br#"<?xml version="1.0"?>
<x:worksheet xmlns:x="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <x:sheetViews><x:sheetView><x:pane ySplit="1" topLeftCell="A2" state="frozen"/></x:sheetView></x:sheetViews>
  <x:cols><x:col min="2" max="3" width="20.5" customWidth="1"/></x:cols>
  <x:sheetData>
    <x:row>
      <x:c t="inlineStr"><x:is><x:t>a &amp; b</x:t></x:is></x:c>
      <x:c t="s"><x:v>1</x:v></x:c>
      <x:c t="b"><x:v>1</x:v></x:c>
      <x:c t="e"><x:v>#N/A</x:v></x:c>
    </x:row>
    <x:row r="3" ht="30" customHeight="1">
      <x:c r="B3"><x:f t="shared" si="0" ref="B3:B5">A3*2</x:f><x:v>2</x:v></x:c>
      <x:c r="D3" t="str"><x:f>"x"&amp;"y"</x:f><x:v>xy</x:v></x:c>
    </x:row>
    <x:row r="4"><x:c r="B4"><x:f t="shared" si="0"/><x:v>4</x:v></x:c></x:row>
    <x:row r="5"><x:c r="A5" t="inlineStr"><x:is><x:r><x:rPr><x:b/></x:rPr><x:t>bold</x:t></x:r><x:r><x:t> plain</x:t></x:r></x:is></x:c>
      <x:c r="B5" s="3"/></x:row>
  </x:sheetData>
  <x:mergeCells><x:mergeCell ref="A7:C7"/></x:mergeCells>
  <x:dataValidations><x:dataValidation type="list" sqref="A1:A3"><x:formula1>"a,b"</x:formula1></x:dataValidation></x:dataValidations>
</x:worksheet>"#;
        let sst: Vec<SharedStr> = vec![(Arc::from("zero"), 0), (Arc::from("one"), 0)];
        let mut sheet = Sheet::default();
        parse(xml, &sst, &[], &[], &mut sheet, 1).unwrap();
        let get = |r: u32, c: u32| sheet.cells.iter().find(|x| (x.row, x.col) == (r, c)).unwrap();
        assert_eq!(get(1, 1).value, Value::Text(Arc::from("a & b")));
        assert_eq!(get(1, 2).value, Value::Text(Arc::from("one")));
        assert_eq!(get(1, 3).value, Value::Bool(true));
        assert_eq!(get(1, 4).value, Value::Error(Arc::from("#N/A")));
        assert_eq!(get(3, 2).formula.as_deref(), Some("A3*2"));
        assert_eq!(get(4, 2).formula.as_deref(), Some("A4*2"));
        assert_eq!(get(3, 4).formula.as_deref(), Some("\"x\"&\"y\""));
        assert_eq!(get(5, 1).value, Value::Text(Arc::from("bold plain")));
        assert_ne!(get(5, 1).rich, 0);
        assert_eq!(get(5, 2).style, 3);
        assert_eq!(sheet.cells.len(), 9);
        assert_eq!(sheet.freeze.as_deref(), Some("A2"));
        assert_eq!(sheet.cols[0].width, Some(20.5));
        assert_eq!(sheet.rows[&3].height, Some(30.0));
        assert_eq!(sheet.merges[0].to_string(), "A7:C7");
        assert_eq!((sheet.validations[0].sqref.as_str(), sheet.validations[0].describe().as_str()), ("A1:A3", "list \"a,b\""));
    }

    /// Reading the rows in pieces must give what reading them in one gives.
    #[test]
    fn rows_read_in_pieces_are_the_same_rows() {
        let row = |r: u32, f: &str| {
            format!(r#"<row r="{r}"><c r="A{r}" t="inlineStr"><is><t>k{r}</t></is></c><c r="B{r}"><v>{r}</v></c><c r="C{r}">{f}</c></row>"#)
        };
        let mut xml =
            String::from(r#"<worksheet><sheetData><row r="1"><c r="C1"><f t="shared" si="0" ref="C1:C400">A1&amp;B1</f></c></row>"#);
        (2..=400).for_each(|r| xml += &row(r, r#"<f t="shared" si="0"/>"#));
        // Out of order, a master formula late in the sheet, and a cell that follows an unknown one.
        xml += &row(900, r#"<f t="shared" si="1">B900</f>"#);
        xml += &row(901, r#"<f t="shared" si="1"/>"#);
        xml += &row(500, r#"<f t="shared" si="7"/>"#);
        xml += "</sheetData></worksheet>";
        let read = |chunk_bytes: usize| {
            let mut sheet = Sheet::default();
            parse_chunked(xml.as_bytes(), &[], &[], &[], &mut sheet, chunk_bytes, 7).unwrap();
            format!("{sheet:?}")
        };
        let whole = read(usize::MAX);
        assert!(whole.contains("A400&B400") && whole.contains("B901"));
        assert!(read(1000) == whole && read(0) == whole);
        // A piece that cannot tell its row numbers is no reason to fail.
        let unnumbered = xml.replace(r#"<row r="300">"#, "<row>");
        let mut sheet = Sheet::default();
        parse_chunked(unnumbered.as_bytes(), &[], &[], &[], &mut sheet, 1000, 7).unwrap();
        assert_eq!(format!("{sheet:?}"), whole);
    }
}
