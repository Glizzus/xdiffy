//! .docx (OOXML WordprocessingML) reader producing the neutral `doc_model::Document`.

mod body;
mod styles;

use crate::doc_model::{Block, CharFmt, Document, ParaFmt, Story, StyleDef, Tracked};
pub use crate::ooxml::Error;
use crate::ooxml::dom::{self, Node};
use crate::ooxml::{PartCache, Rel, parse_rels, read_part, rels_path, resolve};
use body::Walker;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
pub use styles::DEFAULTS;
use styles::{Numbering, RPr, Styles, Theme};

/// One part being read: where it is, and what its relationship ids mean.
pub(crate) struct Part {
    path: String,
    rels: Vec<Rel>,
}

/// A paragraph style as paragraphs use it: defaults and the whole chain folded in.
pub(crate) struct ParaStyle {
    id: Option<String>,
    name: String,
    chars: CharFmt,
    para: ParaFmt,
    num_id: Option<u32>,
    level: Option<u8>,
}

/// Headers and footers a section refers to, and its page setup.
#[derive(Clone, Default)]
struct Section {
    /// (`header`/`footer`, `default`/`first`/`even`, part path)
    refs: Vec<(&'static str, String, String)>,
    title_page: bool,
    page: Vec<(&'static str, String)>,
}

/// What the two documents of a pair share besides raw parts: the theme, the
/// styles and the numbering, parsed. Each is known by the address of the bytes
/// it was parsed from, which the part cache keeps alive.
#[derive(Default)]
pub(crate) struct Parsed {
    theme: Slot<Theme>,
    /// Styles depend on the theme they were resolved against: its address is the second half of the key.
    styles: Slot<Arc<Styles>>,
    numbering: Slot<Arc<Numbering>>,
    /// The table of used styles, known by the styles it was made from and what it depends on.
    style_table: Option<(TableKey, StyleTable)>,
}

/// Something parsed, and the addresses (see `Parsed`) that say what from.
type Slot<T> = Option<((usize, usize), T)>;

type StyleTable = Arc<std::collections::BTreeMap<String, StyleDef>>;

/// What a table of used styles is a function of: the styles (by address), which of them are
/// used, and whether text in the default paragraph style was seen.
type TableKey = (usize, BTreeSet<String>, bool);

type Pkg<'a> = crate::ooxml::Pkg<'a, Parsed>;

/// Every element and attribute name this reader looks for, sorted. The parser leaves out empty
/// elements and namespaced attributes called anything else (spelling marks, bookmarks, revision
/// ids...), which are most of a document. A test keeps the list complete.
const KNOWN: &[&str] = &[
    "a:blip",
    "a:clrScheme",
    "a:custClrLst",
    "a:extLst",
    "a:extraClrSchemeLst",
    "a:fmtScheme",
    "a:latin",
    "a:majorFont",
    "a:minorFont",
    "a:objectDefaults",
    "m:oMath",
    "m:oMathPara",
    "m:t",
    "mc:AlternateContent",
    "mc:Choice",
    "mc:Fallback",
    "r:embed",
    "r:id",
    "r:link",
    "v:imagedata",
    "v:shape",
    "w:abstractNum",
    "w:abstractNumId",
    "w:after",
    "w:anchor",
    "w:ascii",
    "w:asciiTheme",
    "w:author",
    "w:b",
    "w:basedOn",
    "w:bdo",
    "w:before",
    "w:body",
    "w:bottom",
    "w:br",
    "w:caps",
    "w:char",
    "w:color",
    "w:comment",
    "w:commentRangeEnd",
    "w:commentRangeStart",
    "w:commentReference",
    "w:cr",
    "w:customXml",
    "w:default",
    "w:del",
    "w:dir",
    "w:docDefaults",
    "w:drawing",
    "w:dstrike",
    "w:end",
    "w:endnote",
    "w:endnoteReference",
    "w:evenAndOddHeaders",
    "w:fill",
    "w:firstLine",
    "w:fldChar",
    "w:fldCharType",
    "w:fldSimple",
    "w:font",
    "w:footerReference",
    "w:footnote",
    "w:footnoteReference",
    "w:gridBefore",
    "w:gridSpan",
    "w:h",
    "w:hAnsi",
    "w:hAnsiTheme",
    "w:hanging",
    "w:headerReference",
    "w:highlight",
    "w:hyperlink",
    "w:i",
    "w:id",
    "w:ilvl",
    "w:ind",
    "w:ins",
    "w:instr",
    "w:instrText",
    "w:jc",
    "w:keepNext",
    "w:latentStyles",
    "w:left",
    "w:line",
    "w:lineRule",
    "w:lvl",
    "w:lvlOverride",
    "w:moveFrom",
    "w:moveTo",
    "w:name",
    "w:noBreakHyphen",
    "w:num",
    "w:numFmt",
    "w:numId",
    "w:numPr",
    "w:numStyleLink",
    "w:object",
    "w:outlineLvl",
    "w:p",
    "w:pPr",
    "w:pPrChange",
    "w:pPrDefault",
    "w:pStyle",
    "w:pageBreakBefore",
    "w:pgMar",
    "w:pgSz",
    "w:pict",
    "w:ptab",
    "w:r",
    "w:rFonts",
    "w:rPr",
    "w:rPrChange",
    "w:rPrDefault",
    "w:rStyle",
    "w:right",
    "w:sdt",
    "w:sdtContent",
    "w:sectPr",
    "w:sectPrChange",
    "w:shd",
    "w:smallCaps",
    "w:smartTag",
    "w:spacing",
    "w:start",
    "w:strike",
    "w:style",
    "w:styleId",
    "w:sym",
    "w:sz",
    "w:t",
    "w:tab",
    "w:tbl",
    "w:tblPr",
    "w:tblStyle",
    "w:tc",
    "w:tcPr",
    "w:titlePg",
    "w:top",
    "w:tr",
    "w:trPr",
    "w:txbxContent",
    "w:type",
    "w:u",
    "w:val",
    "w:vanish",
    "w:vertAlign",
    "w:w",
    "wp:align",
    "wp:anchor",
    "wp:docPr",
    "wp:extent",
    "wp:inline",
    "wp:posOffset",
    "wp:positionH",
    "wp:positionV",
    "wp:wrapNone",
    "wp:wrapSquare",
    "wp:wrapThrough",
    "wp:wrapTight",
    "wp:wrapTopAndBottom",
];

/// Elements of the styles and theme parts that are large and never read.
const STYLES_SKIP: &[&str] = &["w:latentStyles"];
const THEME_SKIP: &[&str] = &["a:clrScheme", "a:fmtScheme", "a:objectDefaults", "a:extraClrSchemeLst", "a:custClrLst", "a:extLst"];

/// Together the two files of a pair must be at least this large for a second thread to pay off.
const PARALLEL_PAIR_BYTES: usize = 96 * 1024;

/// Stands for "no style" where styles are looked up by id: no attribute value can hold it.
const NO_STYLE: &str = "\0";

/// Resolved formatting, and the name of the character style it came through.
type RunBase = (Arc<CharFmt>, Option<Arc<str>>);

/// State shared by every story of one document.
pub(crate) struct Shared<'p> {
    pkg: Pkg<'p>,
    styles: Arc<Styles>,
    numbering: Arc<Numbering>,
    theme: Theme,
    tracked: Tracked,
    formats: HashSet<Arc<CharFmt>>,
    para_styles: HashMap<String, HashMap<String, Arc<ParaStyle>>>,
    /// (paragraph style, character style) -> formatting before direct properties.
    run_bases: HashMap<usize, HashMap<String, RunBase>>,
    images: HashMap<String, Option<(String, u64)>>,
    used_styles: BTreeSet<String>,
    /// Note and comment ids in the order the body refers to them.
    footnotes: Vec<String>,
    endnotes: Vec<String>,
    comments: Vec<String>,
    /// Comment id -> the text it is attached to.
    anchors: HashMap<String, String>,
    sections: Vec<Section>,
}

fn cm(twips: f64) -> String {
    format!("{:.2}", twips / 566.929)
}

impl<'p> Shared<'p> {
    fn intern(&mut self, f: CharFmt) -> Arc<CharFmt> {
        if let Some(known) = self.formats.get(&f) {
            return known.clone();
        }
        let f = Arc::new(f);
        self.formats.insert(f.clone());
        f
    }

    /// Style of a table that names none.
    fn default_table(&self) -> Option<String> {
        self.styles.default_table.clone()
    }

    /// The paragraph style `id` as it works out inside a table of style `table` (`None` outside tables).
    fn para_style(&mut self, id: Option<&str>, table: Option<&str>) -> Arc<ParaStyle> {
        // An unknown or missing style means the default paragraph style.
        let styles = self.styles.clone();
        let id = id.filter(|i| styles.is_paragraph(i)).or(styles.default_paragraph.as_deref());
        // What a table style says about text overrides the defaults and nothing else. Its
        // conditional parts (first row, banding) are not read.
        let table = table.filter(|t| styles.has(t));
        // Looked up for every paragraph: by text, so that nothing is allocated to ask.
        let key = (id.unwrap_or(NO_STYLE), table.unwrap_or(NO_STYLE));
        if let Some(known) = self.para_styles.get(key.0).and_then(|m| m.get(key.1)) {
            return known.clone();
        }
        let (id, table) = (id.map(str::to_string), table.map(str::to_string));
        let (mut chars, mut para) = self.styles.defaults();
        if let Some(t) = table.as_deref().and_then(|t| self.styles.resolve(t)) {
            t.rpr.apply(&mut chars, false);
            t.ppr.apply(&mut para);
        }
        let mut style = ParaStyle {
            id: id.clone(),
            name: String::new(),
            chars: CharFmt::default(),
            para: ParaFmt::default(),
            num_id: None,
            level: None,
        };
        if let Some(r) = id.as_deref().and_then(|i| self.styles.resolve(i)) {
            r.rpr.apply(&mut chars, false);
            r.ppr.apply(&mut para);
            (style.name, style.num_id, style.level) = (r.name.clone(), r.ppr.num_id, r.ppr.level);
            self.used_styles.insert(id.clone().unwrap_or_default());
        }
        (style.chars, style.para) = (chars, para);
        let style = Arc::new(style);
        self.para_styles.entry(key.0.to_string()).or_default().insert(key.1.to_string(), style.clone());
        style
    }

    /// Effective formatting of a run, and the character style it names.
    fn run_fmt(&mut self, ps: &ParaStyle, rpr: Option<Node>, link: Option<&str>) -> (Arc<CharFmt>, Option<Arc<str>>) {
        let direct = rpr.map(|n| RPr::parse(n, &self.theme)).unwrap_or_default();
        // Paragraph styles stay where they are for as long as the document is read: the address stands for one.
        let key = (ps as *const ParaStyle as usize, direct.style.as_deref().unwrap_or(NO_STYLE));
        let base = match self.run_bases.get(&key.0).and_then(|m| m.get(key.1)) {
            Some(b) => b.clone(),
            None => {
                let mut f = ps.chars.clone();
                let mut name = None;
                if let Some(r) = direct.style.as_deref().and_then(|s| self.styles.resolve(s)) {
                    r.rpr.apply(&mut f, true);
                    name = Some(Arc::from(r.name.to_lowercase().as_str()));
                    self.used_styles.insert(direct.style.clone().unwrap_or_default());
                }
                let b = (self.intern(f), name);
                self.run_bases.entry(key.0).or_default().insert(key.1.to_string(), b.clone());
                b
            }
        };
        if direct.only_style() && link.is_none() {
            return base;
        }
        let mut f = (*base.0).clone();
        direct.apply(&mut f, false);
        f.link = link.unwrap_or("").to_string();
        (self.intern(f), base.1)
    }

    /// SHA-256 and size of an embedded file.
    fn image_file(&mut self, path: &str) -> Option<(String, u64)> {
        if let Some(known) = self.images.get(path) {
            return known.clone();
        }
        let info = read_part(&mut self.pkg, path).map(|data| {
            let hex: String = Sha256::digest(&data[..]).iter().map(|b| format!("{b:02x}")).collect();
            (hex, data.len() as u64)
        });
        self.images.insert(path.to_string(), info.clone());
        info
    }

    fn saw_comment(&mut self, id: &str) {
        if !self.comments.iter().any(|c| c == id) {
            self.comments.push(id.to_string());
        }
    }

    fn section(&mut self, sect: Node, part: &Part) {
        let mut s = Section::default();
        for c in sect.children() {
            match c.name() {
                "w:headerReference" | "w:footerReference" => {
                    let target = c.attr("r:id").and_then(|id| part.rels.iter().find(|r| r.id == id));
                    if let Some(t) = target.filter(|t| !t.external) {
                        let what = if c.name() == "w:headerReference" { "header" } else { "footer" };
                        s.refs.push((what, c.attr("w:type").unwrap_or("default").to_string(), resolve(&part.path, &t.target)));
                    }
                }
                "w:titlePg" => s.title_page = !matches!(c.attr("w:val"), Some("0" | "false" | "off")),
                "w:pgSz" => {
                    let n = |a: &str| styles::twips(c, a).unwrap_or(0) as f64;
                    let (w, h) = (n("w:w"), n("w:h"));
                    s.page.push(("page size", format!("{}×{} cm {}", cm(w), cm(h), if w > h { "landscape" } else { "portrait" })));
                }
                "w:pgMar" => {
                    let n = |a: &str| cm(styles::twips(c, a).unwrap_or(0) as f64);
                    s.page.push((
                        "margins",
                        format!("top {} right {} bottom {} left {} cm", n("w:top"), n("w:right"), n("w:bottom"), n("w:left")),
                    ));
                }
                "w:sectPrChange" => self.tracked.formatting += 1,
                _ => {}
            }
        }
        self.sections.push(s);
    }

    /// Open a part named by a relationship of `owner`, as an element tree.
    fn part(&mut self, path: &str) -> Result<Option<(Part, dom::Tree)>, Error> {
        let Some(xml) = read_part(&mut self.pkg, path) else { return Ok(None) };
        let root = dom::parse_with(&xml, dom::Filter { skip: &[], known: Some(KNOWN) }).map_err(|e| format!("{path}: {e}"))?;
        let rels = read_part(&mut self.pkg, &rels_path(path)).map(|x| parse_rels(&x)).unwrap_or_default();
        Ok(Some((Part { path: path.to_string(), rels }, root)))
    }

    /// A part parsed into something both documents of a pair can use: taken from
    /// the pair's cache when the other document had the same bytes under `also`.
    fn shared<T: Clone>(
        &mut self,
        path: &str,
        also: usize,
        slot: fn(&mut Parsed) -> &mut Slot<T>,
        build: impl FnOnce(&Arc<Vec<u8>>, &Self) -> Result<T, String>,
    ) -> Result<Option<(usize, T)>, Error> {
        let Some(xml) = read_part(&mut self.pkg, path) else { return Ok(None) };
        let key = (Arc::as_ptr(&xml) as usize, also);
        if let Some(cache) = self.pkg.cache
            && let Ok(mut c) = cache.lock()
            && let Some((known, value)) = slot(&mut c.extra)
            && *known == key
        {
            return Ok(Some((key.0, value.clone())));
        }
        let value = build(&xml, self).map_err(|e| format!("{path}: {e}"))?;
        if let Some(cache) = self.pkg.cache
            && let Ok(mut c) = cache.lock()
        {
            *slot(&mut c.extra) = Some((key, value.clone()));
        }
        Ok(Some((key.0, value)))
    }

    /// The styles the document uses and the ones those are based on, resolved.
    fn style_table(&self) -> StyleTable {
        let normal = self.para_styles.get(self.styles.default_paragraph.as_deref().unwrap_or(NO_STYLE)).and_then(|m| m.get(NO_STYLE));
        // Two versions of a document mostly use the same styles from the same styles part: one table for both.
        let key: TableKey = (Arc::as_ptr(&self.styles) as usize, self.used_styles.clone(), normal.is_some());
        if let Some(cache) = self.pkg.cache
            && let Ok(c) = cache.lock()
            && let Some((known, table)) = &c.extra.style_table
            && *known == key
        {
            return table.clone();
        }
        let mut out = std::collections::BTreeMap::new();
        let (chars, para) = self.styles.defaults();
        let normal = normal.map(|s| s.chars.clone()).unwrap_or_else(|| chars.clone());
        out.insert(
            DEFAULTS.to_string(),
            StyleDef { name: DEFAULTS.to_string(), paragraph: true, parent: None, chars: Arc::new(chars.clone()), para: para.clone() },
        );
        let mut todo: Vec<String> = self.used_styles.iter().cloned().collect();
        let mut seen: HashSet<String> = HashSet::new();
        while let Some(id) = todo.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Some(r) = self.styles.resolve(&id) else { continue };
            let paragraph = self.styles.is_paragraph(&id);
            let (mut c, mut p) = if paragraph { (chars.clone(), para.clone()) } else { (normal.clone(), ParaFmt::default()) };
            r.rpr.apply(&mut c, !paragraph);
            if paragraph {
                r.ppr.apply(&mut p);
                if p.outline.is_none() {
                    p.outline = styles::heading_level(&r.name);
                }
            }
            todo.extend(self.styles.parent_id(&id));
            let parent = r.parent.as_ref().map(|n| n.to_lowercase());
            out.insert(r.name.to_lowercase(), StyleDef { name: r.name.clone(), paragraph, parent, chars: Arc::new(c), para: p });
        }
        let out = Arc::new(out);
        if let Some(cache) = self.pkg.cache
            && let Ok(mut c) = cache.lock()
        {
            c.extra.style_table = Some((key, out.clone()));
        }
        out
    }
}

fn is_blank(blocks: &[Block]) -> bool {
    blocks.iter().all(|b| matches!(b, Block::Paragraph(p) if p.text.trim().is_empty()))
}

/// Read a document from the raw bytes of a .docx/.docm/.dotx file.
/// An empty input yields an empty document (useful for added/deleted files).
pub fn read(bytes: &[u8]) -> Result<Document, Error> {
    read_with(bytes, None)
}

/// Read the two documents of a comparison. Two versions of a document usually
/// share their styles, theme and numbering byte for byte: those are unpacked
/// and parsed once. Large pairs are read on two threads instead.
pub fn read_pair(old: &[u8], new: &[u8]) -> (Result<Document, Error>, Result<Document, Error>) {
    // Asking how many processors there are costs a few system calls: only when it matters.
    let large = old.len() + new.len() >= PARALLEL_PAIR_BYTES && !old.is_empty() && !new.is_empty();
    if large && std::thread::available_parallelism().is_ok_and(|n| n.get() > 1) {
        return std::thread::scope(|s| {
            let h = s.spawn(move || read_with(old, None));
            let b = read_with(new, None);
            (h.join().unwrap_or_else(|_| Err("reader panicked".into())), b)
        });
    }
    let cache = Mutex::new(PartCache::default());
    (read_with(old, Some(&cache)), read_with(new, Some(&cache)))
}

fn read_with<'a>(bytes: &'a [u8], cache: Option<&'a Mutex<PartCache<'a, Parsed>>>) -> Result<Document, Error> {
    if bytes.is_empty() {
        return Ok(Document::default());
    }
    let mut pkg: Pkg = Pkg::open(bytes, cache).map_err(|e| format!("not a valid docx (zip) file: {e}"))?;
    let main = read_part(&mut pkg, "_rels/.rels")
        .map(|x| parse_rels(&x))
        .and_then(|rels| rels.into_iter().find(|r| r.kind == "officeDocument"))
        .map(|r| resolve("", &r.target))
        .unwrap_or_else(|| "word/document.xml".to_string());
    let mut cx = Shared {
        pkg,
        styles: Arc::default(),
        numbering: Arc::default(),
        theme: Theme::default(),
        tracked: Tracked::default(),
        formats: HashSet::new(),
        para_styles: HashMap::new(),
        run_bases: HashMap::new(),
        images: HashMap::new(),
        used_styles: BTreeSet::new(),
        footnotes: Vec::new(),
        endnotes: Vec::new(),
        comments: Vec::new(),
        anchors: HashMap::new(),
        sections: Vec::new(),
    };
    let (part, tree) = cx.part(&main)?.ok_or("missing document part (is this a .docx file?)")?;
    let root = tree.root();
    let Some(content) = root.child("w:body") else {
        return Err(format!("{main}: no document body (is this a .docx file?)").into());
    };
    let related = |kind: &str, default: &str| -> String {
        part.rels
            .iter()
            .find(|r| r.kind == kind && !r.external)
            .map(|r| resolve(&main, &r.target))
            .unwrap_or_else(|| resolve(&main, default))
    };
    let tree = |xml: &[u8], skip: &[&str]| dom::parse_with(xml, dom::Filter { skip, known: Some(KNOWN) });
    let mut theme_key = 0;
    if let Some((key, theme)) = cx.shared(
        &related("theme", "theme/theme1.xml"),
        0,
        |p| &mut p.theme,
        |xml, _| match Theme::scan(xml) {
            Some(theme) => Ok(theme),
            None => Ok(Theme::parse(tree(xml, THEME_SKIP)?.root())),
        },
    )? {
        (theme_key, cx.theme) = (key, theme);
    }
    if let Some((_, styles)) = cx.shared(
        &related("styles", "styles.xml"),
        theme_key,
        |p| &mut p.styles,
        |xml, cx| Ok(Arc::new(Styles::parse(xml, &cx.theme, STYLES_SKIP, KNOWN)?)),
    )? {
        cx.styles = styles;
    }
    if let Some((_, numbering)) =
        cx.shared(&related("numbering", "numbering.xml"), 0, |p| &mut p.numbering, |xml, _| Ok(Arc::new(Numbering::new(xml, KNOWN)?)))?
    {
        cx.numbering = numbering;
    }
    let mut doc = Document::default();
    let mut body = Walker::new(&mut cx, &part, false);
    body.blocks_of(content);
    body.finish();
    doc.stories.push(Story { name: "body".into(), blocks: std::mem::take(&mut body.blocks), sections: std::mem::take(&mut body.sections) });

    // Headers and footers, in section order. A section that names none of its own carries on
    // with the previous section's, and one that repeats the previous section's word for word
    // shows nothing new: either way there is one story, not one per section.
    let mut refs: Vec<(&'static str, String, String)> = Vec::new();
    let mut read: HashMap<String, Vec<Block>> = HashMap::new();
    let mut showing: HashMap<(&'static str, String), Vec<Block>> = HashMap::new();
    // Whether odd and even pages differ is a setting, and matters only to a document with headers for even pages.
    // The settings part is long and that one switch is all of it that is read: look before parsing.
    let settings = related("settings", "settings.xml");
    let even_pages = cx.sections.iter().any(|s| s.refs.iter().any(|r| r.1 == "even"))
        && match read_part(&mut cx.pkg, &settings) {
            Some(xml) if xml.windows(17).any(|w| w == b"evenAndOddHeaders") => dom::parse(&xml)
                .map_err(|e| format!("{settings}: {e}"))?
                .root()
                .child("w:evenAndOddHeaders")
                .is_some_and(|e| !matches!(e.attr("w:val"), Some("0" | "false" | "off"))),
            _ => false,
        };
    for (k, section) in cx.sections.clone().into_iter().enumerate() {
        let suffix = if k == 0 { String::new() } else { format!(" (section {})", k + 1) };
        for (key, value) in section.page {
            doc.page.push((format!("{key}{suffix}"), value));
        }
        for r in section.refs {
            match refs.iter_mut().find(|known| known.0 == r.0 && known.1 == r.1) {
                Some(known) => known.2 = r.2,
                None => refs.push(r),
            }
        }
        for (what, kind, path) in refs.clone() {
            let shown = match kind.as_str() {
                "first" => section.title_page,
                "even" => even_pages,
                _ => true,
            };
            if !shown {
                continue;
            }
            let blocks = match read.get(&path) {
                Some(b) => b.clone(),
                None => {
                    let mut blocks = Vec::new();
                    if let Some((part, tree)) = cx.part(&path)? {
                        let mut w = Walker::new(&mut cx, &part, true);
                        w.blocks_of(tree.root());
                        w.finish();
                        blocks = std::mem::take(&mut w.blocks);
                    }
                    read.insert(path.clone(), blocks.clone());
                    blocks
                }
            };
            let key = (what, kind.clone());
            if is_blank(&blocks) {
                showing.remove(&key);
                continue;
            }
            if showing.get(&key) == Some(&blocks) {
                continue;
            }
            showing.insert(key, blocks.clone());
            let name = match kind.as_str() {
                "first" => format!("first-page {what}{suffix}"),
                "even" => format!("even-page {what}{suffix}"),
                _ => format!("{what}{suffix}"),
            };
            doc.stories.push(Story { name, blocks, sections: Vec::new() });
        }
    }
    // Headers come before footers, whatever order the sections list them in.
    doc.stories[1..].sort_by_key(|s| !s.name.contains("header"));

    // Notes and comments, in the order the body refers to them.
    for (story, kind, default, element) in [
        ("footnotes", "footnotes", "footnotes.xml", "w:footnote"),
        ("endnotes", "endnotes", "endnotes.xml", "w:endnote"),
        ("comments", "comments", "comments.xml", "w:comment"),
    ] {
        let Some((part, tree)) = cx.part(&related(kind, default))? else { continue };
        let root = tree.root();
        let wanted = match story {
            "footnotes" => cx.footnotes.clone(),
            "endnotes" => cx.endnotes.clone(),
            _ => cx.comments.clone(),
        };
        let mut items: Vec<Node> = root
            .children_named(element)
            .filter(|n| !matches!(n.attr("w:type"), Some("separator" | "continuationSeparator" | "continuationNotice")))
            .collect();
        let rank = |n: Node| n.attr("w:id").and_then(|id| wanted.iter().position(|w| w == id)).unwrap_or(usize::MAX);
        items.sort_by_key(|n| rank(*n));
        let anchors = cx.anchors.clone();
        let mut w = Walker::new(&mut cx, &part, true);
        for item in items {
            if story == "comments" {
                let author = item.attr("w:author").filter(|a| !a.trim().is_empty()).unwrap_or("unknown author");
                let anchor = item.attr("w:id").and_then(|id| anchors.get(id)).map(|t| body::clip_title(t)).filter(|t| !t.is_empty());
                let title = match anchor {
                    Some(text) => format!("{author} on {}", crate::model::quote(&text)),
                    None => author.to_string(),
                };
                w.sections.push((w.blocks.len(), title));
            }
            w.note_start = true;
            w.blocks_of(item);
            w.finish();
            w.note_start = false;
        }
        if !is_blank(&w.blocks) {
            doc.stories.push(Story {
                name: story.into(),
                blocks: std::mem::take(&mut w.blocks),
                sections: std::mem::take(&mut w.sections),
            });
        }
    }

    doc.styles = cx.style_table();
    doc.tracked = cx.tracked;
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::KNOWN;

    /// The parser drops what is not in KNOWN: a name used in this reader and missing there would never be found.
    #[test]
    fn every_name_the_reader_looks_for_is_known() {
        assert!(KNOWN.windows(2).all(|w| w[0] < w[1]), "KNOWN must be sorted and free of duplicates");
        for source in [include_str!("mod.rs"), include_str!("body.rs"), include_str!("styles.rs")] {
            for literal in source.split('"').skip(1).step_by(2) {
                let Some((prefix, local)) = literal.split_once(':') else { continue };
                let name = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric());
                if name(prefix)
                    && name(local)
                    && prefix.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                    && literal != "position:absolute"
                {
                    assert!(KNOWN.binary_search(&literal).is_ok(), "{literal} is used by the reader but missing from KNOWN");
                }
            }
        }
    }
}
