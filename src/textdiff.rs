//! Word-level diff of two strings, and the token measures used to decide
//! whether two paragraphs are versions of one another.

use crate::align::align;
use crate::ooxml::xml::fnv;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub start: usize,
    pub end: usize,
    /// Letters and digits, as opposed to blanks and punctuation.
    pub word: bool,
}

/// Scripts written without spaces: every character is a word of its own.
fn ideographic(c: char) -> bool {
    matches!(c as u32, 0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0x20000..=0x3FFFF)
}

/// Split into words, runs of blanks, and single other characters.
/// `don't`, `9.75` and `1,000` are one word each.
pub fn tokens(s: &str) -> Vec<Token> {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let end_of = |k: usize| chars.get(k).map_or(s.len(), |c| c.0);
    let wordy = |c: char| c.is_alphanumeric() && !ideographic(c);
    let mut out = Vec::new();
    let mut k = 0;
    while k < chars.len() {
        let (start, c) = chars[k];
        let mut next = k + 1;
        let word = c.is_alphanumeric();
        if wordy(c) {
            loop {
                match chars.get(next) {
                    Some(&(_, n)) if wordy(n) => next += 1,
                    // Joiners count only between two word characters.
                    Some(&(_, '.' | ',' | '\'' | '’')) if chars.get(next + 1).is_some_and(|&(_, n)| wordy(n)) => next += 2,
                    _ => break,
                }
            }
        } else if c.is_whitespace() {
            while chars.get(next).is_some_and(|&(_, n)| n.is_whitespace()) {
                next += 1;
            }
        }
        out.push(Token { start, end: end_of(next), word });
        k = next;
    }
    out
}

/// The words of `s` as a sorted bag of hashes, case folded.
pub fn bag(s: &str) -> Vec<u64> {
    let mut out: Vec<u64> = tokens(s).iter().filter(|t| t.word).map(|t| fnv(s[t.start..t.end].to_lowercase().as_bytes())).collect();
    out.sort_unstable();
    out
}

/// Dice coefficient of two sorted bags: 1 for the same words, 0 for none shared.
pub fn dice(a: &[u64], b: &[u64]) -> f32 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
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
    2.0 * common as f32 / (a.len() + b.len()) as f32
}

/// Two texts count as versions of one another from this much overlap; short
/// ones, where a single shared word goes a long way, need more.
pub fn similar_enough(a: &[u64], b: &[u64]) -> Option<f32> {
    let d = dice(a, b);
    let needed = if a.len().min(b.len()) < 6 { 0.6 } else { 0.5 };
    (d >= needed).then_some(d)
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Equal,
    Delete,
    Insert,
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub op: Op,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct TextDiff {
    /// The whole of both texts in reading order: a deletion comes before the insertion that replaces it.
    pub segments: Vec<Segment>,
    /// Stretches both texts share: (byte offset in old, byte offset in new, length).
    pub equal: Vec<(usize, usize, usize)>,
}

/// Word-level diff. Changes separated by nothing but a single blank are
/// reported as one, so a rewritten phrase reads as a phrase.
pub fn diff(a: &str, b: &str) -> TextDiff {
    let (ta, tb) = (tokens(a), tokens(b));
    let hashes = |s: &str, ts: &[Token]| -> Vec<u64> { ts.iter().map(|t| fnv(&s.as_bytes()[t.start..t.end])).collect() };
    let al = align(&hashes(a, &ta), &hashes(b, &tb), None, &|_, _| None);
    let mut to_b = al.a_to_b;
    // Hashes can collide: a pair is only equal if its text is.
    for (i, j) in to_b.iter_mut().enumerate() {
        if j.is_some_and(|j| a[ta[i].start..ta[i].end] != b[tb[j].start..tb[j].end]) {
            *j = None;
        }
    }
    // A lone blank between two changes joins them.
    let matched_b: Vec<bool> = {
        let mut m = vec![false; tb.len()];
        to_b.iter().flatten().for_each(|&j| m[j] = true);
        m
    };
    let mut drop = Vec::new();
    for i in 0..ta.len() {
        let Some(j) = to_b[i] else { continue };
        if ta[i].word || a[ta[i].start..ta[i].end].chars().count() != 1 {
            continue;
        }
        let before = (i > 0 && to_b[i - 1].is_none()) || (j > 0 && !matched_b[j - 1]);
        let after = (i + 1 < ta.len() && to_b[i + 1].is_none()) || (j + 1 < tb.len() && !matched_b[j + 1]);
        let lone = !(i > 0 && j > 0 && to_b[i - 1] == Some(j - 1)) && !(to_b.get(i + 1).copied().flatten() == Some(j + 1));
        if before && after && lone {
            drop.push(i);
        }
    }
    for i in drop {
        to_b[i] = None;
    }

    let mut out = TextDiff::default();
    let push = |out: &mut TextDiff, op: Op, text: &str| {
        if text.is_empty() {
            return;
        }
        match out.segments.last_mut() {
            Some(last) if last.op == op => last.text.push_str(text),
            _ => out.segments.push(Segment { op, text: text.to_string() }),
        }
    };
    let mut i = 0;
    let (mut pa, mut pb) = (0, 0);
    loop {
        // Next matched pair at or after (i, j).
        let mut ni = i;
        while ni < ta.len() && to_b[ni].is_none() {
            ni += 1;
        }
        let (ea, eb) = match to_b.get(ni).copied().flatten() {
            Some(nj) => (ta[ni].start, tb[nj].start),
            None => (a.len(), b.len()),
        };
        push(&mut out, Op::Delete, &a[pa..ea]);
        push(&mut out, Op::Insert, &b[pb..eb]);
        if to_b.get(ni).copied().flatten().is_none() {
            break;
        }
        let len = ta[ni].end - ta[ni].start;
        push(&mut out, Op::Equal, &a[ea..ea + len]);
        match out.equal.last_mut() {
            Some(last) if last.0 + last.2 == ea && last.1 + last.2 == eb => last.2 += len,
            _ => out.equal.push((ea, eb, len)),
        }
        (pa, pb) = (ea + len, eb + len);
        i = ni + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inline(a: &str, b: &str) -> String {
        diff(a, b)
            .segments
            .iter()
            .map(|s| match s.op {
                Op::Equal => s.text.clone(),
                Op::Delete => format!("[-{}-]", s.text),
                Op::Insert => format!("{{+{}+}}", s.text),
            })
            .collect()
    }

    #[test]
    fn words_numbers_and_punctuation() {
        let words = |s: &str| -> Vec<String> { tokens(s).iter().map(|t| s[t.start..t.end].to_string()).collect() };
        assert_eq!(words("Don't pay 1,000.50 (now)."), ["Don't", " ", "pay", " ", "1,000.50", " ", "(", "now", ")", "."]);
        assert_eq!(words("東京 is"), ["東", "京", " ", "is"]);
        assert_eq!(words("a  b\tc"), ["a", "  ", "b", "\t", "c"]);
    }

    #[test]
    fn single_word_change() {
        assert_eq!(inline("The deadline is Friday.", "The deadline is Monday."), "The deadline is [-Friday-]{+Monday+}.");
        assert_eq!(inline("Pay 9.5 now", "Pay 9.75 now"), "Pay [-9.5-]{+9.75+} now");
    }

    #[test]
    fn changes_split_by_one_space_merge() {
        assert_eq!(inline("the quick fox", "a slow fox"), "[-the quick-]{+a slow+} fox");
        // Two blanks, or a word, keep changes apart.
        assert_eq!(inline("one two three", "uno two tres"), "[-one-]{+uno+} two [-three-]{+tres+}");
    }

    #[test]
    fn insertions_deletions_and_equal_stretches() {
        assert_eq!(inline("a b", "a new b"), "a {+new +}b");
        assert_eq!(inline("a old b", "a b"), "a [-old -]b");
        assert_eq!(inline("", "x"), "{+x+}");
        assert_eq!(inline("same", "same"), "same");
        let d = diff("keep this, drop that", "keep this, add that");
        assert_eq!(d.equal, [(0, 0, 11), (15, 14, 5)]);
    }

    #[test]
    fn similarity() {
        assert_eq!(dice(&bag("a b c"), &bag("A B C")), 1.0);
        assert_eq!(dice(&bag("a b"), &bag("c d")), 0.0);
        assert!(similar_enough(&bag("the quick brown fox jumps over"), &bag("the quick red fox leaps over")).is_some());
        assert!(similar_enough(&bag("alpha beta"), &bag("alpha gamma")).is_none());
    }
}
