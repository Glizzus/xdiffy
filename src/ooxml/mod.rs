//! What every OOXML package shares: the zip container, relationships, XML helpers.

pub mod dom;
pub mod xml;

use quick_xml::Reader;
use quick_xml::events::Event;
use std::io::{Cursor, Read};
use std::sync::{Arc, Mutex};
use xml::attr;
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

/// An opened archive: the zip directory plus the bytes it indexes.
pub struct Pkg<'a, X = ()> {
    pub zip: Zip<'a>,
    pub bytes: &'a [u8],
    pub cache: Option<&'a Mutex<PartCache<'a, X>>>,
}

impl<X> Clone for Pkg<'_, X> {
    fn clone(&self) -> Self {
        Pkg { zip: self.zip.clone(), bytes: self.bytes, cache: self.cache }
    }
}

/// Where a part's stored bytes are, and what they should decode to.
pub struct Entry<'a> {
    index: usize,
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
        Ok(Pkg { zip: ZipArchive::new(Cursor::new(bytes))?, bytes, cache })
    }

    pub fn entry(&mut self, path: &str) -> Option<Entry<'a>> {
        let index = self.zip.index_for_name(path.trim_start_matches('/'))?;
        let f = self.zip.by_index_raw(index).ok()?;
        let (start, len) = (f.data_start() as usize, f.compressed_size() as usize);
        let raw = if f.encrypted() { None } else { self.bytes.get(start..start.checked_add(len)?) };
        Some(Entry { index, method: f.compression(), raw, size: f.size() as usize, crc: f.crc32() })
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
