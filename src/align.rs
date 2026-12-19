//! Sequence alignment used to line up rows (and columns) of two sheets, so an
//! inserted row shows up as one insertion rather than a cascade of changes.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Result: for each side, the index of its partner on the other side.
#[derive(Debug, Default, Clone)]
pub struct Alignment {
    pub a_to_b: Vec<Option<usize>>,
    pub b_to_a: Vec<Option<usize>>,
}

impl Alignment {
    pub fn identity(n: usize, m: usize) -> Self {
        let k = n.min(m);
        Alignment { a_to_b: (0..n).map(|i| (i < k).then_some(i)).collect(), b_to_a: (0..m).map(|i| (i < k).then_some(i)).collect() }
    }

    fn link(&mut self, i: usize, j: usize) {
        self.a_to_b[i] = Some(j);
        self.b_to_a[j] = Some(i);
    }
}

/// A stretch `a0..a1` of one side facing `b0..b1` of the other, and whether it may still be split on the loose hashes.
type Gap = (usize, usize, usize, usize, bool);

/// Link the anchor `pairs` found inside `gap` (ascending, relative to its start) and queue the gaps left between them.
fn anchor(out: &mut Alignment, queue: &mut Vec<Gap>, (a0, a1, b0, b1, may_split): Gap, pairs: Vec<(usize, usize)>) {
    let (mut ai, mut bi) = (a0, b0);
    for (x, y) in pairs.into_iter().map(|(x, y)| (x + a0, y + b0)).chain([(a1, b1)]) {
        if x > ai && y > bi {
            queue.push((ai, x, bi, y, may_split));
        }
        if x < a1 {
            out.link(x, y);
        }
        (ai, bi) = (x + 1, y + 1);
    }
}

const MAX_D: usize = 2000;
const MAX_DP_CELLS: usize = 250_000;

/// Myers O(ND) diff over hash sequences. `None` if the edit distance exceeds the cap.
///
/// Items that occur on one side only can never be matched, and every one of
/// them costs exactly one edit. They are dropped before the search (which is
/// quadratic in the edit distance) and the cap is lowered by their number.
fn myers(a: &[u64], b: &[u64]) -> Option<Vec<(usize, usize)>> {
    if a.is_empty() || b.is_empty() {
        return Some(Vec::new());
    }
    if a.len() + b.len() < 32 {
        return myers_capped(a, b, MAX_D);
    }
    let mut seen: HashMap<u64, u8, BuildHasherDefault<Passthrough>> =
        HashMap::with_capacity_and_hasher(a.len() + b.len(), Default::default());
    for &x in a {
        seen.insert(x, 1);
    }
    for &y in b {
        if let Some(s) = seen.get_mut(&y) {
            *s = 3;
        }
    }
    let keep = |side: &[u64]| -> (Vec<u64>, Vec<u32>) {
        side.iter().enumerate().filter(|&(_, x)| seen.get(x) == Some(&3)).map(|(i, &x)| (x, i as u32)).unzip()
    };
    let ((fa, ia), (fb, ib)) = (keep(a), keep(b));
    let dropped = a.len() - fa.len() + b.len() - fb.len();
    if dropped == 0 {
        return myers_capped(a, b, MAX_D);
    }
    let cap = MAX_D.checked_sub(dropped)?;
    if fa.is_empty() {
        return Some(Vec::new());
    }
    let pairs = myers_capped(&fa, &fb, cap)?;
    Some(pairs.into_iter().map(|(i, j)| (ia[i] as usize, ib[j] as usize)).collect())
}

/// The hashes being aligned are already well mixed; hashing them again is wasted work.
#[derive(Default)]
struct Passthrough(u64);

impl Hasher for Passthrough {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 << 8) | b as u64;
        }
    }
    fn write_u64(&mut self, x: u64) {
        // Row hashes come from a multiplicative mix whose low bits are weak; fold the high half in.
        self.0 = (x ^ (x >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

/// Both sides non-empty. `None` if more than `cap` edits are needed.
fn myers_capped(a: &[u64], b: &[u64], cap: usize) -> Option<Vec<(usize, usize)>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let max = ((n + m) as usize).min(cap) as isize;
    let off = max + 1;
    let mut v = vec![0i32; (2 * max + 3) as usize];
    // Snapshot of `v[-d..=d]` before round d, all rounds back to back: round d starts at d*d.
    let mut trace: Vec<i32> = Vec::new();
    let mut found = None;
    'outer: for d in 0..=max {
        trace.extend_from_slice(&v[(off - d) as usize..=(off + d) as usize]);
        let mut k = -d;
        while k <= d {
            let mut x = if k == -d || (k != d && v[(off + k - 1) as usize] < v[(off + k + 1) as usize]) {
                v[(off + k + 1) as usize]
            } else {
                v[(off + k - 1) as usize] + 1
            } as isize;
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[(off + k) as usize] = x as i32;
            if x >= n && y >= m {
                found = Some(d);
                break 'outer;
            }
            k += 2;
        }
    }
    let d_final = found?;
    let mut pairs = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (1..=d_final).rev() {
        let snap = &trace[(d * d) as usize..];
        let get = |k: isize| snap[(k + d) as usize] as isize;
        let k = x - y;
        let prev_k = if k == -d || (k != d && get(k - 1) < get(k + 1)) { k + 1 } else { k - 1 };
        let prev_x = get(prev_k);
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            pairs.push(((x - 1) as usize, (y - 1) as usize));
            x -= 1;
            y -= 1;
        }
        x = prev_x;
        y = prev_y;
    }
    while x > 0 && y > 0 {
        pairs.push(((x - 1) as usize, (y - 1) as usize));
        x -= 1;
        y -= 1;
    }
    pairs.reverse();
    Some(pairs)
}

/// Align two hash sequences.
///
/// Equal hashes anchor the alignment. Inside each gap between anchors, items
/// are paired by `pair_score(i, j)` (higher is better, `None` forbids the
/// pair); unpaired items are insertions/deletions.
///
/// `loose` is an optional second, more forgiving pair of hash sequences (same
/// lengths) tried when the strict ones are too different to anchor anything.
pub fn align(a: &[u64], b: &[u64], loose: Option<(&[u64], &[u64])>, pair_score: &dyn Fn(usize, usize) -> Option<f32>) -> Alignment {
    let (n, m) = (a.len(), b.len());
    let mut out = Alignment { a_to_b: vec![None; n], b_to_a: vec![None; m] };

    let mut pre = 0;
    while pre < n && pre < m && a[pre] == b[pre] {
        out.link(pre, pre);
        pre += 1;
    }
    let mut suf = 0;
    while suf < n - pre && suf < m - pre && a[n - 1 - suf] == b[m - 1 - suf] {
        suf += 1;
        out.link(n - suf, m - suf);
    }

    // If the sequences are too different, the whole middle becomes one gap.
    let anchors = myers(&a[pre..n - suf], &b[pre..m - suf]).or_else(|| {
        let (la, lb) = loose?;
        myers(&la[pre..n - suf], &lb[pre..m - suf])
    });
    let mut queue: Vec<Gap> = Vec::new();
    anchor(&mut out, &mut queue, (pre, n - suf, pre, m - suf, true), anchors.unwrap_or_default());

    while let Some((a0, a1, b0, b1, may_split)) = queue.pop() {
        let (d, i) = (a1 - a0, b1 - b0);
        if d * i > MAX_DP_CELLS {
            // A gap too large for the pairing DP is first split on the loose hashes
            // (e.g. row labels); only if that finds nothing is it paired by position.
            let split = loose.filter(|_| may_split).and_then(|(la, lb)| myers(&la[a0..a1], &lb[b0..b1])).filter(|p| !p.is_empty());
            match split {
                Some(pairs) => anchor(&mut out, &mut queue, (a0, a1, b0, b1, false), pairs),
                None => (0..d.min(i)).for_each(|k| out.link(a0 + k, b0 + k)),
            }
            continue;
        }
        // DP maximising total pair score.
        let w = i + 1;
        let mut score = vec![0f32; (d + 1) * w];
        let mut choice = vec![0u8; (d + 1) * w];
        for x in 1..=d {
            for y in 1..=i {
                let mut best = score[(x - 1) * w + y];
                let mut ch = 1u8; // skip a
                if score[x * w + y - 1] > best {
                    best = score[x * w + y - 1];
                    ch = 2; // skip b
                }
                if let Some(s) = pair_score(a0 + x - 1, b0 + y - 1) {
                    let cand = score[(x - 1) * w + y - 1] + s;
                    if cand > best {
                        best = cand;
                        ch = 3;
                    }
                }
                score[x * w + y] = best;
                choice[x * w + y] = ch;
            }
        }
        let (mut x, mut y) = (d, i);
        while x > 0 && y > 0 {
            match choice[x * w + y] {
                3 => {
                    out.link(a0 + x - 1, b0 + y - 1);
                    x -= 1;
                    y -= 1;
                }
                2 => y -= 1,
                _ => x -= 1,
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(a: &[u64], b: &[u64]) -> Alignment {
        align(a, b, None, &|_, _| Some(0.1))
    }

    #[test]
    fn insertion_in_middle() {
        let al = run(&[1, 2, 3, 4], &[1, 2, 9, 3, 4]);
        assert_eq!(al.a_to_b, [Some(0), Some(1), Some(3), Some(4)]);
        assert_eq!(al.b_to_a[2], None);
    }

    #[test]
    fn deletion_and_modification() {
        let al = run(&[1, 2, 3, 4, 5], &[1, 7, 4, 5]);
        // 2,3 vs 7: one pairs (modified), one is deleted
        assert_eq!(al.a_to_b.iter().filter(|x| x.is_none()).count(), 1);
        assert_eq!(al.a_to_b[3], Some(2));
    }

    #[test]
    fn totally_different() {
        let a: Vec<u64> = (0..5000).collect();
        let b: Vec<u64> = (10_000..15_000).collect();
        let al = run(&a, &b);
        assert_eq!(al.a_to_b[4999], Some(4999));
    }

    #[test]
    fn loose_fallback() {
        let a: Vec<u64> = (0..5000).collect();
        let b: Vec<u64> = (10_000..15_001).collect();
        let la: Vec<u64> = (0..5000).collect();
        let mut lb: Vec<u64> = (0..5000).collect();
        lb.insert(2500, 99_999);
        let al = align(&a, &b, Some((&la, &lb)), &|_, _| Some(0.1));
        assert_eq!(al.a_to_b[2499], Some(2499));
        assert_eq!(al.a_to_b[2500], Some(2501));
        assert_eq!(al.b_to_a[2500], None);
    }

    #[test]
    fn huge_gap_splits_on_loose_hashes() {
        // Every row edited (strict hashes all differ) plus one insertion at the top.
        let n = 700u64;
        let a: Vec<u64> = (0..n).collect();
        let b: Vec<u64> = (5000..5000 + n + 1).collect();
        let la: Vec<u64> = (0..n).collect();
        let mut lb: Vec<u64> = vec![99_999];
        lb.extend(0..n);
        let al = align(&a, &b, Some((&la, &lb)), &|_, _| Some(0.1));
        assert_eq!(al.b_to_a[0], None);
        assert_eq!(al.a_to_b[0], Some(1));
        assert_eq!(al.a_to_b[699], Some(700));
    }

    /// The plain search the filtered `myers` must agree with, pair for pair.
    fn myers_reference(a: &[u64], b: &[u64]) -> Option<Vec<(usize, usize)>> {
        if a.is_empty() || b.is_empty() { Some(Vec::new()) } else { myers_capped(a, b, MAX_D) }
    }

    #[test]
    fn filtered_search_matches_plain_search() {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        for round in 0..40_000 {
            // Small alphabets force ties; values >= 1000 are unique to their side.
            let alphabet = 1 + next(12);
            let noise = next(100);
            let mut side = |salt: u64| -> Vec<u64> {
                let len = next(if round % 50 == 0 { 400 } else { 70 });
                (0..len).map(|i| if next(100) < noise { 1000 + salt + i * 2 } else { next(alphabet) }).collect()
            };
            let (a, b) = (side(0), side(1));
            assert_eq!(myers(&a, &b), myers_reference(&a, &b), "a={a:?} b={b:?}");
        }
        // The cap counts dropped items too.
        let a: Vec<u64> = (0..1500).map(|i| if i % 3 == 0 { 7 } else { 10_000 + i }).collect();
        let b: Vec<u64> = (0..1500).map(|i| if i % 3 == 0 { 7 } else { 20_000 + i }).collect();
        assert_eq!(myers(&a, &b), myers_reference(&a, &b));
        assert_eq!(myers(&a[..900], &b[..1100]), myers_reference(&a[..900], &b[..1100]));
        assert_eq!(myers(&a[..901], &b[..1100]), myers_reference(&a[..901], &b[..1100]));
        assert!(myers(&a, &b).is_some_and(|p| p.len() == 500));
        // Ten fewer matches: 2020 edits, over the cap of 2000.
        let c: Vec<u64> = a.iter().enumerate().map(|(i, &x)| if i < 30 { 30_000 + i as u64 } else { x }).collect();
        assert_eq!(myers_reference(&c, &b), None);
        assert_eq!(myers(&c, &b), None);
    }

    #[test]
    fn empty_sides() {
        let al = run(&[], &[1, 2]);
        assert_eq!(al.b_to_a, [None, None]);
    }
}
