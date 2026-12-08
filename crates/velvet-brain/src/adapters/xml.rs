//! Zero-dependency, non-recursive, XXE-proof bounded XML parser for WebDAV
//! `PROPFIND` (`207 Multi-Status`) and Plex XML fallback responses.
//!
//! Hardened against XXE, DTD/entity expansion ("billion laughs"), deep nesting,
//! quadratic attribute blowup, invalid Unicode/XML characters, and unbound
//! namespace prefixes. Matches elements by resolved namespace URI (e.g. `DAV:`),
//! never by hardcoded prefixes like `D:`.

use std::collections::HashMap;

pub const MAX_XML_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_XML_DEPTH: usize = 64;
pub const MAX_ATTRS_PER_ELEM: usize = 32;
pub const MAX_NS_PER_ELEM: usize = 16;
pub const MAX_NAME_BYTES: usize = 256;
pub const MAX_ATTR_VALUE_BYTES: usize = 8 * 1024;
pub const MAX_TEXT_BYTES: usize = 64 * 1024;
pub const MAX_ELEMENTS: usize = 200_000;
const MAX_COMMENT_OR_CDATA_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XmlError {
    TooLarge,
    NotUtf8,
    ForbiddenConstruct(&'static str),
    DepthExceeded,
    LimitExceeded(&'static str),
    InvalidSyntax(&'static str),
    InvalidEntity,
    DuplicateAttribute,
    UnboundPrefix,
    MismatchedTag,
}

impl std::fmt::Display for XmlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => write!(f, "XML document exceeds size limit"),
            Self::NotUtf8 => write!(f, "XML document is not valid UTF-8"),
            Self::ForbiddenConstruct(what) => write!(f, "forbidden XML construct: {what}"),
            Self::DepthExceeded => write!(f, "XML nesting depth exceeded"),
            Self::LimitExceeded(what) => write!(f, "XML limit exceeded: {what}"),
            Self::InvalidSyntax(msg) => write!(f, "invalid XML syntax: {msg}"),
            Self::InvalidEntity => {
                write!(f, "invalid or disallowed XML character/entity reference")
            }
            Self::DuplicateAttribute => write!(f, "duplicate XML attribute"),
            Self::UnboundPrefix => write!(f, "unbound XML namespace prefix"),
            Self::MismatchedTag => write!(f, "mismatched XML closing tag"),
        }
    }
}

impl std::error::Error for XmlError {}

/// One parsed XML element node (built iteratively with an explicit stack).
#[derive(Debug, Clone)]
pub struct XmlNode {
    pub namespace: Option<String>,
    pub local_name: String,
    pub attrs: Vec<(String, String)>,
    pub text: String,
    pub children: Vec<XmlNode>,
}

impl XmlNode {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn child(&self, ns: Option<&str>, local: &str) -> Option<&XmlNode> {
        self.children
            .iter()
            .find(|c| c.local_name == local && c.namespace.as_deref() == ns)
    }

    pub fn children_named<'a>(
        &'a self,
        ns: Option<&'a str>,
        local: &'a str,
    ) -> impl Iterator<Item = &'a XmlNode> {
        self.children
            .iter()
            .filter(move |c| c.local_name == local && c.namespace.as_deref() == ns)
    }

    /// Collect direct text content (trimmed).
    pub fn trimmed_text(&self) -> &str {
        self.text.trim()
    }
}

struct Frame {
    raw_name: String,
    node: XmlNode,
    /// Namespace bindings added at this depth: `""` = default namespace.
    ns_bindings: HashMap<String, Option<String>>,
}

/// Parse a bounded UTF-8 XML document into a root [`XmlNode`] without recursion.
pub fn parse_xml(raw: &[u8]) -> Result<XmlNode, XmlError> {
    if raw.len() > MAX_XML_BYTES {
        return Err(XmlError::TooLarge);
    }
    // Reject non-UTF-8 BOMs explicitly (UTF-16/UTF-32).
    if raw.starts_with(&[0xFF, 0xFE])
        || raw.starts_with(&[0xFE, 0xFF])
        || raw.starts_with(&[0x00, 0x00, 0xFE, 0xFF])
    {
        return Err(XmlError::NotUtf8);
    }
    let body = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    let src = std::str::from_utf8(body).map_err(|_| XmlError::NotUtf8)?;
    let bytes = src.as_bytes();
    let mut pos = 0usize;
    let mut stack: Vec<Frame> = Vec::new();
    let mut root: Option<XmlNode> = None;
    let mut element_count = 0usize;
    let mut saw_root = false;

    skip_ws(bytes, &mut pos);

    // Optional leading XML declaration only (no other processing instructions allowed).
    if bytes[pos..].starts_with(b"<?") {
        let end = find_subslice(bytes, pos + 2, b"?>")
            .ok_or(XmlError::InvalidSyntax("unterminated XML declaration"))?;
        let decl = &src[pos + 2..end];
        let trimmed = decl.trim_start();
        if !trimmed.starts_with("xml")
            || trimmed
                .as_bytes()
                .get(3)
                .is_some_and(|b| !b.is_ascii_whitespace())
        {
            return Err(XmlError::ForbiddenConstruct("processing instruction"));
        }
        // If encoding is explicitly stated, allow only UTF-8 or US-ASCII.
        if let Some(enc) = extract_decl_encoding(trimmed)? {
            let lower = enc.to_ascii_lowercase();
            if lower != "utf-8" && lower != "utf8" && lower != "us-ascii" && lower != "ascii" {
                return Err(XmlError::NotUtf8);
            }
        }
        pos = end + 2;
    }

    while pos < bytes.len() {
        if bytes[pos] == b'<' {
            if bytes[pos..].starts_with(b"<!--") {
                let end = find_subslice(bytes, pos + 4, b"-->")
                    .ok_or(XmlError::InvalidSyntax("unterminated comment"))?;
                if end - (pos + 4) > MAX_COMMENT_OR_CDATA_BYTES {
                    return Err(XmlError::LimitExceeded("comment size"));
                }
                if src[pos + 4..end].contains("--") {
                    return Err(XmlError::InvalidSyntax("invalid -- inside comment"));
                }
                pos = end + 3;
                continue;
            }
            if bytes[pos..].starts_with(b"<![CDATA[") {
                if stack.is_empty() {
                    return Err(XmlError::InvalidSyntax("CDATA outside root element"));
                }
                let end = find_subslice(bytes, pos + 9, b"]]>")
                    .ok_or(XmlError::InvalidSyntax("unterminated CDATA"))?;
                let chunk = &src[pos + 9..end];
                if chunk.len() > MAX_COMMENT_OR_CDATA_BYTES {
                    return Err(XmlError::LimitExceeded("CDATA size"));
                }
                let frame = stack.last_mut().unwrap();
                if frame.node.text.len() + chunk.len() > MAX_TEXT_BYTES {
                    return Err(XmlError::LimitExceeded("text node size"));
                }
                frame.node.text.push_str(chunk);
                pos = end + 3;
                continue;
            }
            if bytes[pos..].starts_with(b"<!") {
                let tail = &bytes[pos..];
                if tail.len() >= 9 && tail[..9].eq_ignore_ascii_case(b"<!DOCTYPE") {
                    return Err(XmlError::ForbiddenConstruct("DOCTYPE"));
                }
                if tail.len() >= 8 && tail[..8].eq_ignore_ascii_case(b"<!ENTITY") {
                    return Err(XmlError::ForbiddenConstruct("ENTITY"));
                }
                return Err(XmlError::ForbiddenConstruct("markup declaration"));
            }
            if bytes[pos..].starts_with(b"<?") {
                return Err(XmlError::ForbiddenConstruct("processing instruction"));
            }
            if bytes[pos..].starts_with(b"</") {
                pos += 2;
                let close_name = read_name(src, &mut pos)?;
                skip_ws(bytes, &mut pos);
                if bytes.get(pos) != Some(&b'>') {
                    return Err(XmlError::InvalidSyntax("expected > in closing tag"));
                }
                pos += 1;
                let frame = stack.pop().ok_or(XmlError::MismatchedTag)?;
                if frame.raw_name != close_name {
                    return Err(XmlError::MismatchedTag);
                }
                if let Some(parent) = stack.last_mut() {
                    parent.node.children.push(frame.node);
                } else {
                    root = Some(frame.node);
                }
                continue;
            }

            // Opening or self-closing tag
            if stack.is_empty() && saw_root {
                return Err(XmlError::InvalidSyntax("multiple root elements"));
            }
            if stack.len() >= MAX_XML_DEPTH {
                return Err(XmlError::DepthExceeded);
            }
            element_count += 1;
            if element_count > MAX_ELEMENTS {
                return Err(XmlError::LimitExceeded("element count"));
            }
            pos += 1; // skip '<'
            let raw_name = read_name(src, &mut pos)?.to_owned();
            let mut raw_attrs: Vec<(String, String)> = Vec::new();
            let mut ns_bindings: HashMap<String, Option<String>> = HashMap::new();
            let mut self_closing = false;

            loop {
                let before_ws = pos;
                skip_ws(bytes, &mut pos);
                if bytes.get(pos) == Some(&b'>') {
                    pos += 1;
                    break;
                }
                if bytes[pos..].starts_with(b"/>") {
                    pos += 2;
                    self_closing = true;
                    break;
                }
                if pos == before_ws {
                    return Err(XmlError::InvalidSyntax(
                        "missing whitespace before attribute",
                    ));
                }
                let attr_name = read_name(src, &mut pos)?.to_owned();
                skip_ws(bytes, &mut pos);
                if bytes.get(pos) != Some(&b'=') {
                    return Err(XmlError::InvalidSyntax("expected = after attribute name"));
                }
                pos += 1;
                skip_ws(bytes, &mut pos);
                let quote = match bytes.get(pos) {
                    Some(&b'"') => b'"',
                    Some(&b'\'') => b'\'',
                    _ => return Err(XmlError::InvalidSyntax("expected quoted attribute value")),
                };
                pos += 1;
                let val_start = pos;
                while pos < bytes.len() && bytes[pos] != quote {
                    if bytes[pos] == b'<' {
                        return Err(XmlError::InvalidSyntax("unescaped < in attribute value"));
                    }
                    pos += 1;
                }
                if pos >= bytes.len() {
                    return Err(XmlError::InvalidSyntax("unterminated attribute value"));
                }
                let raw_val = &src[val_start..pos];
                pos += 1; // consume closing quote
                let decoded_val = decode_entities(raw_val, MAX_ATTR_VALUE_BYTES)?;

                if attr_name == "xmlns" {
                    if ns_bindings.contains_key("") {
                        return Err(XmlError::DuplicateAttribute);
                    }
                    if ns_bindings.len() >= MAX_NS_PER_ELEM {
                        return Err(XmlError::LimitExceeded("namespace declarations"));
                    }
                    let binding = if decoded_val.is_empty() {
                        None
                    } else {
                        Some(decoded_val)
                    };
                    ns_bindings.insert(String::new(), binding);
                } else if let Some(prefix) = attr_name.strip_prefix("xmlns:") {
                    if prefix.is_empty() || prefix.contains(':') {
                        return Err(XmlError::InvalidSyntax("invalid namespace prefix"));
                    }
                    if ns_bindings.contains_key(prefix) {
                        return Err(XmlError::DuplicateAttribute);
                    }
                    if ns_bindings.len() >= MAX_NS_PER_ELEM {
                        return Err(XmlError::LimitExceeded("namespace declarations"));
                    }
                    let binding = if decoded_val.is_empty() {
                        None
                    } else {
                        Some(decoded_val)
                    };
                    ns_bindings.insert(prefix.to_owned(), binding);
                } else {
                    if raw_attrs.len() >= MAX_ATTRS_PER_ELEM {
                        return Err(XmlError::LimitExceeded("attribute count"));
                    }
                    if raw_attrs.iter().any(|(k, _)| k == &attr_name) {
                        return Err(XmlError::DuplicateAttribute);
                    }
                    raw_attrs.push((attr_name, decoded_val));
                }
            }

            let (namespace, local_name) = resolve_qname(&raw_name, &stack, &ns_bindings, true)?;
            // Validate attribute prefixes & check for expanded-name duplicates.
            let mut attrs = Vec::with_capacity(raw_attrs.len());
            for (k, v) in raw_attrs {
                let (_attr_ns, attr_local) = resolve_qname(&k, &stack, &ns_bindings, false)?;
                attrs.push((attr_local, v));
            }

            let node = XmlNode {
                namespace,
                local_name,
                attrs,
                text: String::new(),
                children: Vec::new(),
            };
            saw_root = true;

            if self_closing {
                if let Some(parent) = stack.last_mut() {
                    parent.node.children.push(node);
                } else {
                    root = Some(node);
                }
            } else {
                stack.push(Frame {
                    raw_name,
                    node,
                    ns_bindings,
                });
            }
        } else {
            let text_start = pos;
            while pos < bytes.len() && bytes[pos] != b'<' {
                pos += 1;
            }
            let chunk = &src[text_start..pos];
            if chunk.contains("]]>") {
                return Err(XmlError::InvalidSyntax("unescaped ]]> in text"));
            }
            if let Some(frame) = stack.last_mut() {
                let decoded = decode_entities(chunk, MAX_TEXT_BYTES)?;
                if frame.node.text.len() + decoded.len() > MAX_TEXT_BYTES {
                    return Err(XmlError::LimitExceeded("text node size"));
                }
                frame.node.text.push_str(&decoded);
            } else if !chunk.trim().is_empty() {
                return Err(XmlError::InvalidSyntax(
                    "character data outside root element",
                ));
            }
        }
    }

    if !stack.is_empty() {
        return Err(XmlError::MismatchedTag);
    }
    root.ok_or(XmlError::InvalidSyntax("empty XML document"))
}

fn resolve_qname(
    raw: &str,
    stack: &[Frame],
    current_ns: &HashMap<String, Option<String>>,
    use_default: bool,
) -> Result<(Option<String>, String), XmlError> {
    if let Some((prefix, local)) = raw.split_once(':') {
        if prefix.is_empty() || local.is_empty() || local.contains(':') {
            return Err(XmlError::InvalidSyntax("malformed qualified name"));
        }
        if prefix == "xml" {
            return Ok((
                Some("http://www.w3.org/XML/1998/namespace".into()),
                local.to_owned(),
            ));
        }
        if let Some(bound) = current_ns.get(prefix) {
            return match bound {
                Some(uri) => Ok((Some(uri.clone()), local.to_owned())),
                None => Err(XmlError::UnboundPrefix),
            };
        }
        for frame in stack.iter().rev() {
            if let Some(bound) = frame.ns_bindings.get(prefix) {
                return match bound {
                    Some(uri) => Ok((Some(uri.clone()), local.to_owned())),
                    None => Err(XmlError::UnboundPrefix),
                };
            }
        }
        Err(XmlError::UnboundPrefix)
    } else if use_default {
        if let Some(bound) = current_ns.get("") {
            return Ok((bound.clone(), raw.to_owned()));
        }
        for frame in stack.iter().rev() {
            if let Some(bound) = frame.ns_bindings.get("") {
                return Ok((bound.clone(), raw.to_owned()));
            }
        }
        Ok((None, raw.to_owned()))
    } else {
        Ok((None, raw.to_owned()))
    }
}

fn skip_ws(bytes: &[u8], pos: &mut usize) {
    while *pos < bytes.len() && matches!(bytes[*pos], b' ' | b'\t' | b'\r' | b'\n') {
        *pos += 1;
    }
}

fn find_subslice(haystack: &[u8], start: usize, needle: &[u8]) -> Option<usize> {
    if start >= haystack.len() || needle.is_empty() || haystack.len() - start < needle.len() {
        return None;
    }
    haystack[start..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| start + i)
}

fn is_name_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b':' || b >= 0x80
}

fn is_name_char(b: u8) -> bool {
    is_name_start(b) || b.is_ascii_digit() || b == b'-' || b == b'.'
}

fn read_name<'a>(src: &'a str, pos: &mut usize) -> Result<&'a str, XmlError> {
    let bytes = src.as_bytes();
    let start = *pos;
    if start >= bytes.len() || !is_name_start(bytes[start]) {
        return Err(XmlError::InvalidSyntax("invalid XML name"));
    }
    *pos += 1;
    while *pos < bytes.len() && is_name_char(bytes[*pos]) {
        *pos += 1;
        if *pos - start > MAX_NAME_BYTES {
            return Err(XmlError::LimitExceeded("XML name length"));
        }
    }
    if !src.is_char_boundary(*pos) {
        return Err(XmlError::NotUtf8);
    }
    Ok(&src[start..*pos])
}

fn extract_decl_encoding(decl: &str) -> Result<Option<String>, XmlError> {
    let Some(idx) = decl.find("encoding") else {
        return Ok(None);
    };
    let rest = decl[idx + "encoding".len()..].trim_start();
    let Some(rest) = rest.strip_prefix('=') else {
        return Ok(None);
    };
    let rest = rest.trim_start();
    let Some(quote) = rest.chars().next().filter(|&c| c == '"' || c == '\'') else {
        return Err(XmlError::InvalidSyntax(
            "malformed XML declaration encoding",
        ));
    };
    let rest = &rest[1..];
    let Some(end) = rest.find(quote) else {
        return Err(XmlError::InvalidSyntax(
            "unterminated XML declaration encoding",
        ));
    };
    Ok(Some(rest[..end].to_owned()))
}

fn is_valid_xml_char(cp: u32) -> bool {
    matches!(
        cp,
        0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

fn decode_entities(input: &str, max_len: usize) -> Result<String, XmlError> {
    if !input.contains('&') {
        if input.len() > max_len {
            return Err(XmlError::LimitExceeded("decoded text length"));
        }
        return Ok(input.to_owned());
    }
    let mut out = String::with_capacity(input.len().min(max_len));
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        let prefix = &rest[..amp];
        if out.len() + prefix.len() > max_len {
            return Err(XmlError::LimitExceeded("decoded text length"));
        }
        out.push_str(prefix);
        let after_amp = &rest[amp + 1..];
        let Some(semi) = after_amp.find(';') else {
            return Err(XmlError::InvalidEntity);
        };
        let entity = &after_amp[..semi];
        let ch = match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                let digits = &entity[2..];
                if digits.is_empty() || digits.len() > 7 {
                    return Err(XmlError::InvalidEntity);
                }
                let cp = u32::from_str_radix(digits, 16).map_err(|_| XmlError::InvalidEntity)?;
                if !is_valid_xml_char(cp) {
                    return Err(XmlError::InvalidEntity);
                }
                char::from_u32(cp).ok_or(XmlError::InvalidEntity)?
            }
            _ if entity.starts_with('#') => {
                let digits = &entity[1..];
                if digits.is_empty() || digits.len() > 7 {
                    return Err(XmlError::InvalidEntity);
                }
                let cp = digits.parse::<u32>().map_err(|_| XmlError::InvalidEntity)?;
                if !is_valid_xml_char(cp) {
                    return Err(XmlError::InvalidEntity);
                }
                char::from_u32(cp).ok_or(XmlError::InvalidEntity)?
            }
            _ => return Err(XmlError::InvalidEntity),
        };
        if out.len() + ch.len_utf8() > max_len {
            return Err(XmlError::LimitExceeded("decoded text length"));
        }
        out.push(ch);
        rest = &after_amp[semi + 1..];
    }
    if out.len() + rest.len() > max_len {
        return Err(XmlError::LimitExceeded("decoded text length"));
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dav_multistatus_with_arbitrary_namespace_prefixes() {
        let doc = br#"<?xml version="1.0" encoding="utf-8"?>
        <ns0:multistatus xmlns:ns0="DAV:">
          <ns0:response>
            <ns0:href>/movies/Dune%20%282021%29.mkv</ns0:href>
            <ns0:propstat>
              <ns0:prop>
                <ns0:getcontentlength>4294967296</ns0:getcontentlength>
                <ns0:getetag>"abc-123"</ns0:getetag>
                <ns0:resourcetype/>
              </ns0:prop>
              <ns0:status>HTTP/1.1 200 OK</ns0:status>
            </ns0:propstat>
          </ns0:response>
        </ns0:multistatus>"#;
        let root = parse_xml(doc).unwrap();
        assert_eq!(root.namespace.as_deref(), Some("DAV:"));
        assert_eq!(root.local_name, "multistatus");
        let resp = root.child(Some("DAV:"), "response").unwrap();
        assert_eq!(
            resp.child(Some("DAV:"), "href").unwrap().trimmed_text(),
            "/movies/Dune%20%282021%29.mkv"
        );
    }

    #[test]
    fn rejects_xxe_doctype_entity_pis_and_deep_nesting() {
        assert!(matches!(
            parse_xml(b"<!DOCTYPE foo [<!ENTITY xxe SYSTEM 'file:///etc/passwd'>]><a/>"),
            Err(XmlError::ForbiddenConstruct("DOCTYPE"))
        ));
        assert!(matches!(
            parse_xml(b"<a><?php echo 1; ?></a>"),
            Err(XmlError::ForbiddenConstruct("processing instruction"))
        ));
        assert!(matches!(
            parse_xml(b"<a>&custom;</a>"),
            Err(XmlError::InvalidEntity)
        ));
        assert!(matches!(
            parse_xml(b"<a>&#0;</a>"),
            Err(XmlError::InvalidEntity)
        ));
        assert!(matches!(
            parse_xml(b"<a x='1' x='2'/>"),
            Err(XmlError::DuplicateAttribute)
        ));
        assert!(matches!(parse_xml(b"<u:a/>"), Err(XmlError::UnboundPrefix)));
        let mut deep = String::new();
        for _ in 0..=MAX_XML_DEPTH {
            deep.push_str("<a>");
        }
        for _ in 0..=MAX_XML_DEPTH {
            deep.push_str("</a>");
        }
        assert!(matches!(
            parse_xml(deep.as_bytes()),
            Err(XmlError::DepthExceeded)
        ));
        assert!(matches!(
            parse_xml("<a><!AAAAAAAAAAAAAé</a>".as_bytes()),
            Err(XmlError::ForbiddenConstruct("markup declaration"))
        ));
    }

    #[test]
    fn rejects_excessive_attributes_and_oversized_documents() {
        let mut attrs = String::from("<a");
        for i in 0..=MAX_ATTRS_PER_ELEM {
            attrs.push_str(&format!(" k{i}='v'"));
        }
        attrs.push_str("/>");
        assert!(matches!(
            parse_xml(attrs.as_bytes()),
            Err(XmlError::LimitExceeded("attribute count"))
        ));

        let big = vec![b' '; MAX_XML_BYTES + 1];
        assert!(matches!(parse_xml(&big), Err(XmlError::TooLarge)));
    }
}
