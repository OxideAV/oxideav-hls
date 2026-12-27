//! Attribute lists (RFC 8216 §4.2).
//!
//! An attribute list is `NAME=value` pairs separated by commas, with
//! no whitespace. The type of a value depends on the attribute, so the
//! list keeps each value as written — quoted or not — and the typed
//! readers ([`AttributeValue::decimal_integer`] and friends) check the
//! form the attribute's definition asks for.

use std::time::Duration;

/// Which §4.2 rule an attribute list or value broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AttributeError {
    /// A name that is empty or holds a character outside `[A-Z0-9-]`.
    InvalidName,
    /// A name without `=`.
    MissingEquals,
    /// A quoted string that is not closed, or text after its closing
    /// quote.
    UnterminatedString,
    /// An unquoted value that is empty or holds a quote or whitespace.
    InvalidValue,
    /// The same name twice.
    Duplicate,
    /// More pairs than the limit given.
    TooMany,
}

/// One attribute value, as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeValue<'a> {
    /// A quoted-string, without its quotes.
    Quoted(&'a str),
    /// Anything else: a number, a hexadecimal sequence, an enumerated
    /// string, a resolution.
    Unquoted(&'a str),
}

impl<'a> AttributeValue<'a> {
    /// The text of the value, without quotes if it had any.
    pub fn as_str(&self) -> &'a str {
        match *self {
            AttributeValue::Quoted(s) | AttributeValue::Unquoted(s) => s,
        }
    }

    /// The value if it is a quoted-string.
    pub fn quoted(&self) -> Option<&'a str> {
        match *self {
            AttributeValue::Quoted(s) => Some(s),
            AttributeValue::Unquoted(_) => None,
        }
    }

    /// The value if it is unquoted (an enumerated-string, say).
    pub fn unquoted(&self) -> Option<&'a str> {
        match *self {
            AttributeValue::Unquoted(s) => Some(s),
            AttributeValue::Quoted(_) => None,
        }
    }

    /// decimal-integer: 1 to 20 digits, at most 2^64-1.
    pub fn decimal_integer(&self) -> Option<u64> {
        parse_decimal_integer(self.unquoted()?)
    }

    /// decimal-floating-point: digits and at most one `.`.
    pub fn decimal_float(&self) -> Option<f64> {
        parse_decimal_float(self.unquoted()?)
    }

    /// signed-decimal-floating-point: an optional leading `-`, then a
    /// decimal-floating-point.
    pub fn signed_decimal_float(&self) -> Option<f64> {
        let s = self.unquoted()?;
        match s.strip_prefix('-') {
            Some(rest) => parse_decimal_float(rest).map(|v| -v),
            None => parse_decimal_float(s),
        }
    }

    /// hexadecimal-sequence: `0x` or `0X`, then hex digits, as bytes
    /// (an odd count of digits gets a leading zero nibble).
    pub fn hex_sequence(&self) -> Option<Vec<u8>> {
        let digits = hex_digits(self.unquoted()?)?;
        let mut out = Vec::with_capacity(digits.len().div_ceil(2));
        let bytes = digits.as_bytes();
        let mut i = 0;
        if bytes.len() % 2 == 1 {
            out.push(nibble(bytes[0])?);
            i = 1;
        }
        while i < bytes.len() {
            out.push(nibble(bytes[i])? << 4 | nibble(bytes[i + 1])?);
            i += 2;
        }
        Some(out)
    }

    /// hexadecimal-sequence read as a 128-bit big-endian number in 16
    /// bytes, padded on the left (the `IV` attribute). `None` when
    /// there are more than 32 digits.
    pub fn hex_u128(&self) -> Option<[u8; 16]> {
        let digits = hex_digits(self.unquoted()?)?;
        if digits.len() > 32 {
            return None;
        }
        let mut v: u128 = 0;
        for b in digits.bytes() {
            v = v << 4 | u128::from(nibble(b)?);
        }
        Some(v.to_be_bytes())
    }

    /// decimal-resolution: `<width>x<height>`.
    pub fn resolution(&self) -> Option<(u64, u64)> {
        let (w, h) = self.unquoted()?.split_once('x')?;
        Some((parse_decimal_integer(w)?, parse_decimal_integer(h)?))
    }
}

fn nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'A'..=b'F' => Some(b - b'A' + 10),
        // §4.2 names [A..F] only; lowercase digits are read the same.
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

fn hex_digits(s: &str) -> Option<&str> {
    let digits = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))?;
    (!digits.is_empty() && digits.bytes().all(|b| nibble(b).is_some())).then_some(digits)
}

/// decimal-integer (§4.2).
pub fn parse_decimal_integer(s: &str) -> Option<u64> {
    if s.is_empty() || s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn is_decimal_float(s: &str) -> bool {
    let mut digits = 0usize;
    let mut dots = 0usize;
    for b in s.bytes() {
        match b {
            b'0'..=b'9' => digits += 1,
            b'.' => dots += 1,
            _ => return false,
        }
    }
    digits > 0 && dots <= 1
}

/// decimal-floating-point (§4.2): non-negative, digits and one
/// optional `.`.
pub fn parse_decimal_float(s: &str) -> Option<f64> {
    // Long enough for any finite f64 written out in full.
    if !is_decimal_float(s) || s.len() > 512 {
        return None;
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// A decimal-floating-point number of seconds, read exactly (to the
/// nanosecond; further digits are dropped). `None` for a malformed
/// number or one that does not fit.
pub fn parse_seconds(s: &str) -> Option<Duration> {
    if !is_decimal_float(s) {
        return None;
    }
    let (int, frac) = s.split_once('.').unwrap_or((s, ""));
    let int = int.trim_start_matches('0');
    if int.len() > 15 {
        return None;
    }
    let secs: u64 = if int.is_empty() { 0 } else { int.parse().ok()? };
    let mut nanos: u32 = 0;
    let mut scale: u32 = 100_000_000;
    for b in frac.bytes().take(9) {
        nanos += u32::from(b - b'0') * scale;
        scale /= 10;
    }
    Some(Duration::new(secs, nanos))
}

/// A parsed attribute list: the pairs in the order written.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AttributeList<'a> {
    pairs: Vec<(&'a str, AttributeValue<'a>)>,
}

impl<'a> AttributeList<'a> {
    /// Parse `text` (what follows the `:` of a tag), allowing at most
    /// `max_pairs` attributes.
    ///
    /// ```
    /// use oxideav_hls::attr::AttributeList;
    ///
    /// let l = AttributeList::parse(r#"BANDWIDTH=1280000,CODECS="avc1.4d401f,mp4a.40.2",RESOLUTION=1280x720"#, 64).unwrap();
    /// assert_eq!(l.get("BANDWIDTH").unwrap().decimal_integer(), Some(1_280_000));
    /// assert_eq!(l.get("CODECS").unwrap().quoted(), Some("avc1.4d401f,mp4a.40.2"));
    /// assert_eq!(l.get("RESOLUTION").unwrap().resolution(), Some((1280, 720)));
    /// ```
    pub fn parse(text: &'a str, max_pairs: usize) -> Result<Self, AttributeError> {
        Self::parse_inner(text, max_pairs, false)
    }

    /// [`parse`](Self::parse) that also takes spaces and tabs around
    /// names, values and commas, which §4.2 forbids and some writers
    /// emit.
    pub fn parse_lenient(text: &'a str, max_pairs: usize) -> Result<Self, AttributeError> {
        Self::parse_inner(text, max_pairs, true)
    }

    fn parse_inner(text: &'a str, max_pairs: usize, lenient: bool) -> Result<Self, AttributeError> {
        let mut pairs: Vec<(&'a str, AttributeValue<'a>)> = Vec::new();
        let bytes = text.as_bytes();
        let ws = |b: u8| lenient && (b == b' ' || b == b'\t');
        let mut i = 0usize;
        // A trailing comma (and, when lenient, trailing blanks) ends the list.
        loop {
            while i < bytes.len() && ws(bytes[i]) {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let name_start = i;
            while i < bytes.len() && matches!(bytes[i], b'A'..=b'Z' | b'0'..=b'9' | b'-') {
                i += 1;
            }
            let name = &text[name_start..i];
            if name.is_empty() {
                return Err(AttributeError::InvalidName);
            }
            while i < bytes.len() && ws(bytes[i]) {
                i += 1;
            }
            match bytes.get(i) {
                Some(b'=') => i += 1,
                Some(b',') | None => return Err(AttributeError::MissingEquals),
                Some(_) => return Err(AttributeError::InvalidName),
            }
            while i < bytes.len() && ws(bytes[i]) {
                i += 1;
            }
            let value = if bytes.get(i) == Some(&b'"') {
                let start = i + 1;
                let Some(len) = text[start..].find('"') else {
                    return Err(AttributeError::UnterminatedString);
                };
                i = start + len + 1;
                AttributeValue::Quoted(&text[start..start + len])
            } else {
                let start = i;
                while i < bytes.len() && bytes[i] != b',' {
                    i += 1;
                }
                let mut raw = &text[start..i];
                if lenient {
                    raw = raw.trim_end_matches([' ', '\t']);
                }
                if raw.is_empty() || raw.bytes().any(|b| matches!(b, b'"' | b' ' | b'\t')) {
                    return Err(AttributeError::InvalidValue);
                }
                AttributeValue::Unquoted(raw)
            };
            while i < bytes.len() && ws(bytes[i]) {
                i += 1;
            }
            match bytes.get(i) {
                Some(b',') => i += 1,
                None => {}
                Some(_) => return Err(AttributeError::UnterminatedString),
            }
            if pairs.iter().any(|(n, _)| *n == name) {
                return Err(AttributeError::Duplicate);
            }
            if pairs.len() >= max_pairs {
                return Err(AttributeError::TooMany);
            }
            pairs.push((name, value));
        }
        Ok(Self { pairs })
    }

    /// The value of `name`, if the list has it.
    pub fn get(&self, name: &str) -> Option<AttributeValue<'a>> {
        self.pairs.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
    }

    /// The pairs in the order written.
    pub fn iter(&self) -> impl Iterator<Item = (&'a str, AttributeValue<'a>)> + '_ {
        self.pairs.iter().copied()
    }

    /// Number of pairs.
    pub fn len(&self) -> usize {
        self.pairs.len()
    }

    /// `true` for a list without pairs.
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_kinds() {
        let l = AttributeList::parse(
            "A=18446744073709551615,B=0x0aF,C=1.5,D=-2.25,E=\"q,=\\x\",F=YES,G=1920x1080,H=\"\"",
            16,
        )
        .unwrap();
        assert_eq!(l.len(), 8);
        assert_eq!(l.get("A").unwrap().decimal_integer(), Some(u64::MAX));
        assert_eq!(l.get("B").unwrap().hex_sequence(), Some(vec![0x00, 0xAF]));
        assert_eq!(l.get("C").unwrap().decimal_float(), Some(1.5));
        assert_eq!(l.get("D").unwrap().signed_decimal_float(), Some(-2.25));
        assert_eq!(l.get("D").unwrap().decimal_float(), None);
        assert_eq!(l.get("E").unwrap().quoted(), Some("q,=\\x"));
        assert_eq!(l.get("E").unwrap().decimal_integer(), None);
        assert_eq!(l.get("F").unwrap().unquoted(), Some("YES"));
        assert_eq!(l.get("G").unwrap().resolution(), Some((1920, 1080)));
        assert_eq!(l.get("H").unwrap().quoted(), Some(""));
        assert!(l.get("Z").is_none());
    }

    #[test]
    fn integer_bounds() {
        assert_eq!(parse_decimal_integer("18446744073709551616"), None);
        assert_eq!(parse_decimal_integer("000000000000000000001"), None); // 21 digits
        assert_eq!(parse_decimal_integer("00000000000000000001"), Some(1));
        assert_eq!(parse_decimal_integer(""), None);
        assert_eq!(parse_decimal_integer("+1"), None);
        assert_eq!(parse_decimal_integer("1e3"), None);
    }

    #[test]
    fn floats_are_plain_decimals() {
        assert_eq!(parse_decimal_float("10"), Some(10.0));
        assert_eq!(parse_decimal_float(".5"), Some(0.5));
        assert_eq!(parse_decimal_float("5."), Some(5.0));
        for bad in ["", ".", "1.2.3", "1e3", "inf", "NaN", "-1", "+1", " 1"] {
            assert_eq!(parse_decimal_float(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn seconds_are_exact() {
        assert_eq!(parse_seconds("9.009"), Some(Duration::new(9, 9_000_000)));
        assert_eq!(parse_seconds("10"), Some(Duration::from_secs(10)));
        assert_eq!(
            parse_seconds("0.1234567899"),
            Some(Duration::new(0, 123_456_789))
        );
        assert_eq!(
            parse_seconds("0004.50"),
            Some(Duration::new(4, 500_000_000))
        );
        assert_eq!(parse_seconds("1234567890123456"), None);
        assert_eq!(parse_seconds("-1"), None);
        // 0.1 summed a thousand times is exactly 100 s.
        let total: Duration = (0..1000).map(|_| parse_seconds("0.1").unwrap()).sum();
        assert_eq!(total, Duration::from_secs(100));
    }

    #[test]
    fn iv_is_left_padded() {
        let v = AttributeValue::Unquoted("0x1");
        let mut want = [0u8; 16];
        want[15] = 1;
        assert_eq!(v.hex_u128(), Some(want));
        let v = AttributeValue::Unquoted("0X000102030405060708090A0B0C0D0E0F");
        assert_eq!(
            v.hex_u128(),
            Some([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15])
        );
        assert_eq!(
            AttributeValue::Unquoted("0x000102030405060708090A0B0C0D0E0F00").hex_u128(),
            None
        );
        assert_eq!(AttributeValue::Unquoted("0x").hex_u128(), None);
        assert_eq!(AttributeValue::Unquoted("1F").hex_u128(), None);
        assert_eq!(AttributeValue::Unquoted("0xG").hex_sequence(), None);
    }

    #[test]
    fn malformed_lists() {
        use AttributeError::*;
        for (text, want) in [
            ("a=1", InvalidName),
            ("=1", InvalidName),
            ("A", MissingEquals),
            ("A,B=1", MissingEquals),
            ("A =1", InvalidName),
            ("A=", InvalidValue),
            ("A= 1", InvalidValue),
            ("A=1 ,B=2", InvalidValue),
            ("A=\"x", UnterminatedString),
            ("A=\"x\"y", UnterminatedString),
            ("A=x\"y", InvalidValue),
            ("A=1,A=2", Duplicate),
            ("A=1,B=2,C=3", TooMany),
        ] {
            assert_eq!(AttributeList::parse(text, 2), Err(want), "{text:?}");
        }
        assert!(AttributeList::parse("", 2).unwrap().is_empty());
        assert_eq!(AttributeList::parse("A=1,", 2).unwrap().len(), 1);
    }

    #[test]
    fn lenient_takes_blanks() {
        let l = AttributeList::parse_lenient(" A = 1 , B=\"x y\" ,C=Z ", 8).unwrap();
        assert_eq!(l.get("A").unwrap().decimal_integer(), Some(1));
        assert_eq!(l.get("B").unwrap().quoted(), Some("x y"));
        assert_eq!(l.get("C").unwrap().unquoted(), Some("Z"));
        assert_eq!(
            l.iter().map(|(n, _)| n).collect::<Vec<_>>(),
            vec!["A", "B", "C"]
        );
    }
}
