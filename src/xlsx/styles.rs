//! styles.xml + theme -> resolved `Style`s.

use crate::model::Style;
use crate::ooxml::xml::{Event, Reader, Tag};
use std::collections::HashMap;

const INDEXED: [&str; 64] = [
    "000000", "FFFFFF", "FF0000", "00FF00", "0000FF", "FFFF00", "FF00FF", "00FFFF", "000000", "FFFFFF", "FF0000", "00FF00", "0000FF",
    "FFFF00", "FF00FF", "00FFFF", "800000", "008000", "000080", "808000", "800080", "008080", "C0C0C0", "808080", "9999FF", "993366",
    "FFFFCC", "CCFFFF", "660066", "FF8080", "0066CC", "CCCCFF", "000080", "FF00FF", "FFFF00", "00FFFF", "800080", "800000", "008080",
    "0000FF", "00CCFF", "CCFFFF", "CCFFCC", "FFFF99", "99CCFF", "FF99CC", "CC99FF", "FFCC99", "3366FF", "33CCCC", "99CC00", "FFCC00",
    "FF9900", "FF6600", "666699", "969696", "003366", "339966", "003300", "333300", "993300", "993366", "333399", "333333",
];

const DEFAULT_THEME: [&str; 12] =
    ["FFFFFF", "000000", "E7E6E6", "44546A", "4472C4", "ED7D31", "A5A5A5", "FFC000", "5B9BD5", "70AD47", "0563C1", "954F72"];

fn builtin_fmt(id: u32) -> &'static str {
    match id {
        0 => "",
        1 => "0",
        2 => "0.00",
        3 => "#,##0",
        4 => "#,##0.00",
        9 => "0%",
        10 => "0.00%",
        11 => "0.00E+00",
        12 => "# ?/?",
        13 => "# ??/??",
        14 => "mm-dd-yy",
        15 => "d-mmm-yy",
        16 => "d-mmm",
        17 => "mmm-yy",
        18 => "h:mm AM/PM",
        19 => "h:mm:ss AM/PM",
        20 => "h:mm",
        21 => "h:mm:ss",
        22 => "m/d/yy h:mm",
        37 => "#,##0 ;(#,##0)",
        38 => "#,##0 ;[Red](#,##0)",
        39 => "#,##0.00;(#,##0.00)",
        40 => "#,##0.00;[Red](#,##0.00)",
        45 => "mm:ss",
        46 => "[h]:mm:ss",
        47 => "mmss.0",
        48 => "##0.0E+0",
        49 => "@",
        _ => "",
    }
}

/// Does a number format code render as a date/time?
pub fn is_date_format(code: &str) -> bool {
    let mut in_quote = false;
    let mut bracket: Option<String> = None;
    let mut prev = ' ';
    for ch in code.chars() {
        if let Some(b) = bracket.as_mut() {
            if ch == ']' {
                // [h], [mm], [ss]: an elapsed duration, which is not a calendar date
                if !b.is_empty() && b.chars().all(|c| matches!(c, 'h' | 'H' | 'm' | 'M' | 's' | 'S')) {
                    return false;
                }
                bracket = None;
            } else {
                b.push(ch);
            }
            continue;
        }
        match ch {
            '"' => in_quote = !in_quote,
            _ if in_quote || prev == '\\' => {}
            '[' => bracket = Some(String::new()),
            'd' | 'D' | 'm' | 'M' | 'y' | 'Y' | 'h' | 'H' | 's' | 'S' => return true,
            _ => {}
        }
        prev = ch;
    }
    false
}

#[derive(Clone, PartialEq)]
pub struct Theme {
    colors: Vec<String>,
}

impl Default for Theme {
    fn default() -> Self {
        Theme { colors: DEFAULT_THEME.iter().map(|s| s.to_string()).collect() }
    }
}

impl Theme {
    pub fn parse(xml: &[u8]) -> Theme {
        Self::parse_prefix(xml).0
    }

    /// Parse the colour scheme from the start of a theme part. The flag tells
    /// whether the scheme's end was reached: if so, nothing after `xml` matters.
    pub fn parse_prefix(xml: &[u8]) -> (Theme, bool) {
        let mut complete = false;
        let mut named: HashMap<String, String> = HashMap::new();
        let mut reader = Reader::new(xml);
        let mut in_scheme = false;
        let mut slot = String::new();
        loop {
            match reader.event() {
                Ok(Event::Start(e) | Event::Empty(e)) => match e.local() {
                    b"clrScheme" => in_scheme = true,
                    name @ (b"srgbClr" | b"sysClr") if in_scheme => {
                        if let Some(v) = e.attr(if name == b"srgbClr" { b"val" } else { b"lastClr" }) {
                            named.entry(slot.clone()).or_insert(v.to_ascii_uppercase());
                        }
                    }
                    other if in_scheme => slot = String::from_utf8_lossy(other).into_owned(),
                    _ => {}
                },
                Ok(Event::End(name)) if crate::ooxml::xml::local(name) == b"clrScheme" => {
                    complete = true;
                    break;
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
        }
        let order = ["lt1", "dk1", "lt2", "dk2", "accent1", "accent2", "accent3", "accent4", "accent5", "accent6", "hlink", "folHlink"];
        let colors =
            order.iter().enumerate().map(|(i, k)| named.get(*k).cloned().unwrap_or_else(|| DEFAULT_THEME[i].to_string())).collect();
        (Theme { colors }, complete)
    }
}

fn apply_tint(hex: &str, tint: f64) -> String {
    let Ok(v) = u32::from_str_radix(hex, 16) else { return hex.to_string() };
    let (r, g, b) = (((v >> 16) & 255) as f64 / 255.0, ((v >> 8) & 255) as f64 / 255.0, (v & 255) as f64 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let mut l = (max + min) / 2.0;
    let (mut h, mut s) = (0.0, 0.0);
    if max != min {
        let d = max - min;
        s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
        h = if max == r {
            (g - b) / d + if g < b { 6.0 } else { 0.0 }
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        } / 6.0;
    }
    l = if tint < 0.0 { l * (1.0 + tint) } else { l * (1.0 - tint) + tint };
    let hue = |p: f64, q: f64, mut t: f64| {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    let (r, g, b) = if s == 0.0 {
        (l, l, l)
    } else {
        let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
        let p = 2.0 * l - q;
        (hue(p, q, h + 1.0 / 3.0), hue(p, q, h), hue(p, q, h - 1.0 / 3.0))
    };
    let c = |x: f64| (x * 255.0).round().clamp(0.0, 255.0) as u32;
    format!("{:02X}{:02X}{:02X}", c(r), c(g), c(b))
}

/// Resolve a colour element (`rgb` / `theme` / `indexed` / `auto` attrs) to `#RRGGBB`.
fn color(e: &Tag, theme: &Theme) -> String {
    let tint: f64 = e.num(b"tint").unwrap_or(0.0);
    let base = if let Some(rgb) = e.attr(b"rgb") {
        let rgb = rgb.to_ascii_uppercase();
        if rgb.len() == 8 { rgb[2..].to_string() } else { rgb }
    } else if let Some(t) = e.num::<usize>(b"theme") {
        match theme.colors.get(t) {
            Some(c) => c.clone(),
            None => return format!("theme{t}"),
        }
    } else if let Some(i) = e.num::<usize>(b"indexed") {
        match INDEXED.get(i) {
            Some(c) => c.to_string(),
            None => return String::new(), // 64/65: system colours == automatic
        }
    } else {
        return String::new();
    };
    if tint != 0.0 { format!("#{}", apply_tint(&base, tint)) } else { format!("#{base}") }
}

#[derive(Clone, Default)]
struct Font {
    name: String,
    size: String,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    color: String,
}

#[derive(Clone, Default)]
struct Fill {
    pattern: String,
    fg: String,
    bg: String,
    gradient: bool,
}

impl Fill {
    fn describe(&self, dxf: bool) -> String {
        if self.gradient {
            return "gradient".into();
        }
        match self.pattern.as_str() {
            "none" => String::new(),
            "" if !dxf => String::new(),
            "solid" | "" => {
                // In differential styles the visible colour of a solid fill is bgColor.
                let c = if dxf && !self.bg.is_empty() {
                    &self.bg
                } else if !self.fg.is_empty() {
                    &self.fg
                } else {
                    &self.bg
                };
                c.clone()
            }
            p => format!("{p} {}", self.fg).trim().to_string(),
        }
    }
}

type Border = [String; 4];

#[derive(Clone, Default)]
pub struct Dxf {
    font: Option<Font>,
    fill: Option<Fill>,
    border: bool,
    num_fmt: Option<String>,
}

impl Dxf {
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(f) = &self.fill {
            let d = f.describe(true);
            if !d.is_empty() {
                parts.push(format!("fill {d}"));
            }
        }
        if let Some(f) = &self.font {
            if !f.color.is_empty() {
                parts.push(format!("color {}", f.color));
            }
            for (on, n) in [(f.bold, "bold"), (f.italic, "italic"), (f.underline, "underline"), (f.strike, "strike")] {
                if on {
                    parts.push(n.to_string());
                }
            }
        }
        if self.border {
            parts.push("border".into());
        }
        if let Some(n) = &self.num_fmt {
            parts.push(format!("format {n}"));
        }
        if parts.is_empty() { "no formatting".into() } else { parts.join(", ") }
    }
}

#[derive(Clone, Default)]
pub struct StyleSheet {
    pub styles: Vec<Style>,
    pub dxfs: Vec<Dxf>,
}

type Parsed<T> = Result<T, String>;

fn font(r: &mut Reader, open: bool, theme: &Theme) -> Parsed<Font> {
    let (mut font, depth) = (Font::default(), r.depth());
    while open && let Some((e, _)) = r.child(depth)? {
        match e.local() {
            b"b" => font.bold = e.on(),
            b"i" => font.italic = e.on(),
            b"strike" => font.strike = e.on(),
            b"u" => font.underline = e.attr(b"val").is_none_or(|v| v != "none"),
            b"sz" => font.size = e.attr(b"val").unwrap_or_default(),
            b"name" => font.name = e.attr(b"val").unwrap_or_default(),
            b"color" => font.color = color(&e, theme),
            _ => {}
        }
    }
    Ok(font)
}

fn fill(r: &mut Reader, open: bool, theme: &Theme) -> Parsed<Fill> {
    let (mut fill, depth) = (Fill::default(), r.depth());
    while open && let Some((e, _)) = r.child(depth)? {
        match e.local() {
            b"patternFill" => fill.pattern = e.attr(b"patternType").unwrap_or_default(),
            b"gradientFill" => fill.gradient = true,
            b"fgColor" => fill.fg = color(&e, theme),
            b"bgColor" => fill.bg = color(&e, theme),
            _ => {}
        }
    }
    Ok(fill)
}

fn border(r: &mut Reader, open: bool, theme: &Theme) -> Parsed<Border> {
    let (mut border, depth) = (Border::default(), r.depth());
    // The side whose colour may follow.
    let mut side: Option<usize> = None;
    while open && let Some((e, open)) = r.child(depth)? {
        let index = match e.local() {
            b"left" | b"start" => 0,
            b"right" | b"end" => 1,
            b"top" => 2,
            b"bottom" => 3,
            b"color" => {
                let c = color(&e, theme);
                if let Some(i) = side
                    && !border[i].is_empty()
                    && !c.is_empty()
                    && c != "#000000"
                {
                    border[i] = format!("{} {c}", border[i]);
                }
                continue;
            }
            _ => {
                side = None;
                continue;
            }
        };
        border[index] = e.attr(b"style").filter(|s| s != "none").unwrap_or_default();
        side = open.then_some(index);
    }
    Ok(border)
}

pub fn parse(xml: &[u8], theme: &Theme) -> StyleSheet {
    let mut out = StyleSheet::default();
    // A stylesheet that stops making sense is read as far as it did.
    let _ = read(&mut Reader::new(xml), theme, &mut out);
    // A font without an explicit name/size renders with the workbook default.
    if let Some(base) = out.styles.first().cloned() {
        for s in out.styles.iter_mut().skip(1) {
            if s.font.is_empty() {
                s.font = base.font.clone();
            }
            if s.size.is_empty() {
                s.size = base.size.clone();
            }
        }
    }
    out
}

fn read(r: &mut Reader, theme: &Theme, out: &mut StyleSheet) -> Parsed<()> {
    let mut num_fmts: HashMap<u32, String> = HashMap::new();
    let (mut fonts, mut fills, mut borders) = (Vec::new(), Vec::new(), Vec::new());
    // The list being read: a child of the root.
    let mut section: &[u8] = b"";
    while let Some((e, open)) = r.child(0)? {
        let inside = r.depth();
        if inside == 1 + usize::from(open) {
            section = e.local();
            continue;
        }
        match (e.local(), section) {
            (b"numFmt", _) => {
                if let (Some(id), Some(code)) = (e.num::<u32>(b"numFmtId"), e.attr(b"formatCode")) {
                    num_fmts.insert(id, code);
                }
            }
            (b"font", b"fonts") => fonts.push(font(r, open, theme)?),
            (b"fill", b"fills") => fills.push(fill(r, open, theme)?),
            (b"border", b"borders") => borders.push(border(r, open, theme)?),
            (b"dxf", _) => {
                let mut dxf = Dxf::default();
                while open && let Some((e, open)) = r.child(inside)? {
                    match e.local() {
                        b"font" => dxf.font = Some(font(r, open, theme)?),
                        b"fill" => dxf.fill = Some(fill(r, open, theme)?),
                        b"border" => dxf.border = border(r, open, theme)?.iter().any(|s| !s.is_empty()),
                        b"numFmt" => dxf.num_fmt = e.attr(b"formatCode").filter(|_| e.num::<u32>(b"numFmtId").is_some()).or(dxf.num_fmt),
                        _ => {}
                    }
                }
                out.dxfs.push(dxf);
            }
            (b"xf", b"cellXfs") => {
                let f: Font = e.num::<usize>(b"fontId").and_then(|i| fonts.get(i)).cloned().unwrap_or_default();
                let mut s = Style {
                    font: f.name,
                    size: f.size,
                    bold: f.bold,
                    italic: f.italic,
                    underline: f.underline,
                    strike: f.strike,
                    color: if f.color == "#000000" { String::new() } else { f.color },
                    fill: e.num::<usize>(b"fillId").and_then(|i| fills.get(i)).map(|f: &Fill| f.describe(false)).unwrap_or_default(),
                    border: e.num::<usize>(b"borderId").and_then(|i| borders.get(i)).cloned().unwrap_or_default(),
                    ..Default::default()
                };
                let id = e.num(b"numFmtId").unwrap_or(0);
                s.num_fmt = num_fmts.get(&id).cloned().unwrap_or_else(|| builtin_fmt(id).to_string());
                if s.num_fmt.eq_ignore_ascii_case("general") {
                    s.num_fmt.clear();
                }
                s.is_date = is_date_format(&s.num_fmt);
                while open && let Some((e, _)) = r.child(inside)? {
                    match e.local() {
                        b"alignment" => {
                            s.halign = e.attr(b"horizontal").filter(|v| v != "general").unwrap_or_default();
                            s.valign = e.attr(b"vertical").filter(|v| v != "bottom").unwrap_or_default();
                            s.wrap = e.flag(b"wrapText").unwrap_or(false);
                            s.shrink = e.flag(b"shrinkToFit").unwrap_or(false);
                            s.indent = e.num(b"indent").unwrap_or(0);
                            s.rotation = e.num(b"textRotation").unwrap_or(0);
                        }
                        b"protection" => {
                            s.unlocked = e.flag(b"locked") == Some(false);
                            s.formula_hidden = e.flag(b"hidden").unwrap_or(false);
                        }
                        _ => {}
                    }
                }
                out.styles.push(s);
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_formats() {
        assert!(is_date_format("yyyy-mm-dd"));
        assert!(!is_date_format("[h]:mm:ss"));
        assert!(is_date_format("mm-dd-yy"));
        assert!(!is_date_format("#,##0.00"));
        assert!(!is_date_format("[Red]0.00"));
        assert!(!is_date_format("[White]0.00"));
        assert!(!is_date_format("0.00\" days\""));
        assert!(!is_date_format("@"));
    }

    #[test]
    fn tint() {
        assert_eq!(apply_tint("FFFFFF", -0.5), "808080");
        assert_eq!(apply_tint("000000", 0.5), "808080");
    }
}
