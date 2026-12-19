//! A small element tree for the parts where structure matters more than speed
//! (WordprocessingML). Names are resolved through their namespaces to fixed
//! prefixes, so `<w:p>`, `<ns0:p>` and a default-namespace `<p>` all read as `w:p`,
//! and the transitional and strict vocabularies read the same.

use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{PrefixDeclaration, ResolveResult};
use quick_xml::reader::NsReader;

#[derive(Debug, Default, Clone)]
pub struct Node {
    /// Canonical `prefix:local` name; elements of unknown namespaces keep their local name behind `?:`.
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
    /// Character data directly inside this element.
    pub text: String,
}

impl Node {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// `w:val` of the child called `name`.
    pub fn val(&self, name: &str) -> Option<&str> {
        self.child(name).and_then(|c| c.attr("w:val"))
    }

    /// First descendant called `name`, depth first.
    pub fn find(&self, name: &str) -> Option<&Node> {
        self.children.iter().find_map(|c| if c.name == name { Some(c) } else { c.find(name) })
    }
}

/// The prefix a namespace is known by here.
fn prefix_of(ns: &[u8]) -> &'static str {
    let ns = std::str::from_utf8(ns).unwrap_or("");
    // Strict documents use purl.oclc.org names for the same vocabularies.
    let tail = ns
        .strip_prefix("http://schemas.openxmlformats.org/")
        .or_else(|| ns.strip_prefix("http://purl.oclc.org/ooxml/"))
        .map(|t| t.replace("/2006", ""));
    match tail.as_deref() {
        Some("wordprocessingml/main") => return "w",
        Some("officeDocument/relationships") => return "r",
        Some("drawingml/wordprocessingDrawing") => return "wp",
        Some("drawingml/main") => return "a",
        Some("drawingml/picture") => return "pic",
        Some("officeDocument/math") => return "m",
        Some("markup-compatibility") => return "mc",
        Some("package/relationships") => return "rel",
        _ => {}
    }
    match ns {
        "urn:schemas-microsoft-com:vml" => "v",
        "urn:schemas-microsoft-com:office:office" => "o",
        "http://schemas.microsoft.com/office/word/2010/wordprocessingShape" => "wps",
        "http://schemas.microsoft.com/office/word/2010/wordml" => "w14",
        "http://www.w3.org/XML/1998/namespace" => "xml",
        _ => "?",
    }
}

fn open(reader: &NsReader<&[u8]>, e: &BytesStart) -> Node {
    let (ns, local) = reader.resolve_element(e.name());
    let prefix = match ns {
        ResolveResult::Bound(ns) => prefix_of(ns.as_ref()),
        _ => "?",
    };
    let mut node = Node { name: format!("{prefix}:{}", String::from_utf8_lossy(local.as_ref())), ..Default::default() };
    for a in e.attributes().with_checks(false).flatten() {
        if a.key.as_namespace_binding().is_some_and(|b| matches!(b, PrefixDeclaration::Default | PrefixDeclaration::Named(_))) {
            continue;
        }
        let (ns, local) = reader.resolve_attribute(a.key);
        let local = String::from_utf8_lossy(local.as_ref()).into_owned();
        let key = match ns {
            ResolveResult::Bound(ns) => format!("{}:{local}", prefix_of(ns.as_ref())),
            _ => local,
        };
        let value = match a.unescape_value() {
            Ok(v) => v.into_owned(),
            Err(_) => String::from_utf8_lossy(&a.value).into_owned(),
        };
        node.attrs.push((key, value));
    }
    node
}

/// Parse a whole part. The error says where the XML stops making sense.
pub fn parse(xml: &[u8]) -> Result<Node, String> {
    let mut reader = NsReader::from_reader(xml);
    let mut stack: Vec<Node> = vec![Node::default()];
    let close = |stack: &mut Vec<Node>| {
        let done = stack.pop().expect("an open element");
        stack.last_mut().expect("the document node").children.push(done);
    };
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => stack.push(open(&reader, &e)),
            Ok(Event::Empty(e)) => {
                stack.push(open(&reader, &e));
                close(&mut stack);
            }
            Ok(Event::End(_)) => {
                if stack.len() < 2 {
                    return Err("truncated or malformed XML: unexpected closing tag".into());
                }
                close(&mut stack);
            }
            Ok(Event::Text(t)) => {
                let top = stack.last_mut().expect("the document node");
                match t.unescape() {
                    Ok(s) => top.text.push_str(&s),
                    Err(_) => top.text.push_str(&String::from_utf8_lossy(&t)),
                }
            }
            Ok(Event::CData(t)) => stack.last_mut().expect("the document node").text.push_str(&String::from_utf8_lossy(&t)),
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("truncated or malformed XML: {e}")),
            _ => {}
        }
    }
    if stack.len() != 1 {
        return Err(format!("truncated or malformed XML: <{}> is never closed", stack.last().map(|n| n.name.as_str()).unwrap_or("?")));
    }
    let mut doc = stack.pop().expect("the document node");
    if doc.children.is_empty() {
        return Err("truncated or malformed XML: no root element".into());
    }
    Ok(doc.children.swap_remove(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_follow_namespaces_not_spelling() {
        let w = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        let strict = "http://purl.oclc.org/ooxml/wordprocessingml/main";
        for xml in [
            format!(r#"<w:p xmlns:w="{w}"><w:r w:rsidR="1"><w:t xml:space="preserve">a &amp; b</w:t></w:r></w:p>"#),
            format!(r#"<p xmlns="{w}" xmlns:x="{w}"><r x:rsidR="1"><t xml:space="preserve">a &amp; b</t></r></p>"#),
            format!(r#"<n:p xmlns:n="{strict}"><n:r n:rsidR="1"><n:t xml:space="preserve">a &amp; b</n:t></n:r></n:p>"#),
        ] {
            let p = parse(xml.as_bytes()).unwrap();
            assert_eq!(p.name, "w:p");
            let r = p.child("w:r").unwrap();
            assert_eq!(r.attr("w:rsidR"), Some("1"));
            let t = r.child("w:t").unwrap();
            assert_eq!((t.text.as_str(), t.attr("xml:space")), ("a & b", Some("preserve")));
        }
    }

    #[test]
    fn malformed_input_is_an_error() {
        assert!(parse(b"<a><b></a>").is_err());
        assert!(parse(b"<a><b>").unwrap_err().contains("never closed"));
        assert!(parse(b"").is_err());
    }
}
