//! .xlsx (OOXML SpreadsheetML) reader producing the neutral `model::Workbook`.

mod sheet;
mod styles;
mod xml;

use crate::a1::Range;
use crate::model::{Sheet, Workbook};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::io::{Cursor, Read};
use std::sync::Arc;
use xml::{attr, attr_bool, attr_num, attr_q, fnv};
use zip::ZipArchive;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
type Zip<'a> = ZipArchive<Cursor<&'a [u8]>>;

fn read_part(zip: &mut Zip, path: &str) -> Option<Vec<u8>> {
    let path = path.trim_start_matches('/');
    let mut f = zip.by_name(path).ok()?;
    let mut buf = Vec::with_capacity(f.size() as usize);
    f.read_to_end(&mut buf).ok()?;
    Some(buf)
}

struct Rel {
    id: String,
    kind: String,
    target: String,
    external: bool,
}

fn parse_rels(xml: &[u8]) -> Vec<Rel> {
    let mut out = Vec::new();
    let mut reader = Reader::from_reader(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) if e.local_name().as_ref() == b"Relationship" => {
                let kind = attr(&e, b"Type").unwrap_or_default();
                out.push(Rel {
                    id: attr(&e, b"Id").unwrap_or_default(),
                    kind: kind.rsplit('/').next().unwrap_or("").to_string(),
                    target: attr(&e, b"Target").unwrap_or_default(),
                    external: attr(&e, b"TargetMode").as_deref() == Some("External"),
                });
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

/// Resolve a relationship target against the part that owns the rels file.
fn resolve(owner: &str, target: &str) -> String {
    if let Some(abs) = target.strip_prefix('/') {
        return abs.to_string();
    }
    let mut parts: Vec<&str> = owner.split('/').collect();
    parts.pop();
    for seg in target.split('/') {
        match seg {
            ".." => {
                parts.pop();
            }
            "." | "" => {}
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn rels_path(part: &str) -> String {
    match part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}

/// Shared string: text plus a hash of rich-text run formatting (0 = plain).
pub(crate) type SharedStr = (Arc<str>, u32);

/// Parses `<si>`-like content (shared strings, inline strings, comment text).
fn parse_shared_strings(xml: &[u8]) -> Vec<SharedStr> {
    let mut out = Vec::new();
    let mut reader = Reader::from_reader(xml);
    let mut text = String::new();
    let mut rich: Vec<u8> = Vec::new();
    let (mut in_t, mut in_rph, mut in_rpr) = (false, false, false);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                b"si" => {
                    text.clear();
                    rich.clear();
                }
                b"t" if !in_rph => in_t = true,
                b"rPh" => in_rph = true,
                b"rPr" => in_rpr = true,
                _ if in_rpr => rich.extend_from_slice(&e),
                _ => {}
            },
            Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                b"si" => out.push((Arc::from(""), 0)),
                _ if in_rpr => {
                    rich.extend_from_slice(&e);
                    rich.extend_from_slice(text.len().to_string().as_bytes());
                }
                _ => {}
            },
            Ok(Event::Text(t)) if in_t => match t.unescape() {
                Ok(s) => text.push_str(&s),
                Err(_) => text.push_str(&String::from_utf8_lossy(&t)),
            },
            Ok(Event::CData(t)) if in_t => text.push_str(&String::from_utf8_lossy(&t)),
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                b"t" => in_t = false,
                b"rPh" => in_rph = false,
                b"rPr" => in_rpr = false,
                b"si" => {
                    let h = if rich.is_empty() { 0 } else { (fnv(&rich) as u32).max(1) };
                    out.push((Arc::from(unescape_xstr(&text).as_str()), h));
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

/// OOXML escapes control characters as `_xHHHH_`.
pub(crate) fn unescape_xstr(s: &str) -> String {
    if !s.contains("_x") {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'_'
            && i + 6 < b.len()
            && b[i + 1] == b'x'
            && b[i + 6] == b'_'
            && let Some(ch) = s.get(i + 2..i + 6).and_then(|h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32)
        {
            out.push(ch);
            i += 7;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

struct SheetRef {
    name: String,
    state: String,
    path: String,
}

fn parse_comments(xml: &[u8]) -> Vec<((u32, u32), String)> {
    let mut out = Vec::new();
    let mut reader = Reader::from_reader(xml);
    let mut cur: Option<(u32, u32)> = None;
    let mut text = String::new();
    let mut in_t = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                b"comment" => {
                    cur = attr(&e, b"ref").and_then(|r| crate::a1::parse_cell(&r));
                    text.clear();
                }
                b"t" => in_t = true,
                _ => {}
            },
            Ok(Event::Text(t)) if in_t => {
                if let Ok(s) = t.unescape() {
                    text.push_str(&s)
                }
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                b"t" => in_t = false,
                b"comment" => {
                    if let Some(pos) = cur.take() {
                        out.push((pos, text.trim().to_string()));
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out.sort();
    out
}

fn parse_table(xml: &[u8]) -> Option<(String, Range)> {
    let mut reader = Reader::from_reader(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) if e.local_name().as_ref() == b"table" => {
                let name = attr(&e, b"displayName").or_else(|| attr(&e, b"name"))?;
                let range = Range::parse(&attr(&e, b"ref")?)?;
                return Some((name, range));
            }
            Ok(Event::Eof) | Err(_) => return None,
            _ => {}
        }
    }
}

/// Read a workbook from the raw bytes of an .xlsx/.xlsm/.xltx file.
/// An empty input yields an empty workbook (useful for added/deleted files).
pub fn read(bytes: &[u8]) -> Result<Workbook, Error> {
    if bytes.is_empty() {
        return Ok(Workbook::default());
    }
    let mut zip: Zip = ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("not a valid xlsx (zip) file: {e}"))?;

    // Locate the workbook part.
    let wb_path = read_part(&mut zip, "_rels/.rels")
        .map(|x| parse_rels(&x))
        .and_then(|rels| rels.into_iter().find(|r| r.kind == "officeDocument"))
        .map(|r| resolve("", &r.target))
        .unwrap_or_else(|| "xl/workbook.xml".to_string());
    let wb_xml = read_part(&mut zip, &wb_path).ok_or("missing workbook part (is this an .xlsx file?)")?;
    let wb_rels = read_part(&mut zip, &rels_path(&wb_path)).map(|x| parse_rels(&x)).unwrap_or_default();

    let mut wb = Workbook::default();
    let mut sheet_refs: Vec<SheetRef> = Vec::new();
    let mut names: Vec<(String, Option<usize>, String)> = Vec::new();
    {
        let mut reader = Reader::from_reader(&wb_xml[..]);
        let mut cur_name: Option<(String, Option<usize>)> = None;
        let mut text = String::new();
        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                    b"workbookPr" => wb.date1904 = attr_bool(&e, b"date1904").unwrap_or(false),
                    b"sheet" => {
                        let rid = attr_q(&e, b"r:id").or_else(|| attr(&e, b"id")).unwrap_or_default();
                        let path = wb_rels.iter().find(|r| r.id == rid).map(|r| resolve(&wb_path, &r.target)).unwrap_or_default();
                        sheet_refs.push(SheetRef {
                            name: attr(&e, b"name").unwrap_or_default(),
                            state: attr(&e, b"state").unwrap_or_else(|| "visible".into()),
                            path,
                        });
                    }
                    b"definedName" => {
                        cur_name = Some((attr(&e, b"name").unwrap_or_default(), attr_num(&e, b"localSheetId")));
                        text.clear();
                    }
                    _ => {}
                },
                Ok(Event::Text(t)) if cur_name.is_some() => {
                    if let Ok(s) = t.unescape() {
                        text.push_str(&s)
                    }
                }
                Ok(Event::End(e)) if e.local_name().as_ref() == b"definedName" => {
                    if let Some((n, local)) = cur_name.take() {
                        names.push((n, local, text.clone()));
                    }
                }
                Ok(Event::Eof) => break,
                Err(e) => return Err(format!("{wb_path}: {e}").into()),
                _ => {}
            }
        }
    }
    for (name, local, value) in names {
        // _xlnm._FilterDatabase mirrors the autofilter; pure noise.
        if name.starts_with("_xlnm._FilterDatabase") {
            continue;
        }
        let name = name.strip_prefix("_xlnm.").map(|n| n.replace('_', " ")).unwrap_or(name);
        let key = match local.and_then(|i| sheet_refs.get(i)) {
            Some(s) => format!("{name} ({})", s.name),
            None => name,
        };
        wb.defined_names.insert(key, value);
    }

    let part_of = |kind: &str, default: &str| -> String {
        wb_rels.iter().find(|r| r.kind == kind).map(|r| resolve(&wb_path, &r.target)).unwrap_or_else(|| resolve(&wb_path, default))
    };
    let theme = read_part(&mut zip, &part_of("theme", "theme/theme1.xml")).map(|x| styles::Theme::parse(&x)).unwrap_or_default();
    let sheet_styles = read_part(&mut zip, &part_of("styles", "styles.xml")).map(|x| styles::parse(&x, &theme)).unwrap_or_default();
    let sst = read_part(&mut zip, &part_of("sharedStrings", "sharedStrings.xml")).map(|x| parse_shared_strings(&x)).unwrap_or_default();

    // Embedded objects: hash them so image/chart swaps are visible.
    let embedded: Vec<String> = zip
        .file_names()
        .filter(|n| {
            (n.starts_with("xl/media/") || n.starts_with("xl/charts/") || n.starts_with("xl/drawings/") || n.starts_with("xl/embeddings/"))
                && !n.contains("/_rels/")
                && !n.ends_with('/')
                && !n.ends_with(".vml")
        })
        .map(str::to_string)
        .collect();
    for name in embedded {
        if let Some(data) = read_part(&mut zip, &name) {
            wb.parts.insert(name.trim_start_matches("xl/").to_string(), (fnv(&data), data.len() as u64));
        }
    }

    // Sheets parse in parallel; each worker gets its own (cheap) archive handle.
    let dxfs = &sheet_styles.dxfs;
    let sst = &sst;
    let results: Vec<Result<Sheet, Error>> = std::thread::scope(|scope| {
        let handles: Vec<_> = sheet_refs
            .iter()
            .map(|sr| {
                let mut zip = zip.clone();
                scope.spawn(move || -> Result<Sheet, Error> {
                    let mut sheet = Sheet { name: sr.name.clone(), state: sr.state.clone(), ..Default::default() };
                    if !sr.path.contains("worksheets/") {
                        // chartsheet / dialogsheet: no cell grid
                        return Ok(sheet);
                    }
                    let xml = read_part(&mut zip, &sr.path).ok_or_else(|| format!("missing sheet part {}", sr.path))?;
                    let rels = read_part(&mut zip, &rels_path(&sr.path)).map(|x| parse_rels(&x)).unwrap_or_default();
                    let links: Vec<(String, String)> =
                        rels.iter().filter(|r| r.external).map(|r| (r.id.clone(), r.target.clone())).collect();
                    sheet::parse(&xml, sst, dxfs, &links, &mut sheet).map_err(|e| format!("{}: {e}", sr.path))?;
                    for r in rels.iter().filter(|r| !r.external) {
                        let path = resolve(&sr.path, &r.target);
                        match r.kind.as_str() {
                            "comments" => {
                                if let Some(x) = read_part(&mut zip, &path) {
                                    sheet.comments = parse_comments(&x);
                                }
                            }
                            "table" => {
                                if let Some(t) = read_part(&mut zip, &path).and_then(|x| parse_table(&x)) {
                                    sheet.tables.push(t);
                                }
                            }
                            _ => {}
                        }
                    }
                    sheet.tables.sort();
                    Ok(sheet)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("sheet parser panicked".into()))).collect()
    });
    for r in results {
        wb.sheets.push(r?);
    }
    wb.styles = sheet_styles.styles;
    Ok(wb)
}
