//! A note's operations as bytes, version 2: spec `notes`, "A note's operations have one layout".

use pdn_types::PdnId;

use crate::bytes::Reader;
use crate::mergeable::{Decoded, Format};

const MAGIC: &[u8; 4] = b"NOTE";
const VERSION: u8 = 2;

/// A batch's id, chosen when the batch starts: 8 bytes that name its writer, then 8 random
/// ones; ordered by its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BatchId(pub [u8; 16]);

impl BatchId {
    /// A new id for a batch `writer` writes.
    pub fn by(writer: PdnId) -> Self {
        let mut id: [u8; 16] = rand::random();
        for (to, from) in id.iter_mut().zip(Self::tag(writer)) {
            *to = from;
        }
        Self(id)
    }

    /// Whether the id is one `writer` can have chosen; a batch under another's is not read.
    pub fn is_by(&self, writer: PdnId) -> bool {
        self.0.starts_with(&Self::tag(writer))
    }

    fn tag(writer: PdnId) -> [u8; 8] {
        let digest = blake3::hash(writer.as_bytes());
        let mut tag = [0; 8];
        for (to, from) in tag.iter_mut().zip(digest.as_bytes()) {
            *to = *from;
        }
        tag
    }
}

/// The `index`-th scalar its batch inserted, counting across the batch's insert steps in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CharId {
    pub batch: BatchId,
    pub index: u32,
}

/// Where an insert step hangs: the start of the note, or after a character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoteRef {
    Start,
    Char(CharId),
}

/// Characters `from..to` of one batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub batch: BatchId,
    pub from: u32,
    pub to: u32,
}

/// The attributes a character carries, each on or off on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Style(u8);

impl Style {
    pub const PLAIN: Self = Self(0);
    pub const BOLD: Self = Self(1);
    pub const ITALIC: Self = Self(2);
    pub const UNDERLINE: Self = Self(4);
    /// One attribute each, in the order of their numbers in a style step.
    pub const ATTRIBUTES: [Self; 3] = [Self::BOLD, Self::ITALIC, Self::UNDERLINE];
    const ALL: u8 = 7;

    /// The style of these bits; `None` where a bit names no attribute.
    pub fn from_bits(bits: u8) -> Option<Self> {
        (bits & !Self::ALL == 0).then_some(Self(bits))
    }

    pub fn bits(self) -> u8 {
        self.0
    }

    pub fn contains(self, attribute: Self) -> bool {
        self.0 & attribute.0 == attribute.0
    }

    #[must_use]
    pub fn with(self, attribute: Self, on: bool) -> Self {
        if on {
            Self(self.0 | attribute.0)
        } else {
            Self(self.0 & !attribute.0)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Insert {
        lamport: u64,
        parent: NoteRef,
        style: Style,
        text: String,
    },
    Delete(Vec<Span>),
    /// Turns one attribute on or off; the others stay as they are.
    Restyle {
        lamport: u64,
        attribute: Style,
        on: bool,
        spans: Vec<Span>,
    },
}

/// One write of a note's edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    pub id: BatchId,
    /// Milliseconds since 1970 by the writer's clock, set as the batch goes out.
    pub at: u64,
    pub steps: Vec<Step>,
}

/// A note's header: its title and when it was placed, by the placer's clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub title: String,
    pub at: u64,
}

/// The note's binary format, for [`crate::mergeable`].
#[derive(Debug, Clone, Copy)]
pub struct NoteFormat;

impl Format for NoteFormat {
    type Header = Header;
    type Op = Batch;

    fn decode(payload: &[u8]) -> Option<Decoded<Header, Batch>> {
        let mut reader = Reader::new(payload);
        if reader.take(4)? != MAGIC {
            return None;
        }
        match reader.byte()? {
            VERSION => {}
            newer if newer > VERSION => return Some(Decoded::Newer),
            _ => return None,
        }
        match reader.byte()? {
            0 => {
                let at = reader.u64()?;
                let title = std::str::from_utf8(reader.rest()).ok()?;
                is_title(title).then(|| {
                    Decoded::Header(Header {
                        title: title.to_owned(),
                        at,
                    })
                })
            }
            1 => {
                let id = BatchId(reader.array()?);
                let at = reader.u64()?;
                let count = reader.u16()?;
                if count == 0 {
                    return None;
                }
                let steps = (0..count)
                    .map(|_| step(&mut reader))
                    .collect::<Option<Vec<_>>>()?;
                reader
                    .rest()
                    .is_empty()
                    .then_some(Decoded::Op(Batch { id, at, steps }))
            }
            _ => None,
        }
    }
}

/// A title is one line of 1 to 200 bytes of UTF-8.
pub fn is_title(title: &str) -> bool {
    (1..=200).contains(&title.len()) && !title.chars().any(char::is_control)
}

/// The header's bytes; `None` for a title that is not one.
pub fn encode_header(header: &Header) -> Option<Vec<u8>> {
    if !is_title(&header.title) {
        return None;
    }
    let mut out = prefix(0);
    out.extend_from_slice(&header.at.to_be_bytes());
    out.extend_from_slice(header.title.as_bytes());
    Some(out)
}

/// The batch's bytes; `None` where it would not decode: no step, an empty text or span, or more
/// than a count holds.
pub fn encode_batch(batch: &Batch) -> Option<Vec<u8>> {
    let count = u16::try_from(batch.steps.len()).ok().filter(|&c| c > 0)?;
    let mut out = prefix(1);
    out.extend_from_slice(&batch.id.0);
    out.extend_from_slice(&batch.at.to_be_bytes());
    out.extend_from_slice(&count.to_be_bytes());
    for step in &batch.steps {
        put_step(&mut out, step)?;
    }
    Some(out)
}

fn prefix(kind: u8) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.push(VERSION);
    out.push(kind);
    out
}

fn step(reader: &mut Reader<'_>) -> Option<Step> {
    match reader.byte()? {
        0 => {
            let lamport = reader.u64()?;
            let parent = note_ref(reader)?;
            let style = Style::from_bits(reader.byte()?)?;
            let length = usize::try_from(reader.u32()?).ok()?;
            let text = std::str::from_utf8(reader.take(length)?).ok()?;
            if text.is_empty() {
                return None;
            }
            Some(Step::Insert {
                lamport,
                parent,
                style,
                text: text.to_owned(),
            })
        }
        1 => spans(reader).map(Step::Delete),
        2 => {
            let lamport = reader.u64()?;
            let attribute = *Style::ATTRIBUTES.get(usize::from(reader.byte()?))?;
            let on = match reader.byte()? {
                0 => false,
                1 => true,
                _ => return None,
            };
            let spans = spans(reader)?;
            Some(Step::Restyle {
                lamport,
                attribute,
                on,
                spans,
            })
        }
        _ => None,
    }
}

fn note_ref(reader: &mut Reader<'_>) -> Option<NoteRef> {
    match reader.byte()? {
        0 => Some(NoteRef::Start),
        1 => Some(NoteRef::Char(CharId {
            batch: BatchId(reader.array()?),
            index: reader.u32()?,
        })),
        _ => None,
    }
}

fn spans(reader: &mut Reader<'_>) -> Option<Vec<Span>> {
    let count = reader.u16()?;
    if count == 0 {
        return None;
    }
    (0..count)
        .map(|_| {
            let batch = BatchId(reader.array()?);
            let from = reader.u32()?;
            let to = reader.u32()?;
            (to > from).then_some(Span { batch, from, to })
        })
        .collect()
}

fn put_spans(out: &mut Vec<u8>, spans: &[Span]) -> Option<()> {
    let count = u16::try_from(spans.len()).ok().filter(|&c| c > 0)?;
    out.extend_from_slice(&count.to_be_bytes());
    for span in spans {
        if span.to <= span.from {
            return None;
        }
        out.extend_from_slice(&span.batch.0);
        out.extend_from_slice(&span.from.to_be_bytes());
        out.extend_from_slice(&span.to.to_be_bytes());
    }
    Some(())
}

fn put_step(out: &mut Vec<u8>, step: &Step) -> Option<()> {
    match step {
        Step::Insert {
            lamport,
            parent,
            style,
            text,
        } => {
            if text.is_empty() {
                return None;
            }
            out.push(0);
            out.extend_from_slice(&lamport.to_be_bytes());
            match parent {
                NoteRef::Start => out.push(0),
                NoteRef::Char(id) => {
                    out.push(1);
                    out.extend_from_slice(&id.batch.0);
                    out.extend_from_slice(&id.index.to_be_bytes());
                }
            }
            out.push(style.bits());
            out.extend_from_slice(&u32::try_from(text.len()).ok()?.to_be_bytes());
            out.extend_from_slice(text.as_bytes());
        }
        Step::Delete(spans) => {
            out.push(1);
            put_spans(out, spans)?;
        }
        Step::Restyle {
            lamport,
            attribute,
            on,
            spans,
        } => {
            let number = Style::ATTRIBUTES.iter().position(|a| a == attribute)?;
            out.push(2);
            out.extend_from_slice(&lamport.to_be_bytes());
            out.push(u8::try_from(number).ok()?);
            out.push(u8::from(*on));
            put_spans(out, spans)?;
        }
    }
    Some(())
}
