//! What every OOXML package shares: the zip container, relationships, XML helpers.

pub mod dom;
pub mod xml;

use quick_xml::Reader;
use quick_xml::events::Event;
use std::io::{Cursor, Read};
use std::sync::{Arc, Mutex};
use zip::ZipArchive;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Zip<'a> = ZipArchive<Cursor<&'a [u8]>>;

/// Decoded parts of one archive, for reuse by the other archive of a pair.
/// Two versions of a file usually share most parts byte for byte.
/// `extra` is whatever else a reader wants to share between the two (parsed parts).
#[derive(Default)]
pub struct PartCache<'a, X = ()> {
    parts: Vec<CachedPart<'a>>,
    pub extra: X,
}

/// Identity of a part's content: how it is stored, its checksum and its stored bytes.
#[derive(Clone, Copy, PartialEq)]
pub struct Stored<'a> {
    method: zip::CompressionMethod,
    crc: u32,
    size: usize,
    raw: &'a [u8],
}

struct CachedPart<'a> {
    stored: Stored<'a>,
    data: Arc<Vec<u8>>,
}

/// One file of an archive, as the archive's directory lists it.
#[derive(Clone, Copy)]
struct Listed<'a> {
    name: &'a str,
    method: zip::CompressionMethod,
    crc: u32,
    stored: usize,
    size: usize,
    /// Where its local header starts.
    header: usize,
}

fn u16_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The directory of an archive written the plain way, which is how office
/// suites write them: one directory at the very end, nothing encrypted, no
/// zip64, ASCII names, stored or deflated. Reading that much directly is
/// several times quicker than the general reader, and small documents are
/// mostly directory. `None` for anything else: the zip crate then decides
/// what the archive holds, or what is wrong with it.
fn directory(bytes: &[u8]) -> Option<Vec<Listed<'_>>> {
    let end = bytes.len().checked_sub(22)?;
    if u32_at(bytes, end)? != 0x0605_4b50 || bytes[end + 4..end + 8] != [0; 4] || u16_at(bytes, end + 20)? != 0 {
        return None;
    }
    let count = u16_at(bytes, end + 10)?;
    let (size, start) = (u32_at(bytes, end + 12)?, u32_at(bytes, end + 16)?);
    if count != u16_at(bytes, end + 8)? || count == 0xFFFF || size == u32::MAX || start == u32::MAX {
        return None;
    }
    let (size, start) = (size as usize, start as usize);
    if start.checked_add(size)? != end || (end >= 20 && u32_at(bytes, end - 20)? == 0x0706_4b50) {
        return None;
    }
    let mut out: Vec<Listed> = Vec::with_capacity(count);
    let mut at = start;
    for _ in 0..count {
        if u32_at(bytes, at)? != 0x0201_4b50 {
            return None;
        }
        let flags = u16_at(bytes, at + 8)?;
        let method = match u16_at(bytes, at + 10)? {
            0 => zip::CompressionMethod::Stored,
            8 => zip::CompressionMethod::Deflated,
            _ => return None,
        };
        let (crc, stored, size) = (u32_at(bytes, at + 16)?, u32_at(bytes, at + 20)?, u32_at(bytes, at + 24)?);
        let (name_len, extra, comment, disk) =
            (u16_at(bytes, at + 28)?, u16_at(bytes, at + 30)?, u16_at(bytes, at + 32)?, u16_at(bytes, at + 34)?);
        let header = u32_at(bytes, at + 42)?;
        // Encrypted, or with fields that need interpreting.
        if flags & 1 != 0 || extra != 0 || comment != 0 || disk != 0 || stored == u32::MAX || size == u32::MAX || header == u32::MAX {
            return None;
        }
        let name = bytes.get(at + 46..at + 46 + name_len)?;
        if !name.is_ascii() {
            return None;
        }
        let name = std::str::from_utf8(name).ok()?;
        // The same name twice: which one counts is not for this reader to say.
        if out.iter().any(|l| l.name == name) {
            return None;
        }
        out.push(Listed { name, method, crc, stored: stored as usize, size: size as usize, header: header as usize });
        at += 46 + name_len;
    }
    (at == end).then_some(out)
}

/// An opened archive: its directory plus the bytes it indexes.
pub struct Pkg<'a, X = ()> {
    /// The directory, when it could be read directly.
    listed: Option<Arc<[Listed<'a>]>>,
    /// The general reader: opened when the directory is not plain, or a part does not decode.
    zip: Option<Zip<'a>>,
    pub bytes: &'a [u8],
    pub cache: Option<&'a Mutex<PartCache<'a, X>>>,
}

impl<X> Clone for Pkg<'_, X> {
    fn clone(&self) -> Self {
        Pkg { listed: self.listed.clone(), zip: self.zip.clone(), bytes: self.bytes, cache: self.cache }
    }
}

/// Where a part's stored bytes are, and what they should decode to.
pub struct Entry<'a> {
    pub method: zip::CompressionMethod,
    pub raw: Option<&'a [u8]>,
    pub size: usize,
    crc: u32,
}

impl<'a> Entry<'a> {
    pub fn stored(&self) -> Option<Stored<'a>> {
        self.raw.map(|raw| Stored { method: self.method, crc: self.crc, size: self.size, raw })
    }
}

impl<'a, X> Pkg<'a, X> {
    pub fn open(bytes: &'a [u8], cache: Option<&'a Mutex<PartCache<'a, X>>>) -> Result<Self, zip::result::ZipError> {
        match directory(bytes) {
            Some(listed) => Ok(Pkg { listed: Some(listed.into()), zip: None, bytes, cache }),
            None => Ok(Pkg { listed: None, zip: Some(ZipArchive::new(Cursor::new(bytes))?), bytes, cache }),
        }
    }

    /// The general reader, for what the direct one leaves alone.
    fn zip(&mut self) -> Option<&mut Zip<'a>> {
        if self.zip.is_none() {
            self.zip = ZipArchive::new(Cursor::new(self.bytes)).ok();
        }
        self.zip.as_mut()
    }

    /// Names of the files in the archive, in directory order.
    pub fn names(&self) -> Vec<&str> {
        match (&self.listed, &self.zip) {
            (Some(listed), _) => listed.iter().map(|l| l.name).collect(),
            (None, Some(zip)) => zip.file_names().collect(),
            (None, None) => Vec::new(),
        }
    }

    pub fn entry(&mut self, path: &str) -> Option<Entry<'a>> {
        let path = path.trim_start_matches('/');
        if let Some(listed) = &self.listed {
            let l = listed.iter().find(|l| l.name == path)?;
            // The local header repeats the name and may add fields of its own: the data starts after both.
            let bytes = self.bytes;
            let start = (u32_at(bytes, l.header) == Some(0x0403_4b50))
                .then(|| Some(l.header + 30 + u16_at(bytes, l.header + 26)? + u16_at(bytes, l.header + 28)?))
                .flatten()?;
            let raw = bytes.get(start..start.checked_add(l.stored)?);
            return Some(Entry { method: l.method, raw, size: l.size, crc: l.crc });
        }
        let zip = self.zip.as_mut()?;
        let index = zip.index_for_name(path)?;
        let f = zip.by_index_raw(index).ok()?;
        let (start, len) = (f.data_start() as usize, f.compressed_size() as usize);
        let raw = if f.encrypted() { None } else { self.bytes.get(start..start.checked_add(len)?) };
        Some(Entry { method: f.compression(), raw, size: f.size() as usize, crc: f.crc32() })
    }

    /// Uncompressed size of a part, 0 if it does not exist.
    pub fn size_of(&mut self, path: &str) -> u64 {
        self.entry(path).map_or(0, |e| e.size as u64)
    }
}

/// Read and decompress one part. Deflated and stored parts are decoded straight
/// from the in-memory archive; anything else goes through the zip crate.
pub fn read_part<X>(pkg: &mut Pkg<X>, path: &str) -> Option<Arc<Vec<u8>>> {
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
            let mut f = pkg.zip()?.by_name(path.trim_start_matches('/')).ok()?;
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

pub struct Rel {
    pub id: String,
    /// Last path segment of the relationship type, e.g. `officeDocument`.
    pub kind: String,
    pub target: String,
    pub external: bool,
}

pub fn parse_rels(xml: &[u8]) -> Vec<Rel> {
    let mut out = Vec::new();
    let mut reader = Reader::from_reader(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) if e.local_name().as_ref() == b"Relationship" => {
                let mut rel = Rel { id: String::new(), kind: String::new(), target: String::new(), external: false };
                // The first attribute of each name counts.
                let mut seen = [false; 4];
                for a in e.attributes().with_checks(false).flatten() {
                    let which = match a.key.local_name().as_ref() {
                        b"Id" => 0,
                        b"Type" => 1,
                        b"Target" => 2,
                        b"TargetMode" => 3,
                        _ => continue,
                    };
                    if std::mem::replace(&mut seen[which], true) {
                        continue;
                    }
                    let value = match a.unescape_value() {
                        Ok(v) => v,
                        Err(_) => String::from_utf8_lossy(&a.value),
                    };
                    match which {
                        0 => rel.id = value.into_owned(),
                        1 => rel.kind = value.rsplit('/').next().unwrap_or("").to_string(),
                        2 => rel.target = value.into_owned(),
                        _ => rel.external = value == "External",
                    }
                }
                out.push(rel);
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

/// Resolve a relationship target against the part that owns the rels file.
pub fn resolve(owner: &str, target: &str) -> String {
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

pub fn rels_path(part: &str) -> String {
    match part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}

/// Which kind of document a package holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Xlsx,
    Docx,
}

/// Tell a workbook from a document by what the archive contains: the part its
/// root relationship points at, else the well-known part names.
pub fn sniff(bytes: &[u8]) -> Option<Format> {
    let mut pkg: Pkg = Pkg::open(bytes, None).ok()?;
    let by_path = |p: &str| {
        let p = p.trim_start_matches('/');
        if p.starts_with("word/") {
            Some(Format::Docx)
        } else if p.starts_with("xl/") {
            Some(Format::Xlsx)
        } else {
            None
        }
    };
    let main = read_part(&mut pkg, "_rels/.rels")
        .map(|x| parse_rels(&x))
        .and_then(|rels| rels.into_iter().find(|r| r.kind == "officeDocument"))
        .map(|r| resolve("", &r.target));
    if let Some(main) = &main {
        if let Some(f) = by_path(main) {
            return Some(f);
        }
        // An unusual location: the content type of the main part decides.
        let types = read_part(&mut pkg, "[Content_Types].xml").map(|x| String::from_utf8_lossy(&x).into_owned()).unwrap_or_default();
        let part = format!("PartName=\"/{main}\"");
        if let Some(at) = types.find(&part) {
            let decl = &types[types[..at].rfind('<').unwrap_or(0)..];
            let decl = &decl[..decl.find('>').unwrap_or(decl.len())];
            if decl.contains("wordprocessingml") {
                return Some(Format::Docx);
            }
            if decl.contains("spreadsheetml") || decl.contains("ms-excel") {
                return Some(Format::Xlsx);
            }
        }
    }
    let has = |pkg: &mut Pkg, name: &str| pkg.entry(name).is_some();
    if has(&mut pkg, "word/document.xml") {
        Some(Format::Docx)
    } else if has(&mut pkg, "xl/workbook.xml") {
        Some(Format::Xlsx)
    } else {
        None
    }
}
