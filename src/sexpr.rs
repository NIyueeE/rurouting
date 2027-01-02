//! Minimal S-expression reader for Specctra DSN and SES files.

use std::fmt;

/// A parsed S-expression: either an atom or a parenthesised list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sexp {
    Atom(String),
    List(Vec<Sexp>),
}

impl Sexp {
    /// Returns the atom text when this node is an atom.
    pub fn atom(&self) -> Option<&str> {
        match self {
            Self::Atom(text) => Some(text),
            Self::List(_) => None,
        }
    }

    /// Returns the list items when this node is a list.
    pub fn list(&self) -> Option<&[Sexp]> {
        match self {
            Self::List(items) => Some(items),
            Self::Atom(_) => None,
        }
    }

    /// Returns the first atom of a list, the usual scope keyword.
    pub fn head(&self) -> Option<&str> {
        self.list()?.first()?.atom()
    }

    /// Returns the item at `index` of a list.
    pub fn get(&self, index: usize) -> Option<&Sexp> {
        self.list()?.get(index)
    }

    /// Returns the atom at `index` of a list.
    pub fn atom_at(&self, index: usize) -> Option<&str> {
        self.get(index)?.atom()
    }
}

/// Error produced when an S-expression cannot be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    message: String,
    position: usize,
}

impl ParseError {
    fn new(message: impl Into<String>, position: usize) -> Self {
        Self {
            message: message.into(),
            position,
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} at byte {}", self.message, self.position)
    }
}

impl std::error::Error for ParseError {}

/// Parses exactly one S-expression from `input`.
///
/// Trailing whitespace is allowed; trailing non-whitespace data is an error.
#[cfg(test)]
pub fn parse(input: &str) -> Result<Sexp, ParseError> {
    parse_with_quote(input, b'"')
}

/// Parses exactly one S-expression using `quote` as the string delimiter.
pub fn parse_with_quote(input: &str, quote: u8) -> Result<Sexp, ParseError> {
    let mut parser = Reader::new(input, quote);
    parser.skip_whitespace();
    let value = parser.read_sexp()?;
    parser.skip_whitespace();
    if parser.position < parser.bytes.len() {
        return Err(ParseError::new("unexpected trailing data", parser.position));
    }
    Ok(value)
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
    quote: u8,
}

impl<'a> Reader<'a> {
    const fn new(input: &'a str, quote: u8) -> Self {
        Self {
            bytes: input.as_bytes(),
            position: 0,
            quote,
        }
    }

    fn skip_whitespace(&mut self) {
        while let Some(&byte) = self.bytes.get(self.position) {
            if byte.is_ascii_whitespace() {
                self.position += 1;
            } else {
                break;
            }
        }
    }

    fn read_sexp(&mut self) -> Result<Sexp, ParseError> {
        self.skip_whitespace();
        match self.bytes.get(self.position) {
            None => Err(ParseError::new("unexpected end of input", self.position)),
            Some(b'(') => self.read_list(),
            Some(b')') => Err(ParseError::new("unexpected ')'", self.position)),
            Some(byte) if *byte == self.quote => {
                let mut text = self.read_quoted()?;
                while let Some(&next) = self.bytes.get(self.position) {
                    if next.is_ascii_whitespace() || next == b'(' || next == b')' {
                        break;
                    }
                    text.push_str(&self.read_atom()?);
                }
                Ok(Sexp::Atom(text))
            }
            Some(_) => self.read_atom().map(Sexp::Atom),
        }
    }

    fn read_list(&mut self) -> Result<Sexp, ParseError> {
        self.position += 1;
        let mut items = Vec::new();
        loop {
            self.skip_whitespace();
            match self.bytes.get(self.position) {
                None => return Err(ParseError::new("unclosed list", self.position)),
                Some(b')') => {
                    self.position += 1;
                    return Ok(Sexp::List(items));
                }
                Some(_) => items.push(self.read_sexp()?),
            }
        }
    }

    fn read_quoted(&mut self) -> Result<String, ParseError> {
        let start = self.position;
        self.position += 1;
        let mut bytes = Vec::new();
        while let Some(&byte) = self.bytes.get(self.position) {
            self.position += 1;
            match byte {
                byte if byte == self.quote => return Ok(decode_quoted_bytes(bytes)),
                b'\\' => {
                    let Some(&escaped) = self.bytes.get(self.position) else {
                        return Err(ParseError::new("unfinished escape", self.position));
                    };
                    self.position += 1;
                    match escaped {
                        b'n' => bytes.push(b'\n'),
                        b'r' => bytes.push(b'\r'),
                        b't' => bytes.push(b'\t'),
                        other => bytes.push(other),
                    }
                }
                _ => bytes.push(byte),
            }
        }
        Err(ParseError::new("unclosed quoted string", start))
    }

    fn read_atom(&mut self) -> Result<String, ParseError> {
        let start = self.position;
        while let Some(&byte) = self.bytes.get(self.position) {
            if byte.is_ascii_whitespace() || byte == b'(' || byte == b')' {
                break;
            }
            self.position += 1;
        }
        if start == self.position {
            return Err(ParseError::new("empty atom", start));
        }
        String::from_utf8(self.bytes[start..self.position].to_vec())
            .map_err(|_| ParseError::new("atom is not valid UTF-8", start))
    }
}

/// Decodes quoted content as UTF-8, falling back to Latin-1 only when the
/// accumulated bytes are not valid UTF-8 (for example legacy DSNs or escape
/// bytes that split a multi-byte sequence). This keeps quoted strings byte-
/// faithful to the input and consistent with `read_atom`, which already decodes
/// UTF-8: non-ASCII quoted names must survive `write_name`/`parse_with_quote`
/// round-trips instead of turning into Latin-1 mojibake.
fn decode_quoted_bytes(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes)
        .unwrap_or_else(|error| error.into_bytes().into_iter().map(char::from).collect())
}

#[cfg(test)]
mod tests {
    use super::{Sexp, decode_quoted_bytes, parse};

    #[test]
    fn quoted_strings_preserve_utf8_names_and_escapes() -> Result<(), String> {
        // Raw DSN bytes for the real logo image name: 7_2 D1 85 6_7mm (U+0445).
        let name = "logo-beehive:logo-beehive-7_2х6_7mm";
        assert!(
            name.as_bytes()
                .windows(2)
                .any(|pair| pair == [0xD1u8, 0x85].as_slice()),
            "fixture must carry the raw UTF-8 bytes"
        );
        let parsed = parse(&format!("(image \"{name}\")")).map_err(|e| e.to_string())?;
        assert_eq!(parsed.atom_at(1), Some(name));

        let parsed =
            parse("(text \"café\\nsecond \\\"q\\\" \\\\ х\")").map_err(|e| e.to_string())?;
        assert_eq!(parsed.atom_at(1), Some("café\nsecond \"q\" \\ х"));
        Ok(())
    }

    #[test]
    fn quoted_and_unquoted_names_decode_identically() -> Result<(), String> {
        let quoted = parse("(image \"logo-хx\")").map_err(|e| e.to_string())?;
        let unquoted = parse("(image logo-хx)").map_err(|e| e.to_string())?;
        assert_eq!(quoted.atom_at(1), Some("logo-хx"));
        assert_eq!(quoted.atom_at(1), unquoted.atom_at(1));
        Ok(())
    }

    #[test]
    fn quoted_decoder_falls_back_to_latin1_only_for_invalid_bytes() {
        assert_eq!(decode_quoted_bytes(vec![0xD1, 0x85]), "\u{0445}");
        assert_eq!(decode_quoted_bytes(vec![0xFF, 0x80]), "\u{00ff}\u{0080}");
        assert_eq!(
            decode_quoted_bytes(vec![b'a', 0xFF, 0xC3, 0x91]),
            "a\u{00ff}\u{00c3}\u{0091}"
        );
    }

    #[test]
    fn parses_nested_scopes() -> Result<(), String> {
        let parsed = parse("(pcb demo (structure (layer F.Cu (type signal))))")
            .map_err(|e| e.to_string())?;
        assert_eq!(parsed.head(), Some("pcb"));
        assert_eq!(parsed.atom_at(1), Some("demo"));
        let structure = parsed.get(2).ok_or("structure missing")?;
        assert_eq!(structure.head(), Some("structure"));
        assert_eq!(
            structure.get(1).ok_or("layer missing")?.head(),
            Some("layer")
        );
        Ok(())
    }

    #[test]
    fn parses_quoted_strings() -> Result<(), String> {
        let parsed = parse(r#"(place "U 1" 0 0 front 90)"#).map_err(|e| e.to_string())?;
        assert_eq!(parsed.atom_at(1), Some("U 1"));
        Ok(())
    }

    #[test]
    fn decodes_common_quoted_string_escapes() -> Result<(), String> {
        let parsed =
            parse(r#"(text "first\nsecond\t\"quoted\" \\")"#).map_err(|e| e.to_string())?;
        assert_eq!(parsed.atom_at(1), Some("first\nsecond\t\"quoted\" \\"));
        Ok(())
    }

    #[test]
    fn joins_quoted_identifier_suffix_without_whitespace() -> Result<(), String> {
        let parsed = parse(r#"(pins "From Stimlator"-1 "LED 1"-3)"#).map_err(|e| e.to_string())?;
        assert_eq!(parsed.atom_at(1), Some("From Stimlator-1"));
        assert_eq!(parsed.atom_at(2), Some("LED 1-3"));
        Ok(())
    }

    #[test]
    fn rejects_unclosed_lists() {
        assert!(parse("(pcb demo").is_err());
    }

    #[test]
    fn rejects_trailing_data() {
        assert!(parse("(pcb demo) extra").is_err());
    }

    #[test]
    fn list_helpers_are_safe_on_atoms() {
        let atom = Sexp::Atom("x".to_string());
        assert!(atom.list().is_none());
        assert!(atom.get(0).is_none());
        assert_eq!(atom.head(), None);
    }
}
