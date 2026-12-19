//! .xlsx (OOXML SpreadsheetML) reader producing the neutral `model::Workbook`.

mod sheet;
mod styles;

use crate::a1::Range;
use crate::model::{Sheet, Workbook};
use std::borrow::Cow;
use std::sync::{Arc, Mutex};

pub use crate::ooxml::Error;
use crate::ooxml::xml::{Reader, fnv};
use crate::ooxml::{parse_rels, read_part, rels_path, resolve};

/// What a pair of workbooks shares besides raw parts: the parsed theme, and
/// the stylesheet resolved against it.
#[derive(Default)]
pub(crate) struct Parsed<'a> {
    theme: Option<(Stored<'a>, styles::Theme)>,
    styles: Option<(Stored<'a>, styles::Theme, styles::StyleSheet)>,
}

type Stored<'a> = crate::ooxml::Entry<'a>;
type PartCache<'a> = crate::ooxml::PartCache<'a, Parsed<'a>>;
pub(crate) type Pkg<'a> = crate::ooxml::Pkg<'a, Parsed<'a>>;

/// Enough of a theme part to hold its colour scheme, which comes first.
const THEME_PREFIX_BYTES: usize = 4096;

/// The theme's colours. Themes are large and only their first kilobyte or two
/// is of interest, so decoding stops early when it can.
fn read_theme(pkg: &Pkg, path: &str) -> Option<styles::Theme> {
    let e = pkg.entry(path)?;
    if let Some(cache) = pkg.cache
        && let Some((key, theme)) = &cache.lock().ok()?.extra.theme
        && *key == e
    {
        return Some(theme.clone());
    }
    let mut theme = None;
    if e.deflated && e.size > THEME_PREFIX_BYTES * 2 {
        let head = crate::ooxml::inflate(e.raw, THEME_PREFIX_BYTES).unwrap_or_else(|head| head);
        theme = Some(styles::Theme::parse_prefix(&head)).filter(|(_, complete)| *complete).map(|(theme, _)| theme);
    }
    let theme = match theme {
        Some(theme) => theme,
        None => styles::Theme::parse(&read_part(pkg, path)?),
    };
    if let Some(cache) = pkg.cache {
        cache.lock().ok()?.extra.theme = Some((e, theme.clone()));
    }
    Some(theme)
}

/// The stylesheet, resolved against `theme`.
fn read_styles(pkg: &Pkg, path: &str, theme: &styles::Theme) -> Option<styles::StyleSheet> {
    let e = pkg.entry(path)?;
    if let Some(cache) = pkg.cache
        && let Some((key, with, sheet)) = &cache.lock().ok()?.extra.styles
        && *key == e
        && with == theme
    {
        return Some(sheet.clone());
    }
    let sheet = styles::parse(&read_part(pkg, path)?, theme);
    if let Some(cache) = pkg.cache {
        cache.lock().ok()?.extra.styles = Some((e, theme.clone(), sheet.clone()));
    }
    Some(sheet)
}

/// Shared string: text plus a hash of rich-text run formatting (0 = plain).
pub(crate) type SharedStr = (Arc<str>, u32);

fn parse_shared_strings(xml: &[u8]) -> Vec<SharedStr> {
    let mut out = Vec::new();
    let mut reader = Reader::new(xml);
    while let Ok(Some((e, open))) = reader.child(0) {
        if e.local() == b"si" {
            let Ok((text, rich)) = (if open { sheet::string_item(&mut reader) } else { Ok(Default::default()) }) else { break };
            out.push((Arc::from(unescape_xstr(&text).as_ref()), rich));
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
    let mut reader = Reader::new(xml);
    while let Ok(Some((e, open))) = reader.child(0) {
        if e.local() == b"comment"
            && open
            && let Ok((text, _)) = sheet::string_item(&mut reader)
            && let Some(pos) = e.attr(b"ref").and_then(|r| crate::a1::parse_cell(&r))
        {
            out.push((pos, text.trim().to_string()));
        }
    }
    out.sort();
    out
}

fn parse_table(xml: &[u8]) -> Option<(String, Range)> {
    let mut reader = Reader::new(xml);
    while let Some((e, _)) = reader.child(0).ok()? {
        if e.local() == b"table" {
            return Some((e.attr(b"displayName").or_else(|| e.attr(b"name"))?, Range::parse(&e.attr(b"ref")?)?));
        }
    }
    None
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
    let mut zip = Pkg::open(bytes, cache).map_err(|e| format!("not a valid xlsx (zip) file: {e}"))?;

    // Locate the workbook part.
    let wb_path = read_part(&zip, "_rels/.rels")
        .map(|x| parse_rels(&x))
        .and_then(|rels| rels.into_iter().find(|r| r.kind == "officeDocument"))
        .map(|r| resolve("", &r.target))
        .unwrap_or_else(|| "xl/workbook.xml".to_string());
    let wb_xml = read_part(&zip, &wb_path).ok_or("missing workbook part (is this an .xlsx file?)")?;
    let wb_rels = read_part(&zip, &rels_path(&wb_path)).map(|x| parse_rels(&x)).unwrap_or_default();

    let mut wb = Workbook::default();
    let mut sheet_refs: Vec<SheetRef> = Vec::new();
    let mut names: Vec<(String, Option<usize>, String)> = Vec::new();
    let mut reader = Reader::new(&wb_xml);
    while let Some((e, open)) = reader.child(0).map_err(|e| format!("{wb_path}: {e}"))? {
        match e.local() {
            b"workbookPr" => wb.date1904 = e.flag(b"date1904").unwrap_or(false),
            b"sheet" => {
                let rid = e.attr_q(b"r:id").or_else(|| e.attr(b"id")).unwrap_or_default();
                let path = wb_rels.iter().find(|r| r.id == rid).map(|r| resolve(&wb_path, &r.target)).unwrap_or_default();
                sheet_refs.push(SheetRef {
                    name: e.attr(b"name").unwrap_or_default(),
                    state: e.attr(b"state").unwrap_or_else(|| "visible".into()),
                    path,
                });
            }
            b"definedName" if open => {
                let text = reader.text().map_err(|e| format!("{wb_path}: {e}"))?;
                names.push((e.attr(b"name").unwrap_or_default(), e.num(b"localSheetId"), text.into_owned()));
            }
            _ => {}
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
    let theme = read_theme(&zip, &part_of("theme", "theme/theme1.xml")).unwrap_or_default();
    let sheet_styles = read_styles(&zip, &part_of("styles", "styles.xml"), &theme).unwrap_or_default();
    let sst = read_part(&zip, &part_of("sharedStrings", "sharedStrings.xml")).map(|x| parse_shared_strings(&x)).unwrap_or_default();

    // Embedded objects: hash them so image/chart swaps are visible.
    let embedded: Vec<String> = zip
        .names()
        .filter(|n| {
            (n.starts_with("xl/media/") || n.starts_with("xl/charts/") || n.starts_with("xl/drawings/") || n.starts_with("xl/embeddings/"))
                && !n.contains("/_rels/")
                && !n.ends_with('/')
                && !n.ends_with(".vml")
        })
        .map(str::to_string)
        .collect();
    for name in embedded {
        if let Some(data) = read_part(&zip, &name) {
            wb.parts.insert(name.trim_start_matches("xl/").to_string(), (fnv(&data), data.len() as u64));
        }
    }

    // Large workbooks parse their sheets in parallel, each worker with its own
    // (cheap) archive handle. For small ones a thread costs more than the parse.
    let dxfs = &sheet_styles.dxfs;
    let sst = &sst;
    let total: u64 =
        if sheet_refs.len() > 1 { sheet_refs.iter().map(|sr| zip.entry(&sr.path).map_or(0, |e| e.size as u64)).sum() } else { 0 };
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
