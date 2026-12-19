//! Neutral model of a word-processing document: what a reader would see, with
//! the accidents of how a file was saved (run boundaries, revision ids, style
//! indirection, bookmarks) already resolved away.

use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Document {
    /// Body first, then headers and footers, footnotes, endnotes, comments.
    pub stories: Vec<Story>,
    /// Resolved definitions of the styles the document uses, by lower-cased name.
    /// Shared by the two documents of a pair that define and use the same styles.
    pub styles: Arc<BTreeMap<String, StyleDef>>,
    /// Page setup of each section: `page size`, `orientation`, `margins`, ...
    pub page: Vec<(String, String)>,
    /// Tracked changes still awaiting a decision. The text is read as if all were accepted.
    pub tracked: Tracked,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Tracked {
    pub insertions: usize,
    pub deletions: usize,
    pub moves: usize,
    pub formatting: usize,
}

impl Tracked {
    pub fn total(&self) -> usize {
        self.insertions + self.deletions + self.moves + self.formatting
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StyleDef {
    /// Name as the file spells it.
    pub name: String,
    pub paragraph: bool,
    /// Lower-cased name of the style this one is based on.
    pub parent: Option<String>,
    pub chars: Arc<CharFmt>,
    /// Paragraph styles only.
    pub para: ParaFmt,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Story {
    /// `body`, `header`, `first-page footer (section 2)`, `footnotes`, `comments`, ...
    pub name: String,
    pub blocks: Vec<Block>,
    /// Where each titled stretch starts (block index, title): headings in the
    /// body, the author and anchor of each comment. Sorted by index.
    pub sections: Vec<(usize, String)>,
}

impl Story {
    /// Title of the stretch that block `i` is in.
    pub fn section_of(&self, i: usize) -> Option<&str> {
        let at = self.sections.partition_point(|(start, _)| *start <= i);
        at.checked_sub(1).map(|k| self.sections[k].1.as_str())
    }

    /// Ordinal of each block among the blocks of its kind, 1-based: what `Block::addr` takes.
    pub fn numbers(&self) -> Vec<usize> {
        let mut seen = [0; 3];
        let number = |b: &Block| {
            let count = &mut seen[b.kind().0];
            *count += 1;
            *count
        };
        self.blocks.iter().map(number).collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Paragraph(Paragraph),
    Table(Table),
    Image(Image),
}

impl Block {
    /// Index of the kind of block, and what its addresses start with.
    fn kind(&self) -> (usize, &'static str) {
        match self {
            Block::Paragraph(_) => (0, "¶"),
            Block::Table(_) => (1, "table "),
            Block::Image(_) => (2, "image "),
        }
    }

    /// `¶3`, `table 1`, `image 2`.
    pub fn addr(&self, number: usize) -> String {
        format!("{}{number}", self.kind().1)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Paragraph {
    /// All run text joined. Tabs and line breaks are `\t` and `\n`.
    pub text: String,
    /// Formatting of `text`, as byte ranges that cover it without gaps; adjacent spans differ.
    pub spans: Vec<Span>,
    pub props: ParaProps,
    pub list: Option<List>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub fmt: Arc<CharFmt>,
    /// Character style the span's first run names, lower-cased; not part of what is compared.
    pub style: Option<Arc<str>>,
}

/// Effective character formatting: defaults, paragraph style, character style
/// and direct formatting already combined.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CharFmt {
    pub font: String,
    /// Half-points, as the format stores it.
    pub size: u32,
    pub bold: bool,
    pub italic: bool,
    /// `single`, `double`, ...; empty for none.
    pub underline: String,
    pub strike: bool,
    /// `RRGGBB`; empty for automatic.
    pub color: String,
    pub highlight: String,
    /// Background shading, `RRGGBB`.
    pub shading: String,
    /// `superscript` / `subscript`.
    pub vertical: String,
    pub caps: bool,
    pub small_caps: bool,
    pub hidden: bool,
    /// Hyperlink target.
    pub link: String,
}

fn onoff(b: bool) -> String {
    if b { "on" } else { "off" }.to_string()
}

fn or(s: &str, default: &str) -> String {
    if s.is_empty() { default.to_string() } else { s.to_string() }
}

/// A length in twentieths of a point, as points.
pub fn points(twips: i32) -> String {
    let pt = twips as f64 / 20.0;
    if pt == pt.trunc() { format!("{}pt", pt as i64) } else { format!("{}pt", (pt * 100.0).round() / 100.0) }
}

/// `1 row`, `3 rows`.
pub fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

type Props = Vec<(&'static str, String)>;

/// Property-level differences between two property lists: (prop, old, new).
fn changed(a: Props, b: Props) -> Vec<(&'static str, String, String)> {
    a.into_iter().zip(b).filter(|(x, y)| x.1 != y.1).map(|(x, y)| (x.0, x.1, y.1)).collect()
}

/// Formatting that can be spelled out property by property, which is how it is compared and described.
pub trait Fmt: PartialEq {
    /// All properties as display strings, in a fixed order.
    fn props(&self) -> Props;

    fn diff(&self, other: &Self) -> Vec<(&'static str, String, String)> {
        // Nearly always the two are the same: no need to spell out every property to find that out.
        if self == other { Vec::new() } else { changed(self.props(), other.props()) }
    }

    /// How this formatting differs from `base`, e.g. `bold, color=FF0000`.
    fn brief(&self, base: &Self) -> String {
        let said = |(prop, _, new): (&str, String, String)| match new.as_str() {
            "on" => prop.to_string(),
            "off" => format!("no-{prop}"),
            _ => format!("{prop}={new}"),
        };
        base.diff(self).into_iter().map(said).collect::<Vec<_>>().join(", ")
    }
}

impl Fmt for CharFmt {
    fn props(&self) -> Props {
        let size = if self.size == 0 {
            "default".to_string()
        } else if self.size.is_multiple_of(2) {
            format!("{}pt", self.size / 2)
        } else {
            format!("{}.5pt", self.size / 2)
        };
        vec![
            ("font", or(&self.font, "default")),
            ("size", size),
            ("bold", onoff(self.bold)),
            ("italic", onoff(self.italic)),
            ("underline", or(&self.underline, "none")),
            ("strike", onoff(self.strike)),
            ("color", or(&self.color, "auto")),
            ("highlight", or(&self.highlight, "none")),
            ("shading", or(&self.shading, "none")),
            ("position", or(&self.vertical, "baseline")),
            ("caps", onoff(self.caps)),
            ("small-caps", onoff(self.small_caps)),
            ("hidden", onoff(self.hidden)),
            ("link", or(&self.link, "none")),
        ]
    }
}

/// Effective paragraph formatting. Lengths are in twentieths of a point.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParaFmt {
    /// `left`, `center`, `right`, `justify`; empty for the default (left).
    pub align: String,
    pub indent_left: i32,
    pub indent_right: i32,
    /// Negative for a hanging indent.
    pub first_line: i32,
    pub space_before: i32,
    pub space_after: i32,
    /// `1.5×`, `14pt`, `at least 12pt`; empty for single.
    pub line_spacing: String,
    pub keep_with_next: bool,
    pub page_break_before: bool,
    /// Heading level, 1-based.
    pub outline: Option<u8>,
}

impl Fmt for ParaFmt {
    fn props(&self) -> Props {
        vec![
            ("align", or(&self.align, "left")),
            ("indent-left", points(self.indent_left)),
            ("indent-right", points(self.indent_right)),
            ("first-line", points(self.first_line)),
            ("space-before", points(self.space_before)),
            ("space-after", points(self.space_after)),
            ("line-spacing", or(&self.line_spacing, "single")),
            ("keep-with-next", onoff(self.keep_with_next)),
            ("page-break-before", onoff(self.page_break_before)),
            ("outline-level", self.outline.map_or("none".to_string(), |l| l.to_string())),
        ]
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParaProps {
    /// Paragraph style, by name as the file spells it.
    pub style: String,
    pub fmt: ParaFmt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ListKind {
    Bullet,
    Numbered,
}

/// List membership. Labels ("3.", "b)") are not modelled: they follow from position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct List {
    pub kind: ListKind,
    /// 1-based nesting depth.
    pub level: u8,
}

impl List {
    pub fn describe(list: Option<List>) -> String {
        match list {
            None => "none".into(),
            Some(l) => format!("{} (level {})", if l.kind == ListKind::Bullet { "bullet" } else { "numbered" }, l.level),
        }
    }

    /// What stands in for the label when a list paragraph is printed.
    pub fn marker(list: Option<List>) -> String {
        match list {
            None => String::new(),
            Some(l) => {
                format!("{}{} ", "  ".repeat(l.level.saturating_sub(1) as usize), if l.kind == ListKind::Bullet { "•" } else { "#." })
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    pub rows: Vec<Vec<Cell>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cell {
    /// 0-based grid column the cell starts at.
    pub col: usize,
    /// Grid columns covered.
    pub span: usize,
    pub paragraphs: Vec<Paragraph>,
}

impl Cell {
    /// Paragraphs joined by line breaks, without the trailing empty ones.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for (i, p) in self.paragraphs.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&List::marker(p.list));
            out.push_str(&p.text);
        }
        out.truncate(out.trim_end_matches('\n').len());
        out
    }
}

impl Table {
    pub fn columns(&self) -> usize {
        self.rows.iter().filter_map(|r| r.last().map(|c| c.col + c.span.max(1))).max().unwrap_or(0)
    }

    /// `3 rows × 2 columns`.
    pub fn dimensions(&self) -> String {
        format!("{} × {}", plural(self.rows.len(), "row"), plural(self.columns(), "column"))
    }

    /// The cell starting at grid column `col` of row `row`.
    pub fn cell(&self, row: usize, col: usize) -> Option<&Cell> {
        self.rows.get(row)?.iter().find(|c| c.col == col)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Image {
    /// SHA-256 of the image file, hex. Empty when the file is missing or linked.
    pub sha256: String,
    pub bytes: u64,
    /// File type by extension: `png`, `jpeg`, ...; `linked <target>` for a picture that is not embedded.
    pub kind: String,
    pub alt: String,
    /// Displayed size in EMU (914400 per inch).
    pub width: i64,
    pub height: i64,
    /// `inline`, or how a floating picture sits in the text.
    pub placement: String,
}

impl Image {
    pub fn size(&self) -> String {
        let cm = |emu: i64| format!("{:.2}", emu as f64 / 360_000.0);
        if self.width == 0 && self.height == 0 { "unknown".into() } else { format!("{}×{} cm", cm(self.width), cm(self.height)) }
    }

    pub fn content(&self) -> String {
        if self.sha256.is_empty() {
            return if self.kind.starts_with("linked") { self.kind.clone() } else { "missing".into() };
        }
        format!("{} {} bytes sha256:{}", self.kind, self.bytes, &self.sha256[..12.min(self.sha256.len())])
    }

    pub fn describe(&self) -> String {
        let alt = if self.alt.is_empty() { "(no alt text)".to_string() } else { crate::model::quote(&self.alt) };
        format!("{alt} {}, {}, {}", self.content(), self.size(), self.placement)
    }
}
