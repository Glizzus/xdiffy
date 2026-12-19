//! .docx (OOXML WordprocessingML) reader producing the neutral `doc_model::Document`.

mod body;
mod styles;

use crate::doc_model::{Block, CharFmt, Document, ParaFmt, Story, StyleDef, Tracked};
pub use crate::ooxml::Error;
use crate::ooxml::dom::{self, Node};
use crate::ooxml::{PartCache, Rel, parse_rels, read_part, rels_path, resolve};
use body::Walker;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
pub use styles::DEFAULTS;
use styles::{Numbering, Styles, Theme, toggle};

/// One part being read: where it is, and what its relationship ids mean.
pub(crate) struct Part {
    path: String,
    rels: Vec<Rel>,
}

/// A paragraph style as paragraphs use it: defaults and the whole chain folded in.
#[derive(Default)]
pub(crate) struct ParaStyle {
    id: Option<String>,
    /// The table style it is worked out inside, `None` outside tables.
    table: Option<String>,
    name: String,
    chars: CharFmt,
    para: ParaFmt,
    num_id: Option<u32>,
    level: Option<u8>,
    /// Character style -> formatting of a run of it in such a paragraph, before direct properties.
    runs: RefCell<HashMap<String, RunBase>>,
}

/// Headers and footers a section refers to, and its page setup.
#[derive(Default)]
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

type StyleTable = Arc<BTreeMap<String, StyleDef>>;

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

/// Together the two files of a pair must be at least this large for a second thread to pay off.
const PARALLEL_PAIR_BYTES: usize = 96 * 1024;

/// Stands for "no style" where styles are looked up by id: no attribute value can hold it.
const NO_STYLE: &str = "\0";

/// The stories of notes: the part each is in, and the element that holds one note.
const NOTES: [(&str, &str); 3] = [("footnotes", "w:footnote"), ("endnotes", "w:endnote"), ("comments", "w:comment")];
/// Where each is in `NOTES` and in `Shared::refs`.
const FOOTNOTES: usize = 0;
const ENDNOTES: usize = 1;
const COMMENTS: usize = 2;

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
    /// Paragraph style -> what it works out to inside each table style it was met in.
    para_styles: HashMap<String, Vec<Rc<ParaStyle>>>,
    /// Embedded file -> its SHA-256 and size.
    images: HashMap<String, (String, u64)>,
    used_styles: BTreeSet<String>,
    /// Ids of footnotes, endnotes and comments in the order the body refers to them.
    refs: [Vec<String>; 3],
    /// Comment id -> the text it is attached to.
    anchors: HashMap<String, String>,
    sections: Vec<Section>,
}

fn cm(twips: f64) -> String {
    format!("{:.2}", twips / 566.929)
}

impl Shared<'_> {
    fn intern(&mut self, f: CharFmt) -> Arc<CharFmt> {
        if let Some(known) = self.formats.get(&f) {
            return known.clone();
        }
        let f = Arc::new(f);
        self.formats.insert(f.clone());
        f
    }

    /// The paragraph style `id` as it works out inside a table of style `table` (`None` outside tables).
    fn para_style(&mut self, id: Option<&str>, table: Option<&str>) -> Rc<ParaStyle> {
        // An unknown or missing style means the default paragraph style.
        let styles = self.styles.clone();
        let id = id.filter(|i| styles.is_paragraph(i)).or(styles.default_paragraph.as_deref());
        // What a table style says about text overrides the defaults and nothing else. Its
        // conditional parts (first row, banding) are not read.
        let table = table.filter(|t| styles.has(t));
        // Looked up for every paragraph: by text, so that nothing is allocated to ask.
        let met = self.para_styles.get(id.unwrap_or(NO_STYLE));
        if let Some(known) = met.and_then(|met| met.iter().find(|s| s.table.as_deref() == table)) {
            return known.clone();
        }
        let (chars, para) = styles.defaults();
        let mut style = ParaStyle { id: id.map(str::to_string), table: table.map(str::to_string), chars, para, ..Default::default() };
        if let Some(t) = table.and_then(|t| styles.resolve(t)) {
            t.apply(&self.theme, &mut style.chars, Some(&mut style.para), false);
        }
        if let Some((id, r)) = id.and_then(|i| Some((i, styles.resolve(i)?))) {
            r.apply(&self.theme, &mut style.chars, Some(&mut style.para), false);
            (style.name, style.num_id, style.level) = (r.name.clone(), r.num_id, r.level);
            self.used_styles.insert(id.to_string());
        }
        let style = Rc::new(style);
        self.para_styles.entry(id.unwrap_or(NO_STYLE).to_string()).or_default().push(style.clone());
        style
    }

    /// Effective formatting of a run with properties `rpr` in a paragraph of style `ps`, and the character style it names.
    fn run_fmt(&mut self, ps: &ParaStyle, rpr: Option<Node>, link: Option<&str>) -> RunBase {
        let style = rpr.and_then(|n| n.val("w:rStyle"));
        let known = ps.runs.borrow().get(style.unwrap_or(NO_STYLE)).cloned();
        let base = known.unwrap_or_else(|| {
            let mut f = ps.chars.clone();
            let mut name = None;
            if let Some((id, r)) = style.and_then(|s| Some((s, self.styles.resolve(s)?))) {
                r.apply(&self.theme, &mut f, None, true);
                name = Some(Arc::from(r.name.to_lowercase()));
                self.used_styles.insert(id.to_string());
            }
            let base = (self.intern(f), name);
            ps.runs.borrow_mut().insert(style.unwrap_or(NO_STYLE).to_string(), base.clone());
            base
        });
        // A run that states nothing itself, bar its character style, and links nowhere is formatted as that.
        let direct = rpr.filter(|n| n.children().any(|c| c.name() != "w:rStyle"));
        if direct.is_none() && link.is_none() {
            return base;
        }
        let mut f = (*base.0).clone();
        if let Some(rpr) = direct {
            styles::chars(rpr, &self.theme, &mut f);
        }
        f.link = link.unwrap_or("").to_string();
        (self.intern(f), base.1)
    }

    /// Note that the body refers to the footnote, endnote or comment (`kind`) called `id`.
    fn refer(&mut self, kind: usize, id: &str) {
        if !self.refs[kind].iter().any(|seen| seen == id) {
            self.refs[kind].push(id.to_string());
        }
    }

    fn section(&mut self, sect: Node, part: &Part) {
        let mut s = Section::default();
        for c in sect.children() {
            let length = |a: &str| styles::twips(c, a).unwrap_or(0) as f64;
            match c.name() {
                "w:headerReference" | "w:footerReference" => {
                    let target = c.attr("r:id").and_then(|id| part.rels.iter().find(|r| r.id == id));
                    if let Some(t) = target.filter(|t| !t.external) {
                        let what = if c.name() == "w:headerReference" { "header" } else { "footer" };
                        s.refs.push((what, c.attr("w:type").unwrap_or("default").to_string(), resolve(&part.path, &t.target)));
                    }
                }
                "w:titlePg" => s.title_page = toggle(c),
                "w:pgSz" => {
                    let (w, h) = (length("w:w"), length("w:h"));
                    s.page.push(("page size", format!("{}×{} cm {}", cm(w), cm(h), if w > h { "landscape" } else { "portrait" })));
                }
                "w:pgMar" => {
                    let [top, right, bottom, left] = ["w:top", "w:right", "w:bottom", "w:left"].map(|a| cm(length(a)));
                    s.page.push(("margins", format!("top {top} right {right} bottom {bottom} left {left} cm")));
                }
                "w:sectPrChange" => self.tracked.formatting += 1,
                _ => {}
            }
        }
        self.sections.push(s);
    }

    /// The styles the document uses and the ones those are based on, resolved.
    fn style_table(&self) -> StyleTable {
        let normal = self.para_styles.get(self.styles.default_paragraph.as_deref().unwrap_or(NO_STYLE));
        let normal = normal.and_then(|met| met.iter().find(|s| s.table.is_none()));
        // Two versions of a document mostly use the same styles from the same styles part: one table for both.
        let key: TableKey = (Arc::as_ptr(&self.styles) as usize, self.used_styles.clone(), normal.is_some());
        let mut cache = self.pkg.cache.and_then(|c| c.lock().ok());
        let mut unshared = None;
        let slot = cache.as_mut().map_or(&mut unshared, |c| &mut c.extra.style_table);
        if let Some((known, table)) = &*slot
            && *known == key
        {
            return table.clone();
        }
        let (chars, para) = self.styles.defaults();
        let normal = normal.map_or_else(|| chars.clone(), |s| s.chars.clone());
        let defaults =
            StyleDef { name: DEFAULTS.to_string(), paragraph: true, parent: None, chars: Arc::new(chars.clone()), para: para.clone() };
        let mut out = BTreeMap::from([(DEFAULTS.to_string(), defaults)]);
        let mut todo: Vec<String> = self.used_styles.iter().cloned().collect();
        let mut seen = BTreeSet::new();
        while let Some(id) = todo.pop() {
            let Some(r) = self.styles.resolve(&id).filter(|_| seen.insert(id.clone())) else { continue };
            let paragraph = self.styles.is_paragraph(&id);
            let (mut c, mut p) = if paragraph { (chars.clone(), para.clone()) } else { (normal.clone(), ParaFmt::default()) };
            r.apply(&self.theme, &mut c, paragraph.then_some(&mut p), !paragraph);
            if paragraph && p.outline.is_none() {
                p.outline = styles::heading_level(&r.name);
            }
            todo.extend(r.based_on.clone());
            let parent = r.parent.as_ref().map(|n| n.to_lowercase());
            out.insert(r.name.to_lowercase(), StyleDef { name: r.name.clone(), paragraph, parent, chars: Arc::new(c), para: p });
        }
        let out = Arc::new(out);
        *slot = Some((key, out.clone()));
        out
    }
}

/// Open the part at `path` as an element tree, with what its relationship ids mean. `None` when the file has no such part.
fn open(pkg: &mut Pkg, path: &str) -> Result<Option<(Part, dom::Tree)>, Error> {
    let Some(xml) = read_part(pkg, path) else { return Ok(None) };
    let root = dom::parse_with(&xml, dom::Filter { skip: &[], known: Some(KNOWN) }).map_err(|e| format!("{path}: {e}"))?;
    let rels = read_part(pkg, &rels_path(path)).map(|x| parse_rels(&x)).unwrap_or_default();
    Ok(Some((Part { path: path.to_string(), rels }, root)))
}

/// The part at `path` parsed into something both documents of a pair can use, and the address
/// that stands for it: taken from the pair's cache (`slot`) when the other document had the same
/// bytes under `also`. A file without the part gets the default, known by no address.
fn shared<T: Clone + Default>(
    pkg: &mut Pkg,
    path: &str,
    also: usize,
    slot: fn(&mut Parsed) -> &mut Slot<T>,
    build: impl FnOnce(&Arc<Vec<u8>>) -> Result<T, String>,
) -> Result<(usize, T), Error> {
    let Some(xml) = read_part(pkg, path) else { return Ok((0, T::default())) };
    let key = (Arc::as_ptr(&xml) as usize, also);
    let mut cache = pkg.cache.and_then(|c| c.lock().ok());
    let mut unshared = None;
    let slot = cache.as_mut().map_or(&mut unshared, |c| slot(&mut c.extra));
    if let Some((known, value)) = &*slot
        && *known == key
    {
        return Ok((key.0, value.clone()));
    }
    let value = build(&xml).map_err(|e| format!("{path}: {e}"))?;
    *slot = Some((key, value.clone()));
    Ok((key.0, value))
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
    let main = read_part(&pkg, "_rels/.rels")
        .map(|x| parse_rels(&x))
        .and_then(|rels| rels.into_iter().find(|r| r.kind == "officeDocument"))
        .map(|r| resolve("", &r.target))
        .unwrap_or_else(|| "word/document.xml".to_string());
    let (part, tree) = open(&mut pkg, &main)?.ok_or("missing document part (is this a .docx file?)")?;
    let Some(content) = tree.root().child("w:body") else {
        return Err(format!("{main}: no document body (is this a .docx file?)").into());
    };
    // The part a relationship of the main part names, or where such a part usually is.
    let related = |kind: &str, default: &str| -> String {
        let target = part.rels.iter().find(|r| r.kind == kind && !r.external).map_or(default, |r| &r.target);
        resolve(&main, target)
    };
    let (theme_key, theme) = shared(&mut pkg, &related("theme", "theme/theme1.xml"), 0, |p| &mut p.theme, |xml| Theme::read(xml))?;
    let styles = |xml: &_| Ok(Arc::new(Styles::parse(xml, &theme)?));
    let (_, styles) = shared(&mut pkg, &related("styles", "styles.xml"), theme_key, |p| &mut p.styles, styles)?;
    let numbering = |xml: &_| Ok(Arc::new(Numbering::new(xml)?));
    let (_, numbering) = shared(&mut pkg, &related("numbering", "numbering.xml"), 0, |p| &mut p.numbering, numbering)?;
    let mut cx = Shared {
        pkg,
        styles,
        numbering,
        theme,
        tracked: Tracked::default(),
        formats: HashSet::new(),
        para_styles: HashMap::new(),
        images: HashMap::new(),
        used_styles: BTreeSet::new(),
        refs: Default::default(),
        anchors: HashMap::new(),
        sections: Vec::new(),
    };
    let mut doc = Document::default();
    let mut body = Walker::new(&mut cx, &part, false);
    body.blocks_of(content);
    body.finish();
    doc.stories.push(Story { name: "body".into(), blocks: body.blocks, sections: body.sections });

    // Whether odd and even pages differ is a setting, and matters only to a document with headers for even pages.
    // The settings part is long and that one switch is all of it that is read: look before parsing.
    let settings = related("settings", "settings.xml");
    let even_pages = cx.sections.iter().any(|s| s.refs.iter().any(|r| r.1 == "even"))
        && match read_part(&cx.pkg, &settings) {
            Some(xml) if xml.windows(17).any(|w| w == b"evenAndOddHeaders") => {
                dom::parse(&xml).map_err(|e| format!("{settings}: {e}"))?.root().child("w:evenAndOddHeaders").is_some_and(toggle)
            }
            _ => false,
        };
    // Headers and footers, in section order. A section that names none of its own carries on
    // with the previous section's, and one that repeats the previous section's word for word
    // shows nothing new: either way there is one story, not one per section.
    // Each kind of header and footer met so far: (`header`/`footer`, `default`/`first`/`even`, part path, what it shows).
    let mut running: Vec<(&'static str, String, String, Vec<Block>)> = Vec::new();
    let mut read: Vec<(String, Vec<Block>)> = Vec::new();
    // Headers come before footers, whatever order the sections list them in.
    let (mut headers, mut footers) = (Vec::new(), Vec::new());
    for (k, section) in std::mem::take(&mut cx.sections).into_iter().enumerate() {
        let suffix = if k == 0 { String::new() } else { format!(" (section {})", k + 1) };
        for (key, value) in section.page {
            doc.page.push((format!("{key}{suffix}"), value));
        }
        for (what, kind, path) in section.refs {
            match running.iter_mut().find(|known| known.0 == what && known.1 == kind) {
                Some(known) => known.2 = path,
                None => running.push((what, kind, path, Vec::new())),
            }
        }
        for (what, kind, path, showing) in &mut running {
            let (shown, pages) = match kind.as_str() {
                "first" => (section.title_page, "first-page "),
                "even" => (even_pages, "even-page "),
                _ => (true, ""),
            };
            if !shown {
                continue;
            }
            let blocks = match read.iter().find(|known| known.0 == *path) {
                Some(known) => known.1.clone(),
                None => {
                    let mut blocks = Vec::new();
                    if let Some((part, tree)) = open(&mut cx.pkg, path)? {
                        let mut w = Walker::new(&mut cx, &part, true);
                        w.blocks_of(tree.root());
                        w.finish();
                        blocks = w.blocks;
                    }
                    read.push((path.clone(), blocks.clone()));
                    blocks
                }
            };
            // Nothing to show is the same as showing nothing: no story of blank paragraphs.
            if is_blank(&blocks) {
                showing.clear();
            } else if *showing != blocks {
                showing.clone_from(&blocks);
                let stories = if *what == "header" { &mut headers } else { &mut footers };
                stories.push(Story { name: format!("{pages}{what}{suffix}"), blocks, sections: Vec::new() });
            }
        }
    }
    doc.stories.append(&mut headers);
    doc.stories.append(&mut footers);

    // Notes and comments, in the order the body refers to them.
    for (kind, (story, element)) in NOTES.into_iter().enumerate() {
        let Some((part, tree)) = open(&mut cx.pkg, &related(story, &format!("{story}.xml")))? else { continue };
        // One list for each place in that order, and one for what the body never refers to.
        let wanted = &cx.refs[kind];
        let mut ranked = vec![Vec::new(); wanted.len() + 1];
        for item in tree.root().children_named(element) {
            if matches!(item.attr("w:type"), Some("separator" | "continuationSeparator" | "continuationNotice")) {
                continue;
            }
            let id = item.attr("w:id");
            // A comment is a section of its story, titled by who made it and on what.
            let title = (kind == COMMENTS).then(|| {
                let author = item.attr("w:author").filter(|a| !a.trim().is_empty()).unwrap_or("unknown author");
                match id.and_then(|id| cx.anchors.get(id)).map(|t| body::clip_title(t)).filter(|t| !t.is_empty()) {
                    Some(text) => format!("{author} on {}", crate::model::quote(&text)),
                    None => author.to_string(),
                }
            });
            let rank = id.and_then(|id| wanted.iter().position(|w| w == id)).unwrap_or(wanted.len());
            ranked[rank].push((item, title));
        }
        let mut w = Walker::new(&mut cx, &part, true);
        for (item, title) in ranked.into_iter().flatten() {
            if let Some(title) = title {
                w.sections.push((w.blocks.len(), title));
            }
            w.note_start = true;
            w.blocks_of(item);
            w.finish();
            w.note_start = false;
        }
        if !is_blank(&w.blocks) {
            doc.stories.push(Story { name: story.into(), blocks: w.blocks, sections: w.sections });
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
