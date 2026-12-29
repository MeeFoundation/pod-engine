//! A chat's operations as bytes, version 1: spec `chat`, "A chat's operations have one layout".

use crate::bytes::Reader;
use crate::mergeable::{Decoded, Format};

const MAGIC: &[u8; 4] = b"CHAT";
const VERSION: u8 = 1;
const HEADER: u8 = 0;
const MESSAGE: u8 = 1;
const NO_REPLY: u8 = 0;
const REPLY: u8 = 1;

/// A message's id, 16 random bytes its writer chooses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MessageId(pub [u8; 16]);

impl MessageId {
    pub fn random() -> Self {
        Self(rand::random())
    }

    /// The id from the hex its `Display` writes.
    pub fn parse(hex: &str) -> Option<Self> {
        if hex.len() != 32 || !hex.is_ascii() {
            return None;
        }
        let mut bytes = [0u8; 16];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
        }
        Some(Self(bytes))
    }
}

impl std::fmt::Display for MessageId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for byte in &self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// A chat's header: when it was placed, by the placer's clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub at: u64,
}

/// One message as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Posted {
    pub id: MessageId,
    /// Milliseconds since 1970 by the writer's clock.
    pub at: u64,
    pub reply_to: Option<MessageId>,
    pub text: String,
}

/// The chat's binary format, for [`crate::mergeable`].
#[derive(Debug, Clone, Copy)]
pub struct ChatFormat;

impl Format for ChatFormat {
    type Header = Header;
    type Op = Posted;

    fn decode(payload: &[u8]) -> Option<Decoded<Header, Posted>> {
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
            HEADER => {
                let at = reader.u64()?;
                reader
                    .rest()
                    .is_empty()
                    .then_some(Decoded::Header(Header { at }))
            }
            MESSAGE => {
                let id = MessageId(reader.array()?);
                let at = reader.u64()?;
                let reply_to = match reader.byte()? {
                    NO_REPLY => None,
                    REPLY => Some(MessageId(reader.array()?)),
                    _ => return None,
                };
                let text = std::str::from_utf8(reader.rest()).ok()?;
                (!text.trim().is_empty()).then(|| {
                    Decoded::Op(Posted {
                        id,
                        at,
                        reply_to,
                        text: text.to_owned(),
                    })
                })
            }
            _ => None,
        }
    }
}

fn prefix(tag: u8) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.push(VERSION);
    out.push(tag);
    out
}

pub fn encode_header(header: &Header) -> Vec<u8> {
    let mut out = prefix(HEADER);
    out.extend_from_slice(&header.at.to_be_bytes());
    out
}

/// A message's bytes; `None` for a text that is blank.
pub fn encode_message(posted: &Posted) -> Option<Vec<u8>> {
    if posted.text.trim().is_empty() {
        return None;
    }
    let mut out = prefix(MESSAGE);
    out.extend_from_slice(&posted.id.0);
    out.extend_from_slice(&posted.at.to_be_bytes());
    match posted.reply_to {
        None => out.push(NO_REPLY),
        Some(id) => {
            out.push(REPLY);
            out.extend_from_slice(&id.0);
        }
    }
    out.extend_from_slice(posted.text.as_bytes());
    Some(out)
}
