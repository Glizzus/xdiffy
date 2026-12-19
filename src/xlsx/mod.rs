//! .xlsx (OOXML SpreadsheetML) reader producing the neutral `model::Workbook`.

mod rows;
mod sheet;
mod styles;
mod xml;

use crate::a1::Range;
use crate::model::{Sheet, Workbook};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::borrow::Cow;
use std::io::{Cursor, Read};
use std::sync::{Arc, Mutex};
use xml::{attr, attr_bool, attr_num, attr_q, fnv};
use zip::ZipArchive;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
type Zip<'a> = ZipArchive<Cursor<&'a [u8]>>;

/// Decoded parts of one archive, for reuse by the other archive of a pair.
/// Two versions of a workbook usually share most parts byte for byte.
#[derive(Default)]
struct PartCache<'a> {
    parts: Vec<CachedPart<'a>>,
    /// The parsed theme, and the stylesheet resolved against it.
    theme: Option<(Stored<'a>, styles::Theme)>,
    styles: Option<(Stored<'a>, styles::Theme, styles::StyleSheet)>,
}

/// Identity of a part's content: how it is stored, its checksum and its stored bytes.
#[derive(Clone, Copy, PartialEq)]
struct Stored<'a> {
    method: zip::CompressionMethod,
    crc: u32,
    size: usize,
    raw: &'a [u8],
}

struct CachedPart<'a> {
    stored: Stored<'a>,
    data: Arc<Vec<u8>>,
}

/// An opened archive: the zip directory plus the bytes it indexes.
#[derive(Clone)]
struct Pkg<'a> {
    zip: Zip<'a>,
    bytes: &'a [u8],
    cache: Option<&'a Mutex<PartCache<'a>>>,
}

/// Where a part's stored bytes are, and what they should decode to.
struct Entry<'a> {
    index: usize,
    method: zip::CompressionMethod,
    raw: Option<&'a [u8]>,
    size: usize,
    crc: u32,
}

impl<'a> Entry<'a> {
    fn stored(&self) -> Option<Stored<'a>> {
        self.raw.map(|raw| Stored { method: self.method, crc: self.crc, size: self.size, raw })
    }
}

impl<'a> Pkg<'a> {
    fn entry(&mut self, path: &str) -> Option<Entry<'a>> {
        let index = self.zip.index_for_name(path.trim_start_matches('/'))?;
        let f = self.zip.by_index_raw(index).ok()?;
        let (start, len) = (f.data_start() as usize, f.compressed_size() as usize);
        let raw = if f.encrypted() { None } else { self.bytes.get(start..start.checked_add(len)?) };
        Some(Entry { index, method: f.compression(), raw, size: f.size() as usize, crc: f.crc32() })
    }

    /// Uncompressed size of a part, 0 if it does not exist.
    fn size_of(&mut self, path: &str) -> u64 {
        self.entry(path).map_or(0, |e| e.size as u64)
    }
}

/// Read and decompress one part. Deflated and stored parts are decoded straight
/// from the in-memory archive; anything else goes through the zip crate.
fn read_part(pkg: &mut Pkg, path: &str) -> Option<Arc<Vec<u8>>> {
    let e = pkg.entry(path)?;
    if let (Some(cache), Some(stored)) = (pkg.cache, e.stored())
        && let Some(hit) = cache.lock().ok()?.parts.iter().find(|p| p.stored == stored)
    {
        return Some(hit.data.clone());
    }
    let buf = match (e.method, e.raw) {
        (zip::CompressionMethod::Stored, Some(raw)) if raw.len() == e.size => Some(raw.to_vec()),
        (zip::CompressionMethod::Deflated, Some(raw)) => {
            let options = zune_inflate::DeflateOptions::default().set_size_hint(e.size.max(1)).set_limit(e.size.max(1));
            zune_inflate::DeflateDecoder::new_with_options(raw, options).decode_deflate().ok().filter(|b| b.len() == e.size)
        }
        _ => None,
    };
    let data = match buf {
        Some(buf) if crc32fast::hash(&buf) == e.crc => Arc::new(buf),
        // Unusual method, or the fast path disagreed with the directory: let the zip crate decide.
        _ => {
            let mut f = pkg.zip.by_index(e.index).ok()?;
            let mut buf = Vec::with_capacity(f.size() as usize);
            f.read_to_end(&mut buf).ok()?;
            Arc::new(buf)
        }
    };
    if let (Some(cache), Some(stored)) = (pkg.cache, e.stored()) {
        cache.lock().ok()?.parts.push(CachedPart { stored, data: data.clone() });
    }
    Some(data)
}

/// Enough of a theme part to hold its colour scheme, which comes first.
const THEME_PREFIX_BYTES: usize = 4096;

/// The theme's colours. Themes are large and only their first kilobyte or two
/// is of interest, so decoding stops early when it can.
fn read_theme(pkg: &mut Pkg, path: &str) -> Option<styles::Theme> {
    let e = pkg.entry(path)?;
    if let Some(cache) = pkg.cache
        && let Some((key, theme)) = &cache.lock().ok()?.theme
        && Some(*key) == e.stored()
    {
        return Some(theme.clone());
    }
    let mut theme = None;
    if let (zip::CompressionMethod::Deflated, Some(raw)) = (e.method, e.raw)
        && e.size > THEME_PREFIX_BYTES * 2
    {
        let options = zune_inflate::DeflateOptions::default().set_size_hint(THEME_PREFIX_BYTES * 2).set_limit(THEME_PREFIX_BYTES);
        let head = match zune_inflate::DeflateDecoder::new_with_options(raw, options).decode_deflate() {
            Ok(all) => all,
            Err(e) => e.data,
        };
        theme = Some(styles::Theme::parse_prefix(&head)).filter(|(_, complete)| *complete).map(|(theme, _)| theme);
    }
    let theme = match theme {
        Some(theme) => theme,
        None => styles::Theme::parse(&read_part(pkg, path)?),
    };
    if let (Some(cache), Some(key)) = (pkg.cache, e.stored()) {
        cache.lock().ok()?.theme = Some((key, theme.clone()));
    }
    Some(theme)
}

/// The stylesheet, resolved against `theme`.
fn read_styles(pkg: &mut Pkg, path: &str, theme: &styles::Theme) -> Option<styles::StyleSheet> {
    let e = pkg.entry(path)?;
    if let Some(cache) = pkg.cache
        && let Some((key, with, sheet)) = &cache.lock().ok()?.styles
        && Some(*key) == e.stored()
        && with == theme
    {
        return Some(sheet.clone());
    }
    let sheet = styles::parse(&read_part(pkg, path)?, theme);
    if let (Some(cache), Some(key)) = (pkg.cache, e.stored()) {
        cache.lock().ok()?.styles = Some((key, theme.clone(), sheet.clone()));
    }
    Some(sheet)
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
                    out.push((Arc::from(unescape_xstr(&text).as_ref()), h));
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
pub(crate) fn unescape_xstr(s: &str) -> Cow<'_, str> {
    if !s.as_bytes().windows(2).any(|w| w == b"_x") {
        return Cow::Borrowed(s);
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
    Cow::Owned(out)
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

/// Below this much sheet XML (uncompressed, all sheets), parse on the calling thread.
const PARALLEL_SHEET_BYTES: u64 = 512 * 1024;

fn read_sheet(zip: &mut Pkg, sr: &SheetRef, sst: &[SharedStr], dxfs: &[styles::Dxf], threads: usize) -> Result<Sheet, Error> {
    let mut sheet = Sheet { name: sr.name.clone(), state: sr.state.clone(), ..Default::default() };
    if !sr.path.contains("worksheets/") {
        // chartsheet / dialogsheet: no cell grid
        return Ok(sheet);
    }
    let xml = read_part(zip, &sr.path).ok_or_else(|| format!("missing sheet part {}", sr.path))?;
    let rels = read_part(zip, &rels_path(&sr.path)).map(|x| parse_rels(&x)).unwrap_or_default();
    let links: Vec<(String, String)> = rels.iter().filter(|r| r.external).map(|r| (r.id.clone(), r.target.clone())).collect();
    sheet::parse(&xml, sst, dxfs, &links, &mut sheet, threads).map_err(|e| format!("{}: {e}", sr.path))?;
    for r in rels.iter().filter(|r| !r.external) {
        let path = resolve(&sr.path, &r.target);
        match r.kind.as_str() {
            "comments" => {
                if let Some(x) = read_part(zip, &path) {
                    sheet.comments = parse_comments(&x);
                }
            }
            "table" => {
                if let Some(t) = read_part(zip, &path).and_then(|x| parse_table(&x)) {
                    sheet.tables.push(t);
                }
            }
            _ => {}
        }
    }
    sheet.tables.sort();
    Ok(sheet)
}

/// Read a workbook from the raw bytes of an .xlsx/.xlsm/.xltx file.
/// An empty input yields an empty workbook (useful for added/deleted files).
pub fn read(bytes: &[u8]) -> Result<Workbook, Error> {
    read_with(bytes, None, workers())
}

fn workers() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get())
}

/// Above this size (both files together) a pair is read on two threads.
const PARALLEL_PAIR_BYTES: usize = 128 * 1024;

/// Read the two workbooks of a comparison; the same as two calls to `read`, but faster.
///
/// Small pairs are read one after the other, and a part that is byte-for-byte
/// the same in both files (theme, styles, untouched sheets...) is decompressed
/// once. Large pairs are read side by side.
pub fn read_pair(old: &[u8], new: &[u8]) -> (Result<Workbook, Error>, Result<Workbook, Error>) {
    if old.len() + new.len() >= PARALLEL_PAIR_BYTES {
        let half = (workers() / 2).max(1);
        return std::thread::scope(|s| {
            let h = s.spawn(move || read_with(old, None, half));
            let b = read_with(new, None, half);
            (h.join().unwrap_or_else(|_| Err("reader panicked".into())), b)
        });
    }
    let cache = Mutex::new(PartCache::default());
    (read_with(old, Some(&cache), 1), read_with(new, Some(&cache), 1))
}

/// `threads`: how many threads this read may keep busy.
fn read_with<'a>(bytes: &'a [u8], cache: Option<&'a Mutex<PartCache<'a>>>, threads: usize) -> Result<Workbook, Error> {
    if bytes.is_empty() {
        return Ok(Workbook::default());
    }
    let zip: Zip = ZipArchive::new(Cursor::new(bytes)).map_err(|e| format!("not a valid xlsx (zip) file: {e}"))?;
    let mut zip = Pkg { zip, bytes, cache };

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
    let theme = read_theme(&mut zip, &part_of("theme", "theme/theme1.xml")).unwrap_or_default();
    let sheet_styles = read_styles(&mut zip, &part_of("styles", "styles.xml"), &theme).unwrap_or_default();
    let sst = read_part(&mut zip, &part_of("sharedStrings", "sharedStrings.xml")).map(|x| parse_shared_strings(&x)).unwrap_or_default();

    // Embedded objects: hash them so image/chart swaps are visible.
    let embedded: Vec<String> = zip
        .zip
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

    // Large workbooks parse their sheets in parallel, each worker with its own
    // (cheap) archive handle. For small ones a thread costs more than the parse.
    let dxfs = &sheet_styles.dxfs;
    let sst = &sst;
    let total: u64 = if sheet_refs.len() > 1 { sheet_refs.iter().map(|sr| zip.size_of(&sr.path)).sum() } else { 0 };
    let results: Vec<Result<Sheet, Error>> = if total < PARALLEL_SHEET_BYTES {
        sheet_refs.iter().map(|sr| read_sheet(&mut zip, sr, sst, dxfs, threads)).collect()
    } else {
        // Each sheet gets a share of the threads to scan its rows with.
        let share = (threads / sheet_refs.len()).max(1);
        std::thread::scope(|scope| {
            let handles: Vec<_> = sheet_refs
                .iter()
                .map(|sr| {
                    let mut zip = zip.clone();
                    scope.spawn(move || read_sheet(&mut zip, sr, sst, dxfs, share))
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("sheet parser panicked".into()))).collect()
        })
    };
    for r in results {
        wb.sheets.push(r?);
    }
    wb.styles = sheet_styles.styles;
    Ok(wb)
}
