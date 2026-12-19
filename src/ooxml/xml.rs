//! A small XML tokenizer: the tags and text of a part, in order, as slices of it.
//!
//! It reads what office suites write and is strict about structure (every
//! element closed by its own end tag) so that a truncated part is an error
//! everywhere, and lenient about the rest: comments, instructions and
//! doctypes are passed over.

use memchr::{memchr, memmem};
use std::borrow::Cow;

/// A start tag.
#[derive(Clone, Copy)]
pub struct Tag<'a> {
    /// The name as written, prefix included.
    pub name: &'a [u8],
    /// What follows the name: the attributes as written.
    pub rest: &'a [u8],
}

pub enum Event<'a> {
    Start(Tag<'a>),
    /// An element closed by its own start tag.
    Empty(Tag<'a>),
    End(&'a [u8]),
    /// Character data as written: see `unescape`.
    Text(&'a [u8]),
    CData(&'a [u8]),
    Eof,
}

pub struct Reader<'a> {
    xml: &'a [u8],
    /// Where the next event starts.
    pub at: usize,
    /// The names of the open elements, innermost last.
    open: Vec<&'a [u8]>,
    /// Whether all that was read so far is elements, text and the XML
    /// declaration: no comment, CDATA section, instruction or doctype.
    pub plain: bool,
}

fn bad(what: &str, name: &[u8]) -> String {
    format!("truncated or malformed XML: {what}{}", String::from_utf8_lossy(name))
}

/// A name without its namespace prefix.
pub fn local(name: &[u8]) -> &[u8] {
    // Names are a few bytes long: nothing to gain from a vectorised search.
    name.iter().position(|b| *b == b':').map_or(name, |at| &name[at + 1..])
}

impl<'a> Reader<'a> {
    pub fn new(xml: &'a [u8]) -> Self {
        Reader { xml, at: if xml.starts_with(b"\xEF\xBB\xBF") { 3 } else { 0 }, open: Vec::new(), plain: true }
    }

    /// How many elements are open.
    pub fn depth(&self) -> usize {
        self.open.len()
    }

    /// What ends with `end`, from `from` on in `rest`, which is what is left to read: the reader moves past it.
    fn until(&mut self, rest: &'a [u8], from: usize, end: &[u8]) -> Result<&'a [u8], String> {
        let len = memmem::find(&rest[from..], end).ok_or_else(|| bad("unfinished ", &rest[..from]))?;
        self.at += from + len + end.len();
        Ok(&rest[from..from + len])
    }

    #[inline]
    pub fn event(&mut self) -> Result<Event<'a>, String> {
        let xml = self.xml;
        loop {
            let rest = &xml[self.at..];
            let Some(&first) = rest.first() else {
                return self.open.last().map_or(Ok(Event::Eof), |name| Err(bad("no end tag for ", name)));
            };
            if first != b'<' {
                let len = memchr(b'<', rest).unwrap_or(rest.len());
                self.at += len;
                return Ok(Event::Text(&rest[..len]));
            }
            match rest.get(1) {
                Some(b'/') => {
                    let len = memchr(b'>', rest).ok_or_else(|| bad("unfinished ", b"</"))?;
                    let name = rest[2..len].trim_ascii_end();
                    self.at += len + 1;
                    if self.open.pop() != Some(name) {
                        return Err(bad("unexpected end tag ", name));
                    }
                    return Ok(Event::End(name));
                }
                Some(b'?') => self.plain &= self.until(rest, 2, b"?>")?.starts_with(b"xml"),
                Some(b'!') => {
                    self.plain = false;
                    if rest.starts_with(b"<![CDATA[") {
                        return Ok(Event::CData(self.until(rest, 9, b"]]>")?));
                    } else if rest.starts_with(b"<!--") {
                        self.until(rest, 4, b"-->")?;
                    } else {
                        // A doctype, which may hold declarations of its own.
                        let mut nested = 0;
                        let len = rest[2..].iter().position(|b| {
                            nested += i32::from(*b == b'<') - i32::from(*b == b'>');
                            nested < 0
                        });
                        self.at += 3 + len.ok_or_else(|| bad("unfinished ", b"<!"))?;
                    }
                }
                _ => {
                    // The end of the tag is the first `>` outside a quoted value. Tags are
                    // short: looking at each byte beats searching for three kinds at once.
                    let unfinished = || bad("unfinished tag", b"");
                    let mut end = 1;
                    loop {
                        match *rest.get(end).ok_or_else(unfinished)? {
                            b'>' => break,
                            quote @ (b'"' | b'\'') => end += 1 + rest[end + 1..].iter().position(|b| *b == quote).ok_or_else(unfinished)?,
                            _ => {}
                        }
                        end += 1;
                    }
                    self.at += end + 1;
                    let empty = rest[end - 1] == b'/';
                    let inside = &rest[1..end - usize::from(empty)];
                    let name_len = inside.iter().position(u8::is_ascii_whitespace).unwrap_or(inside.len());
                    let tag = Tag { name: &inside[..name_len], rest: &inside[name_len..] };
                    if empty {
                        return Ok(Event::Empty(tag));
                    }
                    self.open.push(tag.name);
                    return Ok(Event::Start(tag));
                }
            }
        }
    }

    /// What is left to read, in bytes.
    pub fn left(&self) -> usize {
        self.xml.len() - self.at
    }

    /// What was read since the reader was at `from`.
    pub fn since(&self, from: usize) -> &'a [u8] {
        &self.xml[from..self.at]
    }

    /// The next start tag, and whether its element has an end tag to come,
    /// for as long as `depth` elements stay open: with `depth` taken from
    /// `depth()` after a start tag, that is every element inside that one;
    /// with 0, every element there is.
    pub fn child(&mut self, depth: usize) -> Result<Option<(Tag<'a>, bool)>, String> {
        while self.open.len() >= depth {
            match self.event()? {
                Event::Start(tag) => return Ok(Some((tag, true))),
                Event::Empty(tag) => return Ok(Some((tag, false))),
                Event::Eof => break,
                _ => {}
            }
        }
        Ok(None)
    }

    /// Pass over the rest of the element that was just opened.
    pub fn skip(&mut self) -> Result<(), String> {
        let depth = self.open.len();
        while self.open.len() >= depth {
            self.event()?;
        }
        Ok(())
    }

    /// The text in the rest of the element that was just opened, markup left out.
    pub fn text(&mut self) -> Result<Cow<'a, str>, String> {
        // Nearly always that is text and the end tag, or the end tag alone.
        let rest = &self.xml[self.at..];
        let len = memchr(b'<', rest).unwrap_or(rest.len());
        if let Some(name) = self.open.last()
            && let Some(after) = rest[len..].strip_prefix(b"</")
            && after.strip_prefix(*name).is_some_and(|tail| tail.first() == Some(&b'>'))
        {
            self.at += len + name.len() + 3;
            self.open.pop();
            return Ok(unescape(&rest[..len]));
        }
        let depth = self.open.len();
        let mut out = Cow::Borrowed("");
        while self.open.len() >= depth {
            let piece = match self.event()? {
                Event::Text(t) => unescape(t),
                Event::CData(t) => String::from_utf8_lossy(t),
                _ => continue,
            };
            if out.is_empty() {
                out = piece;
            } else {
                out.to_mut().push_str(&piece);
            }
        }
        Ok(out)
    }
}

impl<'a> Tag<'a> {
    pub fn local(&self) -> &'a [u8] {
        local(self.name)
    }

    /// The attributes as written: name and value, up to the first that makes no sense.
    pub fn attrs(&self) -> impl Iterator<Item = (&'a [u8], &'a [u8])> + use<'a> {
        let mut rest = self.rest;
        std::iter::from_fn(move || {
            let start = rest.iter().position(|b| !b.is_ascii_whitespace())?;
            let eq = start + rest[start..].iter().position(|b| *b == b'=')?;
            // The value nearly always follows at once.
            let open = eq + 1 + rest[eq + 1..].iter().position(|b| !b.is_ascii_whitespace())?;
            let quote = rest[open];
            let len = rest[open + 1..].iter().position(|b| *b == quote).filter(|_| quote == b'"' || quote == b'\'')?;
            let found = (rest[start..eq].trim_ascii_end(), &rest[open + 1..open + 1 + len]);
            rest = &rest[open + len + 2..];
            Some(found)
        })
    }

    /// The value of the first attribute with this local name.
    pub fn attr(&self, name: &[u8]) -> Option<String> {
        self.attrs().find(|(k, _)| local(k) == name).map(|(_, v)| unescape(v).into_owned())
    }

    /// The value of the attribute with exactly this name, prefix included.
    pub fn attr_q(&self, name: &[u8]) -> Option<String> {
        self.attrs().find(|(k, _)| *k == name).map(|(_, v)| unescape(v).into_owned())
    }

    pub fn flag(&self, name: &[u8]) -> Option<bool> {
        self.attr(name).map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    }

    pub fn num<T: std::str::FromStr>(&self, name: &[u8]) -> Option<T> {
        self.attr(name).and_then(|v| v.trim().parse().ok())
    }

    /// `<b/>` and `<b val="1"/>` are true, `<b val="0"/>` is false.
    pub fn on(&self) -> bool {
        self.flag(b"val").unwrap_or(true)
    }
}

/// Text or an attribute value with its entities resolved. When one of them is
/// not understood, the text stays as it was written.
pub fn unescape(raw: &[u8]) -> Cow<'_, str> {
    // Nearly always plain, valid text: that is quick to see.
    let s = match std::str::from_utf8(raw) {
        Ok(s) if !raw.contains(&b'&') => return Cow::Borrowed(s),
        Ok(s) => Cow::Borrowed(s),
        Err(_) => String::from_utf8_lossy(raw),
    };
    if !s.contains('&') {
        return s;
    }
    let resolved = || {
        let mut out = String::with_capacity(s.len());
        let mut rest = &*s;
        while let Some(at) = rest.find('&') {
            let end = at + rest[at..].find(';')?;
            let name = &rest[at + 1..end];
            out.push_str(&rest[..at]);
            out.push(match name {
                "lt" => '<',
                "gt" => '>',
                "amp" => '&',
                "apos" => '\'',
                "quot" => '"',
                _ => {
                    let code = match name.strip_prefix("#x") {
                        Some(hex) => u32::from_str_radix(hex, 16),
                        None => name.strip_prefix('#')?.parse(),
                    };
                    code.ok().filter(|c| *c != 0).and_then(char::from_u32)?
                }
            });
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        Some(out)
    };
    match resolved() {
        Some(out) => Cow::Owned(out),
        None => s,
    }
}

pub fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}
