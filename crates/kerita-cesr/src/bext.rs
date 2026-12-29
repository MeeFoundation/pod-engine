//! A text of Base64 characters, such as a weighted threshold's, as keripy's `Bexter` packs it into
//! a primitive: under a small code up to 4,095 quadlets, under a big one past them.

use alloc::borrow::ToOwned;
use alloc::string::String;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use crate::count;
use crate::primitive::{Primitive, Refusal};

/// The codes by the lead bytes their value is padded with: 0, 1, 2.
const SMALL: [&str; 3] = ["4A", "5A", "6A"];
const BIG: [&str; 3] = ["7AAA", "8AAA", "9AAA"];

/// The text a Base64 string primitive holds, or none for a primitive of another kind.
pub fn text(primitive: &Primitive) -> Option<String> {
    let of = |codes: [&str; 3]| codes.iter().position(|&c| c == primitive.code());
    let lead = of(SMALL).or_else(|| of(BIG))?;
    let mut padded = alloc::vec![0u8; lead];
    padded.extend_from_slice(primitive.raw());
    let encoded = URL_SAFE_NO_PAD.encode(&padded);
    let wad = if lead == 0 {
        usize::from(encoded.starts_with('A'))
    } else {
        (lead + 1) % 4
    };
    let text = encoded.get(wad..).unwrap_or_default();
    Some(text.strip_prefix('-').unwrap_or(text).to_owned())
}

/// The Base64 string primitive keripy writes for `text`.
pub fn primitive(text: &str) -> Result<Primitive, Refusal> {
    let wad = |t: &str| (4 - t.len() % 4) % 4;
    let escaped = if text.starts_with('-') || (text.starts_with('A') && wad(text) <= 1) {
        alloc::format!("-{text}")
    } else {
        text.to_owned()
    };
    let lead = (3 - escaped.len() % 4) % 3;
    // The wad decodes to the zero bytes of the lead.
    let padded = URL_SAFE_NO_PAD
        .decode(alloc::format!("{}{escaped}", "A".repeat(wad(&escaped))))
        .map_err(|e| Refusal::Malformed(alloc::format!("a Base64 string: {e}")))?;
    let quadlets = padded.len() / 3;
    let (codes, digits) = if quadlets <= count::SMALL {
        (SMALL, 2)
    } else {
        (BIG, 4)
    };
    let (code, size) = codes
        .get(lead)
        .zip(count::encode(quadlets, digits))
        .ok_or_else(|| Refusal::Malformed("a Base64 string past its longest code".to_owned()))?;
    Primitive::read(&alloc::format!(
        "{code}{size}{}",
        URL_SAFE_NO_PAD.encode(&padded)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A text reads back out of the primitive written for it, whichever its length is modulo a
    /// quadlet and whether or not it starts as the padding does.
    #[test]
    fn a_text_round_trips() {
        for text in [
            "1", "1s", "1s2", "1s2c", "1s2c1s2", "A", "AB", "ABC", "ABCD", "-A",
        ] {
            assert_eq!(super::text(&primitive(text).unwrap()).unwrap(), text);
        }
    }

    /// A text of 4,095 quadlets takes a small code and one of 4,096 a big one, for each lead, and
    /// both read back.
    #[test]
    fn a_long_text_takes_a_big_code() {
        for (length, code) in [
            (16_380, "4A"),
            (16_379, "4A"),
            (16_378, "5A"),
            (16_377, "6A"),
            (16_381, "9AAA"),
            (16_382, "8AAA"),
            (16_383, "7AAA"),
            (16_384, "7AAA"),
        ] {
            let text = "1".repeat(length);
            let primitive = primitive(&text).unwrap();
            assert_eq!(primitive.code(), code, "{length}");
            assert_eq!(super::text(&primitive).unwrap(), text, "{length}");
        }
    }

    /// A text with a character Base64 lacks is malformed, and a primitive of another kind holds
    /// no text.
    #[test]
    fn what_is_no_base64_string_is_refused() {
        assert!(matches!(primitive("1/2"), Err(Refusal::Malformed(_))));
        assert!(matches!(primitive("é"), Err(Refusal::Malformed(_))));
        assert_eq!(super::text(&Primitive::read("MAAA").unwrap()), None);
    }
}
