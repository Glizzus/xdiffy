//! Sequence alignment used to line up rows (and columns) of two sheets, so an
//! inserted row shows up as one insertion rather than a cascade of changes.

/// Result: for each side, the index of its partner on the other side.
#[derive(Debug, Default, Clone)]
pub struct Alignment {
    pub a_to_b: Vec<Option<usize>>,
    pub b_to_a: Vec<Option<usize>>,
    /// Pairs matched by exact hash equality (not by similarity pairing).
    pub exact: Vec<(usize, usize)>,
}

impl Alignment {
    pub fn identity(n: usize, m: usize) -> Self {
        let k = n.min(m);
        Alignment {
            a_to_b: (0..n).map(|i| (i < k).then_some(i)).collect(),
            b_to_a: (0..m).map(|i| (i < k).then_some(i)).collect(),
            exact: Vec::new(),
        }
    }
}

const MAX_D: usize = 2000;
const MAX_DP_CELLS: usize = 250_000;

/// Myers O(ND) diff over hash sequences. `None` if the edit distance exceeds the cap.
fn myers(a: &[u64], b: &[u64]) -> Option<Vec<(usize, usize)>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    if n == 0 || m == 0 {
        return Some(Vec::new());
    }
    let max = ((n + m) as usize).min(MAX_D) as isize;
    let off = max + 1;
    let mut v = vec![0isize; (2 * max + 3) as usize];
    let mut trace: Vec<Vec<i32>> = Vec::new();
    let mut found = None;
    'outer: for d in 0..=max {
        trace.push(v[(off - d) as usize..=(off + d) as usize].iter().map(|&x| x as i32).collect());
        let mut k = -d;
        while k <= d {
            let mut x = if k == -d || (k != d && v[(off + k - 1) as usize] < v[(off + k + 1) as usize]) {
                v[(off + k + 1) as usize]
            } else {
                v[(off + k - 1) as usize] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[(off + k) as usize] = x;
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
        let snap = &trace[d as usize];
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
    let mut out = Alignment { a_to_b: vec![None; n], b_to_a: vec![None; m], exact: Vec::new() };

    let mut pre = 0;
    while pre < n && pre < m && a[pre] == b[pre] {
        pre += 1;
    }
    let mut suf = 0;
    while suf < n - pre && suf < m - pre && a[n - 1 - suf] == b[m - 1 - suf] {
        suf += 1;
    }
    let (mid_a, mid_b) = (&a[pre..n - suf], &b[pre..m - suf]);

    let mut exact: Vec<(usize, usize)> = (0..pre).map(|i| (i, i)).collect();
    // If the sequences are too different, the whole middle becomes one gap.
    let anchors = myers(mid_a, mid_b).or_else(|| {
        let (la, lb) = loose?;
        myers(&la[pre..n - suf], &lb[pre..m - suf])
    });
    if let Some(pairs) = anchors {
        exact.extend(pairs.into_iter().map(|(i, j)| (i + pre, j + pre)));
    }
    exact.extend((0..suf).map(|i| (n - suf + i, m - suf + i)));

    let link = |out: &mut Alignment, i: usize, j: usize| {
        out.a_to_b[i] = Some(j);
        out.b_to_a[j] = Some(i);
    };
    let (mut ai, mut bi) = (0usize, 0usize);
    let mut gaps: Vec<(usize, usize, usize, usize)> = Vec::new();
    for &(i, j) in &exact {
        if i > ai && j > bi {
            gaps.push((ai, i, bi, j));
        }
        link(&mut out, i, j);
        ai = i + 1;
        bi = j + 1;
    }
    if n > ai && m > bi {
        gaps.push((ai, n, bi, m));
    }

    // A gap too large for the pairing DP is first split on the loose hashes
    // (e.g. row labels); only if that finds nothing is it paired by position.
    let mut queue: Vec<(usize, usize, usize, usize, bool)> = gaps.into_iter().map(|(a0, a1, b0, b1)| (a0, a1, b0, b1, true)).collect();
    while let Some((a0, a1, b0, b1, may_split)) = queue.pop() {
        let (d, i) = (a1 - a0, b1 - b0);
        if d * i > MAX_DP_CELLS {
            let split = loose.filter(|_| may_split).and_then(|(la, lb)| myers(&la[a0..a1], &lb[b0..b1])).filter(|p| !p.is_empty());
            match split {
                Some(pairs) => {
                    let (mut ai, mut bi) = (a0, b0);
                    for (x, y) in pairs.into_iter().map(|(x, y)| (x + a0, y + b0)).chain([(a1, b1)]) {
                        if x > ai && y > bi {
                            queue.push((ai, x, bi, y, false));
                        }
                        if x < a1 {
                            link(&mut out, x, y);
                        }
                        (ai, bi) = (x + 1, y + 1);
                    }
                }
                None => {
                    for k in 0..d.min(i) {
                        link(&mut out, a0 + k, b0 + k);
                    }
                }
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
                    link(&mut out, a0 + x - 1, b0 + y - 1);
                    x -= 1;
                    y -= 1;
                }
                2 => y -= 1,
                _ => x -= 1,
            }
        }
    }
    out.exact = exact;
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

    #[test]
    fn empty_sides() {
        let al = run(&[], &[1, 2]);
        assert_eq!(al.b_to_a, [None, None]);
    }
}
