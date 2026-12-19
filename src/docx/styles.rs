//! Styles, document defaults and numbering: everything needed to turn "this
//! run has style X and a `<w:b/>`" into the formatting a reader sees.

use super::KNOWN;
use crate::doc_model::{CharFmt, List, ListKind, ParaFmt, points};
use crate::ooxml::dom::{self, Filter, Node, Tree};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

/// For a part, or a piece of one, of which everything this reader knows the name of is wanted.
const WHOLE: Filter = Filter { skip: &[], known: Some(KNOWN) };

/// `<w:b/>` and `<w:b w:val="1"/>` are on, `<w:b w:val="0"/>` is off.
pub fn toggle(n: Node) -> bool {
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
    major: String,
    minor: String,
}

impl Theme {
    /// The fonts of the theme part `xml`.
    pub fn read(xml: &[u8]) -> Result<Theme, String> {
        if let Some(theme) = Theme::scan(xml) {
            return Ok(theme);
        }
        // Written some other way: parsed, without its elements that are large and never read.
        let skip = &["a:clrScheme", "a:fmtScheme", "a:objectDefaults", "a:extraClrSchemeLst", "a:custClrLst", "a:extLst"];
        let tree = dom::parse_with(xml, Filter { skip, known: Some(KNOWN) })?;
        let face = |group: &str| {
            let latin = tree.root().find(group).and_then(|g| g.child("a:latin"));
            latin.and_then(|l| l.attr("typeface")).unwrap_or("").to_string()
        };
        Ok(Theme { major: face("a:majorFont"), minor: face("a:minorFont") })
    }

    /// The two fonts of a theme written the usual way, found without parsing
    /// the part, which is long and holds nothing else of use here. `None` when
    /// it is written some other way (another prefix, say).
    fn scan(xml: &[u8]) -> Option<Theme> {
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

    fn font(&self, name: &str) -> Option<String> {
        let f = if name.starts_with("major") { &self.major } else { &self.minor };
        (!f.is_empty()).then(|| f.clone())
    }
}

/// Lay the character properties one `<w:rPr>` states over `f`: what it does not mention stays.
pub fn chars(rpr: Node, theme: &Theme, f: &mut CharFmt) {
    // Struck through once or twice is one property stated by two elements: either being on is enough.
    let mut struck = false;
    for c in rpr.children() {
        match c.name() {
            "w:rFonts" => {
                // The font of Latin text. The fonts for complex and East Asian scripts are often
                // set on their own (LibreOffice writes `w:cs=""`), and say nothing about it.
                let named = ["w:ascii", "w:hAnsi"].iter().find_map(|a| c.attr(a)).filter(|f| !f.is_empty()).map(str::to_string);
                let themed = || ["w:asciiTheme", "w:hAnsiTheme"].iter().find_map(|a| c.attr(a)).and_then(|t| theme.font(t));
                // A theme reference wins over a literal name, as in Word.
                if let Some(font) = c.attr("w:asciiTheme").and_then(|t| theme.font(t)).or(named).or_else(themed) {
                    f.font = font;
                }
            }
            // Half-points, unless a unit says otherwise.
            "w:sz" => {
                let size = match c.attr("w:val") {
                    Some(v) if v.ends_with(|ch: char| ch.is_ascii_alphabetic()) => twips(c, "w:val").map(|t| (t / 10) as u32),
                    _ => num(c, "w:val"),
                };
                f.size = size.unwrap_or(f.size);
            }
            "w:b" => f.bold = toggle(c),
            "w:i" => f.italic = toggle(c),
            "w:u" => f.underline = c.attr("w:val").filter(|v| *v != "none").unwrap_or("").to_string(),
            "w:strike" | "w:dstrike" => {
                struck |= toggle(c);
                f.strike = struck;
            }
            "w:color" => {
                if let Some(v) = c.attr("w:val") {
                    f.color = colour(v);
                }
            }
            "w:highlight" => f.highlight = c.attr("w:val").filter(|v| *v != "none").unwrap_or("").to_string(),
            "w:shd" => f.shading = c.attr("w:fill").map(colour).unwrap_or_default(),
            "w:vertAlign" => f.vertical = c.attr("w:val").filter(|v| matches!(*v, "superscript" | "subscript")).unwrap_or("").to_string(),
            "w:caps" => f.caps = toggle(c),
            "w:smallCaps" => f.small_caps = toggle(c),
            "w:vanish" => f.hidden = toggle(c),
            _ => {}
        }
    }
}

/// Lay the paragraph properties one `<w:pPr>` states over `f`: what it does not mention stays.
pub fn para(ppr: Node, f: &mut ParaFmt) {
    for c in ppr.children() {
        match c.name() {
            "w:jc" => {
                f.align = match c.attr("w:val").unwrap_or("") {
                    "center" => "center",
                    "right" | "end" => "right",
                    "both" | "distribute" => "justify",
                    _ => "",
                }
                .to_string()
            }
            "w:ind" => {
                f.indent_left = twips(c, "w:left").or_else(|| twips(c, "w:start")).unwrap_or(f.indent_left);
                f.indent_right = twips(c, "w:right").or_else(|| twips(c, "w:end")).unwrap_or(f.indent_right);
                f.first_line = twips(c, "w:hanging").map(|h| -h).or_else(|| twips(c, "w:firstLine")).unwrap_or(f.first_line);
            }
            "w:spacing" => {
                f.space_before = twips(c, "w:before").unwrap_or(f.space_before);
                f.space_after = twips(c, "w:after").unwrap_or(f.space_after);
                if let Some(line) = twips(c, "w:line") {
                    f.line_spacing = match c.attr("w:lineRule") {
                        Some("exact") => format!("exactly {}", points(line)),
                        Some("atLeast") => format!("at least {}", points(line)),
                        _ if line == 240 => String::new(),
                        _ => format!("{}×", (line as f64 / 240.0 * 100.0).round() / 100.0),
                    };
                }
            }
            "w:keepNext" => f.keep_with_next = toggle(c),
            "w:pageBreakBefore" => f.page_break_before = toggle(c),
            "w:outlineLvl" => f.outline = num::<u8>(c, "w:val").filter(|l| *l < 9).map(|l| l + 1),
            _ => {}
        }
    }
}

/// The numbering a `<w:pPr>` names, as (instance, level): either may be stated without the other.
pub fn numbering(ppr: Node) -> (Option<u32>, Option<u8>) {
    let mut out = (None, None);
    for c in ppr.children_named("w:numPr") {
        out.0 = c.child("w:numId").and_then(|x| num(x, "w:val")).or(out.0);
        out.1 = c.child("w:ilvl").and_then(|x| num(x, "w:val")).or(out.1);
    }
    out
}

/// A style with its whole `basedOn` chain.
pub struct Resolved {
    pub name: String,
    /// Name and id of the style this one is based on.
    pub parent: Option<String>,
    pub based_on: Option<String>,
    /// The numbering the style puts its paragraphs in, see `numbering`.
    pub num_id: Option<u32>,
    pub level: Option<u8>,
    /// The style's own element after those of the styles it is based on, furthest first.
    chain: Vec<Tree>,
}

impl Resolved {
    /// Lay the style over `f` and, if it is to say anything about paragraphs, over `p`: what a style
    /// states itself wins over what it inherits. With `toggling`, on/off properties flip what is
    /// there rather than replace it: that is how a character style meets a paragraph style.
    pub fn apply(&self, theme: &Theme, f: &mut CharFmt, mut p: Option<&mut ParaFmt>, toggling: bool) {
        let switches = |f: &mut CharFmt| {
            [&mut f.bold, &mut f.italic, &mut f.strike, &mut f.caps, &mut f.small_caps, &mut f.hidden].map(std::mem::take)
        };
        // To flip, the chain is laid over switches that are all off: the ones it leaves on are the ones to flip.
        let was = if toggling { switches(f) } else { [false; 6] };
        for style in &self.chain {
            if let Some(rpr) = style.root().child("w:rPr") {
                chars(rpr, theme, f);
            }
            if let (Some(ppr), Some(p)) = (style.root().child("w:pPr"), p.as_deref_mut()) {
                para(ppr, p);
            }
        }
        if toggling {
            let flip = switches(f);
            [f.bold, f.italic, f.strike, f.caps, f.small_caps, f.hidden] = std::array::from_fn(|i| was[i] ^ flip[i]);
        }
    }
}

/// Where a style is in the outline, and what has been made of it.
struct Style {
    at: u32,
    paragraph: bool,
    resolved: OnceLock<Option<Arc<Resolved>>>,
}

/// The styles of a document. A document defines many more styles than it uses
/// (Word writes dozens), so the part is read in outline, and a style is parsed
/// when it is first asked for.
#[derive(Default)]
pub struct Styles {
    xml: Arc<Vec<u8>>,
    outline: dom::Outline,
    theme: Theme,
    by_id: HashMap<String, Style>,
    /// The `<w:docDefaults>` element.
    defaults: Option<Tree>,
    /// Id of the paragraph style applied when a paragraph names none.
    pub default_paragraph: Option<String>,
    /// Id of the table style applied when a table names none.
    pub default_table: Option<String>,
}

/// Name given to the document defaults where styles are listed.
pub const DEFAULTS: &str = "(document defaults)";

impl Styles {
    /// Read the styles part, whose fonts `theme` names.
    pub fn parse(xml: &Arc<Vec<u8>>, theme: &Theme) -> Result<Styles, String> {
        // Latent styles are many and never read.
        let outline = dom::Outline::parse(xml, Filter { skip: &["w:latentStyles"], known: Some(KNOWN) })?;
        let mut s = Styles { xml: xml.clone(), theme: theme.clone(), ..Default::default() };
        for c in outline.root().children() {
            match c.name() {
                "w:docDefaults" => s.defaults = outline.open(xml, c.index(), WHOLE),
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
                    let style = Style { at: c.index(), paragraph: kind == Some("paragraph"), resolved: OnceLock::new() };
                    s.by_id.insert(id.to_string(), style);
                }
                _ => {}
            }
        }
        s.outline = outline;
        Ok(s)
    }

    /// The style `id` with everything it inherits from the styles it is based on.
    pub fn resolve(&self, id: &str) -> Option<Arc<Resolved>> {
        self.by_id.get(id)?.resolved.get_or_init(|| self.chain(id).map(Arc::new)).clone()
    }

    fn chain(&self, id: &str) -> Option<Resolved> {
        // The style and the ones it is based on, nearest first.
        let mut chain: Vec<(String, Tree)> = Vec::new();
        let mut next = Some(id.to_string());
        // A chain longer than this is a cycle.
        while chain.len() <= 32
            && let Some(id) = next.take()
            && let Some(tree) = self.by_id.get(&id).and_then(|s| self.outline.open(&self.xml, s.at, WHOLE))
        {
            next = tree.root().val("w:basedOn").map(str::to_string);
            chain.push((id, tree));
        }
        let name = |(id, tree): &(String, Tree)| tree.root().val("w:name").unwrap_or(id).to_string();
        let stated = chain.iter().filter_map(|(_, tree)| tree.root().child("w:pPr")).map(numbering);
        Some(Resolved {
            name: name(chain.first()?),
            parent: chain.get(1).map(name),
            based_on: chain[0].1.root().val("w:basedOn").map(str::to_string),
            num_id: stated.clone().find_map(|n| n.0),
            level: stated.clone().find_map(|n| n.1),
            chain: chain.into_iter().rev().map(|(_, tree)| tree).collect(),
        })
    }

    pub fn is_paragraph(&self, id: &str) -> bool {
        self.by_id.get(id).is_some_and(|s| s.paragraph)
    }

    /// Whether `id` names a style at all.
    pub fn has(&self, id: &str) -> bool {
        self.by_id.contains_key(id)
    }

    /// Formatting of text and paragraphs that no style touches.
    pub fn defaults(&self) -> (CharFmt, ParaFmt) {
        // What the format prescribes when a file leaves the defaults out.
        let mut f = (CharFmt { font: "Times New Roman".into(), size: 20, ..Default::default() }, ParaFmt::default());
        if let Some(root) = self.defaults.as_ref().map(Tree::root) {
            if let Some(rpr) = root.find("w:rPrDefault").and_then(|d| d.child("w:rPr")) {
                chars(rpr, &self.theme, &mut f.0);
            }
            if let Some(ppr) = root.find("w:pPrDefault").and_then(|d| d.child("w:pPr")) {
                para(ppr, &mut f.1);
            }
        }
        f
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
struct Lists {
    /// Abstract definition -> (its levels, the numbering style that holds the real definition).
    abstracts: HashMap<String, (Vec<Level>, Option<String>)>,
    /// Numbering instance -> (abstract definition, level formats it overrides).
    nums: HashMap<u32, (String, Vec<Level>)>,
}

/// The numbering part: read when the first paragraph in a list turns up,
/// since most documents carry one and many have no lists.
#[derive(Default)]
pub struct Numbering {
    xml: Arc<Vec<u8>>,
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
    pub fn new(xml: &Arc<Vec<u8>>) -> Result<Numbering, String> {
        // Well formed or an error, whether or not anything is numbered.
        dom::check(xml)?;
        Ok(Numbering { xml: xml.clone(), lists: OnceLock::new() })
    }

    fn lists(&self) -> &Lists {
        self.lists.get_or_init(|| {
            let mut out = Lists::default();
            // A part that does not parse numbers nothing.
            let Ok(tree) = dom::parse_with(&self.xml, WHOLE) else { return out };
            for c in tree.root().children() {
                match c.name() {
                    "w:abstractNum" => {
                        let Some(id) = c.attr("w:abstractNumId") else { continue };
                        let levels = c.children_named("w:lvl").filter_map(level).collect();
                        out.abstracts.insert(id.to_string(), (levels, c.val("w:numStyleLink").map(str::to_string)));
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
        })
    }

    /// The list a paragraph is in, given its numbering instance, the level it
    /// states (if any) and its paragraph style.
    pub fn list(&self, num_id: Option<u32>, ilvl: Option<u8>, style_id: Option<&str>, styles: &Styles) -> Option<List> {
        let num_id = num_id.filter(|n| *n != 0)?;
        let lists = self.lists();
        let (abs, overrides) = lists.nums.get(&num_id)?;
        let (mut levels, link) = lists.abstracts.get(abs).map(|a| (&a.0, a.1.as_deref()))?;
        // A definition may only point at a numbering style, whose own numbering holds the levels.
        if levels.is_empty()
            && let Some(linked) = link.and_then(|s| styles.resolve(s)).and_then(|s| s.num_id)
            && let Some((target, _)) = lists.nums.get(&linked)
        {
            levels = &lists.abstracts.get(target)?.0;
        }
        let ilvl =
            ilvl.or_else(|| style_id.and_then(|s| levels.iter().find(|l| l.style.as_deref() == Some(s))).map(|l| l.ilvl)).unwrap_or(0);
        let kind = match overrides.iter().chain(levels).find(|l| l.ilvl == ilvl).map_or("decimal", |l| l.format.as_str()) {
            "none" => return None,
            "bullet" => ListKind::Bullet,
            _ => ListKind::Numbered,
        };
        Some(List { kind, level: ilvl + 1 })
    }
}
