//! styles.xml + theme -> resolved `Style`s.

use crate::model::Style;
use crate::ooxml::xml::{attr, attr_bool, attr_num, flag};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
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
        let mut reader = Reader::from_reader(xml);
        let mut in_scheme = false;
        let mut slot: Option<String> = None;
        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                    let name = e.local_name();
                    let name = name.as_ref();
                    if name == b"clrScheme" {
                        in_scheme = true;
                    } else if in_scheme {
                        match name {
                            b"srgbClr" => {
                                if let (Some(s), Some(v)) = (&slot, attr(&e, b"val")) {
                                    named.entry(s.clone()).or_insert(v.to_ascii_uppercase());
                                }
                            }
                            b"sysClr" => {
                                if let (Some(s), Some(v)) = (&slot, attr(&e, b"lastClr")) {
                                    named.entry(s.clone()).or_insert(v.to_ascii_uppercase());
                                }
                            }
                            other => slot = Some(String::from_utf8_lossy(other).into_owned()),
                        }
                    }
                }
                Ok(Event::End(e)) if e.local_name().as_ref() == b"clrScheme" => {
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
fn color(e: &BytesStart, theme: &Theme) -> String {
    let tint: f64 = attr_num(e, b"tint").unwrap_or(0.0);
    let base = if let Some(rgb) = attr(e, b"rgb") {
        let rgb = rgb.to_ascii_uppercase();
        if rgb.len() == 8 { rgb[2..].to_string() } else { rgb }
    } else if let Some(t) = attr_num::<usize>(e, b"theme") {
        match theme.colors.get(t) {
            Some(c) => c.clone(),
            None => return format!("theme{t}"),
        }
    } else if let Some(i) = attr_num::<usize>(e, b"indexed") {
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

#[derive(PartialEq, Clone, Copy)]
enum Section {
    None,
    Fonts,
    Fills,
    Borders,
    CellXfs,
    Dxfs,
    Other,
}

pub fn parse(xml: &[u8], theme: &Theme) -> StyleSheet {
    let mut num_fmts: HashMap<u32, String> = HashMap::new();
    let mut fonts: Vec<Font> = Vec::new();
    let mut fills: Vec<Fill> = Vec::new();
    let mut borders: Vec<Border> = Vec::new();
    let mut out = StyleSheet::default();

    let mut section = Section::None;
    let mut font = Font::default();
    let mut fill = Fill::default();
    let mut border = Border::default();
    let mut side: Option<usize> = None;
    let mut dxf = Dxf::default();
    let mut xf: Option<Style> = None;

    let fmt_of =
        |num_fmts: &HashMap<u32, String>, id: u32| -> String { num_fmts.get(&id).cloned().unwrap_or_else(|| builtin_fmt(id).to_string()) };

    let mut reader = Reader::from_reader(xml);
    loop {
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(ev) => ev,
        };
        let (e, empty) = match &ev {
            Event::Start(e) => (e, false),
            Event::Empty(e) => (e, true),
            Event::End(e) => {
                match e.local_name().as_ref() {
                    b"fonts" | b"fills" | b"borders" | b"cellXfs" | b"dxfs" | b"cellStyleXfs" | b"cellStyles" => section = Section::None,
                    b"font" => match section {
                        Section::Fonts => fonts.push(std::mem::take(&mut font)),
                        Section::Dxfs => dxf.font = Some(std::mem::take(&mut font)),
                        _ => {}
                    },
                    b"fill" => match section {
                        Section::Fills => fills.push(std::mem::take(&mut fill)),
                        Section::Dxfs => dxf.fill = Some(std::mem::take(&mut fill)),
                        _ => {}
                    },
                    b"border" => {
                        side = None;
                        match section {
                            Section::Borders => borders.push(std::mem::take(&mut border)),
                            Section::Dxfs => {
                                dxf.border = border.iter().any(|s| !s.is_empty());
                                border = Border::default();
                            }
                            _ => {}
                        }
                    }
                    b"dxf" => out.dxfs.push(std::mem::take(&mut dxf)),
                    b"xf" => {
                        if let Some(s) = xf.take() {
                            out.styles.push(s);
                        }
                    }
                    b"left" | b"right" | b"top" | b"bottom" | b"start" | b"end" | b"diagonal" => side = None,
                    _ => {}
                }
                continue;
            }
            _ => continue,
        };
        let name = e.local_name();
        match name.as_ref() {
            b"fonts" => section = Section::Fonts,
            b"fills" => section = Section::Fills,
            b"borders" => section = Section::Borders,
            b"cellXfs" => section = Section::CellXfs,
            b"dxfs" => section = Section::Dxfs,
            b"cellStyleXfs" | b"cellStyles" => section = Section::Other,
            b"numFmt" => {
                if let (Some(id), Some(code)) = (attr_num::<u32>(e, b"numFmtId"), attr(e, b"formatCode")) {
                    if section == Section::Dxfs {
                        dxf.num_fmt = Some(code);
                    } else {
                        num_fmts.insert(id, code);
                    }
                }
            }
            b"font" => {
                font = Font::default();
                if empty {
                    match section {
                        Section::Fonts => fonts.push(Font::default()),
                        Section::Dxfs => dxf.font = Some(Font::default()),
                        _ => {}
                    }
                }
            }
            b"b" => font.bold = flag(e),
            b"i" => font.italic = flag(e),
            b"strike" => font.strike = flag(e),
            b"u" => font.underline = attr(e, b"val").map(|v| v != "none").unwrap_or(true),
            b"sz" => font.size = attr(e, b"val").unwrap_or_default(),
            b"name" => font.name = attr(e, b"val").unwrap_or_default(),
            b"fill" => {
                fill = Fill::default();
                if empty && section == Section::Fills {
                    fills.push(Fill::default());
                }
            }
            b"patternFill" => fill.pattern = attr(e, b"patternType").unwrap_or_default(),
            b"gradientFill" => fill.gradient = true,
            b"fgColor" => fill.fg = color(e, theme),
            b"bgColor" => fill.bg = color(e, theme),
            b"border" => {
                border = Border::default();
                if empty && section == Section::Borders {
                    borders.push(Border::default());
                }
            }
            b"left" | b"right" | b"top" | b"bottom" | b"start" | b"end" | b"diagonal" => {
                let idx = match name.as_ref() {
                    b"left" | b"start" => Some(0),
                    b"right" | b"end" => Some(1),
                    b"top" => Some(2),
                    b"bottom" => Some(3),
                    _ => None,
                };
                if let Some(i) = idx {
                    border[i] = attr(e, b"style").filter(|s| s != "none").unwrap_or_default();
                }
                side = if empty { None } else { idx };
            }
            b"color" => {
                let c = color(e, theme);
                if let Some(i) = side {
                    if !border[i].is_empty() && !c.is_empty() && c != "#000000" {
                        border[i] = format!("{} {c}", border[i]);
                    }
                } else if !fill.gradient {
                    font.color = c;
                }
            }
            b"xf" if section == Section::CellXfs => {
                let mut s = Style::default();
                let f = attr_num::<usize>(e, b"fontId").and_then(|i| fonts.get(i)).cloned().unwrap_or_default();
                s.font = f.name;
                s.size = f.size;
                s.bold = f.bold;
                s.italic = f.italic;
                s.underline = f.underline;
                s.strike = f.strike;
                s.color = if f.color == "#000000" { String::new() } else { f.color };
                if let Some(fl) = attr_num::<usize>(e, b"fillId").and_then(|i| fills.get(i)) {
                    s.fill = fl.describe(false);
                }
                if let Some(b) = attr_num::<usize>(e, b"borderId").and_then(|i| borders.get(i)) {
                    s.border = b.clone();
                }
                s.num_fmt = fmt_of(&num_fmts, attr_num(e, b"numFmtId").unwrap_or(0));
                if s.num_fmt.eq_ignore_ascii_case("general") {
                    s.num_fmt.clear();
                }
                s.is_date = is_date_format(&s.num_fmt);
                if empty {
                    out.styles.push(s);
                } else {
                    xf = Some(s);
                }
            }
            b"alignment" => {
                if let Some(s) = xf.as_mut() {
                    s.halign = attr(e, b"horizontal").filter(|v| v != "general").unwrap_or_default();
                    s.valign = attr(e, b"vertical").filter(|v| v != "bottom").unwrap_or_default();
                    s.wrap = attr_bool(e, b"wrapText").unwrap_or(false);
                    s.shrink = attr_bool(e, b"shrinkToFit").unwrap_or(false);
                    s.indent = attr_num(e, b"indent").unwrap_or(0);
                    s.rotation = attr_num(e, b"textRotation").unwrap_or(0);
                }
            }
            b"protection" => {
                if let Some(s) = xf.as_mut() {
                    s.unlocked = attr_bool(e, b"locked") == Some(false);
                    s.formula_hidden = attr_bool(e, b"hidden").unwrap_or(false);
                }
            }
            _ => {}
        }
    }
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
