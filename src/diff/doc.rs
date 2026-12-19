//! Document diff engine. Produces a frontend-neutral `DocDiff`.
//!
//! Each story (body, header, footnotes...) is a sequence of blocks. Blocks are
//! lined up with `align`, paired paragraphs are compared word by word and span
//! by span, tables cell by cell, pictures by content and placement.

use super::Options;
use crate::align::align;
use crate::doc_model::{Block, Document, Image, List, Paragraph, Story, StyleDef, Table, Tracked};
use crate::ooxml::xml::fnv;
use crate::textdiff::{self, Segment, TextDiff};
use serde::Serialize;
use std::collections::HashMap;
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
        let mut t = self.story.clone();
        if let Some(status) = self.status {
            t.push_str(&format!(" ({status})"));
        }
        if let Some(section) = &self.section {
            t.push_str(&format!(" › {section}"));
        }
        t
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

fn table_text(t: &Table) -> String {
    t.rows.iter().map(|r| r.iter().map(|c| c.text()).collect::<Vec<_>>().join("\u{1f}")).collect::<Vec<_>>().join("\u{1e}")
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
            let text = table_text(t);
            let header = t.rows.first().map(|r| r.iter().map(|c| c.text()).collect::<Vec<_>>().join("\u{1f}")).unwrap_or_default();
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
        let mut v = View {
            blocks,
            strict: Vec::with_capacity(n),
            loose: Vec::with_capacity(n),
            words: Vec::with_capacity(n),
            bags: vec![std::cell::OnceCell::new(); n],
            number: Vec::with_capacity(n),
        };
        let (mut paragraphs, mut tables, mut images) = (0, 0, 0);
        for (b, (strict, loose, words)) in blocks.iter().zip(hashes) {
            let count = match b {
                Block::Paragraph(_) => &mut paragraphs,
                Block::Table(_) => &mut tables,
                Block::Image(_) => &mut images,
            };
            *count += 1;
            v.strict.push(strict);
            v.loose.push(loose);
            v.words.push(words);
            v.number.push(*count);
        }
        v
    }

    /// The words of block `i` as a sorted bag.
    fn bag(&self, i: usize) -> &[u64] {
        self.bags[i].get_or_init(|| match &self.blocks[i] {
            Block::Paragraph(p) => textdiff::bag(&p.text),
            Block::Table(t) => textdiff::bag(&table_text(t)),
            Block::Image(_) => Vec::new(),
        })
    }

    fn addr(&self, i: usize) -> String {
        match &self.blocks[i] {
            Block::Paragraph(_) => format!("¶{}", self.number[i]),
            Block::Table(_) => format!("table {}", self.number[i]),
            Block::Image(_) => format!("image {}", self.number[i]),
        }
    }
}

fn paragraph_line(p: &Paragraph) -> String {
    format!("{}{}", List::marker(p.list), p.text)
}

fn row_line(t: &Table, r: usize) -> String {
    t.rows[r].iter().map(|c| c.text().replace('\n', " / ")).collect::<Vec<_>>().join(" | ")
}

fn column_line(t: &Table, col: usize) -> String {
    (0..t.rows.len()).map(|r| t.cell(r, col).map(|c| c.text().replace('\n', " / ")).unwrap_or_default()).collect::<Vec<_>>().join(" | ")
}

/// A block that exists on one side only, as changes of `kind`.
fn whole_block(v: &View, i: usize, kind: DocKind, out: &mut Vec<DocChange>) {
    let addr = v.addr(i);
    match &v.blocks[i] {
        Block::Paragraph(p) => {
            let mut c = DocChange::new(kind, Item::Paragraph, addr);
            c.text = Some(paragraph_line(p));
            out.push(c);
        }
        Block::Table(t) => {
            let mut c = DocChange::new(kind, Item::Table, addr);
            c.text = Some(table_summary(t));
            out.push(c);
        }
        Block::Image(i) => {
            let mut c = DocChange::new(kind, Item::Image, addr);
            c.text = Some(i.describe());
            out.push(c);
        }
    }
}

/// Size on the first line, then one line per row.
fn table_summary(t: &Table) -> String {
    let mut s = format!("{} × {}", plural(t.rows.len(), "row"), plural(t.columns(), "column"));
    for r in 0..t.rows.len() {
        s.push('\n');
        s.push_str(&row_line(t, r));
    }
    s
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// Style definitions of both documents, for telling a change made to a
/// paragraph from one made to the style it uses.
struct StyleTables<'a> {
    old: &'a std::collections::BTreeMap<String, StyleDef>,
    new: &'a std::collections::BTreeMap<String, StyleDef>,
}

impl StyleTables<'_> {
    /// Did the definition of `style` change `prop` from `old` to `new`?
    /// Such a change is reported once, with the style, not on every paragraph.
    fn explains(&self, style: &str, paragraph_prop: bool, prop: &str, old: &str, new: &str) -> bool {
        self.values(style, paragraph_prop, prop).is_some_and(|(va, vb)| va != vb && va == old && vb == new)
    }

    /// The same for a character style, whose effect depends on the paragraph
    /// it is used in: there one end of the change is evidence enough.
    fn explains_either(&self, style: &str, prop: &str, old: &str, new: &str) -> bool {
        self.values(style, false, prop).is_some_and(|(va, vb)| va != vb && (va == old || vb == new))
    }

    /// What `style` says about `prop` in the old and the new document.
    fn values(&self, style: &str, paragraph_prop: bool, prop: &str) -> Option<(String, String)> {
        let key = style.to_lowercase();
        let value = |d: &StyleDef| -> Option<String> {
            let props = if paragraph_prop { d.para.props() } else { d.chars.props() };
            props.into_iter().find(|(p, _)| *p == prop).map(|(_, v)| v)
        };
        Some((value(self.old.get(&key)?)?, value(self.new.get(&key)?)?))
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
    let mut whole: Vec<Prop> = Vec::new();
    if !same_style {
        whole.push(Prop { prop: "style".into(), old: or_none(&a.props.style), new: or_none(&b.props.style) });
    }
    for (prop, old, new) in a.props.fmt.diff(&b.props.fmt) {
        if !(same_style && styles.explains(&b.props.style, true, prop, &old, &new)) {
            whole.push(Prop { prop: prop.into(), old, new });
        }
    }
    if a.list != b.list {
        whole.push(Prop { prop: "list".into(), old: List::describe(a.list), new: List::describe(b.list) });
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
            let mut props = Vec::new();
            if !Arc::ptr_eq(&xa.fmt, &xb.fmt) {
                for (prop, old, new) in xa.fmt.diff(&xb.fmt) {
                    let by_paragraph_style = same_style && styles.explains(&b.props.style, false, prop, &old, &new);
                    let by_character_style = xb
                        .style
                        .as_deref()
                        .is_some_and(|cs| xa.style.as_deref() == Some(cs) && styles.explains_either(cs, prop, &old, &new));
                    if !by_paragraph_style && !by_character_style {
                        props.push(Prop { prop: prop.into(), old, new });
                    }
                }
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
    if !whole.is_empty() {
        let mut c = DocChange::new(DocKind::Format, Item::Paragraph, addr.to_string());
        c.props = whole;
        out.push(c);
    }
    for g in groups {
        let mut c = DocChange::new(DocKind::Format, Item::Paragraph, addr.to_string());
        c.quote = Some(clip_quote(&b.text[g.start..g.end]));
        c.props = g.props;
        out.push(c);
    }
}

fn or_none(s: &str) -> String {
    if s.is_empty() { "none".into() } else { s.to_string() }
}

fn image_changes(a: &Image, b: &Image, addr: String, out: &mut Vec<DocChange>) {
    let mut props = Vec::new();
    for (prop, old, new) in [
        ("content", a.content(), b.content()),
        ("size", a.size(), b.size()),
        ("alt", crate::model::quote(&a.alt), crate::model::quote(&b.alt)),
        ("placement", a.placement.clone(), b.placement.clone()),
    ] {
        if old != new {
            props.push(Prop { prop: prop.into(), old, new });
        }
    }
    if !props.is_empty() {
        let mut c = DocChange::new(DocKind::Modified, Item::Image, addr);
        c.quote = (!b.alt.is_empty()).then(|| b.alt.clone());
        c.props = props;
        out.push(c);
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
    let transpose =
        |g: &[Vec<String>], n: usize| -> Vec<Vec<String>> { (0..n).map(|c| g.iter().map(|row| row[c].clone()).collect()).collect() };
    let (ga, gb) = (grid(a), grid(b));
    let cols = align_lines(&transpose(&ga, a.columns()), &transpose(&gb, b.columns()), true);
    // Rows are compared on the columns both tables have, so a new column does not make every row look new.
    let keep = |g: &[Vec<String>], map: &[Option<usize>]| -> Vec<Vec<String>> {
        g.iter().map(|row| row.iter().enumerate().filter(|(c, _)| map[*c].is_some()).map(|(_, v)| v.clone()).collect()).collect()
    };
    let rows = align_lines(&keep(&ga, &cols.a_to_b), &keep(&gb, &cols.b_to_a), false);

    for (c, _) in cols.a_to_b.iter().enumerate().filter(|(_, m)| m.is_none()) {
        let mut ch = DocChange::new(DocKind::Removed, Item::Column, format!("{addr} column {}", c + 1));
        ch.text = Some(column_line(a, c));
        out.push(ch);
    }
    for (c, _) in cols.b_to_a.iter().enumerate().filter(|(_, m)| m.is_none()) {
        let mut ch = DocChange::new(DocKind::Added, Item::Column, format!("{addr} column {}", c + 1));
        ch.text = Some(column_line(b, c));
        out.push(ch);
    }
    let mut ra = 0;
    let removed_row = |r: usize, out: &mut Vec<DocChange>| {
        let mut ch = DocChange::new(DocKind::Removed, Item::Row, format!("{addr} row {}", r + 1));
        ch.text = Some(row_line(a, r));
        out.push(ch);
    };
    for rb in 0..gb.len() {
        let Some(pa) = rows.b_to_a[rb] else {
            let mut ch = DocChange::new(DocKind::Added, Item::Row, format!("{addr} row {}", rb + 1));
            ch.text = Some(row_line(b, rb));
            out.push(ch);
            continue;
        };
        for r in (ra..pa).filter(|&r| rows.a_to_b[r].is_none()) {
            removed_row(r, out);
        }
        ra = pa + 1;
        for cb in 0..b.columns() {
            let Some(ca) = cols.b_to_a[cb] else { continue };
            let cell = format!("{addr} R{}C{}", rb + 1, cb + 1);
            let was = format!("{addr} R{}C{}", pa + 1, ca + 1);
            let (old, new) = (&ga[pa][ca], &gb[rb][cb]);
            if old != new {
                let mut ch = DocChange::new(DocKind::Modified, Item::Cell, cell);
                ch.old_addr = (was != ch.addr).then_some(was);
                ch.segments = textdiff::diff(old, new).segments;
                out.push(ch);
            } else if opt.styles
                && let (Some(x), Some(y)) = (a.cell(pa, ca), b.cell(rb, cb))
                && x.paragraphs.len() == y.paragraphs.len()
            {
                for (p, q) in x.paragraphs.iter().zip(&y.paragraphs) {
                    let mut found = Vec::new();
                    format_changes(p, q, &[(0, 0, p.text.len())], styles, &cell, &mut found);
                    found.iter_mut().for_each(|c| c.item = Item::Cell);
                    out.extend(found);
                }
            }
        }
    }
    for r in (ra..ga.len()).filter(|&r| rows.a_to_b[r].is_none()) {
        removed_row(r, out);
    }
}

/// Changes of one story, each with the index of the block it is shown at
/// (in the new story, or the old one when `in_old`).
struct Located {
    in_old: bool,
    block: usize,
    change: DocChange,
}

fn story_changes(a: &Story, b: &Story, styles: &StyleTables, opt: &Options) -> Vec<Located> {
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

    let mut out: Vec<Located> = Vec::new();
    let pair = |i: usize, j: usize, moved: bool, out: &mut Vec<Located>| {
        // Most pairs are the same block twice: nothing to find, nothing to build.
        let same = a.blocks[i] == b.blocks[j];
        if same && !moved {
            return;
        }
        let mut found = Vec::new();
        let addr = vb.addr(j);
        match (&a.blocks[i], &b.blocks[j]) {
            (Block::Paragraph(p), Block::Paragraph(q)) => {
                let d = if p.text == q.text {
                    TextDiff { segments: vec![], equal: vec![(0, 0, p.text.len())] }
                } else {
                    let d = textdiff::diff(&p.text, &q.text);
                    let mut c = DocChange::new(DocKind::Modified, Item::Paragraph, addr.clone());
                    c.old_addr = Some(va.addr(i)).filter(|was| *was != addr);
                    c.segments = d.segments.clone();
                    found.push(c);
                    d
                };
                if moved {
                    let mut c = DocChange::new(DocKind::Moved, Item::Paragraph, addr.clone());
                    c.old_addr = Some(va.addr(i));
                    c.text = Some(paragraph_line(q));
                    found.push(c);
                }
                if opt.styles && !same {
                    format_changes(p, q, &d.equal, styles, &addr, &mut found);
                }
            }
            (Block::Table(s), Block::Table(t)) => {
                if moved {
                    let mut c = DocChange::new(DocKind::Moved, Item::Table, addr.clone());
                    c.old_addr = Some(va.addr(i));
                    c.text = Some(table_summary(t));
                    found.push(c);
                }
                if !same {
                    table_changes(s, t, &addr, styles, opt, &mut found);
                }
            }
            (Block::Image(x), Block::Image(y)) => image_changes(x, y, addr, &mut found),
            _ => {}
        }
        out.extend(found.into_iter().map(|change| Located { in_old: false, block: j, change }));
    };
    let one_sided = |v: &View, i: usize, kind: DocKind, out: &mut Vec<Located>| {
        let mut found = Vec::new();
        whole_block(v, i, kind, &mut found);
        out.extend(found.into_iter().map(|change| Located { in_old: kind == DocKind::Removed, block: i, change }));
    };
    // Walk the new story; what was removed is shown where it used to be,
    // ahead of anything added in the same place.
    let mut ia = 0;
    let removed_up_to = |ia: &mut usize, end: usize, out: &mut Vec<Located>| {
        for r in (*ia..end).filter(|&r| al.a_to_b[r].is_none() && !moved_away[r]) {
            one_sided(&va, r, DocKind::Removed, out);
        }
        *ia = end;
    };
    for j in 0..b.blocks.len() {
        if let Some(i) = al.b_to_a[j] {
            removed_up_to(&mut ia, i, &mut out);
            ia = i + 1;
            pair(i, j, false, &mut out);
            continue;
        }
        let next_pair = al.b_to_a[j..].iter().flatten().next().copied().unwrap_or(a.blocks.len());
        removed_up_to(&mut ia, next_pair, &mut out);
        match moved_from[j] {
            Some(i) => pair(i, j, true, &mut out),
            None => one_sided(&vb, j, DocKind::Added, &mut out),
        }
    }
    removed_up_to(&mut ia, a.blocks.len(), &mut out);
    out
}

fn block_text(b: &Block) -> String {
    match b {
        Block::Paragraph(p) => p.text.clone(),
        Block::Table(t) => table_text(t),
        Block::Image(i) => i.sha256.clone(),
    }
}

/// Changes to style definitions. A property a style merely inherits is
/// reported with the style that states it.
fn style_changes(styles: &StyleTables) -> Vec<DocChange> {
    let changes_of = |key: &str| -> Vec<Prop> {
        let (Some(a), Some(b)) = (styles.old.get(key), styles.new.get(key)) else { return Vec::new() };
        let mut props: Vec<Prop> = a.chars.diff(&b.chars).into_iter().map(|(p, old, new)| Prop { prop: p.into(), old, new }).collect();
        if a.paragraph && b.paragraph {
            props.extend(a.para.diff(&b.para).into_iter().map(|(p, old, new)| Prop { prop: p.into(), old, new }));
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
            let mut c = DocChange::new(DocKind::Modified, Item::Style, format!("style {}", b.name));
            c.props = props;
            out.push(c);
        }
    }
    out
}

/// Compare two documents.
pub fn diff(da: &Document, db: &Document, old_label: &str, new_label: &str, opt: &Options) -> DocDiff {
    let styles = StyleTables { old: &da.styles, new: &db.styles };
    let mut hunks: Vec<Hunk> = Vec::new();

    if opt.layout {
        let mut changes = Vec::new();
        let (old, new): (HashMap<&str, &str>, HashMap<&str, &str>) = (
            da.page.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect(),
            db.page.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect(),
        );
        // A file that is absent has no page setup to compare with.
        if !da.stories.is_empty() && !db.stories.is_empty() {
            for (key, value) in &db.page {
                match old.get(key.as_str()) {
                    Some(was) if was == value => {}
                    Some(was) => {
                        let mut c = DocChange::new(DocKind::Modified, Item::Page, key.clone());
                        c.props = vec![Prop { prop: key.clone(), old: was.to_string(), new: value.clone() }];
                        changes.push(c);
                    }
                    None => {
                        let mut c = DocChange::new(DocKind::Added, Item::Page, key.clone());
                        c.text = Some(value.clone());
                        changes.push(c);
                    }
                }
            }
            for (key, value) in da.page.iter().filter(|(k, _)| !new.contains_key(k.as_str())) {
                let mut c = DocChange::new(DocKind::Removed, Item::Page, key.clone());
                c.text = Some(value.clone());
                changes.push(c);
            }
        }
        if !changes.is_empty() {
            hunks.push(Hunk { story: "document".into(), section: None, status: None, changes });
        }
    }
    if opt.styles {
        // One table shared by both documents has no changes in it.
        let changes = if Arc::ptr_eq(&da.styles, &db.styles) { Vec::new() } else { style_changes(&styles) };
        if !changes.is_empty() {
            hunks.push(Hunk { story: "styles".into(), section: None, status: None, changes });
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
        for l in story_changes(sa, sb, &styles, opt) {
            let section = if l.in_old { sa.section_of(l.block) } else { sb.section_of(l.block) }.map(str::to_string);
            match hunks.last_mut() {
                Some(h) if h.story == name && h.section == section => h.changes.push(l.change),
                _ => hunks.push(Hunk { story: name.to_string(), section, status, changes: vec![l.change] }),
            }
        }
    }

    let mut summary = DocSummary::of(&hunks);
    (summary.tracked_old, summary.tracked_new) = (da.tracked, db.tracked);
    DocDiff { old: old_label.to_string(), new: new_label.to_string(), identical: hunks.is_empty(), summary, hunks }
}
