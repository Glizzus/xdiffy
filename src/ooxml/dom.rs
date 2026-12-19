//! A small element tree for WordprocessingML, where structure matters. Names
//! are resolved through their namespaces to fixed prefixes, so `<w:p>`,
//! `<ns0:p>` and a default-namespace `<p>` all read as `w:p`, and the
//! transitional and strict vocabularies read the same.
//!
//! Parsing is most of what reading a document costs, so it is kept lean: each
//! distinct name is resolved and allocated once per part, and subtrees nobody
//! reads can be skipped unparsed.

use quick_xml::events::{BytesStart, Event};
use quick_xml::reader::Reader;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

/// A resolved element or attribute name.
#[derive(Debug, Clone)]
pub enum Name {
    /// One of the names the reader asked for.
    Known(&'static str),
    Other(Arc<str>),
}

impl Name {
    pub fn as_str(&self) -> &str {
        match self {
            Name::Known(s) => s,
            Name::Other(s) => s,
        }
    }
}

/// An element as the tree stores it. Elements lie in document order and are
/// linked to their first child and next sibling; attribute values and text are
/// ranges of two buffers shared by the whole tree. Nothing is allocated per
/// element, which is what makes large documents quick to read and to let go of.
#[derive(Debug)]
struct Raw {
    name: Name,
    /// Range in `Tree::attrs`.
    attrs: (u32, u32),
    first_child: u32,
    last_child: u32,
    next: u32,
    /// Range in `Tree::text`.
    text: (u32, u32),
}

const NONE: u32 = u32::MAX;

/// A parsed part.
#[derive(Debug, Default)]
pub struct Tree {
    /// Element 0 stands for the document: its one child is the root.
    nodes: Vec<Raw>,
    /// Name, and the range of the value in `values`.
    attrs: Vec<(Name, u32, u32)>,
    values: String,
    text: String,
}

impl Tree {
    pub fn root(&self) -> Node<'_> {
        Node { tree: self, at: self.nodes[0].first_child }
    }
}

/// An element of a `Tree`.
#[derive(Clone, Copy)]
pub struct Node<'t> {
    tree: &'t Tree,
    at: u32,
}

impl std::fmt::Debug for Node<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<{}>", self.name())
    }
}

/// The children of an element, in order.
#[derive(Clone)]
pub struct Children<'t> {
    tree: &'t Tree,
    next: u32,
}

impl<'t> Iterator for Children<'t> {
    type Item = Node<'t>;
    fn next(&mut self) -> Option<Node<'t>> {
        if self.next == NONE {
            return None;
        }
        let node = Node { tree: self.tree, at: self.next };
        self.next = self.tree.nodes[self.next as usize].next;
        Some(node)
    }
}

impl<'t> Node<'t> {
    fn raw(&self) -> &'t Raw {
        &self.tree.nodes[self.at as usize]
    }

    /// A number that stands for this element in its tree, see `Outline::open`.
    pub fn index(&self) -> u32 {
        self.at
    }

    /// Canonical `prefix:local` name; elements of unknown namespaces keep their local name behind `?:`.
    pub fn name(&self) -> &'t str {
        self.raw().name.as_str()
    }

    /// Character data directly inside this element.
    pub fn text(&self) -> &'t str {
        let (from, to) = self.raw().text;
        &self.tree.text[from as usize..to as usize]
    }

    pub fn attrs(&self) -> impl Iterator<Item = (&'t str, &'t str)> + use<'t> {
        let (from, to) = self.raw().attrs;
        let tree = self.tree;
        tree.attrs[from as usize..to as usize]
            .iter()
            .map(move |(k, at, len)| (k.as_str(), &tree.values[*at as usize..(*at + *len) as usize]))
    }

    pub fn attr(&self, name: &str) -> Option<&'t str> {
        self.attrs().find(|(k, _)| *k == name).map(|(_, v)| v)
    }

    pub fn children(&self) -> Children<'t> {
        Children { tree: self.tree, next: self.raw().first_child }
    }

    pub fn has_children(&self) -> bool {
        self.raw().first_child != NONE
    }

    pub fn child(&self, name: &str) -> Option<Node<'t>> {
        self.children().find(|c| c.name() == name)
    }

    pub fn children_named<'a>(&self, name: &'a str) -> impl Iterator<Item = Node<'t>> + use<'t, 'a> {
        self.children().filter(move |c| c.name() == name)
    }

    /// `w:val` of the child called `name`.
    pub fn val(&self, name: &str) -> Option<&'t str> {
        self.child(name).and_then(|c| c.attr("w:val"))
    }

    /// First descendant called `name`, depth first.
    pub fn find(&self, name: &str) -> Option<Node<'t>> {
        self.children().find_map(|c| if c.name() == name { Some(c) } else { c.find(name) })
    }
}

/// The prefix a namespace is known by here.
fn prefix_of(ns: &[u8]) -> &'static str {
    let ns = std::str::from_utf8(ns).unwrap_or("");
    // Strict documents use purl.oclc.org names for the same vocabularies, without the year.
    let tail = ns.strip_prefix("http://schemas.openxmlformats.org/").or_else(|| ns.strip_prefix("http://purl.oclc.org/ooxml/"));
    if let Some(tail) = tail {
        let (family, rest) = match tail.find("/2006") {
            Some(at) => (&tail[..at], &tail[at + 5..]),
            None => tail.split_at(tail.find('/').unwrap_or(tail.len())),
        };
        match (family, rest) {
            ("wordprocessingml", "/main") => return "w",
            ("officeDocument", "/relationships") => return "r",
            ("drawingml", "/wordprocessingDrawing") => return "wp",
            ("drawingml", "/main") => return "a",
            ("drawingml", "/picture") => return "pic",
            ("officeDocument", "/math") => return "m",
            ("markup-compatibility", "") => return "mc",
            ("package", "/relationships") => return "rel",
            _ => {}
        }
    }
    match ns {
        "urn:schemas-microsoft-com:vml" => "v",
        "urn:schemas-microsoft-com:office:office" => "o",
        "http://schemas.microsoft.com/office/word/2010/wordprocessingShape" => "wps",
        "http://schemas.microsoft.com/office/word/2010/wordml" => "w14",
        "http://www.w3.org/XML/1998/namespace" => "xml",
        _ => "?",
    }
}

/// The keys are short names, hashed very often: FNV-1a, taking eight bytes at a step.
#[derive(Default)]
struct Fnv(u64);

impl Hasher for Fnv {
    fn finish(&self) -> u64 {
        self.0
    }
    // The length a slice is hashed with: one step, not eight.
    fn write_usize(&mut self, n: usize) {
        self.0 = (self.0 ^ n as u64).wrapping_mul(0x0100_0000_01b3);
    }
    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 { 0xcbf2_9ce4_8422_2325 } else { self.0 };
        let (chunks, rest) = bytes.as_chunks::<8>();
        for c in chunks {
            h = (h ^ u64::from_le_bytes(*c)).wrapping_mul(0x0100_0000_01b3);
            h ^= h >> 29;
        }
        for b in rest {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
        self.0 = h ^ (h >> 32);
    }
}

/// Names as written -> resolved, or `None` for one the reader has no use for.
type Names = HashMap<Box<[u8]>, Option<Name>, BuildHasherDefault<Fnv>>;

/// What names resolve to under one set of namespace declarations.
#[derive(Default)]
struct Tables {
    elements: Names,
    /// The same for empty elements, which are kept only when known.
    empties: Names,
    attributes: Names,
}

/// Namespace bookkeeping. The parts of a document, and the two documents of a
/// pair, declare the same namespaces and use the same few dozen names: what
/// they resolve to is worked out once per thread and kept between parses.
#[derive(Default)]
struct Resolver {
    /// Declarations in force, innermost last: the prefix (a range of `prefixes`) and what it stands for.
    scopes: Vec<((usize, usize), &'static str)>,
    prefixes: Vec<u8>,
    /// Identifies the declarations in force and the filter in use.
    context: u64,
    /// The address of the filter's list of known names, or 0.
    known: u64,
    known_names: Option<&'static [&'static str]>,
    /// The attributes of the tag being read, kept between tags to save allocating.
    found: Vec<(Span, Span)>,
    /// The tables for `context`.
    tables: Tables,
    /// The tables of the contexts seen before.
    shelf: HashMap<u64, Tables, BuildHasherDefault<Fnv>>,
    /// What the declarations of a tag came to when it was last met. The root of a part
    /// declares a dozen namespaces or more, the same in every part of its kind.
    memo: HashMap<u64, Declared, BuildHasherDefault<Fnv>>,
}

struct Declared {
    /// The context the tag was met in, and its attributes as written.
    before: u64,
    raw: Box<[u8]>,
    scopes: Vec<(Box<[u8]>, &'static str)>,
    /// The context its declarations lead to.
    after: u64,
}

thread_local! {
    static RESOLVER: std::cell::Cell<Option<Resolver>> = const { std::cell::Cell::new(None) };
}

/// More contexts than this and the shelf is emptied: no input should make it grow without end.
const SHELF_LIMIT: usize = 64;

impl Resolver {
    /// Take in the namespace declarations of a tag; returns how many there were.
    fn declare(&mut self, e: &BytesStart) -> usize {
        let raw = e.attributes_raw();
        let mut h = Fnv(self.context);
        h.write(raw);
        let key = h.finish();
        if let Some(known) = self.memo.remove(&key) {
            if known.before == self.context && *known.raw == *raw {
                for (prefix, canon) in &known.scopes {
                    self.scope(prefix, canon);
                }
                self.switch(known.after);
                let added = known.scopes.len();
                self.memo.insert(key, known);
                return added;
            }
            self.memo.insert(key, known);
        }
        let before = self.context;
        let mut added = 0;
        for a in e.attributes().with_checks(false).flatten() {
            let key = a.key.as_ref();
            let prefix = match key.strip_prefix(b"xmlns") {
                Some([]) => &[][..],
                Some([b':', prefix @ ..]) => prefix,
                _ => continue,
            };
            self.scope(prefix, prefix_of(&a.value));
            added += 1;
        }
        if added > 0 {
            self.rescope();
            if self.memo.len() >= SHELF_LIMIT {
                self.memo.clear();
            }
            let scopes =
                self.scopes[self.scopes.len() - added..].iter().map(|(p, canon)| (self.prefixes[p.0..p.1].into(), *canon)).collect();
            self.memo.insert(key, Declared { before, raw: raw.into(), scopes, after: self.context });
        }
        added
    }

    /// Put a declaration in force. `rescope` must follow.
    fn scope(&mut self, prefix: &[u8], canon: &'static str) {
        let at = self.prefixes.len();
        self.prefixes.extend_from_slice(prefix);
        self.scopes.push(((at, self.prefixes.len()), canon));
    }

    /// The declarations in force.
    fn declared(&self) -> Vec<(Box<[u8]>, &'static str)> {
        self.scopes.iter().map(|(p, canon)| (self.prefixes[p.0..p.1].into(), *canon)).collect()
    }

    /// Start on a new part.
    fn begin(&mut self, known: Option<&'static [&'static str]>) {
        self.known_names = known;
        self.scopes.clear();
        self.prefixes.clear();
        self.known = known.map_or(0, |k| k.as_ptr() as u64);
        self.rescope();
    }

    /// Declarations went in or out of force: switch to the tables that go with them.
    fn rescope(&mut self) {
        let mut h = Fnv(self.known);
        for (prefix, canon) in &self.scopes {
            h.write(&self.prefixes[prefix.0..prefix.1]);
            h.write(&[0xff]);
            h.write(canon.as_bytes());
            h.write(&[0xfe]);
        }
        self.switch(h.finish() | 1);
    }

    /// Change to the tables of `context`.
    fn switch(&mut self, context: u64) {
        if context == self.context {
            return;
        }
        if self.shelf.len() >= SHELF_LIMIT {
            self.shelf.clear();
        }
        let next = self.shelf.remove(&context).unwrap_or_default();
        let previous = std::mem::replace(&mut self.tables, next);
        if self.context != 0 {
            self.shelf.insert(self.context, previous);
        }
        self.context = context;
    }

    fn close(&mut self, declared: usize) {
        if declared > 0 {
            self.scopes.truncate(self.scopes.len() - declared);
            self.prefixes.truncate(self.scopes.last().map_or(0, |s| s.0.1));
            self.rescope();
        }
    }

    fn resolve(&self, raw: &[u8], attribute: bool) -> Name {
        let (prefix, local) = match raw.iter().position(|b| *b == b':') {
            Some(at) => (&raw[..at], &raw[at + 1..]),
            None => (&[][..], raw),
        };
        let local = String::from_utf8_lossy(local);
        // An attribute without a prefix is in no namespace, whatever the default is.
        let name = if attribute && prefix.is_empty() {
            local.into_owned()
        } else {
            let canon = match prefix {
                b"xml" => "xml",
                _ => self.scopes.iter().rev().find(|(p, _)| self.prefixes[p.0..p.1] == *prefix).map_or("?", |(_, canon)| canon),
            };
            format!("{canon}:{local}")
        };
        match self.known_names.and_then(|k| k.binary_search(&name.as_str()).ok().map(|at| k[at])) {
            Some(known) => Name::Known(known),
            None => Name::Other(Arc::from(name)),
        }
    }

    fn element(&mut self, raw: &[u8]) -> Name {
        if let Some(Some(seen)) = self.tables.elements.get(raw) {
            return seen.clone();
        }
        let name = self.resolve(raw, false);
        self.tables.elements.insert(raw.into(), Some(name.clone()));
        name
    }

    /// The name of an empty element; `None` when only `known` names are wanted and this is not one.
    fn empty(&mut self, raw: &[u8]) -> Option<Name> {
        if let Some(seen) = self.tables.empties.get(raw) {
            return seen.clone();
        }
        let name = Some(self.element(raw)).filter(|n| self.known_names.is_none() || matches!(n, Name::Known(_)));
        self.tables.empties.insert(raw.into(), name.clone());
        name
    }

    /// The name of an attribute. With `known`, attributes of a namespace are kept only when listed.
    fn attribute(&mut self, raw: &[u8]) -> Option<Name> {
        if let Some(seen) = self.tables.attributes.get(raw) {
            return seen.clone();
        }
        let name = Some(self.resolve(raw, true))
            .filter(|n| !n.as_str().contains(':') || self.known_names.is_none() || matches!(n, Name::Known(_)));
        self.tables.attributes.insert(raw.into(), name.clone());
        name
    }

    /// Add the attributes of a tag to the tree, namespace declarations left out. Returns their range.
    /// `whole` is the part as text, when it is valid text: values are then cut out of it unchecked.
    fn attributes(&mut self, e: &BytesStart, whole: Option<&str>, tree: &mut Tree) -> (u32, u32) {
        let from = tree.attrs.len() as u32;
        let raw = e.attributes_raw();
        let mut found = std::mem::take(&mut self.found);
        found.clear();
        if split_attributes(raw, &mut found) {
            for &(key, value) in &found {
                let key = &raw[key.0..key.1];
                if key.starts_with(b"xmlns") && matches!(key.get(5), None | Some(b':')) {
                    continue;
                }
                let Some(name) = self.attribute(key) else { continue };
                let value = &raw[value.0..value.1];
                let at = tree.values.len() as u32;
                match whole.and_then(|w| w.get(offset_in(w.as_bytes(), value)?..)?.get(..value.len())) {
                    // Most values hold nothing to unescape.
                    Some(v) if !v.contains('&') => tree.values.push_str(v),
                    _ => match quick_xml::escape::unescape(&String::from_utf8_lossy(value)) {
                        Ok(v) => tree.values.push_str(&v),
                        Err(_) => tree.values.push_str(&String::from_utf8_lossy(value)),
                    },
                }
                tree.attrs.push((name, at, tree.values.len() as u32 - at));
            }
        } else {
            // Not written the plain way: the XML reader's own, more forgiving, splitting.
            for a in e.attributes().with_checks(false).flatten() {
                let key = a.key.as_ref();
                if key.starts_with(b"xmlns") && matches!(key.get(5), None | Some(b':')) {
                    continue;
                }
                let Some(name) = self.attribute(key) else { continue };
                let at = tree.values.len() as u32;
                match a.unescape_value() {
                    Ok(v) => tree.values.push_str(&v),
                    Err(_) => tree.values.push_str(&String::from_utf8_lossy(&a.value)),
                }
                tree.attrs.push((name, at, tree.values.len() as u32 - at));
            }
        }
        self.found = found;
        (from, tree.attrs.len() as u32)
    }
}

/// Where `piece`, a slice of `whole`, starts in it.
fn offset_in(whole: &[u8], piece: &[u8]) -> Option<usize> {
    let at = (piece.as_ptr() as usize).checked_sub(whole.as_ptr() as usize)?;
    (at + piece.len() <= whole.len()).then_some(at)
}

type Span = (usize, usize);

/// Split the attributes of a tag written the plain way (`key="value"`, either
/// quote, nothing odd) into `out`, as ranges of `raw`. `false` when it is
/// written any other way: `out` is then to be ignored.
fn split_attributes(raw: &[u8], out: &mut Vec<(Span, Span)>) -> bool {
    let n = raw.len();
    let mut i = 0;
    loop {
        while i < n && raw[i].is_ascii_whitespace() {
            i += 1;
        }
        if i == n {
            return true;
        }
        // Attributes are separated from the name and from each other by white space.
        if i == 0 {
            return false;
        }
        let key = i;
        while i < n && !matches!(raw[i], b'=' | b'"' | b'\'' | b'<' | b'>' | b'/') && !raw[i].is_ascii_whitespace() {
            i += 1;
        }
        if i == key || i + 2 > n || raw[i] != b'=' || !matches!(raw[i + 1], b'"' | b'\'') {
            return false;
        }
        let (quote, value) = (raw[i + 1], i + 2);
        let Some(len) = raw[value..].iter().position(|b| *b == quote) else { return false };
        out.push(((key, i), (value, value + len)));
        i = value + len + 1;
        if i < n && !raw[i].is_ascii_whitespace() {
            return false;
        }
    }
}

/// What to leave out of the tree.
#[derive(Clone, Copy, Default)]
pub struct Filter<'f> {
    /// Elements to leave out with all they contain.
    pub skip: &'f [&'f str],
    /// When given (sorted): the names the reader knows. Empty elements and
    /// namespaced attributes called anything else are left out. Elements with
    /// content stay, whatever they are called: what they wrap may matter.
    pub known: Option<&'static [&'static str]>,
}

/// Parse a whole part. The error says where the XML stops making sense.
pub fn parse(xml: &[u8]) -> Result<Tree, String> {
    parse_with(xml, Filter::default())
}

/// Parse a part, leaving out what `filter` says nobody will read.
pub fn parse_with(xml: &[u8], filter: Filter) -> Result<Tree, String> {
    run(xml, filter, &[], None)
}

fn run(xml: &[u8], filter: Filter, declared: &[(Box<[u8]>, &'static str)], outline: Option<&mut Pieces>) -> Result<Tree, String> {
    if xml.len() >= NONE as usize / 2 {
        return Err("truncated or malformed XML: part too large".into());
    }
    let mut names = RESOLVER.take().unwrap_or_default();
    names.begin(filter.known);
    for (prefix, canon) in declared {
        names.scope(prefix, canon);
    }
    names.rescope();
    let tree = build(xml, filter, &mut names, outline);
    RESOLVER.set(Some(names));
    tree
}

/// What `outline` notes besides the tree: where each child of the root is in
/// the part, and the namespaces its root declares.
#[derive(Debug, Default)]
struct Pieces {
    spans: Vec<(u32, (usize, usize))>,
    declared: Vec<(Box<[u8]>, &'static str)>,
}

/// A part whose root has many children of which few will be read, like the
/// styles of a document: the root and its children with their attributes, and
/// each child's content left unparsed until it is asked for. The part is
/// checked for well-formedness all the same.
#[derive(Debug, Default)]
pub struct Outline {
    tree: Tree,
    pieces: Pieces,
}

impl Outline {
    pub fn parse(xml: &[u8], filter: Filter) -> Result<Outline, String> {
        let mut pieces = Pieces::default();
        let tree = run(xml, filter, &[], Some(&mut pieces))?;
        Ok(Outline { tree, pieces })
    }

    /// The root; its children have their attributes and nothing inside.
    pub fn root(&self) -> Node<'_> {
        self.tree.root()
    }

    /// The child of the root that `Node::index` numbered `index`, parsed whole
    /// out of `xml`, which must be the part the outline was made from.
    pub fn open(&self, xml: &[u8], index: u32, filter: Filter) -> Option<Tree> {
        let at = self.pieces.spans.binary_search_by_key(&index, |s| s.0).ok()?;
        let (from, to) = self.pieces.spans[at].1;
        run(xml.get(from..to)?, filter, &self.pieces.declared, None).ok()
    }
}

/// Whether a part is well formed, without building anything: the same verdict
/// and the same words as `parse`, for a part that will be read piece by piece.
/// `Ok(true)` when it holds nothing but elements and text after its
/// declaration: no comments, CDATA sections, instructions or doctype.
pub fn check(xml: &[u8]) -> Result<bool, String> {
    let mut reader = Reader::from_reader(xml);
    let bad = |e: &dyn std::fmt::Display| format!("truncated or malformed XML: {e}");
    let (mut depth, mut roots, mut plain) = (0usize, 0usize, true);
    loop {
        match reader.read_event() {
            Ok(Event::Start(_)) => {
                roots += usize::from(depth == 0);
                depth += 1;
            }
            Ok(Event::Empty(_)) => roots += usize::from(depth == 0),
            Ok(Event::End(_)) => {
                depth = depth.checked_sub(1).ok_or("truncated or malformed XML: unexpected closing tag")?;
            }
            Ok(Event::Text(_) | Event::Decl(_)) => {}
            Ok(Event::Eof) => break,
            Ok(_) => plain = false,
            Err(e) => return Err(bad(&e)),
        }
    }
    if depth != 0 {
        return Err("truncated or malformed XML: an element is never closed".into());
    }
    if roots == 0 {
        return Err("truncated or malformed XML: no root element".into());
    }
    Ok(plain)
}

fn build(xml: &[u8], filter: Filter, names: &mut Resolver, mut outline: Option<&mut Pieces>) -> Result<Tree, String> {
    let mut reader = Reader::from_reader(xml);
    // The part as text, for cutting values and text out of it without checking each one.
    let whole = std::str::from_utf8(xml).ok();
    let mut tree = Tree {
        nodes: Vec::with_capacity(xml.len() / 32 + 8),
        attrs: Vec::with_capacity(xml.len() / 48 + 8),
        values: String::with_capacity(xml.len() / 8 + 16),
        text: String::with_capacity(xml.len() / 4 + 16),
    };
    let blank = |name: Name, attrs: (u32, u32)| Raw { name, attrs, first_child: NONE, last_child: NONE, next: NONE, text: (0, 0) };
    tree.nodes.push(blank(Name::Known(""), (0, 0)));
    // Open elements, innermost last: (index, namespaces it declared).
    let mut stack: Vec<(u32, usize)> = vec![(0, 0)];
    let bad = |e: &dyn std::fmt::Display| format!("truncated or malformed XML: {e}");
    // Asked of every tag, and nearly always answered no.
    let declares = |e: &BytesStart| {
        let mut rest = e.attributes_raw();
        while let Some(at) = rest.iter().position(|b| *b == b'x') {
            if rest[at..].starts_with(b"xmlns") {
                return true;
            }
            rest = &rest[at + 1..];
        }
        false
    };
    // Put a new element under the innermost open one.
    let add = |tree: &mut Tree, parent: u32, raw: Raw| -> u32 {
        let at = tree.nodes.len() as u32;
        tree.nodes.push(raw);
        let last = std::mem::replace(&mut tree.nodes[parent as usize].last_child, at);
        if last == NONE {
            tree.nodes[parent as usize].first_child = at;
        } else {
            tree.nodes[last as usize].next = at;
        }
        at
    };
    let write = |tree: &mut Tree, at: u32, s: &str| {
        let (from, to) = tree.nodes[at as usize].text;
        // Text in several pieces with elements in between: bring the earlier pieces to the end.
        let from = if to as usize == tree.text.len() && from != to {
            from
        } else {
            let start = tree.text.len() as u32;
            if from != to {
                tree.text.extend_from_within(from as usize..to as usize);
            }
            start
        };
        tree.text.push_str(s);
        tree.nodes[at as usize].text = (from, tree.text.len() as u32);
    };
    loop {
        let top = stack.last().expect("the document node").0;
        let before = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let declared = if declares(&e) { names.declare(&e) } else { 0 };
                let name = names.element(e.name().as_ref());
                if filter.skip.contains(&name.as_str()) {
                    reader.read_to_end(e.name()).map_err(|e| bad(&e))?;
                    names.close(declared);
                    continue;
                }
                let attrs = names.attributes(&e, whole, &mut tree);
                let at = add(&mut tree, top, blank(name, attrs));
                match &mut outline {
                    // The root of an outline: what it declares holds for every piece.
                    Some(pieces) if stack.len() == 1 => pieces.declared = names.declared(),
                    // A child of the root: note where it is and pass over what is inside.
                    Some(pieces) if stack.len() == 2 => {
                        reader.read_to_end(e.name()).map_err(|e| bad(&e))?;
                        pieces.spans.push((at, (before, reader.buffer_position() as usize)));
                        names.close(declared);
                        continue;
                    }
                    _ => {}
                }
                stack.push((at, declared));
            }
            Ok(Event::Empty(e)) => {
                let declared = if declares(&e) { names.declare(&e) } else { 0 };
                // The root is the root, whatever it is called and however empty.
                let name = if stack.len() == 1 { Some(names.element(e.name().as_ref())) } else { names.empty(e.name().as_ref()) };
                if let Some(name) = name
                    && !filter.skip.contains(&name.as_str())
                {
                    let attrs = names.attributes(&e, whole, &mut tree);
                    let at = add(&mut tree, top, blank(name, attrs));
                    if let Some(pieces) = &mut outline
                        && stack.len() == 2
                    {
                        pieces.spans.push((at, (before, reader.buffer_position() as usize)));
                    }
                }
                names.close(declared);
            }
            Ok(Event::End(_)) => {
                if stack.len() < 2 {
                    return Err("truncated or malformed XML: unexpected closing tag".into());
                }
                let (_, declared) = stack.pop().expect("an open element");
                names.close(declared);
            }
            Ok(Event::Text(t)) => match whole.and_then(|w| w.get(offset_in(xml, &t)?..)?.get(..t.len())) {
                Some(s) if !s.contains('&') => write(&mut tree, top, s),
                _ => match t.unescape() {
                    Ok(s) => write(&mut tree, top, &s),
                    Err(_) => write(&mut tree, top, &String::from_utf8_lossy(&t)),
                },
            },
            Ok(Event::CData(t)) => write(&mut tree, top, &String::from_utf8_lossy(&t)),
            Ok(Event::Eof) => break,
            Err(e) => return Err(bad(&e)),
            _ => {}
        }
    }
    if stack.len() != 1 {
        let open = stack.last().map_or("?", |(at, _)| tree.nodes[*at as usize].name.as_str());
        return Err(format!("truncated or malformed XML: <{open}> is never closed"));
    }
    if tree.nodes[0].first_child == NONE {
        return Err("truncated or malformed XML: no root element".into());
    }
    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_follow_namespaces_not_spelling() {
        let w = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        let strict = "http://purl.oclc.org/ooxml/wordprocessingml/main";
        for xml in [
            format!(r#"<w:p xmlns:w="{w}"><w:r w:rsidR="1"><w:t xml:space="preserve">a &amp; b</w:t></w:r></w:p>"#),
            format!(r#"<p xmlns="{w}" xmlns:x="{w}"><r x:rsidR="1"><t xml:space="preserve">a &amp; b</t></r></p>"#),
            format!(r#"<n:p xmlns:n="{strict}"><n:r n:rsidR="1"><n:t xml:space="preserve">a &amp; b</n:t></n:r></n:p>"#),
        ] {
            let tree = parse(xml.as_bytes()).unwrap();
            let p = tree.root();
            assert_eq!(p.name(), "w:p");
            let r = p.child("w:r").unwrap();
            assert_eq!(r.attr("w:rsidR"), Some("1"));
            let t = r.child("w:t").unwrap();
            assert_eq!((t.text(), t.attr("xml:space")), ("a & b", Some("preserve")));
        }
    }

    #[test]
    fn namespaces_declared_inside_the_tree_end_with_their_element() {
        let (w, a) =
            ("http://schemas.openxmlformats.org/wordprocessingml/2006/main", "http://schemas.openxmlformats.org/drawingml/2006/main");
        // `x` means drawingml inside the first child only; the default namespace changes and changes back.
        let xml = format!(
            r#"<p xmlns="{w}" xmlns:x="{w}"><r><x:t xmlns:x="{a}" x:k="1"/><g xmlns="{a}"><t/></g></r><r><x:t x:k="2"/><t/></r></p>"#
        );
        let tree = parse(xml.as_bytes()).unwrap();
        let p = tree.root();
        let names = |n: Node| n.children().map(|c| c.name().to_string()).collect::<Vec<_>>();
        fn kid(n: Node, k: usize) -> Node {
            n.children().nth(k).unwrap()
        }
        assert_eq!(names(kid(p, 0)), ["a:t", "a:g"]);
        assert_eq!(kid(kid(p, 0), 0).attr("a:k"), Some("1"));
        assert_eq!(names(kid(kid(p, 0), 1)), ["a:t"]);
        assert_eq!(names(kid(p, 1)), ["w:t", "w:t"]);
        assert_eq!(kid(kid(p, 1), 0).attr("w:k"), Some("2"));
    }

    #[test]
    fn skipped_elements_leave_no_trace() {
        let w = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        let xml = format!(
            r#"<w:styles xmlns:w="{w}"><w:latentStyles><w:lsdException w:name="a"/></w:latentStyles><w:style w:styleId="x"/><w:latentStyles/></w:styles>"#
        );
        let tree = parse_with(xml.as_bytes(), Filter { skip: &["w:latentStyles"], known: None }).unwrap();
        assert_eq!(tree.root().children().count(), 1);
        assert_eq!(tree.root().children().next().unwrap().attr("w:styleId"), Some("x"));
    }

    #[test]
    fn unknown_empty_elements_and_attributes_are_left_out_on_request() {
        let w = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        let xml = format!(
            r#"<w:p xmlns:w="{w}" w:rsidR="1"><w:proofErr w:type="x"/><w:wrap><w:t w:val="a" w:other="b" plain="c"/></w:wrap><w:t/></w:p>"#
        );
        let tree = parse_with(xml.as_bytes(), Filter { skip: &[], known: Some(&["w:p", "w:t", "w:val"]) }).unwrap();
        let p = tree.root();
        assert_eq!(p.attrs().count(), 0);
        let names: Vec<&str> = p.children().map(|c| c.name()).collect();
        assert_eq!(names, ["w:wrap", "w:t"]);
        let t = p.children().next().unwrap().children().next().unwrap();
        assert_eq!((t.attr("w:val"), t.attr("w:other"), t.attr("plain")), (Some("a"), None, Some("c")));
    }

    #[test]
    fn text_in_pieces_around_child_elements_is_joined() {
        let tree = parse(b"<a>one<b>inner</b>two<c/>three &amp; four<d>x</d></a>").unwrap();
        let a = tree.root();
        assert_eq!(a.text(), "onetwothree & four");
        let texts: Vec<(&str, &str)> = a.children().map(|c| (c.name(), c.text())).collect();
        assert_eq!(texts, [("?:b", "inner"), ("?:c", ""), ("?:d", "x")]);
        assert!(a.has_children() && !a.children().next().unwrap().has_children());
    }

    #[test]
    fn check_agrees_with_parse() {
        for xml in ["<a><b/>text</a>", "<a><b></a>", "<a>", "", "</a>", "<a><b>", "<?xml version=\"1.0\"?><a/>"] {
            assert_eq!(check(xml.as_bytes()).is_ok(), parse(xml.as_bytes()).is_ok(), "{xml:?}");
        }
        assert_eq!(check(b"<a><b/>text</a>"), Ok(true));
        assert_eq!(check(b"<a><!-- c --><b/></a>"), Ok(false));
        assert_eq!(check(b"<a><![CDATA[x]]></a>"), Ok(false));
        assert_eq!(check(b"<a><?pi x?></a>"), Ok(false));
    }

    #[test]
    fn attributes_written_any_way_come_out_the_same() {
        let plain = parse(br#"<a k="1" l='two "2"' m="x &amp; y"><b/><c n="&#233;"/></a>"#).unwrap();
        let odd = parse(b"<a k = \"1\" l= 'two \"2\"' m\n=\"x &amp; y\"><b /><c n=\"&#233;\" /></a>").unwrap();
        let dump = |t: &Tree| {
            let a = t.root();
            let attrs = |n: Node| n.attrs().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(";");
            format!("{}|{}", attrs(a), a.children().map(|c| format!("{}:{}", c.name(), attrs(c))).collect::<Vec<_>>().join(","))
        };
        assert_eq!(dump(&plain), "k=1;l=two \"2\";m=x & y|?:b:,?:c:n=\u{e9}");
        assert_eq!(dump(&plain), dump(&odd));
        let mut out = Vec::new();
        assert!(split_attributes(b" a=\"1\"  b='2'\n", &mut out) && out.len() == 2);
        for odd in [&b" a = \"1\""[..], b" a=1", b" a=\"1\"b=\"2\"", b" a=\"1", b" a", b"a=\"1\"", b" =\"1\""] {
            assert!(!split_attributes(odd, &mut Vec::new()), "{:?}", String::from_utf8_lossy(odd));
        }
    }

    #[test]
    fn an_outline_opens_to_what_a_whole_parse_gives() {
        let xml = r#"<?xml version="1.0"?>
<s:styles xmlns:s="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns="urn:x">
  <s:docDefaults><s:rPr><s:b/></s:rPr></s:docDefaults>
  <s:style s:styleId="A" s:type="paragraph"><s:name s:val="a &amp; b"/><plain q="1">t</plain></s:style>
  <s:style s:styleId="B"/>
  <s:style s:styleId="C" xmlns:s="urn:other"><s:name/></s:style>
</s:styles>"#;
        fn dump(n: Node, out: &mut String) {
            out.push_str(&format!("<{}", n.name()));
            n.attrs().for_each(|(k, v)| out.push_str(&format!(" {k}={v}")));
            out.push_str(&format!(">{}", n.text().trim()));
            n.children().for_each(|c| dump(c, out));
            out.push_str("</>");
        }
        let whole = parse(xml.as_bytes()).unwrap();
        let outline = Outline::parse(xml.as_bytes(), Filter::default()).unwrap();
        let (mut kids, mut pieces) = (whole.root().children(), outline.root().children());
        for _ in 0..4 {
            let (kid, piece) = (kids.next().unwrap(), pieces.next().unwrap());
            assert!(!piece.has_children());
            assert_eq!(kid.attrs().collect::<Vec<_>>(), piece.attrs().collect::<Vec<_>>());
            let opened = outline.open(xml.as_bytes(), piece.index(), Filter::default()).unwrap();
            let (mut a, mut b) = (String::new(), String::new());
            dump(kid, &mut a);
            dump(opened.root(), &mut b);
            assert_eq!(a, b);
        }
        assert!(pieces.next().is_none());
        assert!(outline.open(xml.as_bytes(), outline.root().index(), Filter::default()).is_none());
        // Malformed inside a piece is malformed all the same.
        for bad in ["<a><b><c></b></a>", "<a><b><c/></a>", "<a><b>"] {
            assert!(Outline::parse(bad.as_bytes(), Filter::default()).is_err(), "{bad}");
        }
    }

    #[test]
    fn malformed_input_is_an_error() {
        assert!(parse(b"<a><b></a>").is_err());
        assert!(parse(b"<a><b>").unwrap_err().contains("never closed"));
        assert!(parse(b"").is_err());
    }
}
