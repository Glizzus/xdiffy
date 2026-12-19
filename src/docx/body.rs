//! Walks the content of one story (body, header, footnote...) and produces blocks.

use super::styles::{self, heading_level};
use super::{COMMENTS, ENDNOTES, FOOTNOTES, ParaStyle, Part, Shared};
use crate::doc_model::{Block, Cell, CharFmt, Image, ParaProps, Paragraph, Span, Table};
use crate::ooxml::dom::Node;
use crate::ooxml::{read_part, resolve};
use sha2::{Digest, Sha256};
use std::rc::Rc;
use std::sync::Arc;

/// Fields whose result depends on when and where the file was saved, not on what it says.
const VOLATILE: [&str; 12] =
    ["PAGE", "NUMPAGES", "SECTIONPAGES", "DATE", "TIME", "PRINTDATE", "SAVEDATE", "FILENAME", "FILESIZE", "EDITTIME", "REVNUM", "NUMWORDS"];

/// Longest title kept for a section (a heading, the text a comment is attached to).
const TITLE_CHARS: usize = 60;

pub(super) fn clip_title(s: &str) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= TITLE_CHARS { flat } else { format!("{}…", flat.chars().take(TITLE_CHARS).collect::<String>().trim_end()) }
}

/// What stands in for the result of the field `instr` asks for, if that is a volatile one: its name.
fn volatile(instr: &str) -> Option<String> {
    let name = instr.split_whitespace().next()?.to_ascii_uppercase();
    VOLATILE.contains(&name.as_str()).then(|| format!("{{{name}}}"))
}

/// Target of a `HYPERLINK "url"` or `HYPERLINK \l "bookmark"` field instruction.
fn field_link(instr: &str) -> Option<String> {
    let rest = instr.trim().strip_prefix("HYPERLINK")?;
    let mut quoted = rest.split('"').skip(1).step_by(2);
    let local = rest.trim_start().starts_with("\\l");
    let target = quoted.next()?;
    Some(if local { format!("#{target}") } else { target.to_string() })
}

#[derive(Default)]
struct Field {
    instr: String,
    /// The instruction is over; the result follows.
    in_result: bool,
    volatile: bool,
    link: Option<String>,
}

/// One paragraph while its runs are being collected.
#[derive(Default)]
struct Builder<'n> {
    text: String,
    spans: Vec<Span>,
    images: Vec<Image>,
    /// Text boxes anchored in the paragraph; their content follows it.
    boxes: Vec<Node<'n>>,
}

/// Descendants called `name`, not looking inside one another.
fn collect<'n>(n: Node<'n>, name: &str, out: &mut Vec<Node<'n>>) {
    for c in n.children() {
        if c.name() == name {
            out.push(c);
        } else {
            collect(c, name, out);
        }
    }
}

/// The branch of an `mc:AlternateContent` to read: the modern one when there is one.
fn alternate(n: Node) -> Option<Node> {
    n.child("mc:Choice").or_else(|| n.child("mc:Fallback"))
}

pub(super) struct Walker<'c, 'p, 'n> {
    cx: &'c mut Shared<'p>,
    part: &'c Part,
    pub blocks: Vec<Block>,
    pub sections: Vec<(usize, String)>,
    /// A paragraph whose mark is deleted: it runs on into the next one.
    carry: Option<Builder<'n>>,
    fields: Vec<Field>,
    /// Comments whose range is open: (id, text covered so far).
    open_comments: Vec<(String, String)>,
    /// Inside a table cell or text box.
    depth: usize,
    /// Styles of the tables around the current position, innermost last.
    tables: Vec<Option<String>>,
    /// Reading footnotes, endnotes or comments: references found here do not order anything.
    notes: bool,
    /// The next paragraph opens a note: its leading blank (after the note mark) is dropped.
    pub note_start: bool,
}

impl<'c, 'p, 'n> Walker<'c, 'p, 'n> {
    pub fn new(cx: &'c mut Shared<'p>, part: &'c Part, notes: bool) -> Self {
        Walker {
            cx,
            part,
            blocks: Vec::new(),
            sections: Vec::new(),
            carry: None,
            fields: Vec::new(),
            open_comments: Vec::new(),
            depth: 0,
            tables: Vec::new(),
            notes,
            note_start: false,
        }
    }

    /// Block-level content of `parent`.
    pub fn blocks_of(&mut self, parent: Node<'n>) {
        for c in parent.children() {
            match c.name() {
                "w:p" => self.paragraph(c),
                "w:tbl" => {
                    let mut table = Table::default();
                    let style = c.child("w:tblPr").and_then(|p| p.val("w:tblStyle")).map(str::to_string);
                    self.tables.push(style.or_else(|| self.cx.styles.default_table.clone()));
                    self.rows(c, &mut table);
                    self.tables.pop();
                    self.blocks.push(Block::Table(table));
                }
                "w:sdt" | "w:sdtContent" | "w:customXml" | "w:moveTo" => self.blocks_of(c),
                "w:ins" => {
                    self.cx.tracked.insertions += 1;
                    self.blocks_of(c);
                }
                "w:del" => self.cx.tracked.deletions += 1,
                "w:moveFrom" => self.cx.tracked.moves += 1,
                "mc:AlternateContent" => {
                    if let Some(branch) = alternate(c) {
                        self.blocks_of(branch);
                    }
                }
                "w:sectPr" if self.depth == 0 => self.cx.section(c, self.part),
                "w:commentRangeStart" | "w:commentRangeEnd" => self.comment_range(c),
                _ => {}
            }
        }
    }

    /// Close the story: a paragraph still waiting for a successor stands alone.
    pub fn finish(&mut self) {
        self.flush();
        for (id, text) in std::mem::take(&mut self.open_comments) {
            self.cx.anchors.entry(id).or_insert(text);
        }
    }

    /// Emit the paragraph that was waiting for a successor, if there is one.
    fn flush(&mut self) {
        if let Some(b) = self.carry.take() {
            let ps = self.para_style(None);
            self.emit_paragraph(b, &ps, None);
        }
    }

    /// The paragraph style `id` as it works out here: inside the innermost table, if in one.
    fn para_style(&mut self, id: Option<&str>) -> Rc<ParaStyle> {
        self.cx.para_style(id, self.tables.last().and_then(|t| t.as_deref()))
    }

    fn comment_range(&mut self, n: Node) {
        let Some(id) = n.attr("w:id") else { return };
        if n.name() == "w:commentRangeStart" {
            self.cx.refer(COMMENTS, id);
            self.open_comments.push((id.to_string(), String::new()));
        } else if let Some(at) = self.open_comments.iter().position(|(open, _)| open == id) {
            let (id, text) = self.open_comments.remove(at);
            self.cx.anchors.entry(id).or_insert(text);
        }
    }

    /// Add `text` to the paragraph, if text at this point is part of what the reader sees.
    fn text(&mut self, b: &mut Builder<'n>, text: &str, fmt: &Arc<CharFmt>, style: &Option<Arc<str>>) {
        if text.is_empty() || !self.fields.iter().all(|f| f.in_result && !f.volatile) {
            return;
        }
        let start = b.text.len();
        b.text.push_str(text);
        match b.spans.last_mut() {
            Some(last) if Arc::ptr_eq(&last.fmt, fmt) => last.end = b.text.len(),
            _ => b.spans.push(Span { start, end: b.text.len(), fmt: fmt.clone(), style: style.clone() }),
        }
        for (_, covered) in &mut self.open_comments {
            if covered.len() < 4 * TITLE_CHARS {
                covered.push_str(text);
            }
        }
    }

    /// Add text that no run holds (the name of a volatile field, a formula) as the paragraph's own.
    fn plain(&mut self, b: &mut Builder<'n>, text: &str, ps: &ParaStyle, link: Option<&str>) {
        let (fmt, style) = self.cx.run_fmt(ps, None, link);
        self.text(b, text, &fmt, &style);
    }

    fn paragraph(&mut self, p: Node<'n>) {
        let ppr = p.child("w:pPr");
        let ps = self.para_style(ppr.and_then(|p| p.val("w:pStyle")));
        let mut mark_deleted = false;
        if let Some(ppr) = ppr {
            if ppr.child("w:pPrChange").is_some() {
                self.cx.tracked.formatting += 1;
            }
            if let Some(mark) = ppr.child("w:rPr") {
                if mark.child("w:ins").is_some() {
                    self.cx.tracked.insertions += 1;
                }
                if mark.child("w:del").is_some() {
                    self.cx.tracked.deletions += 1;
                    mark_deleted = true;
                }
                // The mark of a paragraph that was moved away goes with it; the move itself is counted at its text.
                mark_deleted |= mark.child("w:moveFrom").is_some();
            }
            if self.depth == 0
                && let Some(sect) = ppr.child("w:sectPr")
            {
                self.cx.section(sect, self.part);
            }
        }
        let mut b = self.carry.take().unwrap_or_default();
        self.inline(p, &ps, &mut b, None);
        if mark_deleted {
            self.carry = Some(b);
        } else {
            self.emit_paragraph(b, &ps, ppr);
        }
    }

    /// Emit a paragraph of style `ps` whose own properties are `ppr`, and after it what it hosts.
    fn emit_paragraph(&mut self, mut b: Builder<'n>, ps: &ParaStyle, ppr: Option<Node>) {
        let mut fmt = ps.para.clone();
        let mut direct = (None, None);
        if let Some(ppr) = ppr {
            styles::para(ppr, &mut fmt);
            direct = styles::numbering(ppr);
        }
        if fmt.outline.is_none() {
            fmt.outline = heading_level(&ps.name);
        }
        let list = match direct {
            (Some(num_id), level) => self.cx.numbering.list(Some(num_id), Some(level.unwrap_or(0)), None, &self.cx.styles),
            (None, level) => self.cx.numbering.list(ps.num_id, level.or(ps.level), ps.id.as_deref(), &self.cx.styles),
        };
        if std::mem::take(&mut self.note_start) {
            let cut = b.text.len() - b.text.trim_start().len();
            if cut > 0 {
                b.text.drain(..cut);
                b.spans.retain_mut(|s| {
                    (s.start, s.end) = (s.start.saturating_sub(cut), s.end.saturating_sub(cut));
                    s.end > s.start
                });
            }
        }
        let hosts_only_objects = b.text.is_empty() && !(b.images.is_empty() && b.boxes.is_empty());
        if !hosts_only_objects {
            if self.depth == 0 && fmt.outline.is_some() && !b.text.trim().is_empty() {
                self.sections.push((self.blocks.len(), clip_title(&b.text)));
            }
            let props = ParaProps { style: ps.name.clone(), fmt };
            self.blocks.push(Block::Paragraph(Paragraph { text: b.text, spans: b.spans, props, list }));
        }
        self.blocks.extend(b.images.into_iter().map(Block::Image));
        for content in b.boxes {
            self.depth += 1;
            self.blocks_of(content);
            self.depth -= 1;
        }
    }

    /// Run-level content of `parent`, which is a paragraph or something inside one.
    fn inline(&mut self, parent: Node<'n>, ps: &ParaStyle, b: &mut Builder<'n>, link: Option<&str>) {
        for c in parent.children() {
            match c.name() {
                "w:r" => {
                    let rpr = c.child("w:rPr");
                    if rpr.is_some_and(|p| p.child("w:rPrChange").is_some()) {
                        self.cx.tracked.formatting += 1;
                    }
                    let field_link = self.fields.iter().rev().find_map(|f| f.link.clone());
                    let (fmt, style) = self.cx.run_fmt(ps, rpr, link.or(field_link.as_deref()));
                    self.run_content(c, ps, b, &fmt, &style);
                }
                "w:hyperlink" => {
                    let target = c.attr("r:id").and_then(|id| self.part.rels.iter().find(|r| r.id == id)).map(|r| r.target.clone());
                    let target = match (target, c.attr("w:anchor")) {
                        (Some(t), Some(a)) => format!("{t}#{a}"),
                        (Some(t), None) => t,
                        (None, Some(a)) => format!("#{a}"),
                        (None, None) => String::new(),
                    };
                    self.inline(c, ps, b, if target.is_empty() { link } else { Some(&target) });
                }
                "w:ins" => {
                    self.cx.tracked.insertions += 1;
                    self.inline(c, ps, b, link);
                }
                "w:del" => self.cx.tracked.deletions += 1,
                "w:moveFrom" => self.cx.tracked.moves += 1,
                "w:moveTo" | "w:smartTag" | "w:customXml" | "w:sdt" | "w:sdtContent" | "w:dir" | "w:bdo" => self.inline(c, ps, b, link),
                "w:fldSimple" => {
                    let instr = c.attr("w:instr").unwrap_or("");
                    match volatile(instr) {
                        Some(name) => self.plain(b, &name, ps, link),
                        None => self.inline(c, ps, b, field_link(instr).as_deref().or(link)),
                    }
                }
                "mc:AlternateContent" => {
                    if let Some(branch) = alternate(c) {
                        self.inline(branch, ps, b, link);
                    }
                }
                "m:oMath" | "m:oMathPara" => {
                    let mut parts = Vec::new();
                    collect(c, "m:t", &mut parts);
                    let math: String = parts.iter().map(|t| t.text()).collect();
                    self.plain(b, &math, ps, link);
                }
                "w:commentRangeStart" | "w:commentRangeEnd" => self.comment_range(c),
                _ => {}
            }
        }
    }

    fn run_content(&mut self, r: Node<'n>, ps: &ParaStyle, b: &mut Builder<'n>, fmt: &Arc<CharFmt>, style: &Option<Arc<str>>) {
        for c in r.children() {
            match c.name() {
                "w:t" => self.text(b, c.text(), fmt, style),
                "w:tab" | "w:ptab" => self.text(b, "\t", fmt, style),
                "w:br" => match c.attr("w:type") {
                    Some("page") => self.text(b, "[page break]", fmt, style),
                    Some("column") => self.text(b, "[column break]", fmt, style),
                    _ => self.text(b, "\n", fmt, style),
                },
                "w:cr" => self.text(b, "\n", fmt, style),
                "w:noBreakHyphen" => self.text(b, "\u{2011}", fmt, style),
                "w:sym" => {
                    // A glyph of a symbol font: its code means nothing without the font, so both are spelled out.
                    let (font, code) = (c.attr("w:font").unwrap_or("?"), c.attr("w:char").unwrap_or("?"));
                    self.text(b, &format!("[symbol {font} {}]", code.to_ascii_uppercase()), fmt, style);
                }
                "w:fldChar" => match c.attr("w:fldCharType") {
                    Some("begin") => self.fields.push(Field::default()),
                    Some("separate") => {
                        let Some(top) = self.fields.len().checked_sub(1) else { continue };
                        self.fields[top].in_result = true;
                        match volatile(&self.fields[top].instr) {
                            // Shown where the result would be, in place of it.
                            Some(name) => {
                                self.plain(b, &name, ps, None);
                                self.fields[top].volatile = true;
                            }
                            None => self.fields[top].link = field_link(&self.fields[top].instr),
                        }
                    }
                    Some("end") => {
                        if let Some(name) = self.fields.pop().filter(|done| !done.in_result).and_then(|done| volatile(&done.instr)) {
                            self.plain(b, &name, ps, None);
                        }
                    }
                    _ => {}
                },
                "w:instrText" => {
                    if let Some(f) = self.fields.last_mut().filter(|f| !f.in_result) {
                        f.instr.push_str(c.text());
                    }
                }
                "w:footnoteReference" | "w:endnoteReference" => {
                    let (kind, mark) = if c.name() == "w:footnoteReference" { (FOOTNOTES, "[footnote]") } else { (ENDNOTES, "[endnote]") };
                    if let Some(id) = c.attr("w:id").filter(|_| !self.notes) {
                        self.cx.refer(kind, id);
                    }
                    self.text(b, mark, fmt, style);
                }
                "w:commentReference" => {
                    if let Some(id) = c.attr("w:id").filter(|_| !self.notes) {
                        self.cx.refer(COMMENTS, id);
                    }
                }
                "w:drawing" => self.drawing(c, b),
                "w:pict" | "w:object" => self.vml(c, b),
                "mc:AlternateContent" => {
                    if let Some(branch) = alternate(c) {
                        self.run_content(branch, ps, b, fmt, style);
                    }
                }
                _ => {}
            }
        }
    }

    /// The picture the relationship `rel` names: what kind of file, and the file itself if it is embedded.
    fn image(&mut self, rel: Option<&str>, linked: bool) -> Image {
        let mut image = Image::default();
        let Some(target) = rel.and_then(|id| self.part.rels.iter().find(|r| r.id == id)) else { return image };
        if linked || target.external {
            image.kind = format!("linked {}", target.target);
            return image;
        }
        image.kind = target.target.rsplit('.').next().filter(|e| e.len() <= 5).unwrap_or("").to_ascii_lowercase().replace("jpg", "jpeg");
        // A file shown many times is hashed once; one that is missing has no hash and no size.
        let file = self.cx.images.entry(resolve(&self.part.path, &target.target)).or_insert_with_key(|path| {
            let hash = |data: &[u8]| Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
            read_part(&self.cx.pkg, path).map(|data| (hash(&data), data.len() as u64)).unwrap_or_default()
        });
        (image.sha256, image.bytes) = file.clone();
        image
    }

    fn drawing(&mut self, d: Node<'n>, b: &mut Builder<'n>) {
        for frame in d.children().filter(|c| matches!(c.name(), "wp:inline" | "wp:anchor")) {
            let Some(blip) = frame.find("a:blip") else {
                collect(frame, "w:txbxContent", &mut b.boxes);
                continue;
            };
            let embedded = blip.attr("r:embed");
            let mut image = self.image(embedded.or(blip.attr("r:link")), embedded.is_none());
            if let Some(pr) = frame.child("wp:docPr") {
                image.alt = pr.attr("descr").or_else(|| pr.attr("title")).unwrap_or("").to_string();
            }
            if let Some(extent) = frame.child("wp:extent") {
                let emu = |a: &str| extent.attr(a).and_then(|v| v.parse().ok()).unwrap_or(0);
                (image.width, image.height) = (emu("cx"), emu("cy"));
            }
            image.placement = if frame.name() == "wp:inline" { "inline".to_string() } else { floating(frame) };
            b.images.push(image);
        }
    }

    /// Legacy (VML) pictures and text boxes.
    fn vml(&mut self, pict: Node<'n>, b: &mut Builder<'n>) {
        let mut data = Vec::new();
        collect(pict, "v:imagedata", &mut data);
        for d in data {
            let mut image = self.image(d.attr("r:id"), false);
            let shape = pict.find("v:shape");
            image.alt = shape.and_then(|s| s.attr("alt")).unwrap_or("").to_string();
            let style = shape.and_then(|s| s.attr("style")).unwrap_or("");
            // A length in points out of the shape's CSS, as EMU.
            let emu = |key: &str| {
                let value = style.split(';').filter_map(|kv| kv.split_once(':')).find(|(k, _)| k.trim() == key);
                let pt: f64 = value.and_then(|(_, v)| v.trim().strip_suffix("pt")?.parse().ok()).unwrap_or(0.0);
                (pt * 12700.0) as i64
            };
            (image.width, image.height) = (emu("width"), emu("height"));
            image.placement = if style.contains("position:absolute") { "floating".into() } else { "inline".into() };
            b.images.push(image);
        }
        collect(pict, "w:txbxContent", &mut b.boxes);
    }

    fn rows(&mut self, parent: Node<'n>, table: &mut Table) {
        for c in parent.children() {
            match c.name() {
                "w:tr" => {
                    let pr = c.child("w:trPr");
                    if pr.is_some_and(|p| p.child("w:del").is_some()) {
                        self.cx.tracked.deletions += 1;
                        continue;
                    }
                    if pr.is_some_and(|p| p.child("w:ins").is_some()) {
                        self.cx.tracked.insertions += 1;
                    }
                    let mut col = pr.and_then(|p| p.val("w:gridBefore")).and_then(|v| v.parse().ok()).unwrap_or(0);
                    let mut row = Vec::new();
                    self.cells(c, &mut col, &mut row);
                    table.rows.push(row);
                }
                "w:sdt" | "w:sdtContent" | "w:customXml" | "w:ins" | "w:moveTo" => self.rows(c, table),
                _ => {}
            }
        }
    }

    fn cells(&mut self, parent: Node<'n>, col: &mut usize, row: &mut Vec<Cell>) {
        for c in parent.children() {
            match c.name() {
                "w:tc" => {
                    let span = c.child("w:tcPr").and_then(|p| p.val("w:gridSpan")).and_then(|v| v.parse().ok()).unwrap_or(1).max(1);
                    let outer = (std::mem::take(&mut self.blocks), std::mem::take(&mut self.sections), self.carry.take());
                    self.depth += 1;
                    self.blocks_of(c);
                    self.flush();
                    self.depth -= 1;
                    let inner = std::mem::replace(&mut self.blocks, outer.0);
                    (self.sections, self.carry) = (outer.1, outer.2);
                    row.push(Cell { col: *col, span, paragraphs: self.flatten(inner) });
                    *col += span;
                }
                "w:sdt" | "w:sdtContent" | "w:customXml" => self.cells(c, col, row),
                _ => {}
            }
        }
    }

    /// A cell holds paragraphs only: nested tables and pictures become lines of text.
    fn flatten(&mut self, blocks: Vec<Block>) -> Vec<Paragraph> {
        let mut out = Vec::new();
        let ps = self.para_style(None);
        let (fmt, _) = self.cx.run_fmt(&ps, None, None);
        let line = |text: String| {
            let spans = if text.is_empty() { vec![] } else { vec![Span { start: 0, end: text.len(), fmt: fmt.clone(), style: None }] };
            Paragraph { text, spans, props: ParaProps { style: ps.name.clone(), fmt: ps.para.clone() }, list: None }
        };
        for b in blocks {
            match b {
                Block::Paragraph(p) => out.push(p),
                Block::Image(i) => out.push(line(format!("[image: {}]", i.describe()))),
                Block::Table(t) => {
                    for row in &t.rows {
                        out.push(line(row.iter().map(|c| c.text().replace('\n', " / ")).collect::<Vec<_>>().join(" | ")));
                    }
                }
            }
        }
        out
    }
}

/// How a floating picture sits in the text.
fn floating(anchor: Node) -> String {
    let wrap = anchor.children().find_map(|c| {
        Some(match c.name() {
            "wp:wrapSquare" => "square wrap",
            "wp:wrapTight" => "tight wrap",
            "wp:wrapThrough" => "through wrap",
            "wp:wrapTopAndBottom" => "top-and-bottom wrap",
            "wp:wrapNone" if anchor.attr("behindDoc") == Some("1") => "behind text",
            "wp:wrapNone" => "in front of text",
            _ => return None,
        })
    });
    let offset = |axis: &str| -> Option<String> {
        let pos = anchor.child(axis)?;
        if let Some(align) = pos.child("wp:align") {
            return Some(align.text().trim().to_string());
        }
        let emu: i64 = pos.child("wp:posOffset")?.text().trim().parse().ok()?;
        Some(format!("{:.2} cm from {}", emu as f64 / 360_000.0, pos.attr("relativeFrom").unwrap_or("column")))
    };
    let at = offset("wp:positionH").zip(offset("wp:positionV")).map(|(h, v)| format!(", at {h} / {v}"));
    format!("floating, {}{}", wrap.unwrap_or("in front of text"), at.unwrap_or_default())
}
