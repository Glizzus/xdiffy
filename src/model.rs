//! Format-neutral workbook model: what a person looking at the workbook sees.

use crate::a1::Range;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Empty,
    Text(Arc<str>),
    Number(f64),
    Bool(bool),
    Error(Arc<str>),
}

#[derive(Clone, Debug)]
pub struct Cell {
    pub row: u32,
    pub col: u32,
    pub value: Value,
    pub formula: Option<Box<str>>,
    /// Index into `Workbook::styles`.
    pub style: u32,
    /// Non-zero when the text carries per-run (rich text) formatting; a hash of it.
    pub rich: u32,
}

impl Cell {
    /// Does the cell hold anything a user would see as content?
    pub fn has_content(&self) -> bool {
        self.formula.is_some() || self.value != Value::Empty
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColSpan {
    pub min: u32,
    pub max: u32,
    pub width: Option<f64>,
    pub hidden: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RowProps {
    pub height: Option<f64>,
    pub hidden: bool,
}

/// A conditional-format or data-validation rule applied to `sqref`.
/// Formulas are kept apart from the rest of the description so they can be
/// adjusted for inserted/deleted rows and columns before comparing.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rule {
    pub sqref: String,
    /// e.g. `cellIs greaterThan`, `list`
    pub head: String,
    pub formulas: Vec<String>,
    /// e.g. ` → fill #FFC7CE`
    pub tail: String,
}

impl Rule {
    pub fn describe(&self) -> String {
        self.describe_with(&self.formulas)
    }

    /// Description using (possibly adjusted) formulas in place of the rule's own.
    pub fn describe_with(&self, formulas: &[String]) -> String {
        let mut s = self.head.clone();
        if !formulas.is_empty() {
            s.push(' ');
            s.push_str(&formulas.join(" .. "));
        }
        s.push_str(&self.tail);
        s
    }
}

#[derive(Clone, Debug, Default)]
pub struct Sheet {
    pub name: String,
    /// "visible", "hidden" or "veryHidden"
    pub state: String,
    /// Sorted row-major.
    pub cells: Vec<Cell>,
    pub merges: Vec<Range>,
    pub cols: Vec<ColSpan>,
    pub rows: BTreeMap<u32, RowProps>,
    pub freeze: Option<String>,
    pub tab_color: Option<String>,
    pub cond_formats: Vec<Rule>,
    pub validations: Vec<Rule>,
    pub hyperlinks: Vec<(Range, String)>,
    pub comments: Vec<((u32, u32), String)>,
    pub auto_filter: Option<Range>,
    pub tables: Vec<(String, Range)>,
    pub protected: bool,
    pub page_setup: Option<String>,
}

impl Sheet {
    pub fn used_range(&self) -> Option<Range> {
        let mut it = self.cells.iter().filter(|c| c.has_content());
        let first = it.next()?;
        let mut r = Range::cell(first.row, first.col);
        for c in it {
            r.r2 = r.r2.max(c.row);
            r.c1 = r.c1.min(c.col);
            r.c2 = r.c2.max(c.col);
        }
        Some(r)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Workbook {
    pub sheets: Vec<Sheet>,
    pub styles: Vec<Style>,
    pub defined_names: BTreeMap<String, String>,
    /// Embedded parts (images, charts, drawings): path -> (content hash, size)
    pub parts: BTreeMap<String, (u64, u64)>,
    pub date1904: bool,
}

impl Workbook {
    pub fn style(&self, idx: u32) -> &Style {
        static DEFAULT: std::sync::OnceLock<Style> = std::sync::OnceLock::new();
        self.styles.get(idx as usize).or_else(|| self.styles.first()).unwrap_or_else(|| DEFAULT.get_or_init(Style::default))
    }
}

/// Fully resolved cell formatting (theme colours resolved to RGB etc).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Style {
    pub font: String,
    pub size: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub color: String,
    pub fill: String,
    /// left, right, top, bottom
    pub border: [String; 4],
    pub num_fmt: String,
    pub is_date: bool,
    pub halign: String,
    pub valign: String,
    pub wrap: bool,
    pub indent: u32,
    pub rotation: i32,
    pub shrink: bool,
    pub unlocked: bool,
    pub formula_hidden: bool,
}

fn onoff(b: bool) -> String {
    if b { "on" } else { "off" }.to_string()
}

fn or(s: &str, default: &str) -> String {
    if s.is_empty() { default.to_string() } else { s.to_string() }
}

impl Style {
    /// All properties as display strings, in a fixed order.
    pub fn props(&self) -> Vec<(&'static str, String)> {
        vec![
            ("font", or(&self.font, "default")),
            ("size", or(&self.size, "default")),
            ("bold", onoff(self.bold)),
            ("italic", onoff(self.italic)),
            ("underline", onoff(self.underline)),
            ("strike", onoff(self.strike)),
            ("color", or(&self.color, "auto")),
            ("fill", or(&self.fill, "none")),
            ("border-left", or(&self.border[0], "none")),
            ("border-right", or(&self.border[1], "none")),
            ("border-top", or(&self.border[2], "none")),
            ("border-bottom", or(&self.border[3], "none")),
            ("format", or(&self.num_fmt, "General")),
            ("align", or(&self.halign, "general")),
            ("valign", or(&self.valign, "bottom")),
            ("wrap", onoff(self.wrap)),
            ("indent", self.indent.to_string()),
            ("rotation", self.rotation.to_string()),
            ("shrink", onoff(self.shrink)),
            ("locked", onoff(!self.unlocked)),
            ("formula-hidden", onoff(self.formula_hidden)),
        ]
    }

    /// Property-level differences: (prop, old, new).
    pub fn diff(&self, other: &Style) -> Vec<(&'static str, String, String)> {
        self.props().into_iter().zip(other.props()).filter(|(a, b)| a.1 != b.1).map(|(a, b)| (a.0, a.1, b.1)).collect()
    }

    /// Compact description of how this style differs from `base`.
    pub fn brief(&self, base: &Style) -> String {
        let mut parts = Vec::new();
        for (prop, _, new) in base.diff(self) {
            match new.as_str() {
                "on" => parts.push(prop.to_string()),
                "off" => parts.push(format!("no-{prop}")),
                _ => parts.push(format!("{prop}={new}")),
            }
        }
        parts.join(", ")
    }
}

fn num_str(n: f64) -> String {
    if n == n.trunc() && n.abs() < 1e15 { format!("{}", n as i64) } else { format!("{n}") }
}

/// Round to 2 decimals for display/comparison of widths and heights.
pub fn dim_str(n: f64) -> String {
    let r = (n * 100.0).round() / 100.0;
    num_str(r)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Render an Excel serial date as ISO text.
pub fn serial_to_iso(serial: f64, date1904: bool) -> Option<String> {
    if !(0.0..2_958_466.0).contains(&serial) {
        return None;
    }
    let mut days = serial.floor() as i64;
    let mut secs = ((serial - serial.floor()) * 86_400.0).round() as i64;
    if secs >= 86_400 {
        secs = 0;
        days += 1;
    }
    let time = format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
    if days == 0 && !date1904 {
        return Some(time);
    }
    // days since 1970-01-01
    let unix_days = if date1904 {
        days - 24_107
    } else if days < 60 {
        days - 25_568
    } else {
        days - 25_569
    };
    let (y, m, d) = civil_from_days(unix_days);
    Some(if secs == 0 { format!("{y:04}-{m:02}-{d:02}") } else { format!("{y:04}-{m:02}-{d:02} {time}") })
}

pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Literal, unambiguous rendering of a value: text is quoted, numbers are bare.
pub fn value_literal(v: &Value, style: &Style, date1904: bool) -> String {
    match v {
        Value::Empty => String::new(),
        Value::Text(s) => quote(s),
        Value::Number(n) => {
            if style.is_date
                && let Some(s) = serial_to_iso(*n, date1904)
            {
                return s;
            }
            num_str(*n)
        }
        Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
        Value::Error(e) => e.to_string(),
    }
}

/// Literal rendering of a cell's content: `=FORMULA`, `"text"`, `42`, ...
pub fn cell_literal(c: &Cell, wb: &Workbook, cached: bool) -> String {
    match &c.formula {
        Some(f) => {
            // Keep one cell on one line even if the formula was wrapped with Alt+Enter.
            let f = if f.contains(['\n', '\r', '\t']) {
                f.replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t")
            } else {
                f.to_string()
            };
            if cached && c.value != Value::Empty {
                format!("={f} (={})", value_literal(&c.value, wb.style(c.style), wb.date1904))
            } else {
                format!("={f}")
            }
        }
        None => value_literal(&c.value, wb.style(c.style), wb.date1904),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(serial_to_iso(45306.0, false).unwrap(), "2024-01-15");
        assert_eq!(serial_to_iso(45306.5, false).unwrap(), "2024-01-15 12:00:00");
        assert_eq!(serial_to_iso(0.25, false).unwrap(), "06:00:00");
        assert_eq!(serial_to_iso(1.0, false).unwrap(), "1900-01-01");
        assert_eq!(serial_to_iso(61.0, false).unwrap(), "1900-03-01");
    }

    #[test]
    fn literals() {
        assert_eq!(quote("a\"b\nc"), "\"a\\\"b\\nc\"");
        assert_eq!(num_str(42.0), "42");
        assert_eq!(num_str(0.1), "0.1");
        assert_eq!(dim_str(12.7109375), "12.71");
    }
}
