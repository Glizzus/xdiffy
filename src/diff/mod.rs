//! Workbook diff engine. Produces a frontend-neutral `WorkbookDiff`.

pub mod doc;

use crate::a1::{MAX_COL, MAX_ROW, Range, cell_name, coalesce, col_name, runs};
use crate::align::{Alignment, align};
use crate::formula;
use crate::model::{Cell, ColSpan, RowProps, Rule, Sheet, Value, Workbook, cell_literal, dim_str, quote};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};

#[derive(Clone, Debug)]
pub struct Options {
    /// Compare cell formatting.
    pub styles: bool,
    /// Compare layout (widths, merges, validations, ...).
    pub layout: bool,
    /// Also compare cached results of formulas.
    pub cached_values: bool,
    /// Detect inserted/deleted rows and columns.
    pub align: bool,
    /// Restrict to these sheet names (empty = all).
    pub sheets: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options { styles: true, layout: true, cached_values: false, align: true, sheets: Vec::new() }
    }
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Added,
    Removed,
    #[default]
    Modified,
}

impl Kind {
    /// What became of something, given whether the old side and the new side have it.
    fn of(old: bool, new: bool) -> Kind {
        if !old {
            Kind::Added
        } else if !new {
            Kind::Removed
        } else {
            Kind::Modified
        }
    }
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum SheetStatus {
    Added,
    Removed,
    Renamed,
    #[default]
    Modified,
}

#[derive(Serialize, Debug, Clone, Default)]
pub struct CellChange {
    pub kind: Kind,
    /// Address in the new workbook (old address for removed cells of removed rows).
    pub addr: String,
    /// Address in the old workbook, when it differs from `addr` (rows/cols shifted).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_addr: Option<String>,
    /// Literal content: `"text"`, `42`, `=FORMULA`, `TRUE`, `#N/A`, `2024-01-31`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<String>,
    /// Extra explanation when old/new alone would be confusing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Serialize, Debug, Clone)]
pub struct CellLit {
    pub addr: String,
    pub value: String,
}

/// A whole inserted/deleted row or column with its content.
#[derive(Serialize, Debug, Clone)]
pub struct Line {
    pub kind: Kind,
    /// "row" or "column"
    pub axis: &'static str,
    /// Row number or column letter (in the new workbook if added, old if removed).
    pub label: String,
    pub cells: Vec<CellLit>,
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq, Hash)]
pub struct PropChange {
    pub prop: String,
    pub old: String,
    pub new: String,
}

#[derive(Serialize, Debug, Clone)]
pub struct StyleChange {
    pub ranges: Vec<String>,
    pub cells: usize,
    pub changes: Vec<PropChange>,
}

#[derive(Serialize, Debug, Clone, Default)]
pub struct Change {
    pub kind: Kind,
    /// Category, e.g. "merge", "column width", "validation".
    pub what: String,
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Serialize, Debug, Clone, Default)]
pub struct SheetDiff {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_name: Option<String>,
    pub status: SheetStatus,
    /// Inserted row numbers (new workbook), collapsed: "14", "20-22".
    pub rows_inserted: Vec<String>,
    /// Deleted row numbers (old workbook).
    pub rows_deleted: Vec<String>,
    pub cols_inserted: Vec<String>,
    pub cols_deleted: Vec<String>,
    /// Content of inserted/deleted rows and columns.
    pub lines: Vec<Line>,
    pub cells: Vec<CellChange>,
    pub styles: Vec<StyleChange>,
    pub layout: Vec<Change>,
    /// How many rows were inserted, rows deleted, columns inserted and columns deleted: the summary counts them.
    #[serde(skip)]
    moved: [usize; 4],
}

impl SheetDiff {
    pub fn is_empty(&self) -> bool {
        self.status == SheetStatus::Modified
            && self.rows_inserted.is_empty()
            && self.rows_deleted.is_empty()
            && self.cols_inserted.is_empty()
            && self.cols_deleted.is_empty()
            && self.lines.is_empty()
            && self.cells.is_empty()
            && self.styles.is_empty()
            && self.layout.is_empty()
    }
}

#[derive(Serialize, Debug, Clone, Default)]
pub struct Summary {
    pub sheets_added: usize,
    pub sheets_removed: usize,
    pub sheets_renamed: usize,
    pub sheets_modified: usize,
    pub cells_added: usize,
    pub cells_removed: usize,
    pub cells_modified: usize,
    pub rows_inserted: usize,
    pub rows_deleted: usize,
    pub cols_inserted: usize,
    pub cols_deleted: usize,
    pub style_cells: usize,
    pub layout_changes: usize,
    pub workbook_changes: usize,
}

#[derive(Serialize, Debug, Clone)]
pub struct WorkbookDiff {
    pub old: String,
    pub new: String,
    pub identical: bool,
    pub summary: Summary,
    /// Workbook-level changes: defined names, sheet order, embedded objects.
    pub workbook: Vec<Change>,
    pub sheets: Vec<SheetDiff>,
}

// ---------------------------------------------------------------------------

fn hash_of<T: Hash>(t: T) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    t.hash(&mut h);
    h.finish().max(1)
}

/// Content hash used to line rows and columns up; 0 for a cell without content.
/// Formulas hash by shape (references blanked), so a formula whose references
/// were adjusted for an insertion still matches its old self.
fn content_hash(c: &Cell) -> u64 {
    if let Some(f) = &c.formula {
        return hash_of(("f", formula::shape(f)));
    }
    match &c.value {
        Value::Empty => 0,
        Value::Text(s) => hash_of(("t", &**s)),
        Value::Number(n) => hash_of(("n", n.to_bits())),
        Value::Bool(b) => hash_of(("b", b)),
        Value::Error(e) => hash_of(("e", &**e)),
    }
}

fn mix(h: u64, x: u64) -> u64 {
    (h.rotate_left(5) ^ x).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// From this many cells up, a sheet's content hashes are computed on several threads.
const PARALLEL_HASH_CELLS: usize = 100_000;

/// A sheet prepared for alignment.
struct View<'a> {
    sheet: &'a Sheet,
    hashes: Vec<u64>,
    /// Extent of content (rows/cols beyond hold formatting only).
    nrows: usize,
    ncols: usize,
    /// Per row (0-based): hash of its content sequence, 0 if empty.
    row_hash: Vec<u64>,
    /// Hash of the row's first content cell only: a coarse "row label" used to
    /// find anchors when most rows were edited and exact matching fails.
    row_key: Vec<u64>,
    /// Per row: index range into `sheet.cells`.
    row_span: Vec<(u32, u32)>,
}

impl<'a> View<'a> {
    fn new(sheet: &'a Sheet) -> Self {
        // Hashing is most of the work here, and every cell is on its own.
        let hashes: Vec<u64> = if sheet.cells.len() < PARALLEL_HASH_CELLS {
            sheet.cells.iter().map(content_hash).collect()
        } else {
            let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
            let per = sheet.cells.len().div_ceil(threads);
            let mut hashes = vec![0u64; sheet.cells.len()];
            std::thread::scope(|scope| {
                for (cells, out) in sheet.cells.chunks(per).zip(hashes.chunks_mut(per)) {
                    scope.spawn(move || {
                        for (c, h) in cells.iter().zip(out) {
                            *h = content_hash(c);
                        }
                    });
                }
            });
            hashes
        };
        let (mut nrows, mut ncols) = (0usize, 0usize);
        for (c, &h) in sheet.cells.iter().zip(&hashes) {
            if h != 0 {
                nrows = nrows.max(c.row as usize);
                ncols = ncols.max(c.col as usize);
            }
        }
        let mut row_hash = vec![0u64; nrows];
        let mut row_key = vec![0u64; nrows];
        let mut row_span = vec![(0u32, 0u32); nrows];
        for (i, c) in sheet.cells.iter().enumerate() {
            let r = c.row as usize;
            if r == 0 || r > nrows {
                continue;
            }
            let span = &mut row_span[r - 1];
            if span.1 == 0 {
                span.0 = i as u32;
            }
            span.1 = i as u32 + 1;
            if hashes[i] != 0 {
                row_hash[r - 1] = mix(row_hash[r - 1], hashes[i]).max(1);
                if row_key[r - 1] == 0 {
                    row_key[r - 1] = hashes[i];
                }
            }
        }
        View { sheet, hashes, nrows, ncols, row_hash, row_key, row_span }
    }

    fn row_bag(&self, row0: usize) -> Vec<u64> {
        let (s, e) = self.row_span[row0];
        let mut v: Vec<u64> = self.hashes[s as usize..e as usize].iter().copied().filter(|&h| h != 0).collect();
        v.sort_unstable();
        v
    }
}

/// How much of the longer of two lists the other shares with it. Both are
/// sorted by `key`; items under the same key count when they are equal.
fn similarity<T: PartialEq, K: Ord>(a: &[T], b: &[T], key: impl Fn(&T) -> K) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (mut i, mut j, mut common) = (0, 0, 0usize);
    while i < a.len() && j < b.len() {
        match key(&a[i]).cmp(&key(&b[j])) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                common += (a[i] == b[j]) as usize;
                i += 1;
                j += 1;
            }
        }
    }
    common as f32 / a.len().max(b.len()) as f32
}

/// Monotonic index mapping between old and new along one axis (1-based).
struct AxisMap {
    fwd: Vec<u32>,
    back: Vec<u32>,
}

impl AxisMap {
    fn from(al: &Alignment) -> Self {
        let mut fwd = vec![0u32; al.a_to_b.len() + 1];
        let mut back = vec![0u32; al.b_to_a.len() + 1];
        for (i, j) in al.a_to_b.iter().enumerate() {
            if let Some(j) = j {
                fwd[i + 1] = *j as u32 + 1;
                back[*j + 1] = i as u32 + 1;
            }
        }
        AxisMap { fwd, back }
    }
    /// Where line `i` of the old sheet went (`forward`), or where line `i` of
    /// the new one came from. Beyond the aligned extent, indices shift rigidly.
    fn map(&self, forward: bool, i: u32) -> Option<u32> {
        let (from, to) = if forward { (&self.fwd, &self.back) } else { (&self.back, &self.fwd) };
        match from.get(i as usize) {
            Some(&partner) => (partner != 0).then_some(partner),
            None => Some(i - from.len() as u32 + to.len() as u32),
        }
    }
    /// Where line `i` of the old sheet (`old_side`) or of the new one sits in
    /// the new sheet; None if the other side has no such line.
    fn new_pos(&self, old_side: bool, i: u32) -> Option<u32> {
        self.map(old_side, i).map(|partner| if old_side { partner } else { i })
    }
    /// The lines of one side (`fwd` or `back`) without a partner on the other.
    fn unmatched(side: &[u32]) -> Vec<u32> {
        (1..side.len() as u32).filter(|&i| side[i as usize] == 0).collect()
    }
    /// Map an inclusive old span to the new axis; None if nothing survives.
    fn span(&self, lo: u32, hi: u32, max: u32) -> Option<(u32, u32)> {
        if lo == 1 && hi >= max {
            return Some((lo, hi));
        }
        let start = (lo..=hi).find_map(|i| self.map(true, i))?;
        let end = (lo..=hi).rev().find_map(|i| self.map(true, i))?;
        Some((start.min(max), end.min(max)))
    }
}

struct Maps {
    rows: AxisMap,
    cols: AxisMap,
    /// No row or column was inserted or deleted.
    identity: bool,
}

impl Maps {
    fn new(rows: &Alignment, cols: &Alignment) -> Maps {
        let (rows, cols) = (AxisMap::from(rows), AxisMap::from(cols));
        let same = |v: &[u32]| v.iter().enumerate().all(|(i, &v)| v as usize == i);
        let identity = [&rows, &cols].iter().all(|m| same(&m.fwd) && same(&m.back));
        Maps { rows, cols, identity }
    }
    fn range(&self, r: Range) -> Option<Range> {
        let (r1, r2) = self.rows.span(r.r1, r.r2, MAX_ROW)?;
        let (c1, c2) = self.cols.span(r.c1, r.c2, MAX_COL)?;
        Some(Range { r1, c1, r2, c2 })
    }
    fn sqref(&self, s: &str) -> Option<String> {
        let parts: Vec<String> = s
            .split_whitespace()
            .filter_map(|p| match Range::parse(p) {
                Some(r) => self.range(r).map(|r| r.to_string()),
                None => Some(p.to_string()),
            })
            .collect();
        if parts.is_empty() { None } else { Some(parts.join(" ")) }
    }
}

fn build_maps(va: &View, vb: &View, do_align: bool) -> Maps {
    if !do_align {
        // Same address on both sides, everywhere.
        let (r, c) = (va.nrows.min(vb.nrows), va.ncols.min(vb.ncols));
        return Maps::new(&Alignment::identity(r, r), &Alignment::identity(c, c));
    }
    let mut row_al = align(&va.row_hash, &vb.row_hash, Some((&va.row_key, &vb.row_key)), &|i, j| {
        // A blank row may become a filled one (a cell typed into it), but two
        // rows that both have content are the better pair.
        if va.row_hash[i] == 0 || vb.row_hash[j] == 0 {
            return Some(0.02);
        }
        Some(0.05 + similarity(&va.row_bag(i), &vb.row_bag(j), |&h| h))
    });

    // Columns are compared on (a sample of) the paired rows.
    let mut anchors: Vec<(usize, usize)> = row_al
        .a_to_b
        .iter()
        .enumerate()
        .filter_map(|(i, j)| j.map(|j| (i, j)))
        .filter(|&(i, j)| va.row_hash[i] != 0 || vb.row_hash[j] != 0)
        .collect();
    if anchors.len() > 2000 {
        let step = anchors.len().div_ceil(2000);
        anchors = anchors.into_iter().step_by(step).collect();
    }
    let mut col_al = if anchors.is_empty() {
        Alignment::identity(va.ncols, vb.ncols)
    } else {
        let column_sigs = |v: &View, side_a: bool| -> Vec<Vec<(u32, u64)>> {
            let mut anchor_of = vec![u32::MAX; v.nrows];
            for (k, &(i, j)) in anchors.iter().enumerate() {
                anchor_of[if side_a { i } else { j }] = k as u32;
            }
            let mut sigs: Vec<Vec<(u32, u64)>> = vec![Vec::new(); v.ncols];
            for (c, &h) in v.sheet.cells.iter().zip(&v.hashes) {
                if h == 0 || c.row as usize > v.nrows {
                    continue;
                }
                let k = anchor_of[c.row as usize - 1];
                if k != u32::MAX {
                    sigs[c.col as usize - 1].push((k, h));
                }
            }
            sigs
        };
        let (sa, sb) = (column_sigs(va, true), column_sigs(vb, false));
        let sig_hash = |s: &Vec<Vec<(u32, u64)>>| -> Vec<u64> {
            s.iter().map(|col| if col.is_empty() { 0 } else { col.iter().fold(7, |h, &(k, x)| mix(mix(h, k as u64), x)) }).collect()
        };
        align(&sig_hash(&sa), &sig_hash(&sb), None, &|i, j| {
            let (x, y) = (&sa[i], &sb[j]);
            if x.is_empty() || y.is_empty() {
                return (x.is_empty() && y.is_empty()).then_some(0.01);
            }
            Some(0.01 + similarity(x, y, |&(anchor, _)| anchor))
        })
    };
    // A stray cell past the old extent reads better as "cell added" than as
    // "row/column inserted": drop trailing unmatched lines that are nearly empty.
    let col_counts = |v: &View| {
        let mut n = vec![0usize; v.ncols];
        for (c, &h) in v.sheet.cells.iter().zip(&v.hashes) {
            if h != 0 {
                n[c.col as usize - 1] += 1;
            }
        }
        n
    };
    let row_counts = |v: &View| (0..v.nrows).map(|r| v.row_bag(r).len()).collect::<Vec<_>>();
    let trim = |side: &mut Vec<Option<usize>>, counts: &dyn Fn() -> Vec<usize>| {
        if side.last().is_some_and(|x| x.is_none()) {
            let counts = counts();
            while side.last().is_some_and(|x| x.is_none()) && counts[side.len() - 1] < 2 {
                side.pop();
            }
        }
    };
    trim(&mut row_al.a_to_b, &|| row_counts(va));
    trim(&mut row_al.b_to_a, &|| row_counts(vb));
    trim(&mut col_al.a_to_b, &|| col_counts(va));
    trim(&mut col_al.b_to_a, &|| col_counts(vb));
    Maps::new(&row_al, &col_al)
}

/// Label of the lines `a..=b` of an axis: `3`, `3-5`, `C`, `C:E`.
fn span_label(by_col: bool, a: u32, b: u32) -> String {
    match (by_col, a == b) {
        (true, true) => col_name(a),
        (true, false) => format!("{}:{}", col_name(a), col_name(b)),
        (false, true) => a.to_string(),
        (false, false) => format!("{a}-{b}"),
    }
}

fn collapse(v: &[u32], by_col: bool) -> Vec<String> {
    runs(v).into_iter().map(|(a, b)| span_label(by_col, a, b)).collect()
}

/// Group content cells into row (or column) lines.
fn lines_of(cells: &[&Cell], wb: &Workbook, kind: Kind, by_col: bool, opt: &Options) -> Vec<Line> {
    let mut map: BTreeMap<u32, Vec<CellLit>> = BTreeMap::new();
    for c in cells {
        if !c.has_content() {
            continue;
        }
        map.entry(if by_col { c.col } else { c.row })
            .or_default()
            .push(CellLit { addr: cell_name(c.row, c.col), value: cell_literal(c, wb, opt.cached_values) });
    }
    map.into_iter()
        .map(|(k, cells)| Line { kind, axis: if by_col { "column" } else { "row" }, label: span_label(by_col, k, k), cells })
        .collect()
}

fn whole_sheet(s: &Sheet, wb: &Workbook, status: SheetStatus, opt: &Options) -> SheetDiff {
    let kind = if status == SheetStatus::Added { Kind::Added } else { Kind::Removed };
    let cells: Vec<&Cell> = s.cells.iter().collect();
    SheetDiff { name: s.name.clone(), status, lines: lines_of(&cells, wb, kind, false, opt), ..Default::default() }
}

/// One distinct set of property changes and the cells it applies to.
type StyleGroup = (Vec<PropChange>, Vec<(u32, u32)>);

/// Old style, new style, old rich-text hash, new rich-text hash.
type StylePair = (u32, u32, u32, u32);

#[derive(Default)]
struct StyleGroups {
    /// The previous lookup: neighbouring cells mostly repeat it.
    last: Option<(StylePair, Option<usize>)>,
    cache: HashMap<StylePair, Option<usize>>,
    index: HashMap<Vec<PropChange>, usize>,
    groups: Vec<StyleGroup>,
}

impl StyleGroups {
    fn record(&mut self, wa: &Workbook, wb: &Workbook, sa: u32, sb: u32, rich: (u32, u32), at: (u32, u32)) {
        let key = (sa, sb, rich.0, rich.1);
        let slot = match self.last.filter(|(k, _)| *k == key).map(|(_, s)| s).or_else(|| self.cache.get(&key).copied()) {
            Some(s) => s,
            None => {
                let mut props: Vec<PropChange> = wa
                    .style(sa)
                    .diff(wb.style(sb))
                    .into_iter()
                    .map(|(p, o, n)| PropChange { prop: p.to_string(), old: o, new: n })
                    .collect();
                if rich.0 != rich.1 {
                    let d = |r: u32| if r == 0 { "plain" } else { "mixed" }.to_string();
                    let (o, n) = (d(rich.0), d(rich.1));
                    props.push(PropChange {
                        prop: "rich-text".into(),
                        old: o.clone(),
                        new: if o == n { "mixed (changed)".into() } else { n },
                    });
                }
                let slot = if props.is_empty() {
                    None
                } else {
                    Some(*self.index.entry(props.clone()).or_insert_with(|| {
                        self.groups.push((props, Vec::new()));
                        self.groups.len() - 1
                    }))
                };
                self.cache.insert(key, slot);
                slot
            }
        };
        self.last = Some((key, slot));
        if let Some(i) = slot {
            self.groups[i].1.push(at);
        }
    }
}

/// A pair of sheets lined up and ready to compare.
struct Prepared<'a> {
    old: &'a Sheet,
    new: &'a Sheet,
    va: View<'a>,
    vb: View<'a>,
    maps: Maps,
}

/// How rows/columns moved on every paired sheet, so formulas that point at
/// another sheet can be adjusted too.
struct Shifts<'a> {
    /// Old sheet name (lower-cased) -> its maps.
    by_sheet: HashMap<String, &'a Maps>,
    /// Nothing moved anywhere: formulas can be compared as plain text.
    none: bool,
}

impl Shifts<'_> {
    /// Where line `i` on `axis` of `sheet` went (`forward`) or came from.
    fn resolve(&self, own: Option<&Maps>, forward: bool, sheet: Option<&str>, axis: formula::Axis, i: u32) -> Option<u32> {
        let maps = match sheet {
            None => own,
            Some(name) => self.by_sheet.get(&name.to_lowercase()).copied(),
        };
        let Some(m) = maps else { return Some(i) };
        let axis_map = if axis == formula::Axis::Row { &m.rows } else { &m.cols };
        axis_map.map(forward, i)
    }

    /// `f` as a spreadsheet app would have rewritten it, for a formula living on the sheet with `own` maps.
    fn adjust(&self, own: Option<&Maps>, f: &str) -> Option<String> {
        if self.none {
            return Some(f.to_string());
        }
        formula::remap(f, &|sheet, axis, i| self.resolve(own, true, sheet, axis, i))
    }

    /// Is old formula `fa` (on the sheet with `own` maps) the same as new formula `fb`?
    fn same_formula(&self, own: &Maps, fa: &str, fb: &str) -> bool {
        if self.adjust(Some(own), fa).as_deref() == Some(fb) {
            return true;
        }
        // Unchanged text can still be right: e.g. a row moved within a summed range.
        fa == fb
            && formula::covers_same_cells(fa, &|sheet, axis, i| self.resolve(Some(own), true, sheet, axis, i), &|sheet, axis, i| {
                self.resolve(Some(own), false, sheet, axis, i)
            })
    }
}

/// The next cell from `*i` on whose row and column both exist on the other
/// side, as its address in the new sheet. Cells passed over on the way are
/// collected in `gone`: those of a lost row, then those of a lost column.
fn next_kept<'c>(cells: &'c [Cell], i: &mut usize, maps: &Maps, old_side: bool, gone: &mut [Vec<&'c Cell>; 2]) -> Option<(u32, u32)> {
    loop {
        let c = cells.get(*i)?;
        match (maps.rows.new_pos(old_side, c.row), maps.cols.new_pos(old_side, c.col)) {
            (Some(row), Some(col)) => return Some((row, col)),
            (None, _) => gone[0].push(c),
            (_, None) => gone[1].push(c),
        }
        *i += 1;
    }
}

/// Stands in for the cell that one side does not have.
static BLANK: Cell = Cell { row: 0, col: 0, value: Value::Empty, formula: None, style: 0, rich: 0 };

fn diff_sheet(p: &Prepared, wa: &Workbook, wb: &Workbook, shifts: &Shifts, opt: &Options) -> SheetDiff {
    let (a, b, va, vb, maps) = (p.old, p.new, &p.va, &p.vb, &p.maps);
    let mut d = SheetDiff { name: b.name.clone(), ..Default::default() };

    let (rows_del, rows_ins) = (AxisMap::unmatched(&maps.rows.fwd), AxisMap::unmatched(&maps.rows.back));
    let (cols_del, cols_ins) = (AxisMap::unmatched(&maps.cols.fwd), AxisMap::unmatched(&maps.cols.back));
    d.rows_deleted = collapse(&rows_del, false);
    d.rows_inserted = collapse(&rows_ins, false);
    d.cols_deleted = collapse(&cols_del, true);
    d.cols_inserted = collapse(&cols_ins, true);
    d.moved = [rows_ins.len(), rows_del.len(), cols_ins.len(), cols_del.len()];

    let mut styles = StyleGroups::default();
    let (mut gone_old, mut gone_new): ([Vec<&Cell>; 2], [Vec<&Cell>; 2]) = Default::default();
    let (ca, cb) = (&a.cells, &b.cells);
    let (mut i, mut j) = (0usize, 0usize);
    let lit = |c: &Cell, w: &Workbook| cell_literal(c, w, opt.cached_values);
    loop {
        // Walk both sides in the order of the new sheet's addresses.
        let ka = next_kept(ca, &mut i, maps, true, &mut gone_old);
        let kb = next_kept(cb, &mut j, maps, false, &mut gone_new);
        let (at, in_old, in_new) = match (ka, kb) {
            (None, None) => break,
            (Some(x), Some(y)) => (x.min(y), x <= y, y <= x),
            (Some(x), None) => (x, true, false),
            (None, Some(y)) => (y, false, true),
        };
        // An address only one side has a cell at is compared with a blank cell.
        let (oc, ha) = if in_old { (&ca[i], va.hashes[i]) } else { (&BLANK, 0) };
        let (nc, hb) = if in_new { (&cb[j], vb.hashes[j]) } else { (&BLANK, 0) };
        let same_content = match (&oc.formula, &nc.formula) {
            // Formulas are equal when the old one, adjusted for inserted/deleted
            // rows and columns the way a spreadsheet app would, gives the new one.
            (Some(fa), Some(fb)) => shifts.same_formula(maps, fa, fb),
            (None, None) => ha == hb,
            _ => false,
        };
        let same = same_content && (!opt.cached_values || oc.value == nc.value);
        if !same {
            let (o, n) = (oc.has_content(), nc.has_content());
            let stale = oc.formula.is_some() && oc.formula == nc.formula && !same_content;
            d.cells.push(CellChange {
                kind: Kind::of(o, n),
                addr: cell_name(at.0, at.1),
                old_addr: (o && (oc.row, oc.col) != at).then(|| cell_name(oc.row, oc.col)),
                old: o.then(|| lit(oc, wa)),
                new: n.then(|| lit(nc, wb)),
                note: stale.then(|| "text unchanged, but its references were not adjusted for the shifted rows/columns".to_string()),
            });
        }
        if opt.styles {
            let rich = if same && in_old && in_new { (oc.rich, nc.rich) } else { (0, 0) };
            styles.record(wa, wb, oc.style, nc.style, rich, at);
        }
        i += in_old as usize;
        j += in_new as usize;
    }

    // Deleted rows, inserted rows, deleted columns, inserted columns.
    for by_col in [false, true] {
        d.lines.extend(lines_of(&gone_old[by_col as usize], wa, Kind::Removed, by_col, opt));
        d.lines.extend(lines_of(&gone_new[by_col as usize], wb, Kind::Added, by_col, opt));
    }

    for (changes, mut at) in styles.groups {
        at.sort_unstable();
        d.styles.push(StyleChange { ranges: coalesce(&at).iter().map(|r| r.to_string()).collect(), cells: at.len(), changes });
    }
    d.styles.sort_by(|x, y| {
        let key = |s: &StyleChange| s.ranges.first().and_then(|r| Range::parse(r)).map(|r| (r.r1, r.c1));
        key(x).cmp(&key(y))
    });

    if opt.layout {
        layout_diff(a, b, maps, shifts, &mut d.layout);
    }
    d
}

type Keyed = BTreeMap<String, String>;

/// Diff two keyed collections. `old` is keyed in *new* coordinates (already
/// translated through the row/column alignment); `origin` maps those keys back
/// to where the item sat in the old file (empty: nothing was translated). An
/// item that kept its literal address while its surrounding content shifted is
/// reported once, as "did not move", rather than as an unrelated removal plus
/// addition.
fn keyed(what: &str, old: &Keyed, origin: &Keyed, new: &Keyed, out: &mut Vec<Change>) {
    let opt = |s: &String| (!s.is_empty()).then(|| s.clone());
    let mut push = |kind, key: &String, old, new, note| out.push(Change { kind, what: what.into(), key: key.clone(), old, new, note });
    let mut stale: BTreeSet<&String> = BTreeSet::new();
    for (k, o) in old {
        match new.get(k) {
            None => {
                let orig = origin.get(k).filter(|orig| *orig != k);
                if let Some(orig) = orig.filter(|orig| new.get(*orig) == Some(o) && !old.contains_key(*orig)) {
                    stale.insert(orig);
                    let note = format!("did not move with the shifted rows/columns; the cells it covered are now at {k}");
                    push(Kind::Modified, orig, None, opt(o), Some(note));
                } else {
                    push(Kind::Removed, k, opt(o), None, None);
                }
            }
            Some(n) if n != o => push(Kind::Modified, k, Some(o.clone()), Some(n.clone()), None),
            _ => {}
        }
    }
    for (k, n) in new {
        if !old.contains_key(k) && !stale.contains(k) {
            push(Kind::Added, k, None, opt(n), None);
        }
    }
}

fn scalar(what: &str, old: Option<String>, new: Option<String>, out: &mut Vec<Change>) {
    if old == new {
        return;
    }
    out.push(Change { kind: Kind::of(old.is_some(), new.is_some()), what: what.into(), key: String::new(), old, new, note: None });
}

/// Sparse per-index properties (column widths, row heights...): `(index, value id)`.
/// Values are stored once per source span, not once per index: a width set on
/// all 16384 columns is one string.
#[derive(Default)]
struct AxisProps {
    at: Vec<(u32, u32)>,
    values: Vec<String>,
}

impl AxisProps {
    fn value(&mut self, v: String) -> u32 {
        self.values.push(v);
        self.values.len() as u32 - 1
    }
    /// Sort by index; where an index was set more than once the last value wins.
    fn finish(mut self) -> Self {
        if !self.at.is_sorted_by(|x, y| x.0 < y.0) {
            self.at.sort_by_key(|x| x.0);
            self.at.dedup_by(|later, earlier| {
                let same = later.0 == earlier.0;
                if same {
                    earlier.1 = later.1;
                }
                same
            });
        }
        self
    }
    fn get(&self, i: usize) -> Option<(u32, &str)> {
        self.at.get(i).map(|&(k, v)| (k, self.values[v as usize].as_str()))
    }
}

/// Per-index property diff (column widths, row heights...), collapsed into runs.
fn axis_props(what: &str, old: &AxisProps, new: &AxisProps, default: &str, by_col: bool, out: &mut Vec<Change>) {
    let mut run: Option<(u32, u32, &str, &str)> = None;
    let mut flush = |run: &mut Option<(u32, u32, &str, &str)>| {
        if let Some((a, b, o, n)) = run.take() {
            let (old, new) = (Some(o.to_string()), Some(n.to_string()));
            out.push(Change { what: what.into(), key: span_label(by_col, a, b), old, new, ..Default::default() });
        }
    };
    let (mut i, mut j) = (0usize, 0usize);
    loop {
        // Walk the union of both index lists in order.
        let (k, o, n) = match (old.get(i), new.get(j)) {
            (None, None) => break,
            (Some((ka, o)), Some((kb, n))) if ka == kb => {
                (i, j) = (i + 1, j + 1);
                (ka, o, n)
            }
            (Some((ka, o)), kb) if kb.is_none_or(|(kb, _)| ka < kb) => {
                i += 1;
                (ka, o, default)
            }
            (_, Some((kb, n))) => {
                j += 1;
                (kb, default, n)
            }
            (Some(_), None) => unreachable!(),
        };
        if o == n {
            continue;
        }
        match &mut run {
            Some((_, end, ro, rn)) if *end + 1 == k && *ro == o && *rn == n => *end = k,
            _ => {
                flush(&mut run);
                run = Some((k, k, o, n));
            }
        }
    }
    flush(&mut run);
}

/// Lines `.0..=.1` of an axis with their size (width or height) and whether they are hidden.
type Span = (u32, u32, Option<f64>, bool);

/// Sizes and hidden lines along one axis (`what` names the two), compared at
/// their position in the new sheet: lines the other side lacks are left out.
fn axis_layout(what: [&str; 2], by_col: bool, maps: &Maps, sides: [&mut dyn Iterator<Item = Span>; 2], out: &mut Vec<Change>) {
    let (map, limit) = if by_col { (&maps.cols, MAX_COL) } else { (&maps.rows, u32::MAX) };
    let props = |spans: &mut dyn Iterator<Item = Span>, old_side: bool| -> (AxisProps, AxisProps) {
        let (mut sizes, mut hidden) = (AxisProps::default(), AxisProps::default());
        let is_hidden = hidden.value("hidden".to_string());
        for (first, last, size, hide) in spans {
            let size = size.map(|x| sizes.value(dim_str(x)));
            for key in (first..=last).filter_map(|i| map.new_pos(old_side, i)).filter(|&key| key <= limit) {
                sizes.at.extend(size.map(|size| (key, size)));
                if hide {
                    hidden.at.push((key, is_hidden));
                }
            }
        }
        (sizes.finish(), hidden.finish())
    };
    let [old, new] = sides;
    let ((size_a, hidden_a), (size_b, hidden_b)) = (props(old, true), props(new, false));
    axis_props(what[0], &size_a, &size_b, "default", by_col, out);
    axis_props(what[1], &hidden_a, &hidden_b, "visible", by_col, out);
}

fn layout_diff(a: &Sheet, b: &Sheet, maps: &Maps, shifts: &Shifts, out: &mut Vec<Change>) {
    let some_if = |s: &str, default: &str| (s != default).then(|| s.to_string());
    scalar("visibility", some_if(&a.state, ""), some_if(&b.state, ""), out);
    scalar("tab color", a.tab_color.clone(), b.tab_color.clone(), out);
    let map_cell = |s: &String| Range::parse(s).and_then(|r| maps.range(r)).map(|r| r.to_string()).unwrap_or_else(|| s.clone());
    scalar("freeze panes", a.freeze.as_ref().map(map_cell), b.freeze.clone(), out);
    scalar("autofilter", a.auto_filter.and_then(|r| maps.range(r)).map(|r| r.to_string()), b.auto_filter.map(|r| r.to_string()), out);
    let prot = |p: bool| p.then(|| "protected".to_string());
    scalar("sheet protection", prot(a.protected), prot(b.protected), out);
    scalar("page setup", a.page_setup.clone(), b.page_setup.clone(), out);

    let col_span = |c: &ColSpan| (c.min, c.max.min(MAX_COL), c.width, c.hidden);
    axis_layout(
        ["column width", "column visibility"],
        true,
        maps,
        [&mut a.cols.iter().map(col_span), &mut b.cols.iter().map(col_span)],
        out,
    );
    let row_span = |(&r, p): (&u32, &RowProps)| (r, r, p.height, p.hidden);
    axis_layout(["row height", "row visibility"], false, maps, [&mut a.rows.iter().map(row_span), &mut b.rows.iter().map(row_span)], out);

    // Keyed collections, each item as (key as written, key in new coordinates,
    // value). Old keys are translated into new coordinates first, so an inserted
    // row does not make every merge below it look changed.
    type Item = (String, Option<String>, String);
    let items = |s: &Sheet, old: bool| -> [Vec<Item>; 5] {
        let at = |r: Range, value: String| (r.to_string(), if old { maps.range(r) } else { Some(r) }.map(|r| r.to_string()), value);
        let rule = |r: &Rule| {
            if !old {
                return (r.sqref.clone(), Some(r.sqref.clone()), r.describe());
            }
            // Formulas inside rules shift with their rows/columns like any other formula.
            let formulas: Vec<String> = r.formulas.iter().map(|f| shifts.adjust(Some(maps), f).unwrap_or_else(|| f.clone())).collect();
            (r.sqref.clone(), maps.sqref(&r.sqref), r.describe_with(&formulas))
        };
        [
            s.merges.iter().map(|r| at(*r, String::new())).collect(),
            s.cond_formats.iter().map(rule).collect(),
            s.validations.iter().map(rule).collect(),
            s.hyperlinks.iter().map(|(r, t)| at(*r, t.clone())).collect(),
            s.comments.iter().map(|(p, t)| at(Range::cell(p.0, p.1), quote(t))).collect(),
        ]
    };
    // (values by new key, several under one key joined; old key by new key)
    let by_key = |items: Vec<Item>| -> (Keyed, Keyed) {
        let (mut values, mut origin) = (Keyed::new(), Keyed::new());
        for (orig, mapped, value) in items {
            let Some(k) = mapped else { continue };
            origin.insert(k.clone(), orig);
            if let Some(joined) = values.get_mut(&k) {
                joined.push_str("; ");
                joined.push_str(&value);
            } else {
                values.insert(k, value);
            }
        }
        (values, origin)
    };
    let whats = ["merge", "conditional format", "validation", "hyperlink", "comment"];
    for ((what, old), new) in whats.into_iter().zip(items(a, true)).zip(items(b, false)) {
        let ((old, origin), (new, _)) = (by_key(old), by_key(new));
        keyed(what, &old, &origin, &new, out);
    }

    let tables_a: Keyed = a.tables.iter().map(|(n, r)| (n.clone(), maps.range(*r).map(|r| r.to_string()).unwrap_or_default())).collect();
    let tables_b: Keyed = b.tables.iter().map(|(n, r)| (n.clone(), r.to_string())).collect();
    keyed("table", &tables_a, &Keyed::new(), &tables_b, out);
}

fn sheet_similarity(a: &View, b: &View) -> f32 {
    let bag = |v: &View| {
        let mut x: Vec<u64> = v.row_hash.iter().copied().filter(|&h| h != 0).collect();
        x.sort_unstable();
        x
    };
    similarity(&bag(a), &bag(b), |&h| h)
}

/// Below this many cells (both workbooks), sheets are compared on the calling thread.
const PARALLEL_CELLS: usize = 20_000;

/// `f(0)..f(n)` in order, each on a thread of its own if `parallel`.
fn each<T: Send>(parallel: bool, n: usize, f: &(dyn Fn(usize) -> Option<T> + Sync)) -> Vec<Option<T>> {
    if !parallel {
        return (0..n).map(f).collect();
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..n).map(|j| scope.spawn(move || f(j))).collect();
        handles.into_iter().map(|h| h.join().ok().flatten()).collect()
    })
}

pub fn diff(wa: &Workbook, wb: &Workbook, old_label: &str, new_label: &str, opt: &Options) -> WorkbookDiff {
    let (old_sheets, new_sheets) = (&wa.sheets, &wb.sheets);

    // Pair sheets: by name first, then renamed sheets by content similarity.
    let mut pair_of_new: Vec<Option<usize>> = new_sheets.iter().map(|n| old_sheets.iter().position(|o| o.name == n.name)).collect();
    let mut old_free: Vec<usize> = (0..old_sheets.len()).filter(|i| !pair_of_new.contains(&Some(*i))).collect();
    let new_free: Vec<usize> = (0..new_sheets.len()).filter(|j| pair_of_new[*j].is_none()).collect();
    let mut renamed: Vec<usize> = Vec::new();
    if !old_free.is_empty() && !new_free.is_empty() {
        let mut ov: Vec<View> = old_free.iter().map(|&i| View::new(&old_sheets[i])).collect();
        for &j in &new_free {
            let nv = View::new(&new_sheets[j]);
            let best = ov.iter().map(|v| sheet_similarity(v, &nv)).enumerate().max_by(|x, y| x.1.total_cmp(&y.1));
            if let Some((k, sim)) = best
                && sim >= 0.5
            {
                ov.remove(k);
                pair_of_new[j] = Some(old_free.remove(k));
                renamed.push(j);
            }
        }
    }

    // --sheet matches a pair by either its old or its new name.
    let wanted = |names: &[&str]| opt.sheets.is_empty() || names.iter().any(|n| opt.sheets.iter().any(|s| s == n));

    // Phase 1: line up every pair (in parallel). All pairs are needed, even
    // filtered-out ones: formulas elsewhere may point into them.
    // Small workbooks are done before a thread could even start.
    let parallel = new_sheets.len() > 1 && old_sheets.iter().chain(new_sheets).map(|s| s.cells.len()).sum::<usize>() >= PARALLEL_CELLS;
    let prepared: Vec<Option<Prepared>> = each(parallel, new_sheets.len(), &|j| {
        let (old, new) = (&old_sheets[pair_of_new[j]?], &new_sheets[j]);
        let (va, vb) = (View::new(old), View::new(new));
        let maps = build_maps(&va, &vb, opt.align);
        Some(Prepared { old, new, va, vb, maps })
    });
    let shifts = Shifts {
        by_sheet: prepared.iter().flatten().map(|p| (p.old.name.to_lowercase(), &p.maps)).collect(),
        none: prepared.iter().flatten().all(|p| p.maps.identity),
    };

    // Phase 2: compare (in parallel).
    let sheet_diffs: Vec<Option<SheetDiff>> = each(parallel, new_sheets.len(), &|j| {
        let (ns, p) = (&new_sheets[j], prepared[j].as_ref());
        match p {
            _ if !wanted(&[&ns.name, p.map_or("", |p| &p.old.name)]) => None,
            Some(p) => Some(diff_sheet(p, wa, wb, &shifts, opt)),
            None => Some(whole_sheet(ns, wb, SheetStatus::Added, opt)),
        }
    });

    let mut sheets: Vec<SheetDiff> = Vec::new();
    for (j, d) in sheet_diffs.into_iter().enumerate() {
        let Some(mut d) = d else { continue };
        if renamed.contains(&j) {
            d.status = SheetStatus::Renamed;
            d.old_name = pair_of_new[j].map(|i| old_sheets[i].name.clone());
        }
        if !d.is_empty() {
            sheets.push(d);
        }
    }
    for &i in &old_free {
        if wanted(&[&old_sheets[i].name]) {
            sheets.push(whole_sheet(&old_sheets[i], wa, SheetStatus::Removed, opt));
        }
    }

    // Workbook-level changes
    let mut workbook = Vec::new();
    if opt.layout {
        // The order of the (wanted) sheets that both workbooks have.
        let common = |these: &[Sheet], those: &[Sheet]| -> Vec<String> {
            let names = these.iter().map(|s| &s.name).filter(|n| wanted(&[n]) && those.iter().any(|s| s.name == **n));
            names.cloned().collect()
        };
        let (common_old, common_new) = (common(old_sheets, new_sheets), common(new_sheets, old_sheets));
        if common_old != common_new {
            scalar("sheet order", Some(common_old.join(", ")), Some(common_new.join(", ")), &mut workbook);
        }
        if opt.sheets.is_empty() {
            if wa.date1904 != wb.date1904 && !wa.sheets.is_empty() && !wb.sheets.is_empty() {
                let name = |d: bool| Some(if d { "1904" } else { "1900" }.to_string());
                let mut c = Change { what: "date system".into(), old: name(wa.date1904), new: name(wb.date1904), ..Default::default() };
                c.note = Some("every date in the workbook shifts by four years".into());
                workbook.push(c);
            }
            // Names that followed their cells through an insertion are unchanged.
            let names_old: Keyed =
                wa.defined_names.iter().map(|(k, v)| (k.clone(), shifts.adjust(None, v).unwrap_or_else(|| v.clone()))).collect();
            keyed("defined name", &names_old, &Keyed::new(), &wb.defined_names, &mut workbook);
            // Embedded objects are compared by content, not by path: tools renumber them freely.
            // Per kind and content: how many more copies the old workbook holds than the new one.
            let mut surplus: BTreeMap<(&str, u64, u64), isize> = BTreeMap::new();
            for (w, sign) in [(wa, 1), (wb, -1)] {
                for (path, (hash, size)) in &w.parts {
                    let kind = match path.split('/').next() {
                        Some("media") => "image",
                        Some("charts") => "chart",
                        Some("drawings") => "drawing",
                        _ => "embedded object",
                    };
                    *surplus.entry((kind, *hash, *size)).or_default() += sign;
                }
            }
            for kind in ["chart", "drawing", "embedded object", "image"] {
                let count = |sign: isize| surplus.iter().filter(|(k, _)| k.0 == kind).map(|(_, n)| (n * sign).max(0) as usize).sum();
                let plural = |n: usize| format!("{n} {kind}{}", if n == 1 { "" } else { "s" });
                let change = match (count(1), count(-1)) {
                    (0, 0) => continue,
                    (gone, 0) => Change { kind: Kind::Removed, key: plural(gone), ..Default::default() },
                    (0, came) => Change { kind: Kind::Added, key: plural(came), ..Default::default() },
                    (gone, came) => {
                        Change { old: Some(plural(gone)), new: Some(format!("{} (content changed)", plural(came))), ..Default::default() }
                    }
                };
                workbook.push(Change { what: kind.into(), ..change });
            }
        }
    }

    let mut s = Summary { workbook_changes: workbook.len(), ..Default::default() };
    for d in &sheets {
        match d.status {
            SheetStatus::Added => s.sheets_added += 1,
            SheetStatus::Removed => s.sheets_removed += 1,
            SheetStatus::Renamed => s.sheets_renamed += 1,
            SheetStatus::Modified => s.sheets_modified += 1,
        }
        for c in &d.cells {
            match c.kind {
                Kind::Added => s.cells_added += 1,
                Kind::Removed => s.cells_removed += 1,
                Kind::Modified => s.cells_modified += 1,
            }
        }
        // Cells inside inserted/deleted rows and columns (and whole sheets) count too.
        for l in &d.lines {
            match l.kind {
                Kind::Removed => s.cells_removed += l.cells.len(),
                _ => s.cells_added += l.cells.len(),
            }
        }
        s.rows_inserted += d.moved[0];
        s.rows_deleted += d.moved[1];
        s.cols_inserted += d.moved[2];
        s.cols_deleted += d.moved[3];
        s.style_cells += d.styles.iter().map(|x| x.cells).sum::<usize>();
        s.layout_changes += d.layout.len();
    }

    WorkbookDiff {
        old: old_label.to_string(),
        new: new_label.to_string(),
        identical: sheets.is_empty() && workbook.is_empty(),
        summary: s,
        workbook,
        sheets,
    }
}
