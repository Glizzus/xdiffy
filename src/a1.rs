//! A1-style cell addressing helpers. Rows and columns are 1-based.

use std::fmt;

pub const MAX_ROW: u32 = 1_048_576;
pub const MAX_COL: u32 = 16_384;

pub fn col_name(mut c: u32) -> String {
    let mut buf = [0u8; 8];
    let mut i = buf.len();
    while c > 0 {
        let rem = ((c - 1) % 26) as u8;
        i -= 1;
        buf[i] = b'A' + rem;
        c = (c - 1) / 26;
    }
    String::from_utf8_lossy(&buf[i..]).into_owned()
}

pub fn cell_name(row: u32, col: u32) -> String {
    format!("{}{}", col_name(col), row)
}

/// Parse `A1`, `$A$1` -> (row, col).
pub fn parse_cell(s: &str) -> Option<(u32, u32)> {
    parse_cell_bytes(s.as_bytes())
}

pub fn parse_cell_bytes(b: &[u8]) -> Option<(u32, u32)> {
    let (mut col, mut row) = (0u32, 0u32);
    let mut i = 0;
    while i < b.len() {
        let ch = b[i];
        if ch == b'$' {
        } else if ch.is_ascii_alphabetic() {
            col = col.checked_mul(26)?.checked_add((ch.to_ascii_uppercase() - b'A') as u32 + 1)?;
        } else {
            break;
        }
        i += 1;
    }
    while i < b.len() {
        let ch = b[i];
        if ch == b'$' {
        } else if ch.is_ascii_digit() {
            row = row.checked_mul(10)?.checked_add((ch - b'0') as u32)?;
        } else {
            return None;
        }
        i += 1;
    }
    if col == 0 || row == 0 || col > MAX_COL || row > MAX_ROW { None } else { Some((row, col)) }
}

/// Inclusive rectangular range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Range {
    pub r1: u32,
    pub c1: u32,
    pub r2: u32,
    pub c2: u32,
}

impl Range {
    pub fn cell(row: u32, col: u32) -> Self {
        Range { r1: row, c1: col, r2: row, c2: col }
    }

    /// Parses `A1`, `A1:B2`, `A:C`, `1:5` (sheet prefixes are not accepted).
    pub fn parse(s: &str) -> Option<Range> {
        let s = s.trim();
        let (a, b) = match s.split_once(':') {
            Some((a, b)) => (a, b),
            None => (s, s),
        };
        let (r1, c1) = parse_part(a)?;
        let (r2, c2) = parse_part(b)?;
        // Both endpoints name a row (or a column), or neither does: then it is the whole axis.
        let span = |x: Option<u32>, y: Option<u32>, max: u32| match (x, y) {
            (Some(x), Some(y)) => Some((x.min(y), x.max(y))),
            (None, None) => Some((1, max)),
            _ => None,
        };
        let ((r1, r2), (c1, c2)) = (span(r1, r2, MAX_ROW)?, span(c1, c2, MAX_COL)?);
        Some(Range { r1, c1, r2, c2 })
    }
}

/// One endpoint: `A1`, `$A$1`, or only a column (`A`) or a row (`5`) -> (row, col).
fn parse_part(s: &str) -> Option<(Option<u32>, Option<u32>)> {
    let (mut col, mut row) = (0u32, 0u32);
    let (mut has_col, mut has_row) = (false, false);
    for ch in s.bytes() {
        if ch == b'$' {
            continue;
        } else if ch.is_ascii_alphabetic() && !has_row {
            has_col = true;
            col = col.checked_mul(26)?.checked_add((ch.to_ascii_uppercase() - b'A') as u32 + 1)?;
        } else if ch.is_ascii_digit() {
            has_row = true;
            row = row.checked_mul(10)?.checked_add((ch - b'0') as u32)?;
        } else {
            return None;
        }
    }
    if (!has_col && !has_row) || (has_col && !(1..=MAX_COL).contains(&col)) || (has_row && !(1..=MAX_ROW).contains(&row)) {
        return None;
    }
    Some((has_row.then_some(row), has_col.then_some(col)))
}

impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let full_rows = self.r1 == 1 && self.r2 >= MAX_ROW;
        let full_cols = self.c1 == 1 && self.c2 >= MAX_COL;
        if full_rows && !full_cols {
            write!(f, "{}:{}", col_name(self.c1), col_name(self.c2))
        } else if full_cols && !full_rows {
            write!(f, "{}:{}", self.r1, self.r2)
        } else if self.r1 == self.r2 && self.c1 == self.c2 {
            write!(f, "{}{}", col_name(self.c1), self.r1)
        } else {
            write!(f, "{}{}:{}{}", col_name(self.c1), self.r1, col_name(self.c2), self.r2)
        }
    }
}

/// Collapse a sorted list of indices into `(start, end)` runs.
pub fn runs(sorted: &[u32]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for &v in sorted {
        match out.last_mut() {
            Some(last) if last.1 + 1 == v || last.1 == v => last.1 = v,
            _ => out.push((v, v)),
        }
    }
    out
}

/// Collapse a set of cells (sorted row-major) into maximal-ish rectangles.
pub fn coalesce(cells: &[(u32, u32)]) -> Vec<Range> {
    // horizontal runs per row
    let mut runs: Vec<Range> = Vec::new();
    for &(r, c) in cells {
        match runs.last_mut() {
            Some(last) if last.r1 == r && last.c2 + 1 == c => last.c2 = c,
            _ => runs.push(Range::cell(r, c)),
        }
    }
    // merge vertically: runs with identical column span on consecutive rows
    let mut out: Vec<Range> = Vec::new();
    let mut open: std::collections::HashMap<(u32, u32), usize> = std::collections::HashMap::new();
    for run in runs {
        let key = (run.c1, run.c2);
        if let Some(&idx) = open.get(&key)
            && out[idx].r2 + 1 == run.r1
        {
            out[idx].r2 = run.r1;
            continue;
        }
        open.insert(key, out.len());
        out.push(run);
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(col_name(1), "A");
        assert_eq!(col_name(26), "Z");
        assert_eq!(col_name(27), "AA");
        assert_eq!(col_name(16384), "XFD");
        assert_eq!(parse_cell("$AB$12"), Some((12, 28)));
        assert_eq!(parse_cell("12"), None);
    }

    #[test]
    fn ranges() {
        assert_eq!(Range::parse("A1:B2").unwrap().to_string(), "A1:B2");
        assert_eq!(Range::parse("C3").unwrap().to_string(), "C3");
        assert_eq!(Range::parse("A:C").unwrap().to_string(), "A:C");
        assert_eq!(Range::parse("2:5").unwrap().to_string(), "2:5");
        assert!(Range::parse("Sheet!A1").is_none());
    }

    #[test]
    fn coalescing() {
        let cells = [(1, 1), (1, 2), (1, 3), (2, 1), (2, 2), (2, 3), (4, 2)];
        let r: Vec<String> = coalesce(&cells).iter().map(|r| r.to_string()).collect();
        assert_eq!(r, ["A1:C2", "B4"]);
        assert_eq!(runs(&[1, 2, 3, 7, 9, 10]), [(1, 3), (7, 7), (9, 10)]);
    }
}
