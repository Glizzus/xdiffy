//! Workbook diff engine. Produces a frontend-neutral `WorkbookDiff`.

pub mod doc;

use crate::a1::{MAX_COL, MAX_ROW, Range, cell_name, coalesce, col_name, runs};
use crate::align::{Alignment, align};
use crate::formula;
use crate::model::{Cell, Sheet, Value, Workbook, cell_literal, dim_str, quote};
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

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SheetStatus {
    Added,
    Removed,
    Renamed,
    Modified,
}

#[derive(Serialize, Debug, Clone)]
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

#[derive(Serialize, Debug, Clone)]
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
}

impl SheetDiff {
    fn new(name: &str, status: SheetStatus) -> Self {
        SheetDiff {
            name: name.to_string(),
            old_name: None,
            status,
            rows_inserted: vec![],
            rows_deleted: vec![],
            cols_inserted: vec![],
            cols_deleted: vec![],
            lines: vec![],
            cells: vec![],
            styles: vec![],
            layout: vec![],
        }
    }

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

fn bag_similarity(a: &[u64], b: &[u64]) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (mut i, mut j, mut common) = (0, 0, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                common += 1;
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
    fn na(&self) -> u32 {
        self.fwd.len() as u32 - 1
    }
    fn nb(&self) -> u32 {
        self.back.len() as u32 - 1
    }
    /// old index -> new index. Beyond the aligned extent, indices shift rigidly.
    fn to_new(&self, i: u32) -> Option<u32> {
        if i <= self.na() { Some(self.fwd[i as usize]).filter(|&v| v != 0) } else { Some(i - self.na() + self.nb()) }
    }
    fn to_old(&self, j: u32) -> Option<u32> {
        if j <= self.nb() { Some(self.back[j as usize]).filter(|&v| v != 0) } else { Some(j - self.nb() + self.na()) }
    }
    fn deleted(&self) -> Vec<u32> {
        (1..=self.na()).filter(|&i| self.fwd[i as usize] == 0).collect()
    }
    fn inserted(&self) -> Vec<u32> {
        (1..=self.nb()).filter(|&j| self.back[j as usize] == 0).collect()
    }
    /// Map an inclusive old span to the new axis; None if nothing survives.
    fn span(&self, lo: u32, hi: u32, max: u32) -> Option<(u32, u32)> {
        if lo == 1 && hi >= max {
            return Some((lo, hi));
        }
        let mut a = lo;
        let start = loop {
            if a > hi {
                return None;
            }
            if let Some(v) = self.to_new(a) {
                break v;
            }
            a += 1;
        };
        let mut z = hi;
        let end = loop {
            if let Some(v) = self.to_new(z) {
                break v;
            }
            z -= 1; // terminates: `a` maps and a <= z
        };
        Some((start.min(max), end.min(max)))
    }
}

struct Maps {
    rows: AxisMap,
    cols: AxisMap,
    /// No row or column was inserted or deleted.
    identity: bool,
}

fn make_maps(rows: AxisMap, cols: AxisMap) -> Maps {
    let same =
        |m: &AxisMap| m.fwd.iter().enumerate().all(|(i, &v)| v as usize == i) && m.back.iter().enumerate().all(|(i, &v)| v as usize == i);
    let identity = same(&rows) && same(&cols);
    Maps { rows, cols, identity }
}

impl Maps {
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
        return make_maps(AxisMap::from(&Alignment::identity(r, r)), AxisMap::from(&Alignment::identity(c, c)));
    }
    let row_al = align(&va.row_hash, &vb.row_hash, Some((&va.row_key, &vb.row_key)), &|i, j| {
        // A blank row may become a filled one (a cell typed into it), but two
        // rows that both have content are the better pair.
        if va.row_hash[i] == 0 || vb.row_hash[j] == 0 {
            return Some(0.02);
        }
        Some(0.05 + bag_similarity(&va.row_bag(i), &vb.row_bag(j)))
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
    let col_al = if anchors.is_empty() {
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
            let (mut p, mut q, mut common) = (0, 0, 0usize);
            while p < x.len() && q < y.len() {
                match x[p].0.cmp(&y[q].0) {
                    std::cmp::Ordering::Less => p += 1,
                    std::cmp::Ordering::Greater => q += 1,
                    std::cmp::Ordering::Equal => {
                        common += (x[p].1 == y[q].1) as usize;
                        p += 1;
                        q += 1;
                    }
                }
            }
            Some(0.01 + common as f32 / x.len().max(y.len()) as f32)
        })
    };
    // A stray cell past the old extent reads better as "cell added" than as
    // "row/column inserted": drop trailing unmatched lines that are nearly empty.
    let mut row_al = row_al;
    let mut col_al = col_al;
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
    make_maps(AxisMap::from(&row_al), AxisMap::from(&col_al))
}

fn collapse_rows(v: &[u32]) -> Vec<String> {
    runs(v).into_iter().map(|(a, b)| if a == b { a.to_string() } else { format!("{a}-{b}") }).collect()
}

fn collapse_cols(v: &[u32]) -> Vec<String> {
    runs(v).into_iter().map(|(a, b)| if a == b { col_name(a) } else { format!("{}:{}", col_name(a), col_name(b)) }).collect()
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
        .map(|(k, cells)| Line {
            kind,
            axis: if by_col { "column" } else { "row" },
            label: if by_col { col_name(k) } else { k.to_string() },
            cells,
        })
        .collect()
}

fn whole_sheet(s: &Sheet, wb: &Workbook, status: SheetStatus, opt: &Options) -> SheetDiff {
    let mut d = SheetDiff::new(&s.name, status);
    let kind = if status == SheetStatus::Added { Kind::Added } else { Kind::Removed };
    let cells: Vec<&Cell> = s.cells.iter().collect();
    d.lines = lines_of(&cells, wb, kind, false, opt);
    d
}

/// One distinct set of property changes and the cells it applies to.
type StyleGroup = (Vec<PropChange>, Vec<(u32, u32)>);

/// Old style, new style, old rich-text hash, new rich-text hash.
type StylePair = (u32, u32, u32, u32);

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
        if forward { axis_map.to_new(i) } else { axis_map.to_old(i) }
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

fn diff_sheet(p: &Prepared, wa: &Workbook, wb: &Workbook, shifts: &Shifts, opt: &Options) -> SheetDiff {
    let (a, b, va, vb, maps) = (p.old, p.new, &p.va, &p.vb, &p.maps);
    let mut d = SheetDiff::new(&b.name, SheetStatus::Modified);

    let (rows_del, rows_ins) = (maps.rows.deleted(), maps.rows.inserted());
    let (cols_del, cols_ins) = (maps.cols.deleted(), maps.cols.inserted());
    d.rows_deleted = collapse_rows(&rows_del);
    d.rows_inserted = collapse_rows(&rows_ins);
    d.cols_deleted = collapse_cols(&cols_del);
    d.cols_inserted = collapse_cols(&cols_ins);

    let mut styles = StyleGroups { last: None, cache: HashMap::new(), index: HashMap::new(), groups: Vec::new() };
    let (mut del_row_cells, mut del_col_cells): (Vec<&Cell>, Vec<&Cell>) = (vec![], vec![]);
    let (mut ins_row_cells, mut ins_col_cells): (Vec<&Cell>, Vec<&Cell>) = (vec![], vec![]);

    let (ca, cb) = (&a.cells, &b.cells);
    let (mut i, mut j) = (0usize, 0usize);
    let lit = |c: &Cell, w: &Workbook| cell_literal(c, w, opt.cached_values);
    loop {
        // Next old cell that survives, expressed in new coordinates.
        let ka = loop {
            let Some(c) = ca.get(i) else { break None };
            match (maps.rows.to_new(c.row), maps.cols.to_new(c.col)) {
                (Some(r), Some(col)) => break Some((r, col)),
                (None, _) => del_row_cells.push(c),
                (_, None) => del_col_cells.push(c),
            }
            i += 1;
        };
        let kb = loop {
            let Some(c) = cb.get(j) else { break None };
            match (maps.rows.to_old(c.row), maps.cols.to_old(c.col)) {
                (Some(_), Some(_)) => break Some((c.row, c.col)),
                (None, _) => ins_row_cells.push(c),
                (_, None) => ins_col_cells.push(c),
            }
            j += 1;
        };
        match (ka, kb) {
            (None, None) => break,
            (Some(x), Some(y)) if x == y => {
                let (oc, nc) = (&ca[i], &cb[j]);
                let moved = (oc.row, oc.col) != x;
                let same_content = match (&oc.formula, &nc.formula) {
                    // Formulas are equal when the old one, adjusted for inserted/deleted
                    // rows and columns the way a spreadsheet app would, gives the new one.
                    (Some(fa), Some(fb)) => shifts.same_formula(maps, fa, fb),
                    (None, None) => va.hashes[i] == vb.hashes[j],
                    _ => false,
                };
                let same = same_content && (!opt.cached_values || oc.value == nc.value);
                if !same {
                    let (o, n) = (oc.has_content(), nc.has_content());
                    let stale = oc.formula.is_some() && oc.formula == nc.formula && !same_content;
                    d.cells.push(CellChange {
                        kind: if !o {
                            Kind::Added
                        } else if !n {
                            Kind::Removed
                        } else {
                            Kind::Modified
                        },
                        addr: cell_name(x.0, x.1),
                        old_addr: (moved && o).then(|| cell_name(oc.row, oc.col)),
                        old: o.then(|| lit(oc, wa)),
                        new: n.then(|| lit(nc, wb)),
                        note: stale
                            .then(|| "text unchanged, but its references were not adjusted for the shifted rows/columns".to_string()),
                    });
                }
                if opt.styles {
                    let rich = if same { (oc.rich, nc.rich) } else { (0, 0) };
                    styles.record(wa, wb, oc.style, nc.style, rich, x);
                }
                i += 1;
                j += 1;
            }
            (Some(x), y) if y.is_none_or(|y| x < y) => {
                let oc = &ca[i];
                if oc.has_content() {
                    let moved = (oc.row, oc.col) != x;
                    d.cells.push(CellChange {
                        kind: Kind::Removed,
                        addr: cell_name(x.0, x.1),
                        old_addr: moved.then(|| cell_name(oc.row, oc.col)),
                        old: Some(lit(oc, wa)),
                        new: None,
                        note: None,
                    });
                }
                if opt.styles {
                    styles.record(wa, wb, oc.style, 0, (0, 0), x);
                }
                i += 1;
            }
            (_, Some(y)) => {
                let nc = &cb[j];
                if nc.has_content() {
                    d.cells.push(CellChange {
                        kind: Kind::Added,
                        addr: cell_name(y.0, y.1),
                        old_addr: None,
                        old: None,
                        new: Some(lit(nc, wb)),
                        note: None,
                    });
                }
                if opt.styles {
                    styles.record(wa, wb, 0, nc.style, (0, 0), y);
                }
                j += 1;
            }
            (Some(_), None) => unreachable!(),
        }
    }

    d.lines.extend(lines_of(&del_row_cells, wa, Kind::Removed, false, opt));
    d.lines.extend(lines_of(&ins_row_cells, wb, Kind::Added, false, opt));
    d.lines.extend(lines_of(&del_col_cells, wa, Kind::Removed, true, opt));
    d.lines.extend(lines_of(&ins_col_cells, wb, Kind::Added, true, opt));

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

fn keyed(what: &str, old: &BTreeMap<String, String>, new: &BTreeMap<String, String>, out: &mut Vec<Change>) {
    keyed_shifted(what, old, &BTreeMap::new(), new, out)
}

/// Diff two keyed collections. `old` is keyed in *new* coordinates (already
/// translated through the row/column alignment); `origin` maps those keys back
/// to where the item sat in the old file. An item that kept its literal
/// address while its surrounding content shifted is reported once, as "did
/// not move", rather than as an unrelated removal plus addition.
fn keyed_shifted(
    what: &str,
    old: &BTreeMap<String, String>,
    origin: &BTreeMap<String, String>,
    new: &BTreeMap<String, String>,
    out: &mut Vec<Change>,
) {
    let opt = |s: &String| (!s.is_empty()).then(|| s.clone());
    let mut stale: BTreeSet<&String> = BTreeSet::new();
    for (k, o) in old {
        match new.get(k) {
            None => {
                let orig = origin.get(k).filter(|orig| *orig != k);
                if let Some(orig) = orig.filter(|orig| new.get(*orig) == Some(o) && !old.contains_key(*orig)) {
                    stale.insert(orig);
                    out.push(Change {
                        kind: Kind::Modified,
                        what: what.into(),
                        key: orig.clone(),
                        old: None,
                        new: opt(o),
                        note: Some(format!("did not move with the shifted rows/columns; the cells it covered are now at {k}")),
                    });
                } else {
                    out.push(Change { kind: Kind::Removed, what: what.into(), key: k.clone(), old: opt(o), new: None, note: None });
                }
            }
            Some(n) if n != o => out.push(Change {
                kind: Kind::Modified,
                what: what.into(),
                key: k.clone(),
                old: Some(o.clone()),
                new: Some(n.clone()),
                note: None,
            }),
            _ => {}
        }
    }
    for (k, n) in new {
        if !old.contains_key(k) && !stale.contains(k) {
            out.push(Change { kind: Kind::Added, what: what.into(), key: k.clone(), old: None, new: opt(n), note: None });
        }
    }
}

fn scalar(what: &str, old: Option<String>, new: Option<String>, out: &mut Vec<Change>) {
    if old == new {
        return;
    }
    let kind = match (&old, &new) {
        (None, _) => Kind::Added,
        (_, None) => Kind::Removed,
        _ => Kind::Modified,
    };
    out.push(Change { kind, what: what.into(), key: String::new(), old, new, note: None });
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
    fn set(&mut self, index: u32, value: u32) {
        self.at.push((index, value));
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
fn axis_props(what: &str, old: &AxisProps, new: &AxisProps, default: &str, label: &dyn Fn(u32, u32) -> String, out: &mut Vec<Change>) {
    let mut run: Option<(u32, u32, &str, &str)> = None;
    let mut flush = |run: &mut Option<(u32, u32, &str, &str)>| {
        if let Some((a, b, o, n)) = run.take() {
            out.push(Change {
                kind: Kind::Modified,
                what: what.into(),
                key: label(a, b),
                old: Some(o.to_string()),
                new: Some(n.to_string()),
                note: None,
            });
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

    // Column widths / hidden columns
    let cols = |s: &Sheet, old_side: bool| -> (AxisProps, AxisProps) {
        let (mut w, mut h) = (AxisProps::default(), AxisProps::default());
        let hidden = h.value("hidden".to_string());
        for span in &s.cols {
            let width = span.width.map(|x| w.value(dim_str(x)));
            for c in span.min..=span.max.min(MAX_COL) {
                let key = if old_side {
                    match maps.cols.to_new(c) {
                        Some(k) if k <= MAX_COL => k,
                        _ => continue,
                    }
                } else {
                    if maps.cols.to_old(c).is_none() {
                        continue;
                    }
                    c
                };
                if let Some(width) = width {
                    w.set(key, width);
                }
                if span.hidden {
                    h.set(key, hidden);
                }
            }
        }
        (w.finish(), h.finish())
    };
    let ((wa, ha), (wb, hb)) = (cols(a, true), cols(b, false));
    let col_label = |x: u32, y: u32| if x == y { col_name(x) } else { format!("{}:{}", col_name(x), col_name(y)) };
    axis_props("column width", &wa, &wb, "default", &col_label, out);
    axis_props("column visibility", &ha, &hb, "visible", &col_label, out);

    let rows = |s: &Sheet, old_side: bool| -> (AxisProps, AxisProps) {
        let (mut ht, mut h) = (AxisProps::default(), AxisProps::default());
        let hidden = h.value("hidden".to_string());
        for (&r, p) in &s.rows {
            let key = if old_side {
                match maps.rows.to_new(r) {
                    Some(k) => k,
                    None => continue,
                }
            } else {
                if maps.rows.to_old(r).is_none() {
                    continue;
                }
                r
            };
            if let Some(x) = p.height {
                let v = ht.value(dim_str(x));
                ht.set(key, v);
            }
            if p.hidden {
                h.set(key, hidden);
            }
        }
        (ht.finish(), h.finish())
    };
    let ((hta, hda), (htb, hdb)) = (rows(a, true), rows(b, false));
    let row_label = |x: u32, y: u32| if x == y { x.to_string() } else { format!("{x}-{y}") };
    axis_props("row height", &hta, &htb, "default", &row_label, out);
    axis_props("row visibility", &hda, &hdb, "visible", &row_label, out);

    // Keyed collections. Old keys are translated into new coordinates first, so
    // an inserted row does not make every merge below it look changed.
    type Keyed = BTreeMap<String, String>;
    let translate = |items: Vec<(String, Option<String>, String)>| -> (Keyed, Keyed) {
        let (mut vals, mut origin): (BTreeMap<String, Vec<String>>, Keyed) = (BTreeMap::new(), BTreeMap::new());
        for (orig, mapped, value) in items {
            let Some(k) = mapped else { continue };
            origin.insert(k.clone(), orig);
            vals.entry(k).or_default().push(value);
        }
        (vals.into_iter().map(|(k, v)| (k, v.join("; "))).collect(), origin)
    };
    let plain = |items: Vec<(String, String)>| -> Keyed {
        let mut vals: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (k, v) in items {
            vals.entry(k).or_default().push(v);
        }
        vals.into_iter().map(|(k, v)| (k, v.join("; "))).collect()
    };
    let map_range = |r: Range| maps.range(r).map(|r| r.to_string());

    let (o, origin) = translate(a.merges.iter().map(|r| (r.to_string(), map_range(*r), String::new())).collect());
    keyed_shifted("merge", &o, &origin, &plain(b.merges.iter().map(|r| (r.to_string(), String::new())).collect()), out);

    // Formulas inside rules shift with their rows/columns like any other formula.
    let adjusted = |r: &crate::model::Rule| -> String {
        let formulas: Vec<String> = r.formulas.iter().map(|f| shifts.adjust(Some(maps), f).unwrap_or_else(|| f.clone())).collect();
        r.describe_with(&formulas)
    };
    let rules_old = |rules: &[crate::model::Rule]| rules.iter().map(|r| (r.sqref.clone(), maps.sqref(&r.sqref), adjusted(r))).collect();
    let rules_new = |rules: &[crate::model::Rule]| rules.iter().map(|r| (r.sqref.clone(), r.describe())).collect();
    let (o, origin) = translate(rules_old(&a.cond_formats));
    keyed_shifted("conditional format", &o, &origin, &plain(rules_new(&b.cond_formats)), out);

    let (o, origin) = translate(rules_old(&a.validations));
    keyed_shifted("validation", &o, &origin, &plain(rules_new(&b.validations)), out);

    let (o, origin) = translate(a.hyperlinks.iter().map(|(r, t)| (r.to_string(), map_range(*r), t.clone())).collect());
    keyed_shifted("hyperlink", &o, &origin, &plain(b.hyperlinks.iter().map(|(r, t)| (r.to_string(), t.clone())).collect()), out);

    let (o, origin) =
        translate(a.comments.iter().map(|(p, t)| (cell_name(p.0, p.1), map_range(Range::cell(p.0, p.1)), quote(t))).collect());
    keyed_shifted("comment", &o, &origin, &plain(b.comments.iter().map(|(p, t)| (cell_name(p.0, p.1), quote(t))).collect()), out);

    let tables_a: Keyed = a.tables.iter().map(|(n, r)| (n.clone(), map_range(*r).unwrap_or_default())).collect();
    let tables_b: Keyed = b.tables.iter().map(|(n, r)| (n.clone(), r.to_string())).collect();
    keyed("table", &tables_a, &tables_b, out);
}

fn sheet_similarity(a: &View, b: &View) -> f32 {
    let bag = |v: &View| {
        let mut x: Vec<u64> = v.row_hash.iter().copied().filter(|&h| h != 0).collect();
        x.sort_unstable();
        x
    };
    let (x, y) = (bag(a), bag(b));
    bag_similarity(&x, &y)
}

/// Below this many cells (both workbooks), sheets are compared on the calling thread.
const PARALLEL_CELLS: usize = 20_000;

pub fn diff(wa: &Workbook, wb: &Workbook, old_label: &str, new_label: &str, opt: &Options) -> WorkbookDiff {
    let (old_sheets, new_sheets): (Vec<&Sheet>, Vec<&Sheet>) = (wa.sheets.iter().collect(), wb.sheets.iter().collect());

    // Pair sheets: by name first, then renamed sheets by content similarity.
    let mut pair_of_new: Vec<Option<usize>> = new_sheets.iter().map(|n| old_sheets.iter().position(|o| o.name == n.name)).collect();
    let mut old_free: Vec<usize> = (0..old_sheets.len()).filter(|i| !pair_of_new.contains(&Some(*i))).collect();
    let new_free: Vec<usize> = (0..new_sheets.len()).filter(|j| pair_of_new[*j].is_none()).collect();
    let mut renamed: Vec<usize> = Vec::new();
    if !old_free.is_empty() && !new_free.is_empty() {
        let ov: Vec<View> = old_free.iter().map(|&i| View::new(old_sheets[i])).collect();
        for &j in &new_free {
            let nv = View::new(new_sheets[j]);
            let best = ov
                .iter()
                .enumerate()
                .filter(|(k, _)| old_free[*k] != usize::MAX)
                .map(|(k, v)| (k, sheet_similarity(v, &nv)))
                .max_by(|x, y| x.1.total_cmp(&y.1));
            if let Some((k, sim)) = best
                && sim >= 0.5
            {
                pair_of_new[j] = Some(old_free[k]);
                old_free[k] = usize::MAX;
                renamed.push(j);
            }
        }
    }
    old_free.retain(|&i| i != usize::MAX);

    // --sheet matches a pair by either its old or its new name.
    let wanted = |names: &[&str]| opt.sheets.is_empty() || names.iter().any(|n| opt.sheets.iter().any(|s| s == n));

    // Phase 1: line up every pair (in parallel). All pairs are needed, even
    // filtered-out ones: formulas elsewhere may point into them.
    // Small workbooks are done before a thread could even start.
    let parallel = new_sheets.len() > 1 && wa.sheets.iter().chain(&wb.sheets).map(|s| s.cells.len()).sum::<usize>() >= PARALLEL_CELLS;
    let prepare = |j: usize| -> Option<Prepared> {
        let ns = new_sheets[j];
        pair_of_new[j].map(|i| old_sheets[i]).map(|os| {
            let (va, vb) = (View::new(os), View::new(ns));
            let maps = build_maps(&va, &vb, opt.align);
            Prepared { old: os, new: ns, va, vb, maps }
        })
    };
    let prepare = &prepare;
    let prepared: Vec<Option<Prepared>> = if parallel {
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..new_sheets.len()).map(|j| scope.spawn(move || prepare(j))).collect();
            handles.into_iter().map(|h| h.join().ok().flatten()).collect()
        })
    } else {
        (0..new_sheets.len()).map(prepare).collect()
    };
    let shifts = Shifts {
        by_sheet: prepared.iter().flatten().map(|p| (p.old.name.to_lowercase(), &p.maps)).collect(),
        none: prepared.iter().flatten().all(|p| p.maps.identity),
    };

    // Phase 2: compare (in parallel).
    let shifts_ref = &shifts;
    let compare = |j: usize, ns: &Sheet| -> Option<SheetDiff> {
        let p = prepared[j].as_ref();
        match p {
            _ if !wanted(&[ns.name.as_str(), p.map(|p| p.old.name.as_str()).unwrap_or("")]) => None,
            Some(p) => Some(diff_sheet(p, wa, wb, shifts_ref, opt)),
            None => Some(whole_sheet(ns, wb, SheetStatus::Added, opt)),
        }
    };
    let compare = &compare;
    let mut sheet_diffs: Vec<Option<SheetDiff>> = if parallel {
        std::thread::scope(|scope| {
            let handles: Vec<_> = new_sheets.iter().enumerate().map(|(j, &ns)| scope.spawn(move || compare(j, ns))).collect();
            handles.into_iter().map(|h| h.join().ok().flatten()).collect()
        })
    } else {
        new_sheets.iter().enumerate().map(|(j, &ns)| compare(j, ns)).collect()
    };

    let mut sheets: Vec<SheetDiff> = Vec::new();
    for (j, d) in sheet_diffs.iter_mut().enumerate() {
        let Some(mut d) = d.take() else { continue };
        if renamed.contains(&j) {
            d.status = SheetStatus::Renamed;
            d.old_name = pair_of_new[j].map(|i| old_sheets[i].name.clone());
        }
        if !d.is_empty() {
            sheets.push(d);
        }
    }
    for &i in &old_free {
        if wanted(&[old_sheets[i].name.as_str()]) {
            sheets.push(whole_sheet(old_sheets[i], wa, SheetStatus::Removed, opt));
        }
    }
    let old_sheets: Vec<&Sheet> = old_sheets.into_iter().filter(|s| wanted(&[s.name.as_str()])).collect();
    let new_sheets: Vec<&Sheet> = new_sheets.into_iter().filter(|s| wanted(&[s.name.as_str()])).collect();

    // Workbook-level changes
    let mut workbook = Vec::new();
    if opt.layout {
        let common_old: Vec<&str> =
            old_sheets.iter().map(|s| s.name.as_str()).filter(|n| new_sheets.iter().any(|s| s.name == *n)).collect();
        let common_new: Vec<&str> =
            new_sheets.iter().map(|s| s.name.as_str()).filter(|n| old_sheets.iter().any(|s| s.name == *n)).collect();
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
            let names_old: BTreeMap<String, String> =
                wa.defined_names.iter().map(|(k, v)| (k.clone(), shifts.adjust(None, v).unwrap_or_else(|| v.clone()))).collect();
            keyed("defined name", &names_old, &wb.defined_names, &mut workbook);
            // Embedded objects are compared by content, not by path: tools renumber them freely.
            let bag = |w: &Workbook| -> BTreeMap<(String, u64, u64), usize> {
                let mut m = BTreeMap::new();
                for (path, (hash, size)) in &w.parts {
                    let kind = match path.split('/').next() {
                        Some("media") => "image",
                        Some("charts") => "chart",
                        Some("drawings") => "drawing",
                        _ => "embedded object",
                    };
                    *m.entry((kind.to_string(), *hash, *size)).or_insert(0) += 1;
                }
                m
            };
            let (pa, pb) = (bag(wa), bag(wb));
            let mut delta: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
            for (k, n) in &pa {
                let other = pb.get(k).copied().unwrap_or(0);
                delta.entry(&k.0).or_default().0 += n.saturating_sub(other);
            }
            for (k, n) in &pb {
                let other = pa.get(k).copied().unwrap_or(0);
                delta.entry(&k.0).or_default().1 += n.saturating_sub(other);
            }
            for (kind, (gone, came)) in delta {
                let plural = |n: usize| format!("{n} {kind}{}", if n == 1 { "" } else { "s" });
                match (gone, came) {
                    (0, 0) => {}
                    (g, 0) => {
                        workbook.push(Change { kind: Kind::Removed, what: kind.into(), key: plural(g), old: None, new: None, note: None })
                    }
                    (0, c) => {
                        workbook.push(Change { kind: Kind::Added, what: kind.into(), key: plural(c), old: None, new: None, note: None })
                    }
                    (g, c) => workbook.push(Change {
                        kind: Kind::Modified,
                        what: kind.into(),
                        key: String::new(),
                        old: Some(plural(g)),
                        new: Some(format!("{} (content changed)", plural(c))),
                        note: None,
                    }),
                }
            }
        }
    }

    let mut s = Summary::default();
    let count = |v: &[String]| -> usize {
        v.iter()
            .map(|r| match r.split_once(['-', ':']) {
                Some((a, b)) => match (a.parse::<usize>(), b.parse::<usize>()) {
                    (Ok(a), Ok(b)) => b - a + 1,
                    _ => {
                        let n = |x: &str| Range::parse(&format!("{x}1")).map(|r| r.c1 as usize).unwrap_or(0);
                        n(b) - n(a) + 1
                    }
                },
                None => 1,
            })
            .sum()
    };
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
        s.rows_inserted += count(&d.rows_inserted);
        s.rows_deleted += count(&d.rows_deleted);
        s.cols_inserted += count(&d.cols_inserted);
        s.cols_deleted += count(&d.cols_deleted);
        s.style_cells += d.styles.iter().map(|x| x.cells).sum::<usize>();
        s.layout_changes += d.layout.len();
    }
    s.workbook_changes = workbook.len();

    WorkbookDiff {
        old: old_label.to_string(),
        new: new_label.to_string(),
        identical: sheets.is_empty() && workbook.is_empty(),
        summary: s,
        workbook,
        sheets,
    }
}
