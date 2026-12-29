//! CESR primitives of the subset in the text domain: a key, a digest, a signature, a number, a tag
//! or a Base64 string, and an indexed signature. Spec: `kerita-cesr/primitives`.

use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::cesr::b64::charset::is_b64_url_safe_charset;
use crate::cesr::core::indexer::IndexerBuilder;
use crate::cesr::core::indexer::code::{IndexedSigCode, hardage};
use crate::cesr::core::matter::builder::MatterBuilder;
use crate::cesr::core::matter::code::MatterCode;
use crate::cesr::core::matter::code::hard::get_hard_size_from_byte;
use crate::subset;

/// Why an input is not read: outside the subset, or not CESR the reference reads.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("malformed: {0}")]
    Malformed(String),
    /// A group declared longer than the caller's limit, refused before its content is read.
    #[error("over the limit: {0}")]
    OverLimit(String),
    /// Read, but breaking a rule of the protocol it carries, such as KERI's for an event of a KEL.
    #[error("invalid: {0}")]
    Invalid(String),
}

/// A primitive of the subset: its code, its value and, for a tag or a number with one, its soft
/// part.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Primitive {
    code: &'static str,
    raw: Vec<u8>,
    soft: String,
    text: String,
}

impl Primitive {
    /// The primitive `text` holds, and nothing after it.
    pub fn read(text: &str) -> Result<Self, Refusal> {
        match Self::read_prefix(text)? {
            (primitive, used) if used == text.len() => Ok(primitive),
            _ => Err(malformed(text, "more than one primitive")),
        }
    }

    /// The primitive `text` starts with, and how many characters it takes.
    pub fn read_prefix(text: &str) -> Result<(Self, usize), Refusal> {
        let size = |first| get_hard_size_from_byte(first).map(usize::from);
        let code = code_of(text, size, subset::PRIMITIVES)?;
        let matter = MatterBuilder::new()
            .from_qualified_base64(text.as_bytes())
            .map_err(|e| malformed(text, &e.to_string()))?;
        let written = matter.to_qb64();
        if !text.starts_with(written.as_str()) {
            return Err(malformed(text, "not canonical"));
        }
        let used = written.len();
        let primitive = Self {
            code,
            raw: matter.raw().to_vec(),
            soft: matter.soft().to_owned(),
            text: written,
        };
        Ok((primitive, used))
    }

    /// A primitive of the subset from its code and value.
    pub fn new(code: &str, raw: &[u8]) -> Result<Self, Refusal> {
        let code = subset_code(code)?;
        let matter = MatterBuilder::new()
            .with_code(code)
            .with_raw(raw)
            .map_err(|e| Refusal::Malformed(e.to_string()))?
            .build()
            .map_err(|e| Refusal::Malformed(e.to_string()))?;
        Self::read(&matter.to_qb64())
    }

    /// A tag of the subset — a version, an event type, a trait — from its code and text; a text of
    /// another length than the code holds is malformed, where keripy cuts a longer one.
    pub fn tag(code: &str, soft: &str) -> Result<Self, Refusal> {
        let code = subset_code(code)?;
        // The fork cuts the text by bytes, which only ASCII survives.
        if !is_b64_url_safe_charset(soft.as_bytes()) {
            return Err(malformed(soft, "a tag that is not Base64"));
        }
        let matter = MatterBuilder::new()
            .with_code(code)
            .with_raw(&[][..])
            .map_err(|e| Refusal::Malformed(e.to_string()))?
            .with_soft(soft)
            .map_err(|e| Refusal::Malformed(e.to_string()))?
            .build()
            .map_err(|e| Refusal::Malformed(e.to_string()))?;
        let tag = Self::read(&matter.to_qb64())?;
        if tag.soft() != soft {
            return Err(malformed(soft, "a tag longer than its code holds"));
        }
        Ok(tag)
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    pub fn soft(&self) -> &str {
        &self.soft
    }

    pub fn to_text(&self) -> &str {
        &self.text
    }
}

/// An indexed signature of the subset: its code, its index into the current keys, its index into
/// the prior next keys when it has one, and its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexedSignature {
    code: &'static str,
    index: u32,
    ondex: Option<u32>,
    raw: Vec<u8>,
    text: String,
}

impl IndexedSignature {
    /// The indexed signature `raw` makes for a key of `key`'s algorithm, at `index` into the
    /// current keys and at `ondex` into the prior next keys, or in the current keys alone when
    /// `ondex` is `None`; the code is the one keripy picks for those indices.
    pub fn new(
        key: &Primitive,
        index: u32,
        ondex: Option<u32>,
        raw: &[u8],
    ) -> Result<Self, Refusal> {
        // One index in both lists, the current list alone, 2 different indices.
        let (same, current, two) = match key.code() {
            "D" | "B" => ("A", "B", "2A"),
            "1AAJ" | "1AAI" => ("E", "F", "2E"),
            "2AAE" | "2AAD" => ("0G", "0H", "3G"),
            other => return Err(Refusal::Unsupported(other.to_owned())),
        };
        let code = match ondex {
            None => current,
            Some(o) if o == index => same,
            Some(_) => two,
        };
        let code: IndexedSigCode = IndexedSigCode::from_hard(code)
            .map_err(|e| Refusal::Malformed(alloc::format!("{e:?}")))?
            .for_index(index.max(ondex.unwrap_or(0)));
        let builder = IndexerBuilder::new().with_code(code);
        let indexed = match ondex {
            None => builder.with_index(index),
            Some(o) => builder.with_indices(index, o),
        }
        .map_err(|e| Refusal::Malformed(alloc::format!("{e:?}")))?;
        let built = indexed
            .with_raw(raw)
            .map_err(|e| Refusal::Malformed(alloc::format!("{e:?}")))?;
        Self::read(&built.to_qb64())
    }

    /// The indexed signature `text` holds, and nothing after it.
    pub fn read(text: &str) -> Result<Self, Refusal> {
        match Self::read_prefix(text)? {
            (signature, used) if used == text.len() => Ok(signature),
            _ => Err(malformed(text, "more than one signature")),
        }
    }

    /// The indexed signature `text` starts with, and how many characters it takes.
    pub fn read_prefix(text: &str) -> Result<(Self, usize), Refusal> {
        let size = |first| hardage(char::from(first));
        let code = code_of(text, size, subset::INDEXED_SIGNATURES)?;
        let (indexer, used) = IndexerBuilder::new()
            .from_qb64(text.as_bytes())
            .map_err(|e| malformed(text, &alloc::format!("{e:?}")))?;
        let signature = Self {
            code,
            index: indexer.index(),
            ondex: indexer.ondex(),
            raw: indexer.raw().to_vec(),
            text: indexer.to_qb64(),
        };
        Ok((signature, used))
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn index(&self) -> u32 {
        self.index
    }

    pub fn ondex(&self) -> Option<u32> {
        self.ondex
    }

    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    pub fn to_text(&self) -> &str {
        &self.text
    }
}

/// The table's code for a code of the subset.
fn subset_code(code: &str) -> Result<MatterCode, Refusal> {
    if !subset::PRIMITIVES.contains(&code) {
        return Err(Refusal::Unsupported(code.to_owned()));
    }
    code.parse()
        .map_err(|_| Refusal::Unsupported(code.to_owned()))
}

/// The code of `codes` that `text` starts with, told from the code's own characters, so that
/// nothing under another code is parsed; `size` gives a code's length by its first character. A
/// code the table lacks may be one of keripy's newer table: unsupported, unless it is no
/// primitive's code at all.
fn code_of(
    text: &str,
    size: impl Fn(u8) -> Option<usize>,
    codes: &[&'static str],
) -> Result<&'static str, Refusal> {
    let first = text.bytes().next();
    let hard = text
        .get(..first.and_then(size).unwrap_or(1))
        .ok_or_else(|| malformed(text, "a code cut short"))?;
    if let Some(code) = codes.iter().find(|&&c| c == hard) {
        return Ok(code);
    }
    // `-` and `_` start count codes and op codes.
    if matches!(first, Some(b'-' | b'_')) || !is_b64_url_safe_charset(hard.as_bytes()) {
        return Err(malformed(text, "no primitive's code"));
    }
    Err(Refusal::Unsupported(hard.to_owned()))
}

fn malformed(text: &str, why: &str) -> Refusal {
    Refusal::Malformed(alloc::format!("{}: {why}", head(text)))
}

/// The first characters of `text`, enough to tell it by.
pub(crate) fn head(text: &str) -> &str {
    let end = text.char_indices().nth(8).map_or(text.len(), |(at, _)| at);
    text.get(..end).unwrap_or(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tag holds the whole text it was given. Refused as malformed: a text shorter or longer
    /// than its code holds, one with a character Base64 lacks, ASCII or not; refused as
    /// unsupported, a code outside the subset.
    #[test]
    fn a_tag_holds_the_whole_text_it_was_given() {
        assert_eq!(Primitive::tag("X", "icp").unwrap().to_text(), "Xicp");
        assert_eq!(Primitive::tag("0J", "A").unwrap().to_text(), "0J_A");
        for (code, soft) in [
            ("X", "ic"),
            ("X", "icpx"),
            ("X", "!!!"),
            ("X", "éa"),
            ("0J", "é"),
        ] {
            assert!(
                matches!(Primitive::tag(code, soft), Err(Refusal::Malformed(_))),
                "{code} {soft}"
            );
        }
        assert_eq!(
            Primitive::tag("1AAB", "icp"),
            Err(Refusal::Unsupported("1AAB".to_owned()))
        );
    }

    /// No code of the subset takes a text it does not hold, whatever kind of primitive the code
    /// is of.
    #[test]
    fn no_code_takes_a_tag_it_does_not_hold() {
        for code in subset::PRIMITIVES {
            for soft in ["", "A", "AB", "ABC", "ABCD", "ABCDEFGHIJKL", "é", "aé"] {
                if let Ok(tag) = Primitive::tag(code, soft) {
                    assert_eq!((tag.code(), tag.soft()), (*code, soft));
                }
            }
        }
    }

    /// A text is refused by its code before it is parsed: as unsupported under a code outside the
    /// subset or unknown to the table, as malformed where no primitive's code stands — a character
    /// Base64 lacks, a count code, a code cut short.
    #[test]
    fn a_text_is_refused_by_its_code() {
        let unsupported = |code: &str| Some(Refusal::Unsupported(code.to_owned()));
        for (text, code) in [("1AAB", "1AAB"), ("hello", "h"), ("1ZZZ", "1ZZZ")] {
            assert_eq!(Primitive::read(text).err(), unsupported(code));
        }
        for (text, code) in [("CAAA", "C"), ("ZAAA", "Z"), ("5AAA", "5")] {
            assert_eq!(IndexedSignature::read(text).err(), unsupported(code));
        }
        for text in ["", "!AAA", "1!AA", "é", "1é", "2AAé", "-JAA", "_AAA", "1AA"] {
            assert!(
                matches!(Primitive::read(text), Err(Refusal::Malformed(_))),
                "{text}"
            );
        }
        for text in ["", "~AAA", "2!AA", "é", "2é", "-KAA", "_AAA", "0"] {
            assert!(
                matches!(IndexedSignature::read(text), Err(Refusal::Malformed(_))),
                "{text}"
            );
        }
    }

    /// A primitive whose value carries Base64 padding is refused, though padding decodes.
    #[test]
    fn a_padded_value_is_malformed() {
        assert!(matches!(
            Primitive::read("MAA=AA"),
            Err(Refusal::Malformed(_))
        ));
    }
}
