//! Worksheet XML parser.

use super::rows;
use super::styles::Dxf;
use super::{Error, SharedStr, unescape_xstr};
use crate::a1::{Range, parse_cell_bytes};
use crate::formula;
use crate::model::{Cell, ColSpan, RowProps, Rule, Sheet, Value};
use crate::ooxml::xml::{attr, attr_bool, attr_num, attr_q, fnv};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum CellType {
    Number,
    Shared,
    Str,
    Inline,
    Bool,
    Error,
}

#[derive(PartialEq, Clone, Copy)]
enum Capture {
    None,
    V,
    F,
    InlineT,
    CfFormula,
    DvFormula1,
    DvFormula2,
}

pub(super) struct Pending {
    pub row: u32,
    pub col: u32,
    pub ty: CellType,
    pub style: u32,
    pub has_f: bool,
    pub shared_si: Option<u32>,
}

impl Pending {
    /// A cell at the next free position; `attr` then applies its attributes.
    pub fn new(row: u32, col: u32) -> Self {
        Pending { row, col, ty: CellType::Number, style: 0, has_f: false, shared_si: None }
    }

    /// Apply one attribute of a `<c>` element (qualified name, raw value).
    #[inline]
    pub fn attr(&mut self, key: &[u8], value: &[u8]) {
        match key {
            b"r" => {
                if let Some((r, c)) = parse_cell_bytes(value) {
                    self.row = r;
                    self.col = c;
                }
            }
            b"t" => {
                self.ty = match value {
                    b"s" => CellType::Shared,
                    b"str" | b"d" => CellType::Str,
                    b"inlineStr" => CellType::Inline,
                    b"b" => CellType::Bool,
                    b"e" => CellType::Error,
                    _ => CellType::Number,
                }
            }
            b"s" => self.style = parse_u32(value),
            _ => {}
        }
    }
}

/// Shared formulas seen so far: si -> (master row, master col, text).
pub(super) type SharedFormulas = HashMap<u32, (u32, u32, String)>;

/// A cell's value from the text of its `<v>` / `<is>` children, plus the
/// rich-text hash (`inline_rich`: the hashed run properties of an inline string).
#[inline]
pub(super) fn cell_value(ty: CellType, v: &str, is: &str, inline_rich: Option<&[u8]>, sst: &[SharedStr]) -> (Value, u32) {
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
            if let Some(bytes) = inline_rich {
                rich = (fnv(bytes) as u32).max(1);
            }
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

/// Row number and properties from a `<row>` element's attributes (looked up by local name).
#[inline]
pub(super) fn row_props<'a>(attr: impl Fn(&[u8]) -> Option<Cow<'a, str>>, prev_row: u32) -> (u32, Option<RowProps>) {
    let num = |name: &[u8]| attr(name);
    let flag = |name: &[u8]| attr(name).is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let row = num(b"r")
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|r| (1..=crate::a1::MAX_ROW).contains(r))
        .unwrap_or(prev_row.saturating_add(1))
        .min(crate::a1::MAX_ROW);
    let hidden = flag(b"hidden");
    let height = if flag(b"customHeight") { num(b"ht").and_then(|v| v.trim().parse::<f64>().ok()) } else { None };
    (row, (hidden || height.is_some()).then_some(RowProps { height, hidden }))
}

fn parse_u32(b: &[u8]) -> u32 {
    let mut n = 0u32;
    for &c in b {
        if c.is_ascii_digit() {
            n = n.wrapping_mul(10).wrapping_add((c - b'0') as u32);
        }
    }
    n
}

/// Parse a worksheet part into `sheet`.
///
/// Nearly all of a sheet is its `<sheetData>`: rows of plain cells. When that
/// block has the shape every mainstream writer produces, `rows::scan` reads
/// it directly (several chunks at once if it is large) and only the rest of
/// the document goes through the general XML parser. Anything out of the
/// ordinary anywhere, and the general parser reads the whole part instead.
/// `sheet` must be new: only its name and state survive. `threads` is how
/// many threads this sheet may keep busy.
pub fn parse(
    xml: &[u8],
    sst: &[SharedStr],
    dxfs: &[Dxf],
    links: &[(String, String)],
    sheet: &mut Sheet,
    threads: usize,
) -> Result<(), Error> {
    parse_chunked(xml, sst, dxfs, links, sheet, rows::CHUNK_BYTES, threads)
}

pub(super) fn parse_chunked(
    xml: &[u8],
    sst: &[SharedStr],
    dxfs: &[Dxf],
    links: &[(String, String)],
    sheet: &mut Sheet,
    chunk_bytes: usize,
    max_chunks: usize,
) -> Result<(), Error> {
    let Some(found) = rows::scan(xml, sst, chunk_bytes, max_chunks) else {
        return parse_general(xml, sst, dxfs, links, sheet);
    };
    // The document with its rows cut out is still a complete worksheet.
    let mut rest = Vec::with_capacity(found.start + xml.len() - found.end);
    rest.extend_from_slice(&xml[..found.start]);
    rest.extend_from_slice(&xml[found.end..]);
    let blank =
        |sheet: &mut Sheet| Sheet { name: std::mem::take(&mut sheet.name), state: std::mem::take(&mut sheet.state), ..Default::default() };
    *sheet = blank(sheet);
    // Cells or row properties outside <sheetData> would interleave with the scanned ones.
    if parse_general(&rest, sst, dxfs, links, sheet).is_ok() && sheet.cells.is_empty() && sheet.rows.is_empty() {
        sheet.cells = found.cells;
        sheet.rows = found.rows;
        return Ok(());
    }
    *sheet = blank(sheet);
    parse_general(xml, sst, dxfs, links, sheet)
}

pub(super) fn parse_general(
    xml: &[u8],
    sst: &[SharedStr],
    dxfs: &[Dxf],
    links: &[(String, String)],
    sheet: &mut Sheet,
) -> Result<(), Error> {
    let mut reader = Reader::from_reader(xml);
    let mut cells: Vec<Cell> = Vec::new();
    let mut sorted = true;
    let mut last_key = (0u32, 0u32);

    let mut cur_row = 0u32;
    let mut next_col = 1u32;
    let mut pending: Option<Pending> = None;
    let mut capture = Capture::None;
    let mut v = String::new();
    let mut f = String::new();
    let mut is = String::new();
    let mut in_rph = false;
    let mut inline_rich = false;
    let mut in_rpr = false;
    let mut rich_bytes: Vec<u8> = Vec::new();
    let mut depth = 0i32;
    let mut in_cf_rule = false;
    let mut cf_extra = String::new();
    let mut shared = SharedFormulas::new();

    // conditional formatting / validation builders
    let mut cf_sqref = String::new();
    let mut cf_rule = String::new();
    let mut cf_formulas: Vec<String> = Vec::new();
    let mut cf_dxf: Option<usize> = None;
    let mut dv: Option<(String, String)> = None; // (sqref, head)
    let mut dv_f = (String::new(), String::new());
    let mut text = String::new();

    macro_rules! finish_cell {
        () => {
            if let Some(p) = pending.take() {
                let (value, rich) = cell_value(p.ty, &v, &is, inline_rich.then_some(&rich_bytes[..]), sst);
                let formula: Option<Box<str>> = if p.has_f {
                    if let Some(si) = p.shared_si {
                        if f.is_empty() {
                            shared.get(&si).map(|(mr, mc, text)| {
                                formula::shift(text, p.row as i64 - *mr as i64, p.col as i64 - *mc as i64).into_boxed_str()
                            })
                        } else {
                            shared.insert(si, (p.row, p.col, f.clone()));
                            Some(f.as_str().into())
                        }
                    } else if f.is_empty() {
                        None
                    } else {
                        Some(f.as_str().into())
                    }
                } else {
                    None
                };
                if formula.is_some() || value != Value::Empty || p.style != 0 {
                    let key = (p.row, p.col);
                    if key <= last_key {
                        sorted = false;
                    }
                    last_key = key;
                    cells.push(Cell { row: p.row, col: p.col, value, formula, style: p.style, rich });
                }
                v.clear();
                f.clear();
                is.clear();
                inline_rich = false;
                rich_bytes.clear();
            }
        };
    }

    let start_cell = |e: &BytesStart, cur_row: u32, next_col: &mut u32| -> Pending {
        let mut p = Pending::new(cur_row, *next_col);
        for a in e.attributes().with_checks(false).flatten() {
            p.attr(a.key.as_ref(), &a.value);
        }
        *next_col = p.col + 1;
        p
    };

    loop {
        let ev = match reader.read_event() {
            Ok(ev) => ev,
            Err(e) => return Err(format!("XML error at byte {}: {e}", reader.buffer_position()).into()),
        };
        match ev {
            Event::Start(e) => {
                depth += 1;
                match e.local_name().as_ref() {
                    _ if in_rpr => rich_bytes.extend_from_slice(&e),
                    b"cfvo" | b"color" if in_cf_rule => cf_detail(&e, &mut cf_extra),
                    b"colorScale" | b"dataBar" | b"iconSet" if in_cf_rule => {
                        if let Some(set) = attr(&e, b"iconSet") {
                            cf_extra.push_str(&format!(" {set}"));
                        }
                    }
                    b"c" => pending = Some(start_cell(&e, cur_row, &mut next_col)),
                    b"v" if pending.is_some() => capture = Capture::V,
                    b"f" if pending.is_some() => {
                        capture = Capture::F;
                        if let Some(p) = pending.as_mut() {
                            p.has_f = true;
                            if attr(&e, b"t").as_deref() == Some("shared") {
                                p.shared_si = attr_num(&e, b"si");
                            }
                        }
                    }
                    b"t" if pending.is_some() && !in_rph => capture = Capture::InlineT,
                    b"rPh" => in_rph = true,
                    b"rPr" if pending.is_some() => {
                        inline_rich = true;
                        in_rpr = true;
                        rich_bytes.extend_from_slice(is.len().to_string().as_bytes());
                    }
                    b"row" => row_start(&e, sheet, &mut cur_row, &mut next_col),
                    b"conditionalFormatting" => cf_sqref = attr(&e, b"sqref").unwrap_or_default(),
                    b"cfRule" => {
                        cf_rule = cf_head(&e);
                        in_cf_rule = true;
                        cf_extra.clear();
                        cf_dxf = attr_num(&e, b"dxfId");
                        cf_formulas.clear();
                    }
                    b"formula" => {
                        capture = Capture::CfFormula;
                        text.clear();
                    }
                    b"dataValidation" => {
                        dv = Some((attr(&e, b"sqref").unwrap_or_default(), dv_head(&e)));
                        dv_f = Default::default();
                    }
                    b"formula1" => {
                        capture = Capture::DvFormula1;
                        text.clear();
                    }
                    b"formula2" => {
                        capture = Capture::DvFormula2;
                        text.clear();
                    }
                    other => simple_element(other, &e, sheet, links),
                }
            }
            Event::Empty(e) => match e.local_name().as_ref() {
                _ if in_rpr => rich_bytes.extend_from_slice(&e),
                b"cfvo" | b"color" if in_cf_rule => cf_detail(&e, &mut cf_extra),
                b"c" => {
                    pending = Some(start_cell(&e, cur_row, &mut next_col));
                    finish_cell!();
                }
                b"f" => {
                    if let Some(p) = pending.as_mut() {
                        p.has_f = true;
                        if attr(&e, b"t").as_deref() == Some("shared") {
                            p.shared_si = attr_num(&e, b"si");
                        }
                    }
                }
                b"row" => row_start(&e, sheet, &mut cur_row, &mut next_col),
                b"cfRule" => {
                    let tail = cf_tail("", attr_num(&e, b"dxfId"), dxfs);
                    sheet.cond_formats.push(Rule { sqref: cf_sqref.clone(), head: cf_head(&e), formulas: vec![], tail });
                }
                b"dataValidation" => {
                    sheet.validations.push(Rule { sqref: attr(&e, b"sqref").unwrap_or_default(), head: dv_head(&e), ..Default::default() });
                }
                other => simple_element(other, &e, sheet, links),
            },
            Event::Text(t) if capture != Capture::None => {
                let s = match t.unescape() {
                    Ok(s) => s,
                    Err(_) => String::from_utf8_lossy(&t).into_owned().into(),
                };
                match capture {
                    Capture::V => v.push_str(&s),
                    Capture::F => f.push_str(&s),
                    Capture::InlineT => is.push_str(&s),
                    _ => text.push_str(&s),
                }
            }
            Event::CData(t) if capture != Capture::None => {
                let s = String::from_utf8_lossy(&t);
                match capture {
                    Capture::V => v.push_str(&s),
                    Capture::F => f.push_str(&s),
                    Capture::InlineT => is.push_str(&s),
                    _ => text.push_str(&s),
                }
            }
            Event::End(e) => {
                depth -= 1;
                match e.local_name().as_ref() {
                    b"rPr" => in_rpr = false,
                    b"c" => finish_cell!(),
                    b"v" | b"f" | b"t" => capture = Capture::None,
                    b"rPh" => in_rph = false,
                    b"formula" => {
                        cf_formulas.push(std::mem::take(&mut text));
                        capture = Capture::None;
                    }
                    b"cfRule" => {
                        in_cf_rule = false;
                        let tail = cf_tail(&cf_extra, cf_dxf, dxfs);
                        sheet.cond_formats.push(Rule {
                            sqref: cf_sqref.clone(),
                            head: std::mem::take(&mut cf_rule),
                            formulas: std::mem::take(&mut cf_formulas),
                            tail,
                        });
                    }
                    b"formula1" => {
                        dv_f.0 = std::mem::take(&mut text);
                        capture = Capture::None;
                    }
                    b"formula2" => {
                        dv_f.1 = std::mem::take(&mut text);
                        capture = Capture::None;
                    }
                    b"dataValidation" => {
                        if let Some((sqref, head)) = dv.take() {
                            let (f1, f2) = std::mem::take(&mut dv_f);
                            let formulas = [f1, f2].into_iter().filter(|f| !f.is_empty()).collect();
                            sheet.validations.push(Rule { sqref, head, formulas, tail: String::new() });
                        }
                    }
                    _ => {}
                }
            }
            Event::Eof => {
                if depth != 0 {
                    return Err("sheet XML is truncated or malformed (unclosed elements)".into());
                }
                break;
            }
            _ => {}
        }
    }
    if !sorted {
        cells.sort_by_key(|c| (c.row, c.col));
        cells.dedup_by_key(|c| (c.row, c.col));
    }
    sheet.cells = cells;
    sheet.merges.sort();
    sheet.cond_formats.sort();
    sheet.validations.sort();
    sheet.hyperlinks.sort();
    Ok(())
}

fn row_start(e: &BytesStart, sheet: &mut Sheet, cur_row: &mut u32, next_col: &mut u32) {
    let (row, props) = row_props(|name| attr(e, name).map(Cow::Owned), *cur_row);
    *cur_row = row;
    *next_col = 1;
    if let Some(props) = props {
        sheet.rows.insert(row, props);
    }
}

fn cf_head(e: &BytesStart) -> String {
    let mut s = attr(e, b"type").unwrap_or_default();
    for key in [&b"operator"[..], b"text", b"timePeriod", b"rank", b"percent", b"bottom", b"aboveAverage"] {
        if let Some(v) = attr(e, key) {
            if key == b"operator" || key == b"text" || key == b"timePeriod" {
                s.push_str(&format!(" {v}"));
            } else {
                s.push_str(&format!(" {}={v}", String::from_utf8_lossy(key)));
            }
        }
    }
    s
}

/// Everything after the formulas: scale/bar/icon details and the applied format.
fn cf_tail(extra: &str, dxf: Option<usize>, dxfs: &[Dxf]) -> String {
    let mut s = extra.to_string();
    if let Some(d) = dxf.and_then(|i| dxfs.get(i)) {
        s.push_str(" → ");
        s.push_str(&d.describe());
    }
    s
}

/// Thresholds and colours of colour scales, data bars and icon sets.
fn cf_detail(e: &BytesStart, out: &mut String) {
    if e.local_name().as_ref() == b"cfvo" {
        out.push(' ');
        out.push_str(&attr(e, b"type").unwrap_or_default());
        if let Some(v) = attr(e, b"val") {
            out.push(':');
            out.push_str(&v);
        }
    } else if let Some(rgb) = attr(e, b"rgb") {
        out.push_str(&format!(" #{}", if rgb.len() == 8 { &rgb[2..] } else { &rgb }));
    } else if let Some(t) = attr(e, b"theme") {
        out.push_str(&format!(" theme{t}"));
    }
}

fn dv_head(e: &BytesStart) -> String {
    let mut s = attr(e, b"type").unwrap_or_else(|| "any".into());
    if let Some(op) = attr(e, b"operator") {
        s.push(' ');
        s.push_str(&op);
    }
    s
}

/// Elements whose attributes alone carry the information.
fn simple_element(name: &[u8], e: &BytesStart, sheet: &mut Sheet, links: &[(String, String)]) {
    match name {
        b"col" => {
            let min = attr_num(e, b"min").unwrap_or(1);
            let max = attr_num(e, b"max").unwrap_or(min);
            let hidden = attr_bool(e, b"hidden").unwrap_or(false);
            let width = attr_num::<f64>(e, b"width");
            let custom = attr_bool(e, b"customWidth").unwrap_or(false);
            // Non-custom widths are auto-computed defaults; treat as unset.
            let width = if custom { width } else { None };
            if hidden || width.is_some() {
                sheet.cols.push(ColSpan { min, max, width, hidden });
            }
        }
        b"mergeCell" => {
            if let Some(r) = attr(e, b"ref").and_then(|r| Range::parse(&r)) {
                sheet.merges.push(r);
            }
        }
        b"pane" => {
            if attr(e, b"state").is_some_and(|s| s.starts_with("frozen")) {
                sheet.freeze = attr(e, b"topLeftCell");
            }
        }
        b"tabColor" => {
            sheet.tab_color = attr(e, b"rgb").map(|c| format!("#{}", if c.len() == 8 { &c[2..] } else { &c }));
            if sheet.tab_color.is_none() {
                sheet.tab_color =
                    attr(e, b"theme").map(|t| format!("theme{t}")).or_else(|| attr(e, b"indexed").map(|t| format!("indexed{t}")));
            }
        }
        b"hyperlink" => {
            let Some(range) = attr(e, b"ref").and_then(|r| Range::parse(&r)) else { return };
            let rid = attr_q(e, b"r:id");
            let mut target = rid.and_then(|id| links.iter().find(|(i, _)| *i == id)).map(|(_, t)| t.clone()).unwrap_or_default();
            if let Some(loc) = attr(e, b"location") {
                target.push('#');
                target.push_str(&loc);
            }
            sheet.hyperlinks.push((range, target));
        }
        b"autoFilter" => sheet.auto_filter = attr(e, b"ref").and_then(|r| Range::parse(&r)),
        b"sheetProtection" => sheet.protected = attr_bool(e, b"sheet").unwrap_or(false),
        b"pageSetup" => {
            let mut parts = Vec::new();
            for key in [&b"orientation"[..], b"paperSize", b"scale", b"fitToWidth", b"fitToHeight"] {
                if let Some(v) = attr(e, key)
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
}
