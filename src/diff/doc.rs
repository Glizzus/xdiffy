//! Document diff engine. Produces a frontend-neutral `DocDiff`.
//!
//! Each story (body, header, footnotes...) is a sequence of blocks. Blocks are
//! lined up with `align`, paired paragraphs are compared word by word and span
//! by span, tables cell by cell, pictures by content and placement.

use super::Options;
use crate::align::align;
use crate::doc_model::{Block, Cell, Document, Fmt, Image, List, Paragraph, Story, StyleDef, Table, Tracked};
use crate::ooxml::xml::fnv;
use crate::textdiff::{self, Segment};
use serde::Serialize;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DocKind {
    Added,
    Removed,
    /// Text or content changed in place.
    Modified,
    /// Same text, new position.
    Moved,
    /// Looks different, reads the same.
    Format,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Item {
    Paragraph,
    Table,
    Row,
    Column,
    Cell,
    Image,
    Style,
    Page,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub struct Prop {
    pub prop: String,
    pub old: String,
    pub new: String,
}

impl From<(&str, String, String)> for Prop {
    fn from((prop, old, new): (&str, String, String)) -> Prop {
        Prop { prop: prop.into(), old, new }
    }
}

#[derive(Serialize, Debug, Clone)]
pub struct DocChange {
    pub kind: DocKind,
    pub item: Item,
    /// Where: `¶3`, `table 1 R3C2`, `table 2 row 4`, `image 1`, `style Heading 1`.
    /// Numbered as in the new document, or the old one for what was removed.
    pub addr: String,
    /// Where it was in the old document, when that differs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_addr: Option<String>,
    /// Content of what was added, removed or moved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Word-level diff of a changed paragraph or cell.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<Segment>,
    /// The stretch of text a formatting change applies to; absent when it is the whole item.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub props: Vec<Prop>,
}

impl DocChange {
    fn new(kind: DocKind, item: Item, addr: String) -> Self {
        DocChange { kind, item, addr, old_addr: None, text: None, segments: Vec::new(), quote: None, props: Vec::new() }
    }
}

/// Changes that belong together: one stretch of one story.
#[derive(Serialize, Debug, Clone)]
pub struct Hunk {
    /// `body`, `header`, `footnotes`, ... or `styles` / `document`.
    pub story: String,
    /// Heading the changes are under.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// `added` / `removed` when the whole story is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
    pub changes: Vec<DocChange>,
}

impl Hunk {
    pub fn title(&self) -> String {
        let status = self.status.map(|s| format!(" ({s})")).unwrap_or_default();
        let section = self.section.as_ref().map(|s| format!(" › {s}")).unwrap_or_default();
        format!("{}{status}{section}", self.story)
    }
}

#[derive(Serialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct DocSummary {
    pub paragraphs_changed: usize,
    pub paragraphs_added: usize,
    pub paragraphs_removed: usize,
    pub paragraphs_moved: usize,
    pub tables_added: usize,
    pub tables_removed: usize,
    pub tables_moved: usize,
    pub cells_changed: usize,
    pub rows_added: usize,
    pub rows_removed: usize,
    pub columns_added: usize,
    pub columns_removed: usize,
    pub images_changed: usize,
    pub images_added: usize,
    pub images_removed: usize,
    pub format_changes: usize,
    pub style_changes: usize,
    pub page_changes: usize,
    /// Tracked changes awaiting a decision in each file. Not a difference in
    /// themselves: both files are compared as if every change were accepted.
    pub tracked_old: Tracked,
    pub tracked_new: Tracked,
}

impl DocSummary {
    /// Count what the hunks list.
    pub fn of(hunks: &[Hunk]) -> DocSummary {
        use DocKind::*;
        let mut s = DocSummary::default();
        for c in hunks.iter().flat_map(|h| &h.changes) {
            let slot = match (c.item, c.kind) {
                (_, Format) => &mut s.format_changes,
                (Item::Paragraph, Modified) => &mut s.paragraphs_changed,
                (Item::Paragraph, Added) => &mut s.paragraphs_added,
                (Item::Paragraph, Removed) => &mut s.paragraphs_removed,
                (Item::Paragraph, Moved) => &mut s.paragraphs_moved,
                (Item::Table, Added) => &mut s.tables_added,
                (Item::Table, Removed) => &mut s.tables_removed,
                (Item::Table, _) => &mut s.tables_moved,
                (Item::Cell, _) => &mut s.cells_changed,
                (Item::Row, Added) => &mut s.rows_added,
                (Item::Row, _) => &mut s.rows_removed,
                (Item::Column, Added) => &mut s.columns_added,
                (Item::Column, _) => &mut s.columns_removed,
                (Item::Image, Added) => &mut s.images_added,
                (Item::Image, Removed) => &mut s.images_removed,
                (Item::Image, _) => &mut s.images_changed,
                (Item::Style, _) => &mut s.style_changes,
                (Item::Page, _) => &mut s.page_changes,
            };
            *slot += 1;
        }
        s
    }
}

#[derive(Serialize, Debug, Clone)]
pub struct DocDiff {
    pub old: String,
    pub new: String,
    pub identical: bool,
    pub summary: DocSummary,
    pub hunks: Vec<Hunk>,
}

// ---------------------------------------------------------------------------

/// A moved block must have this many words: short lines ("Yes", "Total") recur by chance.
const MOVE_MIN_WORDS: usize = 4;

/// A hash of `s` that tells kinds of block apart. Eight bytes at a time: every paragraph goes through here.
fn hash_str(tag: u8, s: &str) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h = (s.len() as u64 ^ 0xcbf2_9ce4_8422_2325).wrapping_mul(K);
    let (chunks, rest) = s.as_bytes().as_chunks::<8>();
    for c in chunks {
        h = (h ^ u64::from_le_bytes(*c)).wrapping_mul(K);
        h ^= h >> 32;
    }
    if !rest.is_empty() {
        let mut last = [0u8; 8];
        last[..rest.len()].copy_from_slice(rest);
        h = (h ^ u64::from_le_bytes(last)).wrapping_mul(K);
        h ^= h >> 32;
    }
    h.wrapping_mul(31).wrapping_add(tag as u64).max(1)
}

/// The text of the cells of a row, with `sep` between them.
fn row_text(row: &[Cell], sep: &str) -> String {
    row.iter().map(Cell::text).collect::<Vec<_>>().join(sep)
}

/// The text that blocks are matched on: a paragraph's own, every cell of a table. A picture has none.
fn block_text(b: &Block) -> Cow<'_, str> {
    match b {
        Block::Paragraph(p) => Cow::Borrowed(&p.text),
        Block::Table(t) => Cow::Owned(t.rows.iter().map(|r| row_text(r, "\u{1f}")).collect::<Vec<_>>().join("\u{1e}")),
        Block::Image(_) => Cow::Borrowed(""),
    }
}

/// What alignment needs to know about each block of a story.
struct View<'a> {
    blocks: &'a [Block],
    strict: Vec<u64>,
    loose: Vec<u64>,
    /// How many words each block holds.
    words: Vec<usize>,
    /// The words of each block, worked out when a block has to be scored against another:
    /// in two versions of a document that is a small minority.
    bags: Vec<std::cell::OnceCell<Vec<u64>>>,
    /// Ordinal of each block among the blocks of its kind, 1-based.
    number: Vec<usize>,
}

/// A story with at least this much text has its blocks hashed on several threads.
const PARALLEL_HASH_BYTES: usize = 256 * 1024;

/// Strict hash, loose hash and word count of a block.
fn block_hashes(b: &Block) -> (u64, u64, usize) {
    match b {
        Block::Paragraph(p) => {
            let (signature, words) = textdiff::bag_signature(&p.text);
            (hash_str(1, &p.text), signature, words)
        }
        Block::Table(t) => {
            let text = block_text(b);
            let header = t.rows.first().map(|r| row_text(r, "\u{1f}")).unwrap_or_default();
            (hash_str(2, &text), hash_str(2, &header.to_lowercase()), textdiff::bag_signature(&text).1)
        }
        Block::Image(i) => (hash_str(3, &i.sha256), 3, 0),
    }
}

impl<'a> View<'a> {
    fn new(story: &'a Story) -> Self {
        let blocks = &story.blocks[..];
        let n = blocks.len();
        let text: usize = blocks.iter().map(|b| if let Block::Paragraph(p) = b { p.text.len() } else { 0 }).sum();
        let threads = if text >= PARALLEL_HASH_BYTES { std::thread::available_parallelism().map_or(1, |t| t.get().min(4)) } else { 1 };
        let hashes: Vec<(u64, u64, usize)> = if threads > 1 {
            std::thread::scope(|s| {
                let workers: Vec<_> = blocks
                    .chunks(n.div_ceil(threads))
                    .map(|part| s.spawn(move || part.iter().map(block_hashes).collect::<Vec<_>>()))
                    .collect();
                workers.into_iter().flat_map(|w| w.join().expect("hashing does not panic")).collect()
            })
        } else {
            blocks.iter().map(block_hashes).collect()
        };
        View {
            blocks,
            strict: hashes.iter().map(|h| h.0).collect(),
            loose: hashes.iter().map(|h| h.1).collect(),
            words: hashes.iter().map(|h| h.2).collect(),
            bags: vec![std::cell::OnceCell::new(); n],
            number: story.numbers(),
        }
    }

    /// The words of block `i` as a sorted bag.
    fn bag(&self, i: usize) -> &[u64] {
        self.bags[i].get_or_init(|| textdiff::bag(&block_text(&self.blocks[i])))
    }

    fn addr(&self, i: usize) -> String {
        self.blocks[i].addr(self.number[i])
    }

    /// Block `i` as a whole, for a change of `kind`: added, removed or moved.
    fn whole(&self, i: usize, kind: DocKind) -> DocChange {
        let (item, text) = match &self.blocks[i] {
            Block::Paragraph(p) => (Item::Paragraph, format!("{}{}", List::marker(p.list), p.text)),
            // Size on the first line, then one line per row.
            Block::Table(t) => {
                (Item::Table, std::iter::once(t.dimensions()).chain(t.rows.iter().map(|r| row_line(r))).collect::<Vec<_>>().join("\n"))
            }
            Block::Image(i) => (Item::Image, i.describe()),
        };
        DocChange { text: Some(text), ..DocChange::new(kind, item, self.addr(i)) }
    }
}

/// Cells on one line, as a row or a column is shown.
fn one_line(cells: &[String]) -> String {
    cells.iter().map(|c| c.replace('\n', " / ")).collect::<Vec<_>>().join(" | ")
}

fn row_line(row: &[Cell]) -> String {
    one_line(&row.iter().map(Cell::text).collect::<Vec<_>>())
}

/// Style definitions of both documents, for telling a change made to a
/// paragraph from one made to the style it uses.
struct StyleTables<'a> {
    old: &'a BTreeMap<String, StyleDef>,
    new: &'a BTreeMap<String, StyleDef>,
}

impl StyleTables<'_> {
    /// Did the definition of `style` change `prop` from `old` to `new`?
    /// Such a change is reported once, with the style, not on every paragraph.
    /// The effect of a character style depends on the paragraph it is used in:
    /// for one (`either_end`), one end of the change is evidence enough.
    fn explains(&self, style: &str, paragraph_prop: bool, either_end: bool, prop: &str, old: &str, new: &str) -> bool {
        let key = style.to_lowercase();
        // What the style says about `prop` in one of the documents.
        let value = |d: &StyleDef| -> Option<String> {
            let props = if paragraph_prop { d.para.props() } else { d.chars.props() };
            props.into_iter().find(|(p, _)| *p == prop).map(|(_, v)| v)
        };
        let (Some(va), Some(vb)) = (self.old.get(&key).and_then(value), self.new.get(&key).and_then(value)) else { return false };
        va != vb && if either_end { va == old || vb == new } else { va == old && vb == new }
    }
}

fn clip_quote(s: &str) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let n = flat.chars().count();
    if n <= 48 {
        return flat;
    }
    let head: String = flat.chars().take(22).collect();
    let tail: String = flat.chars().skip(n - 22).collect();
    format!("{} … {}", head.trim_end(), tail.trim_start())
}

/// Formatting differences between two versions of a paragraph. `equal` lists
/// the stretches of text they share; only those can be said to be reformatted.
fn format_changes(
    a: &Paragraph,
    b: &Paragraph,
    equal: &[(usize, usize, usize)],
    styles: &StyleTables,
    addr: &str,
    out: &mut Vec<DocChange>,
) {
    let same_style = a.props.style.eq_ignore_ascii_case(&b.props.style);
    let by_paragraph_style = |paragraph_prop: bool, prop: &str, old: &str, new: &str| {
        same_style && styles.explains(&b.props.style, paragraph_prop, false, prop, old, new)
    };
    let or_none = |s: &str| if s.is_empty() { "none".to_string() } else { s.to_string() };
    let mut whole: Vec<Prop> = Vec::new();
    if !same_style {
        whole.push(("style", or_none(&a.props.style), or_none(&b.props.style)).into());
    }
    whole.extend(
        a.props.fmt.diff(&b.props.fmt).into_iter().filter(|(prop, old, new)| !by_paragraph_style(true, prop, old, new)).map(Prop::from),
    );
    if a.list != b.list {
        whole.push(("list", List::describe(a.list), List::describe(b.list)).into());
    }

    // Cut the shared text where either side changes formatting, and compare piece by piece.
    struct Group {
        start: usize,
        end: usize,
        props: Vec<Prop>,
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut open = false;
    let (mut ia, mut ib) = (0, 0);
    for &(sa, sb, len) in equal {
        let mut done = 0;
        while done < len {
            let (pa, pb) = (sa + done, sb + done);
            while ia < a.spans.len() && a.spans[ia].end <= pa {
                ia += 1;
            }
            while ib < b.spans.len() && b.spans[ib].end <= pb {
                ib += 1;
            }
            let (Some(xa), Some(xb)) = (a.spans.get(ia), b.spans.get(ib)) else { break };
            let piece = (xa.end - pa).min(xb.end - pb).min(len - done);
            let text = &b.text[pb..pb + piece];
            done += piece;
            // Formatting of blanks is rarely visible and never worth a line.
            if text.trim().is_empty() {
                continue;
            }
            let mut props: Vec<Prop> = Vec::new();
            if !Arc::ptr_eq(&xa.fmt, &xb.fmt) {
                let by_character_style = |prop: &str, old: &str, new: &str| {
                    xb.style
                        .as_deref()
                        .is_some_and(|cs| xa.style.as_deref() == Some(cs) && styles.explains(cs, false, true, prop, old, new))
                };
                let direct = |(prop, old, new): &(&str, String, String)| {
                    !by_paragraph_style(false, prop, old, new) && !by_character_style(prop, old, new)
                };
                props.extend(xa.fmt.diff(&xb.fmt).into_iter().filter(direct).map(Prop::from));
            }
            if props.is_empty() {
                open = false;
                continue;
            }
            match groups.last_mut() {
                Some(g) if open && g.props == props => g.end = pb + piece,
                _ => groups.push(Group { start: pb, end: pb + piece, props }),
            }
            open = true;
        }
    }
    // One group spanning all the text is a change to the paragraph as a whole.
    let all = b.text.trim();
    let covers_all = |g: &Group| !all.is_empty() && a.text.trim() == all && b.text[g.start..g.end].trim() == all;
    if groups.len() == 1 && covers_all(&groups[0]) {
        whole.extend(groups.pop().map(|g| g.props).unwrap_or_default());
    }
    let change = |quote: Option<String>, props: Vec<Prop>| DocChange {
        quote,
        props,
        ..DocChange::new(DocKind::Format, Item::Paragraph, addr.to_string())
    };
    if !whole.is_empty() {
        out.push(change(None, whole));
    }
    out.extend(groups.into_iter().map(|g| change(Some(clip_quote(&b.text[g.start..g.end])), g.props)));
}

fn image_changes(a: &Image, b: &Image, addr: String, out: &mut Vec<DocChange>) {
    let props: Vec<Prop> = [
        ("content", a.content(), b.content()),
        ("size", a.size(), b.size()),
        ("alt", crate::model::quote(&a.alt), crate::model::quote(&b.alt)),
        ("placement", a.placement.clone(), b.placement.clone()),
    ]
    .into_iter()
    .filter(|(_, old, new)| old != new)
    .map(Prop::from)
    .collect();
    if !props.is_empty() {
        let quote = (!b.alt.is_empty()).then(|| b.alt.clone());
        out.push(DocChange { quote, props, ..DocChange::new(DocKind::Modified, Item::Image, addr) });
    }
}

/// Line up the rows or columns of two tables. Lines pair when their leading
/// cells (the row label, the column heading) are equal and say something, or
/// when enough of their cells or words agree. With `pair_leftovers`, lines
/// that are left over at the same place pair too: a column whose every cell
/// changed is still the same column.
fn align_lines(a: &[Vec<String>], b: &[Vec<String>], pair_leftovers: bool) -> crate::align::Alignment {
    let blank = |line: &Vec<String>| line.iter().all(|c| c.trim().is_empty());
    // A blank line says nothing about which line it is: it never anchors the
    // alignment, and pairs with whatever takes its place (a template row filled in).
    let hashes = |lines: &[Vec<String>], side: u8| -> Vec<u64> {
        lines
            .iter()
            .enumerate()
            .map(|(k, l)| if blank(l) { hash_str(side, &k.to_string()) } else { hash_str(4, &l.join("\u{1f}")) })
            .collect()
    };
    let bags = |lines: &[Vec<String>]| -> Vec<(Vec<u64>, Vec<u64>)> {
        lines
            .iter()
            .map(|l| {
                let mut cells: Vec<u64> = l.iter().filter(|c| !c.is_empty()).map(|c| fnv(c.as_bytes())).collect();
                cells.sort_unstable();
                (cells, textdiff::bag(&l.join(" ")))
            })
            .collect()
    };
    let (ha, hb) = (hashes(a, 5), hashes(b, 6));
    let (ba, bb) = (bags(a), bags(b));
    align(&ha, &hb, None, &|i, j| {
        match (blank(&a[i]), blank(&b[j])) {
            // Blank lines pair with each other, the nearer the better.
            (true, true) => return Some(1.0 - 0.001 * (i.abs_diff(j).min(500) as f32)),
            (true, false) | (false, true) => return Some(0.1),
            _ => {}
        }
        let same_label = a[i].first().is_some_and(|l| !l.trim().is_empty() && Some(l) == b[j].first());
        let score = textdiff::dice(&ba[i].0, &bb[j].0).max(textdiff::dice(&ba[i].1, &bb[j].1));
        if same_label {
            Some(score.max(0.5) + 0.5)
        } else if score >= 0.5 {
            Some(score)
        } else if pair_leftovers {
            Some(0.01)
        } else {
            None
        }
    })
}

fn table_changes(a: &Table, b: &Table, addr: &str, styles: &StyleTables, opt: &Options, out: &mut Vec<DocChange>) {
    let grid = |t: &Table| -> Vec<Vec<String>> {
        let n = t.columns();
        (0..t.rows.len()).map(|r| (0..n).map(|c| t.cell(r, c).map(|c| c.text()).unwrap_or_default()).collect()).collect()
    };
    // The same cells column by column: columns are lined up, and shown, like rows.
    let transpose =
        |g: &[Vec<String>], n: usize| -> Vec<Vec<String>> { (0..n).map(|c| g.iter().map(|row| row[c].clone()).collect()).collect() };
    let (ga, gb) = (grid(a), grid(b));
    let (ca, cb) = (transpose(&ga, a.columns()), transpose(&gb, b.columns()));
    let cols = align_lines(&ca, &cb, true);
    // Rows are compared on the columns both tables have, so a new column does not make every row look new.
    let keep = |g: &[Vec<String>], map: &[Option<usize>]| -> Vec<Vec<String>> {
        g.iter().map(|row| row.iter().enumerate().filter(|(c, _)| map[*c].is_some()).map(|(_, v)| v.clone()).collect()).collect()
    };
    let rows = align_lines(&keep(&ga, &cols.a_to_b), &keep(&gb, &cols.b_to_a), false);

    // A row or column that exists on one side only.
    let line = |kind: DocKind, item: Item, n: usize, text: String| {
        let what = if item == Item::Row { "row" } else { "column" };
        DocChange { text: Some(text), ..DocChange::new(kind, item, format!("{addr} {what} {}", n + 1)) }
    };
    for (kind, columns, partner) in [(DocKind::Removed, &ca, &cols.a_to_b), (DocKind::Added, &cb, &cols.b_to_a)] {
        for c in (0..columns.len()).filter(|&c| partner[c].is_none()) {
            out.push(line(kind, Item::Column, c, one_line(&columns[c])));
        }
    }
    let mut ra = 0;
    let removed_rows = |from: usize, to: usize, out: &mut Vec<DocChange>| {
        for r in (from..to).filter(|&r| rows.a_to_b[r].is_none()) {
            out.push(line(DocKind::Removed, Item::Row, r, row_line(&a.rows[r])));
        }
    };
    for rb in 0..gb.len() {
        let Some(pa) = rows.b_to_a[rb] else {
            out.push(line(DocKind::Added, Item::Row, rb, row_line(&b.rows[rb])));
            continue;
        };
        removed_rows(ra, pa, out);
        ra = pa + 1;
        for cb in 0..b.columns() {
            let Some(ca) = cols.b_to_a[cb] else { continue };
            let cell = format!("{addr} R{}C{}", rb + 1, cb + 1);
            let (old, new) = (&ga[pa][ca], &gb[rb][cb]);
            if old != new {
                let was = format!("{addr} R{}C{}", pa + 1, ca + 1);
                let segments = textdiff::diff(old, new).segments;
                out.push(DocChange {
                    old_addr: (was != cell).then_some(was),
                    segments,
                    ..DocChange::new(DocKind::Modified, Item::Cell, cell)
                });
            } else if opt.styles
                && let (Some(x), Some(y)) = (a.cell(pa, ca), b.cell(rb, cb))
                && x.paragraphs.len() == y.paragraphs.len()
            {
                let from = out.len();
                for (p, q) in x.paragraphs.iter().zip(&y.paragraphs) {
                    format_changes(p, q, &[(0, 0, p.text.len())], styles, &cell, out);
                }
                out[from..].iter_mut().for_each(|c| c.item = Item::Cell);
            }
        }
    }
    removed_rows(ra, ga.len(), out);
}

/// Changes of one story, each with the title of the stretch it is shown in:
/// that of its block in the new story, or in the old one for what was removed.
fn story_changes<'a>(a: &'a Story, b: &'a Story, styles: &StyleTables, opt: &Options) -> Vec<(Option<&'a str>, DocChange)> {
    let (va, vb) = (View::new(a), View::new(b));
    let al = align(&va.strict, &vb.strict, Some((&va.loose, &vb.loose)), &|i, j| match (&a.blocks[i], &b.blocks[j]) {
        (Block::Paragraph(_), Block::Paragraph(_)) => {
            if va.words[i] == 0 || vb.words[j] == 0 {
                return None;
            }
            textdiff::similar_enough(va.bag(i), vb.bag(j))
        }
        // Tables are few and rarely replaced outright: pair them on little evidence.
        (Block::Table(_), Block::Table(_)) => Some(textdiff::dice(va.bag(i), vb.bag(j)).max(0.3)),
        (Block::Image(x), Block::Image(y)) => Some(if x.sha256 == y.sha256 {
            1.0
        } else if !x.alt.is_empty() && x.alt == y.alt {
            0.8
        } else {
            0.5
        }),
        _ => None,
    });

    // Unpaired blocks with the same content on both sides have moved.
    let movable = |v: &View, i: usize| match &v.blocks[i] {
        Block::Paragraph(_) => v.words[i] >= MOVE_MIN_WORDS,
        Block::Table(_) => v.words[i] > 0,
        Block::Image(_) => false,
    };
    let mut waiting: HashMap<u64, Vec<usize>> = HashMap::new();
    for i in (0..a.blocks.len()).rev().filter(|&i| al.a_to_b[i].is_none() && movable(&va, i)) {
        waiting.entry(va.strict[i]).or_default().push(i);
    }
    let mut moved_from: Vec<Option<usize>> = vec![None; b.blocks.len()];
    let mut moved_away = vec![false; a.blocks.len()];
    for j in (0..b.blocks.len()).filter(|&j| al.b_to_a[j].is_none() && movable(&vb, j)) {
        if let Some(i) = waiting.get_mut(&vb.strict[j]).and_then(|list| list.pop())
            && block_text(&a.blocks[i]) == block_text(&b.blocks[j])
        {
            moved_from[j] = Some(i);
            moved_away[i] = true;
        }
    }

    let mut out = Vec::new();
    let pair = |i: usize, j: usize, moved: bool, out: &mut Vec<_>| {
        let mut found = Vec::new();
        if moved {
            found.push(DocChange { old_addr: Some(va.addr(i)), ..vb.whole(j, DocKind::Moved) });
        }
        // Most pairs are the same block twice: nothing to find, nothing to build.
        if a.blocks[i] != b.blocks[j] {
            let addr = vb.addr(j);
            match (&a.blocks[i], &b.blocks[j]) {
                (Block::Paragraph(p), Block::Paragraph(q)) => {
                    let mut equal = vec![(0, 0, p.text.len())];
                    if p.text != q.text {
                        let d = textdiff::diff(&p.text, &q.text);
                        let old_addr = Some(va.addr(i)).filter(|was| *was != addr);
                        found.push(DocChange {
                            old_addr,
                            segments: d.segments,
                            ..DocChange::new(DocKind::Modified, Item::Paragraph, addr.clone())
                        });
                        equal = d.equal;
                    }
                    if opt.styles {
                        format_changes(p, q, &equal, styles, &addr, &mut found);
                    }
                }
                (Block::Table(s), Block::Table(t)) => table_changes(s, t, &addr, styles, opt, &mut found),
                (Block::Image(x), Block::Image(y)) => image_changes(x, y, addr, &mut found),
                _ => {}
            }
        }
        out.extend(found.into_iter().map(|change| (b.section_of(j), change)));
    };
    // Walk the new story; what was removed is shown where it used to be,
    // ahead of anything added in the same place.
    let mut ia = 0;
    let removed = |from: usize, to: usize, out: &mut Vec<_>| {
        for r in (from..to).filter(|&r| al.a_to_b[r].is_none() && !moved_away[r]) {
            out.push((a.section_of(r), va.whole(r, DocKind::Removed)));
        }
    };
    for j in 0..b.blocks.len() {
        // The next block that has a partner, which may be this one.
        let next_pair = al.b_to_a[j..].iter().flatten().next().copied().unwrap_or(a.blocks.len());
        removed(ia, next_pair, &mut out);
        ia = next_pair;
        match (al.b_to_a[j], moved_from[j]) {
            (Some(i), _) => {
                ia = i + 1;
                pair(i, j, false, &mut out);
            }
            (None, Some(i)) => pair(i, j, true, &mut out),
            (None, None) => out.push((b.section_of(j), vb.whole(j, DocKind::Added))),
        }
    }
    removed(ia, a.blocks.len(), &mut out);
    out
}

/// Changes to style definitions. A property a style merely inherits is
/// reported with the style that states it.
fn style_changes(styles: &StyleTables) -> Vec<DocChange> {
    let changes_of = |key: &str| -> Vec<Prop> {
        let (Some(a), Some(b)) = (styles.old.get(key), styles.new.get(key)) else { return Vec::new() };
        let mut props: Vec<Prop> = a.chars.diff(&b.chars).into_iter().map(Prop::from).collect();
        if a.paragraph && b.paragraph {
            props.extend(a.para.diff(&b.para).into_iter().map(Prop::from));
        }
        props
    };
    let defaults = crate::docx::DEFAULTS;
    let mut out = Vec::new();
    for (key, b) in styles.new {
        let props: Vec<Prop> = if key == defaults {
            // The defaults matter through the styles that inherit them: a
            // default every style in use overrides changes nothing on the page.
            let inherited_somewhere = |p: &Prop| styles.new.keys().any(|k| k != defaults && changes_of(k).contains(p));
            changes_of(key).into_iter().filter(inherited_somewhere).collect()
        } else {
            // Character styles sit on the default paragraph style, which this table cannot name; the defaults are the next best thing.
            let inherited = changes_of(b.parent.as_deref().unwrap_or(defaults));
            changes_of(key).into_iter().filter(|p| !inherited.contains(p)).collect()
        };
        if !props.is_empty() {
            out.push(DocChange { props, ..DocChange::new(DocKind::Modified, Item::Style, format!("style {}", b.name)) });
        }
    }
    out
}

/// Compare two documents.
pub fn diff(da: &Document, db: &Document, old_label: &str, new_label: &str, opt: &Options) -> DocDiff {
    let styles = StyleTables { old: &da.styles, new: &db.styles };
    let page_change = |kind: DocKind, key: &String| DocChange::new(kind, Item::Page, key.clone());
    let mut page = Vec::new();
    // A file that is absent has no page setup to compare with.
    if opt.layout && !da.stories.is_empty() && !db.stories.is_empty() {
        fn by_key(d: &Document) -> HashMap<&str, &String> {
            d.page.iter().map(|(k, v)| (k.as_str(), v)).collect()
        }
        let (old, new) = (by_key(da), by_key(db));
        for (key, value) in &db.page {
            match old.get(key.as_str()) {
                Some(was) if *was == value => {}
                Some(was) => page.push(DocChange {
                    props: vec![(key.as_str(), (*was).clone(), value.clone()).into()],
                    ..page_change(DocKind::Modified, key)
                }),
                None => page.push(DocChange { text: Some(value.clone()), ..page_change(DocKind::Added, key) }),
            }
        }
        for (key, value) in da.page.iter().filter(|(k, _)| !new.contains_key(k.as_str())) {
            page.push(DocChange { text: Some(value.clone()), ..page_change(DocKind::Removed, key) });
        }
    }
    // One table shared by both documents has no changes in it.
    let style = if opt.styles && !Arc::ptr_eq(&da.styles, &db.styles) { style_changes(&styles) } else { Vec::new() };
    let mut hunks: Vec<Hunk> = Vec::new();
    for (story, changes) in [("document", page), ("styles", style)] {
        if !changes.is_empty() {
            hunks.push(Hunk { story: story.into(), section: None, status: None, changes });
        }
    }

    let empty = Story::default();
    // New order, with stories that are gone placed where they used to be.
    let mut names: Vec<&str> = db.stories.iter().map(|s| s.name.as_str()).collect();
    for (k, s) in da.stories.iter().enumerate() {
        if !names.contains(&s.name.as_str()) {
            let after = da.stories[..k].iter().rev().find_map(|p| names.iter().position(|n| *n == p.name));
            names.insert(after.map_or(0, |p| p + 1), &s.name);
        }
    }
    for name in names {
        let (sa, sb) = (da.stories.iter().find(|s| s.name == name), db.stories.iter().find(|s| s.name == name));
        let status = match (sa, sb) {
            (None, _) => Some("added"),
            (_, None) => Some("removed"),
            _ => None,
        };
        let (sa, sb) = (sa.unwrap_or(&empty), sb.unwrap_or(&empty));
        for (section, change) in story_changes(sa, sb, &styles, opt) {
            match hunks.last_mut() {
                Some(h) if h.story == name && h.section.as_deref() == section => h.changes.push(change),
                _ => hunks.push(Hunk { story: name.to_string(), section: section.map(str::to_string), status, changes: vec![change] }),
            }
        }
    }

    let mut summary = DocSummary::of(&hunks);
    (summary.tracked_old, summary.tracked_new) = (da.tracked, db.tracked);
    DocDiff { old: old_label.to_string(), new: new_label.to_string(), identical: hunks.is_empty(), summary, hunks }
}
