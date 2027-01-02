//! TeamSpeak command escaping; ported from tsproto/Commands.kt at 09e2024.
//! Byte input is kept opaque; no UTF-8 conversion for binary parameter values.
use std::fmt;

const ESCAPES: &[(u8, u8)] = &[
    (b'\\', b'\\'),
    (b'/', b'/'),
    (b' ', b's'),
    (b'|', b'p'),
    (7, b'a'),
    (8, b'b'),
    (12, b'f'),
    (b'\n', b'n'),
    (b'\r', b'r'),
    (b'\t', b't'),
    (11, b'v'),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParseError {
    TrailingEscape,
    UnknownEscape(u8),
    InvalidUtf8,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TrailingEscape => f.write_str("invalid trailing escape"),
            Self::UnknownEscape(_) => f.write_str("unknown escape"),
            Self::InvalidUtf8 => f.write_str("invalid UTF-8 command"),
        }
    }
}
impl std::error::Error for ParseError {}

pub fn escape_bytes(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    for &b in input {
        if let Some(&(_, e)) = ESCAPES.iter().find(|&&(raw, _)| raw == b) {
            out.extend_from_slice(&[b'\\', e]);
        } else {
            out.push(b);
        }
    }
    out
}

pub fn unescape_bytes(input: &[u8]) -> Result<Vec<u8>, ParseError> {
    let mut out = Vec::with_capacity(input.len());
    let mut bytes = input.iter().copied();
    while let Some(b) = bytes.next() {
        if b == b'\\' {
            let e = bytes.next().ok_or(ParseError::TrailingEscape)?;
            out.push(
                ESCAPES
                    .iter()
                    .find(|&&(_, code)| code == e)
                    .map(|&(raw, _)| raw)
                    .ok_or(ParseError::UnknownEscape(e))?,
            );
        } else {
            out.push(b);
        }
    }
    Ok(out)
}

pub fn escape(input: &str) -> String {
    String::from_utf8(escape_bytes(input.as_bytes())).expect("ASCII escapes preserve UTF-8")
}

pub fn unescape(input: &str) -> Result<String, ParseError> {
    String::from_utf8(unescape_bytes(input.as_bytes())?).map_err(|_| ParseError::InvalidUtf8)
}

pub type Parameters = Vec<(String, String)>;

#[derive(PartialEq, Eq)]
pub struct Command {
    pub name: String,
    pub groups: Vec<Parameters>,
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Command(redacted)")
    }
}

impl Command {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.groups
            .first()?
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

pub fn parse(raw: &str) -> Result<Command, ParseError> {
    let mut parts = raw.split('|');
    let mut first = parts.next().unwrap_or_default().trim().split(' ');
    let name = unescape(first.next().unwrap_or_default())?;
    let mut groups = vec![parse_tokens(first)?];
    for group in parts {
        groups.push(parse_tokens(group.trim().split(' '))?);
    }
    Ok(Command { name, groups })
}

fn parse_tokens<'a>(tokens: impl Iterator<Item = &'a str>) -> Result<Parameters, ParseError> {
    let mut group: Parameters = Vec::new();
    for token in tokens.filter(|t| !t.is_empty()) {
        let (key, value) = token.split_once('=').unwrap_or((token, ""));
        let value = unescape(value)?;
        if let Some((_, previous)) = group.iter_mut().find(|(k, _)| k == key) {
            *previous = value;
        } else {
            group.push((key.to_owned(), value));
        }
    }
    Ok(group)
}

pub fn build(name: &str, params: &[(&str, Option<&str>)]) -> String {
    let mut out = escape(name);
    for (key, value) in params {
        if let Some(value) = value {
            out.push(' ');
            out.push_str(key);
            out.push('=');
            out.push_str(&escape(value));
        }
    }
    out
}

pub fn build_bytes(name: &str, params: &[(&str, Option<&[u8]>)]) -> Vec<u8> {
    let mut out = escape_bytes(name.as_bytes());
    for (key, value) in params {
        if let Some(value) = value {
            out.push(b' ');
            out.extend_from_slice(&escape_bytes(key.as_bytes()));
            out.push(b'=');
            out.extend_from_slice(&escape_bytes(value));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_matches_kotlin_control_characters_and_unicode() {
        let value = "你好 /\\|\x07\x08\x0c\n\r\t\x0b";
        assert_eq!(escape(value), r"你好\s\/\\\p\a\b\f\n\r\t\v");
        assert_eq!(unescape(&escape(value)).unwrap(), value);
    }

    #[test]
    fn binary_values_are_not_utf8_encoded() {
        let bytes: Vec<_> = (0..=255).collect();
        assert_eq!(unescape_bytes(&escape_bytes(&bytes)).unwrap(), bytes);
        assert_eq!(
            build_bytes("cmd", &[("v", Some(&[0xff, b' ']))]),
            b"cmd v=\xff\\s"
        );
    }

    #[test]
    fn groups_flags_duplicates_and_equals_match_baseline() {
        let c = parse(r"notify a=one\stwo b= x=1 a=last|clid=4 flag key=a=b").unwrap();
        assert_eq!(c.name, "notify");
        assert_eq!(c.get("a"), Some("last"));
        assert_eq!(c.get("b"), Some(""));
        assert_eq!(
            c.groups[1],
            vec![
                ("clid".into(), "4".into()),
                ("flag".into(), "".into()),
                ("key".into(), "a=b".into())
            ]
        );
        assert_eq!(
            build(
                "cmd",
                &[("a", Some("two words")), ("skip", None), ("f", Some("1"))]
            ),
            r"cmd a=two\swords f=1"
        );
    }

    #[test]
    fn invalid_escapes_return_errors() {
        assert_eq!(parse("cmd a=\\").unwrap_err(), ParseError::TrailingEscape);
        assert_eq!(
            parse(r"cmd a=\q").unwrap_err(),
            ParseError::UnknownEscape(b'q')
        );
    }
}
