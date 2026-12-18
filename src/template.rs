//! Brace-style template awareness: `{{ value }}` and `{% tag %}`.

/// Result of scanning one text for template tags.
#[derive(Debug, Default, PartialEq)]
pub struct Scan {
    /// Normalised tags, e.g. `{{ customer.name }}`, `{% for x in xs %}`.
    pub tags: Vec<String>,
    /// Description of a brace problem, if any.
    pub problem: Option<&'static str>,
}

fn normalise(open: &str, inner: &str, close: &str) -> String {
    // `{{- x -}}` / `{%+ x %}` only control surrounding whitespace: same tag.
    let inner = inner.strip_prefix(['-', '+']).unwrap_or(inner);
    let inner = inner.strip_suffix(['-', '+']).unwrap_or(inner);
    let inner = inner.split_whitespace().collect::<Vec<_>>().join(" ");
    if inner.is_empty() { format!("{open} {close}") } else { format!("{open} {inner} {close}") }
}

pub fn scan(text: &str) -> Scan {
    let mut out = Scan::default();
    if !text.contains('{') && !text.contains('}') {
        return out;
    }
    let b = text.as_bytes();
    let mut i = 0;
    while i + 1 < b.len() {
        let pair = (b[i], b[i + 1]);
        let (open, close) = match pair {
            (b'{', b'{') => ("{{", "}}"),
            (b'{', b'%') => ("{%", "%}"),
            (b'{', b'#') => ("{#", "#}"),
            (b'}', b'}') => {
                out.problem.get_or_insert("closing }} without opening {{");
                i += 2;
                continue;
            }
            (b'%', b'}') => {
                out.problem.get_or_insert("closing %} without opening {%");
                i += 2;
                continue;
            }
            _ => {
                i += 1;
                continue;
            }
        };
        let rest = &text[i + 2..];
        match rest.find(close) {
            Some(end) => {
                let inner = &rest[..end];
                if inner.contains("{{") || inner.contains("{%") {
                    out.problem.get_or_insert("nested or unclosed opening braces");
                } else if open == "{{" && (inner.starts_with('{') || rest[end + 2..].starts_with('}')) {
                    out.problem.get_or_insert("three braces where two are expected");
                }
                if open != "{#" {
                    if inner.trim().is_empty() {
                        out.problem.get_or_insert("empty placeholder");
                    }
                    out.tags.push(normalise(open, inner, close));
                }
                i += 2 + end + 2;
            }
            None => {
                out.problem.get_or_insert(if open == "{{" { "opening {{ without closing }}" } else { "unclosed template tag" });
                i += 2;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_tags() {
        let s = scan("Hello {{name}} and {{  user.email | upper }}{% if x %}!{% endif %}");
        assert_eq!(s.tags, ["{{ name }}", "{{ user.email | upper }}", "{% if x %}", "{% endif %}"]);
        assert_eq!(s.problem, None);
    }

    #[test]
    fn flags_problems() {
        assert!(scan("{{ total }").problem.is_some());
        assert!(scan("total }}").problem.is_some());
        assert!(scan("{{ a {{ b }}").problem.is_some());
        assert!(scan("{{ }}").problem.is_some());
        assert!(scan("plain {text} with single braces").problem.is_none());
        assert!(scan("{# note #} {{ ok }}").problem.is_none());
        assert!(scan("{{{ triple }}}").problem.is_some());
    }

    #[test]
    fn whitespace_control_is_the_same_tag() {
        assert_eq!(scan("{%- endfor -%}{{- x -}}").tags, ["{% endfor %}", "{{ x }}"]);
    }
}
