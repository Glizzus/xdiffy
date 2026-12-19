//! .docx (OOXML WordprocessingML) reader producing the neutral `doc_model::Document`.

mod body;
mod styles;

use crate::doc_model::{Block, CharFmt, Document, ParaFmt, Story, StyleDef, Tracked};
pub use crate::ooxml::Error;
use crate::ooxml::dom::{self, Node};
use crate::ooxml::{Pkg, Rel, parse_rels, read_part, rels_path, resolve};
use body::Walker;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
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
    /// Style of the table the paragraph is in: it sits between the defaults and the paragraph style.
    table: Option<String>,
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

/// A paragraph style id, the style of the table around it, and a character style id.
type StylePair = (Option<String>, Option<String>, Option<String>);
/// Resolved formatting, and the name of the character style it came through.
type RunBase = (Arc<CharFmt>, Option<Arc<str>>);

/// State shared by every story of one document.
pub(crate) struct Shared<'p> {
    pkg: Pkg<'p>,
    styles: Styles,
    numbering: Numbering,
    theme: Theme,
    tracked: Tracked,
    formats: HashSet<Arc<CharFmt>>,
    para_styles: HashMap<(Option<String>, Option<String>), Arc<ParaStyle>>,
    /// (paragraph style, character style) -> formatting before direct properties.
    run_bases: HashMap<StylePair, RunBase>,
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
        let id = id.filter(|i| self.styles.is_paragraph(i)).map(str::to_string).or_else(|| self.styles.default_paragraph.clone());
        // What a table style says about text overrides the defaults and nothing else. Its
        // conditional parts (first row, banding) are not read.
        let table = table.map(str::to_string).filter(|t| self.styles.resolve(t).is_some());
        let key = (id, table);
        if let Some(known) = self.para_styles.get(&key) {
            return known.clone();
        }
        let (id, table) = key.clone();
        let (mut chars, mut para) = self.styles.defaults();
        if let Some(t) = table.as_deref().and_then(|t| self.styles.resolve(t)) {
            t.rpr.apply(&mut chars, false);
            t.ppr.apply(&mut para);
        }
        let mut style = ParaStyle {
            id: id.clone(),
            table,
            name: String::new(),
            chars: CharFmt::default(),
            para: ParaFmt::default(),
            num_id: None,
            level: None,
        };
        if let Some(r) = id.as_deref().and_then(|i| self.styles.resolve(i)) {
            r.rpr.apply(&mut chars, false);
            r.ppr.apply(&mut para);
            (style.name, style.num_id, style.level) = (r.name, r.ppr.num_id, r.ppr.level);
            self.used_styles.insert(id.clone().unwrap_or_default());
        }
        (style.chars, style.para) = (chars, para);
        let style = Arc::new(style);
        self.para_styles.insert(key, style.clone());
        style
    }

    /// Effective formatting of a run, and the character style it names.
    fn run_fmt(&mut self, ps: &ParaStyle, rpr: Option<&Node>, link: Option<&str>) -> (Arc<CharFmt>, Option<Arc<str>>) {
        let direct = rpr.map(|n| RPr::parse(n, &self.theme)).unwrap_or_default();
        let key = (ps.id.clone(), ps.table.clone(), direct.style.clone());
        let base = match self.run_bases.get(&key) {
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
                self.run_bases.insert(key, b.clone());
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

    fn section(&mut self, sect: &Node, part: &Part) {
        let mut s = Section::default();
        for c in &sect.children {
            match c.name.as_str() {
                "w:headerReference" | "w:footerReference" => {
                    let target = c.attr("r:id").and_then(|id| part.rels.iter().find(|r| r.id == id));
                    if let Some(t) = target.filter(|t| !t.external) {
                        let what = if c.name == "w:headerReference" { "header" } else { "footer" };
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
    fn part(&mut self, path: &str) -> Result<Option<(Part, Node)>, Error> {
        let Some(xml) = read_part(&mut self.pkg, path) else { return Ok(None) };
        let root = dom::parse(&xml).map_err(|e| format!("{path}: {e}"))?;
        let rels = read_part(&mut self.pkg, &rels_path(path)).map(|x| parse_rels(&x)).unwrap_or_default();
        Ok(Some((Part { path: path.to_string(), rels }, root)))
    }

    /// The styles the document uses and the ones those are based on, resolved.
    fn style_table(&self) -> std::collections::BTreeMap<String, StyleDef> {
        let mut out = std::collections::BTreeMap::new();
        let (chars, para) = self.styles.defaults();
        let normal =
            self.para_styles.get(&(self.styles.default_paragraph.clone(), None)).map(|s| s.chars.clone()).unwrap_or_else(|| chars.clone());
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
            let parent = r.parent.map(|n| n.to_lowercase());
            out.insert(r.name.to_lowercase(), StyleDef { name: r.name, paragraph, parent, chars: Arc::new(c), para: p });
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
    if bytes.is_empty() {
        return Ok(Document::default());
    }
    let mut pkg: Pkg = Pkg::open(bytes, None).map_err(|e| format!("not a valid docx (zip) file: {e}"))?;
    let main = read_part(&mut pkg, "_rels/.rels")
        .map(|x| parse_rels(&x))
        .and_then(|rels| rels.into_iter().find(|r| r.kind == "officeDocument"))
        .map(|r| resolve("", &r.target))
        .unwrap_or_else(|| "word/document.xml".to_string());
    let mut cx = Shared {
        pkg,
        styles: Styles::default(),
        numbering: Numbering::default(),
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
    let (part, root) = cx.part(&main)?.ok_or("missing document part (is this a .docx file?)")?;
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
    if let Some((_, theme)) = cx.part(&related("theme", "theme/theme1.xml"))? {
        cx.theme = Theme::parse(&theme);
    }
    if let Some((_, s)) = cx.part(&related("styles", "styles.xml"))? {
        cx.styles = Styles::parse(&s, &cx.theme);
    }
    if let Some((_, n)) = cx.part(&related("numbering", "numbering.xml"))? {
        cx.numbering = Numbering::parse(&n);
    }
    let even_pages = cx
        .part(&related("settings", "settings.xml"))?
        .and_then(|(_, s)| s.child("w:evenAndOddHeaders").map(|e| !matches!(e.attr("w:val"), Some("0" | "false" | "off"))))
        .unwrap_or(false);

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
                    if let Some((part, root)) = cx.part(&path)? {
                        let mut w = Walker::new(&mut cx, &part, true);
                        w.blocks_of(&root);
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
        let Some((part, root)) = cx.part(&related(kind, default))? else { continue };
        let wanted = match story {
            "footnotes" => cx.footnotes.clone(),
            "endnotes" => cx.endnotes.clone(),
            _ => cx.comments.clone(),
        };
        let mut items: Vec<&Node> = root
            .children_named(element)
            .filter(|n| !matches!(n.attr("w:type"), Some("separator" | "continuationSeparator" | "continuationNotice")))
            .collect();
        let rank = |n: &Node| n.attr("w:id").and_then(|id| wanted.iter().position(|w| w == id)).unwrap_or(usize::MAX);
        items.sort_by_key(|n| rank(n));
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
