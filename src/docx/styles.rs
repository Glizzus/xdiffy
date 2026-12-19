//! Styles, document defaults and numbering: everything needed to turn "this
//! run has style X and a `<w:b/>`" into the formatting a reader sees.

use crate::doc_model::{CharFmt, List, ListKind, ParaFmt};
use crate::ooxml::dom::{self, Filter, Node};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// `<w:b/>` and `<w:b w:val="1"/>` are on, `<w:b w:val="0"/>` is off.
fn toggle(n: Node) -> bool {
    !matches!(n.attr("w:val"), Some("0" | "false" | "off"))
}

fn num<T: std::str::FromStr>(n: Node, attr: &str) -> Option<T> {
    let v = n.attr(attr)?.trim();
    // Some writers store lengths with a fraction.
    v.parse().ok().or_else(|| v.split('.').next()?.parse().ok())
}

/// A length in twentieths of a point. Transitional files store the bare
/// number; strict ones may spell a unit out (`12pt`, `0.5in`).
pub fn twips(n: Node, attr: &str) -> Option<i32> {
    let v = n.attr(attr)?.trim();
    let digits = v.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let number: f64 = digits.parse().ok()?;
    let per_unit = match &v[digits.len()..] {
        "" => 1.0,
        "pt" => 20.0,
        "in" => 1440.0,
        "cm" => 1440.0 / 2.54,
        "mm" => 144.0 / 2.54,
        "pc" | "pi" => 240.0,
        _ => return None,
    };
    Some((number * per_unit).round() as i32)
}

fn colour(v: &str) -> String {
    if v.eq_ignore_ascii_case("auto") { String::new() } else { v.to_ascii_uppercase() }
}

/// Fonts a theme stands for.
#[derive(Default, Clone)]
pub struct Theme {
    pub major: String,
    pub minor: String,
}

impl Theme {
    /// The two fonts of a theme written the usual way, found without parsing
    /// the part, which is long and holds nothing else of use here. `None` when
    /// it is written some other way (another prefix, say): then it is parsed.
    pub fn scan(xml: &[u8]) -> Option<Theme> {
        let xml = std::str::from_utf8(xml).ok()?;
        // Both fonts are in the font scheme, which comes after the long colour scheme.
        let xml = &xml[xml.find("<a:fontScheme")?..];
        let face = |open: &str, close: &str| -> Option<String> {
            let from = xml.find(open)?;
            let rest = &xml[from..from + xml[from..].find(close)?];
            let latin = &rest[rest.find("<a:latin ")?..];
            let value = &latin[latin[..latin.find('>')?].find("typeface=\"")? + 10..];
            let value = &value[..value.find('"')?];
            // A character reference in a font name: leave that to the parser.
            (!value.contains('&')).then(|| value.to_string())
        };
        Some(Theme { major: face("<a:majorFont>", "</a:majorFont>")?, minor: face("<a:minorFont>", "</a:minorFont>")? })
    }

    pub fn parse(root: Node) -> Theme {
        let face =
            |group: &str| root.find(group).and_then(|g| g.child("a:latin")).and_then(|l| l.attr("typeface")).unwrap_or("").to_string();
        Theme { major: face("a:majorFont"), minor: face("a:minorFont") }
    }

    fn font(&self, name: &str) -> Option<String> {
        let f = if name.starts_with("major") { &self.major } else { &self.minor };
        (!f.is_empty()).then(|| f.clone())
    }
}

/// Character properties as one `<w:rPr>` states them: only what it mentions.
#[derive(Default, Clone, PartialEq)]
pub struct RPr {
    pub style: Option<String>,
    font: Option<String>,
    size: Option<u32>,
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<String>,
    strike: Option<bool>,
    color: Option<String>,
    highlight: Option<String>,
    shading: Option<String>,
    vertical: Option<String>,
    caps: Option<bool>,
    small_caps: Option<bool>,
    hidden: Option<bool>,
}

impl RPr {
    pub fn parse(n: Node, theme: &Theme) -> RPr {
        let mut p = RPr::default();
        for c in n.children() {
            match c.name() {
                "w:rStyle" => p.style = c.attr("w:val").map(str::to_string),
                "w:rFonts" => {
                    // The font of Latin text. The fonts for complex and East Asian scripts are often
                    // set on their own (LibreOffice writes `w:cs=""`), and say nothing about it.
                    let named = ["w:ascii", "w:hAnsi"].iter().find_map(|a| c.attr(a)).filter(|f| !f.is_empty()).map(str::to_string);
                    let themed = || ["w:asciiTheme", "w:hAnsiTheme"].iter().find_map(|a| c.attr(a)).and_then(|t| theme.font(t));
                    // A theme reference wins over a literal name, as in Word.
                    if let Some(font) = c.attr("w:asciiTheme").and_then(|t| theme.font(t)).or(named).or_else(themed) {
                        p.font = Some(font);
                    }
                }
                // Half-points, unless a unit says otherwise.
                "w:sz" => {
                    p.size = match c.attr("w:val") {
                        Some(v) if v.ends_with(|ch: char| ch.is_ascii_alphabetic()) => twips(c, "w:val").map(|t| (t / 10) as u32),
                        _ => num(c, "w:val"),
                    }
                }
                "w:b" => p.bold = Some(toggle(c)),
                "w:i" => p.italic = Some(toggle(c)),
                "w:u" => p.underline = Some(c.attr("w:val").filter(|v| *v != "none").unwrap_or("").to_string()),
                "w:strike" | "w:dstrike" => p.strike = Some(toggle(c) || p.strike == Some(true)),
                "w:color" => p.color = c.attr("w:val").map(colour),
                "w:highlight" => p.highlight = Some(c.attr("w:val").filter(|v| *v != "none").unwrap_or("").to_string()),
                "w:shd" => p.shading = Some(c.attr("w:fill").map(colour).unwrap_or_default()),
                "w:vertAlign" => {
                    p.vertical = Some(c.attr("w:val").filter(|v| matches!(*v, "superscript" | "subscript")).unwrap_or("").to_string())
                }
                "w:caps" => p.caps = Some(toggle(c)),
                "w:smallCaps" => p.small_caps = Some(toggle(c)),
                "w:vanish" => p.hidden = Some(toggle(c)),
                _ => {}
            }
        }
        p
    }

    /// Lay `self` over `other`: what `self` mentions wins.
    fn over(&self, other: &RPr) -> RPr {
        macro_rules! pick {
            ($($f:ident),*) => { RPr { $($f: self.$f.clone().or_else(|| other.$f.clone())),* } };
        }
        pick!(style, font, size, bold, italic, underline, strike, color, highlight, shading, vertical, caps, small_caps, hidden)
    }

    /// Apply to `f`. With `toggling`, on/off properties flip what is there
    /// rather than replace it: that is how a character style meets a paragraph style.
    pub fn apply(&self, f: &mut CharFmt, toggling: bool) {
        macro_rules! set {
            ($($field:ident),*) => { $(if let Some(v) = &self.$field { f.$field = v.clone(); })* };
        }
        macro_rules! flip {
            ($($field:ident),*) => { $(if let Some(v) = self.$field { f.$field = if toggling { f.$field ^ v } else { v }; })* };
        }
        set!(font, size, underline, color, highlight, shading, vertical);
        flip!(bold, italic, strike, caps, small_caps, hidden);
    }

    /// Nothing but (perhaps) a character style: no direct formatting.
    pub fn only_style(&self) -> bool {
        RPr { style: self.style.clone(), ..Default::default() } == *self
    }
}

/// Paragraph properties as one `<w:pPr>` states them.
#[derive(Default, Clone)]
pub struct PPr {
    pub style: Option<String>,
    align: Option<String>,
    indent_left: Option<i32>,
    indent_right: Option<i32>,
    first_line: Option<i32>,
    space_before: Option<i32>,
    space_after: Option<i32>,
    line_spacing: Option<String>,
    keep_with_next: Option<bool>,
    page_break_before: Option<bool>,
    outline: Option<Option<u8>>,
    /// (numbering instance, level): either may be stated without the other.
    pub num_id: Option<u32>,
    pub level: Option<u8>,
}

impl PPr {
    pub fn parse(n: Node) -> PPr {
        let mut p = PPr::default();
        for c in n.children() {
            match c.name() {
                "w:pStyle" => p.style = c.attr("w:val").map(str::to_string),
                "w:jc" => {
                    p.align = Some(
                        match c.attr("w:val").unwrap_or("") {
                            "center" => "center",
                            "right" | "end" => "right",
                            "both" | "distribute" => "justify",
                            _ => "",
                        }
                        .to_string(),
                    )
                }
                "w:ind" => {
                    p.indent_left = twips(c, "w:left").or_else(|| twips(c, "w:start")).or(p.indent_left);
                    p.indent_right = twips(c, "w:right").or_else(|| twips(c, "w:end")).or(p.indent_right);
                    p.first_line = twips(c, "w:hanging").map(|h| -h).or_else(|| twips(c, "w:firstLine")).or(p.first_line);
                }
                "w:spacing" => {
                    p.space_before = twips(c, "w:before").or(p.space_before);
                    p.space_after = twips(c, "w:after").or(p.space_after);
                    if let Some(line) = twips(c, "w:line") {
                        p.line_spacing = Some(match c.attr("w:lineRule") {
                            Some("exact") => format!("exactly {}", crate::doc_model::points(line)),
                            Some("atLeast") => format!("at least {}", crate::doc_model::points(line)),
                            _ if line == 240 => String::new(),
                            _ => format!("{}×", (line as f64 / 240.0 * 100.0).round() / 100.0),
                        });
                    }
                }
                "w:keepNext" => p.keep_with_next = Some(toggle(c)),
                "w:pageBreakBefore" => p.page_break_before = Some(toggle(c)),
                "w:outlineLvl" => p.outline = Some(num::<u8>(c, "w:val").filter(|l| *l < 9).map(|l| l + 1)),
                "w:numPr" => {
                    p.num_id = c.child("w:numId").and_then(|x| num(x, "w:val")).or(p.num_id);
                    p.level = c.child("w:ilvl").and_then(|x| num(x, "w:val")).or(p.level);
                }
                _ => {}
            }
        }
        p
    }

    fn over(&self, other: &PPr) -> PPr {
        macro_rules! pick {
            ($($f:ident),*) => { PPr { $($f: self.$f.clone().or_else(|| other.$f.clone())),* } };
        }
        pick!(
            style,
            align,
            indent_left,
            indent_right,
            first_line,
            space_before,
            space_after,
            line_spacing,
            keep_with_next,
            page_break_before,
            outline,
            num_id,
            level
        )
    }

    pub fn apply(&self, f: &mut ParaFmt) {
        macro_rules! set {
            ($($field:ident),*) => { $(if let Some(v) = &self.$field { f.$field = v.clone(); })* };
        }
        set!(
            align,
            indent_left,
            indent_right,
            first_line,
            space_before,
            space_after,
            line_spacing,
            keep_with_next,
            page_break_before,
            outline
        );
    }
}

struct RawStyle {
    name: String,
    based_on: Option<String>,
    rpr: RPr,
    ppr: PPr,
}

/// A style with its whole `basedOn` chain folded in.
#[derive(Clone, Default)]
pub struct Resolved {
    pub name: String,
    /// Name of the style this one is based on.
    pub parent: Option<String>,
    pub rpr: RPr,
    pub ppr: PPr,
}

type Known = &'static [&'static str];

/// The styles of a document. A document defines many more styles than it uses
/// (Word writes dozens), so the part is read in outline, and a style is parsed
/// when it is first asked for.
#[derive(Default)]
pub struct Styles {
    xml: Arc<Vec<u8>>,
    outline: dom::Outline,
    known: Option<Known>,
    theme: Theme,
    /// Where each style is in the tree, and whether it is a paragraph style.
    by_id: HashMap<String, (u32, bool)>,
    /// The styles asked for so far.
    seen: Mutex<HashMap<u32, Arc<RawStyle>>>,
    /// The same with what they inherit folded in.
    resolved: Mutex<HashMap<u32, Arc<Resolved>>>,
    default_rpr: RPr,
    default_ppr: PPr,
    /// Id of the paragraph style applied when a paragraph names none.
    pub default_paragraph: Option<String>,
    /// Id of the table style applied when a table names none.
    pub default_table: Option<String>,
}

/// Name given to the document defaults where styles are listed.
pub const DEFAULTS: &str = "(document defaults)";

impl Styles {
    /// Read the styles part. `skip` and `known` are for the tree builder (see `dom::Filter`).
    pub fn parse(xml: &Arc<Vec<u8>>, theme: &Theme, skip: &[&str], known: Known) -> Result<Styles, String> {
        let outline = dom::Outline::parse(xml, Filter { skip, known: Some(known) })?;
        let mut s = Styles { xml: xml.clone(), known: Some(known), theme: theme.clone(), ..Default::default() };
        for c in outline.root().children() {
            match c.name() {
                "w:docDefaults" => {
                    let Some(tree) = outline.open(xml, c.index(), Filter { skip: &[], known: s.known }) else { continue };
                    let c = tree.root();
                    if let Some(r) = c.find("w:rPrDefault").and_then(|d| d.child("w:rPr")) {
                        s.default_rpr = RPr::parse(r, theme);
                    }
                    if let Some(p) = c.find("w:pPrDefault").and_then(|d| d.child("w:pPr")) {
                        s.default_ppr = PPr::parse(p);
                    }
                }
                "w:style" => {
                    let Some(id) = c.attr("w:styleId") else { continue };
                    let kind = c.attr("w:type");
                    if c.attr("w:default").is_some_and(|v| !matches!(v, "0" | "false")) {
                        match kind {
                            Some("paragraph") => s.default_paragraph = Some(id.to_string()),
                            Some("table") => s.default_table = Some(id.to_string()),
                            _ => {}
                        }
                    }
                    s.by_id.insert(id.to_string(), (c.index(), kind == Some("paragraph")));
                }
                _ => {}
            }
        }
        s.outline = outline;
        Ok(s)
    }

    fn get(&self, id: &str) -> Option<Arc<RawStyle>> {
        let &(at, _) = self.by_id.get(id)?;
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(known) = seen.get(&at) {
            return Some(known.clone());
        }
        let tree = self.outline.open(&self.xml, at, Filter { skip: &[], known: self.known })?;
        let c = tree.root();
        let style = Arc::new(RawStyle {
            name: c.val("w:name").unwrap_or(id).to_string(),
            based_on: c.val("w:basedOn").map(str::to_string),
            rpr: c.child("w:rPr").map(|r| RPr::parse(r, &self.theme)).unwrap_or_default(),
            ppr: c.child("w:pPr").map(PPr::parse).unwrap_or_default(),
        });
        seen.insert(at, style.clone());
        Some(style)
    }

    /// The style `id` with everything it inherits from the styles it is based on.
    pub fn resolve(&self, id: &str) -> Option<Arc<Resolved>> {
        let at = self.by_id.get(id)?.0;
        if let Some(known) = self.resolved.lock().unwrap_or_else(|e| e.into_inner()).get(&at) {
            return Some(known.clone());
        }
        let first = self.get(id)?;
        let mut out = Resolved {
            name: first.name.clone(),
            parent: first.based_on.as_ref().and_then(|p| self.get(p)).map(|p| p.name.clone()),
            rpr: first.rpr.clone(),
            ppr: first.ppr.clone(),
        };
        let mut next = first.based_on.clone();
        // A chain longer than this is a cycle.
        for _ in 0..32 {
            let Some(parent) = next.as_deref().and_then(|p| self.get(p)) else { break };
            out.rpr = out.rpr.over(&parent.rpr);
            out.ppr = out.ppr.over(&parent.ppr);
            next = parent.based_on.clone();
        }
        let out = Arc::new(out);
        self.resolved.lock().unwrap_or_else(|e| e.into_inner()).insert(at, out.clone());
        Some(out)
    }

    pub fn parent_id(&self, id: &str) -> Option<String> {
        self.get(id)?.based_on.clone()
    }

    pub fn is_paragraph(&self, id: &str) -> bool {
        self.by_id.get(id).is_some_and(|s| s.1)
    }

    /// Whether `id` names a style at all.
    pub fn has(&self, id: &str) -> bool {
        self.by_id.contains_key(id)
    }

    /// Formatting of text and paragraphs that no style touches.
    pub fn defaults(&self) -> (CharFmt, ParaFmt) {
        // What the format prescribes when a file leaves the defaults out.
        let mut chars = CharFmt { font: "Times New Roman".into(), size: 20, ..Default::default() };
        self.default_rpr.apply(&mut chars, false);
        let mut para = ParaFmt::default();
        self.default_ppr.apply(&mut para);
        (chars, para)
    }
}

/// Heading level a style name implies when the style does not state one.
pub fn heading_level(style_name: &str) -> Option<u8> {
    let (word, number) = style_name.split_at_checked(8)?;
    let n: u8 = number.trim().parse().ok().filter(|_| word.eq_ignore_ascii_case("heading "))?;
    (1..=9).contains(&n).then_some(n)
}

struct Level {
    ilvl: u8,
    format: String,
    /// Paragraph style that puts a paragraph on this level.
    style: Option<String>,
}

#[derive(Default)]
struct Abstract {
    levels: Vec<Level>,
    /// Numbering style that holds the real definition.
    link: Option<String>,
}

#[derive(Default)]
struct Lists {
    abstracts: HashMap<String, Abstract>,
    /// Numbering instance -> (abstract definition, level formats it overrides).
    nums: HashMap<u32, (String, Vec<Level>)>,
}

/// The numbering part: read when the first paragraph in a list turns up,
/// since most documents carry one and many have no lists.
#[derive(Default)]
pub struct Numbering {
    xml: Arc<Vec<u8>>,
    known: Option<Known>,
    lists: OnceLock<Lists>,
}

fn level(n: Node) -> Option<Level> {
    Some(Level {
        ilvl: num(n, "w:ilvl")?,
        format: n.val("w:numFmt").unwrap_or("decimal").to_string(),
        style: n.val("w:pStyle").map(str::to_string),
    })
}

impl Numbering {
    pub fn new(xml: &Arc<Vec<u8>>, known: Known) -> Result<Numbering, String> {
        // Well formed or an error, whether or not anything is numbered.
        dom::check(xml)?;
        Ok(Numbering { xml: xml.clone(), known: Some(known), lists: OnceLock::new() })
    }

    fn lists(&self) -> &Lists {
        self.lists.get_or_init(|| {
            // A part that does not parse numbers nothing.
            let Ok(tree) = dom::parse_with(&self.xml, Filter { skip: &[], known: self.known }) else { return Lists::default() };
            Self::parse(tree.root())
        })
    }

    fn parse(root: Node) -> Lists {
        let mut out = Lists::default();
        for c in root.children() {
            match c.name() {
                "w:abstractNum" => {
                    let Some(id) = c.attr("w:abstractNumId") else { continue };
                    let a = Abstract {
                        levels: c.children_named("w:lvl").filter_map(level).collect(),
                        link: c.val("w:numStyleLink").map(str::to_string),
                    };
                    out.abstracts.insert(id.to_string(), a);
                }
                "w:num" => {
                    let (Some(id), Some(a)) = (num(c, "w:numId"), c.val("w:abstractNumId")) else { continue };
                    let overrides = c.children_named("w:lvlOverride").filter_map(|o| o.child("w:lvl")).filter_map(level).collect();
                    out.nums.insert(id, (a.to_string(), overrides));
                }
                _ => {}
            }
        }
        out
    }

    fn definition<'a>(&'a self, num_id: u32, styles: &Styles) -> Option<(&'a Abstract, &'a [Level])> {
        let lists = self.lists();
        let (abs, overrides) = lists.nums.get(&num_id)?;
        let mut a = lists.abstracts.get(abs)?;
        // A definition may only point at a numbering style, whose own numbering holds the levels.
        if a.levels.is_empty()
            && let Some(linked) = a.link.as_ref().and_then(|s| styles.resolve(s)).and_then(|s| s.ppr.num_id)
            && let Some((target, _)) = lists.nums.get(&linked)
        {
            a = lists.abstracts.get(target)?;
        }
        Some((a, overrides))
    }

    /// The list a paragraph is in, given its numbering instance, the level it
    /// states (if any) and its paragraph style.
    pub fn list(&self, num_id: Option<u32>, ilvl: Option<u8>, style_id: Option<&str>, styles: &Styles) -> Option<List> {
        let num_id = num_id.filter(|n| *n != 0)?;
        let (a, overrides) = self.definition(num_id, styles)?;
        let ilvl =
            ilvl.or_else(|| style_id.and_then(|s| a.levels.iter().find(|l| l.style.as_deref() == Some(s))).map(|l| l.ilvl)).unwrap_or(0);
        let format = overrides.iter().chain(&a.levels).find(|l| l.ilvl == ilvl).map(|l| l.format.as_str()).unwrap_or("decimal").to_string();
        let kind = match format.as_str() {
            "none" => return None,
            "bullet" => ListKind::Bullet,
            _ => ListKind::Numbered,
        };
        Some(List { kind, level: ilvl + 1 })
    }
}
