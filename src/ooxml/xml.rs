//! Small helpers over quick-xml.

use quick_xml::events::BytesStart;

/// Attribute value by local name (namespace prefix ignored).
pub fn attr(e: &BytesStart, name: &[u8]) -> Option<String> {
    for a in e.attributes().with_checks(false).flatten() {
        if a.key.local_name().as_ref() == name {
            return match a.unescape_value() {
                Ok(v) => Some(v.into_owned()),
                Err(_) => Some(String::from_utf8_lossy(&a.value).into_owned()),
            };
        }
    }
    None
}

/// Attribute value by exact qualified name.
pub fn attr_q(e: &BytesStart, name: &[u8]) -> Option<String> {
    for a in e.attributes().with_checks(false).flatten() {
        if a.key.as_ref() == name {
            return a.unescape_value().ok().map(|v| v.into_owned());
        }
    }
    None
}

pub fn attr_bool(e: &BytesStart, name: &[u8]) -> Option<bool> {
    attr(e, name).map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

pub fn attr_num<T: std::str::FromStr>(e: &BytesStart, name: &[u8]) -> Option<T> {
    attr(e, name).and_then(|v| v.trim().parse().ok())
}

/// `<b/>` and `<b val="1"/>` are true, `<b val="0"/>` is false.
pub fn flag(e: &BytesStart) -> bool {
    attr_bool(e, b"val").unwrap_or(true)
}

pub fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}
