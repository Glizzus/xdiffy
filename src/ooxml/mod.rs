//! What every OOXML package shares: the zip container, relationships, XML helpers.

pub mod dom;
pub mod xml;

use std::sync::{Arc, Mutex};

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// Decoded parts of one archive, for reuse by the other archive of a pair.
/// Two versions of a file usually share most parts byte for byte.
/// `extra` is whatever else a reader wants to share between the two (parsed parts).
#[derive(Default)]
pub struct PartCache<'a, X = ()> {
    parts: Vec<(Entry<'a>, Arc<Vec<u8>>)>,
    pub extra: X,
}

/// One file of an archive: where its stored bytes are, and what they should
/// decode to. Two entries that are equal hold the same content.
#[derive(Clone, Copy, PartialEq)]
pub struct Entry<'a> {
    name: &'a [u8],
    pub deflated: bool,
    crc: u32,
    pub size: usize,
    pub raw: &'a [u8],
}

fn u16_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn u32_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// The files of an archive, from the directory at its end. What office files
/// never are is not read: split or zip64 archives, encrypted files, and
/// compression other than deflate.
fn directory(bytes: &[u8]) -> Option<Vec<Entry<'_>>> {
    // The end record is the last thing in the file, but for a comment.
    let last = bytes.len().checked_sub(22)?;
    let end = (last.saturating_sub(0xFFFF)..=last).rev().find(|&at| bytes[at..].starts_with(b"PK\x05\x06"))?;
    let (count, mut at) = (u16_at(bytes, end + 10)?, u32_at(bytes, end + 16)?);
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if !bytes.get(at..)?.starts_with(b"PK\x01\x02") {
            return None;
        }
        let (flags, method) = (u16_at(bytes, at + 8)?, u16_at(bytes, at + 10)?);
        let (crc, stored, size) = (u32_at(bytes, at + 16)? as u32, u32_at(bytes, at + 20)?, u32_at(bytes, at + 24)?);
        let (name_len, skip, header) =
            (u16_at(bytes, at + 28)?, u16_at(bytes, at + 30)? + u16_at(bytes, at + 32)?, u32_at(bytes, at + 42)?);
        let name = bytes.get(at + 46..at + 46 + name_len)?;
        at += 46 + name_len + skip;
        // The local header repeats the name and may add fields of its own: the data starts after both.
        let start = header + 30 + u16_at(bytes, header + 26)? + u16_at(bytes, header + 28)?;
        if bytes.get(header..)?.starts_with(b"PK\x03\x04")
            && flags & 1 == 0
            && method & !8 == 0
            && let Some(raw) = bytes.get(start..start.checked_add(stored)?)
        {
            out.push(Entry { name, deflated: method == 8, crc, size, raw });
        }
    }
    Some(out)
}

/// An opened archive: its directory plus the bytes it indexes.
pub struct Pkg<'a, X = ()> {
    listed: Arc<[Entry<'a>]>,
    pub cache: Option<&'a Mutex<PartCache<'a, X>>>,
}

impl<X> Clone for Pkg<'_, X> {
    fn clone(&self) -> Self {
        Pkg { listed: self.listed.clone(), cache: self.cache }
    }
}

impl<'a, X> Pkg<'a, X> {
    pub fn open(bytes: &'a [u8], cache: Option<&'a Mutex<PartCache<'a, X>>>) -> Result<Self, &'static str> {
        Ok(Pkg { listed: directory(bytes).ok_or("no zip directory found")?.into(), cache })
    }

    /// Names of the files in the archive, in directory order.
    pub fn names(&self) -> impl Iterator<Item = &'a str> + use<'a, '_, X> {
        self.listed.iter().filter_map(|e| std::str::from_utf8(e.name).ok())
    }

    /// The file called `path`: the last of that name, as other readers have it.
    pub fn entry(&self, path: &str) -> Option<Entry<'a>> {
        let path = path.trim_start_matches('/').as_bytes();
        self.listed.iter().rfind(|e| e.name == path).copied()
    }
}

/// Decompress `raw`, giving up beyond `limit` bytes: what was decoded by then is returned all the same.
pub fn inflate(raw: &[u8], limit: usize) -> Result<Vec<u8>, Vec<u8>> {
    let options = zune_inflate::DeflateOptions::default().set_size_hint(limit).set_limit(limit);
    zune_inflate::DeflateDecoder::new_with_options(raw, options).decode_deflate().map_err(|e| e.data)
}

/// Read and decompress one part; `None` when it is missing or damaged.
pub fn read_part<X>(pkg: &Pkg<X>, path: &str) -> Option<Arc<Vec<u8>>> {
    let e = pkg.entry(path)?;
    if let Some(cache) = pkg.cache
        && let Some((_, hit)) = cache.lock().ok()?.parts.iter().find(|p| p.0 == e)
    {
        return Some(hit.clone());
    }
    let buf = if e.deflated { inflate(e.raw, e.size.max(1)).ok()? } else { e.raw.to_vec() };
    if buf.len() != e.size || crc32fast::hash(&buf) != e.crc {
        return None;
    }
    let data = Arc::new(buf);
    if let Some(cache) = pkg.cache {
        cache.lock().ok()?.parts.push((e, data.clone()));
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
    let mut reader = xml::Reader::new(xml);
    while let Ok(Some((e, _))) = reader.child(0) {
        if e.local() == b"Relationship" {
            out.push(Rel {
                id: e.attr(b"Id").unwrap_or_default(),
                kind: e.attr(b"Type").unwrap_or_default().rsplit('/').next().unwrap_or("").to_string(),
                target: e.attr(b"Target").unwrap_or_default(),
                external: e.attr(b"TargetMode").as_deref() == Some("External"),
            });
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
    let pkg: Pkg = Pkg::open(bytes, None).ok()?;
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
    let main = read_part(&pkg, "_rels/.rels")
        .map(|x| parse_rels(&x))
        .and_then(|rels| rels.into_iter().find(|r| r.kind == "officeDocument"))
        .map(|r| resolve("", &r.target));
    if let Some(main) = &main {
        if let Some(f) = by_path(main) {
            return Some(f);
        }
        // An unusual location: the content type of the main part decides.
        let types = read_part(&pkg, "[Content_Types].xml").map(|x| String::from_utf8_lossy(&x).into_owned()).unwrap_or_default();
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
    if pkg.entry("word/document.xml").is_some() {
        Some(Format::Docx)
    } else if pkg.entry("xl/workbook.xml").is_some() {
        Some(Format::Xlsx)
    } else {
        None
    }
}
