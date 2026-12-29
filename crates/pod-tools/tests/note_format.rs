//! A note's operations as bytes, and their fold: the shared vectors and the style registers.

use pod_tools::mergeable::{Decoded, Format};
use pod_tools::notes::{
    encode_batch, encode_header, Batch, BatchId, CharId, Header, NoteFormat, NoteRef, Span, Step,
    Style, Text,
};

const VECTORS: &str = include_str!("vectors/notes.txt");

/// A new batch id of one writer: a fold takes batches whoever wrote them.
fn writers_batch_id() -> BatchId {
    BatchId::by(pod_tools::PdnId::from_bytes([7; 32]))
}

fn lines() -> Vec<Vec<&'static str>> {
    VECTORS
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| l.split(' ').collect())
        .collect()
}

fn hex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks(2)
        .filter_map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

fn batch_id(first: u8) -> BatchId {
    let mut bytes = [0; 16];
    bytes[0] = first;
    BatchId(bytes)
}

fn batch(payload: &[u8]) -> Option<Batch> {
    match NoteFormat::decode(payload) {
        Some(Decoded::Op(batch)) => Some(batch),
        _ => None,
    }
}

/// Each shared operation decodes as the operation its name stands for and encodes back to its
/// bytes, and each malformed one is refused.
#[test]
fn the_shared_note_vectors_read_alike() {
    let vectors: Vec<(&str, Vec<u8>)> = lines()
        .into_iter()
        .filter(|l| l[0] != "fold" && !l[0].starts_with("by-"))
        .map(|l| (l[0], hex(l[1])))
        .collect();
    let named = |name: &str| vectors.iter().find(|(n, _)| *n == name).unwrap().1.clone();
    let a = batch_id(1);
    let header = Header {
        title: "Trip".to_owned(),
        at: 1_761_670_000_000,
    };
    let edit = Batch {
        id: a,
        at: 1_761_670_000_001,
        steps: vec![
            Step::Insert {
                lamport: 1,
                parent: NoteRef::Start,
                style: Style::ITALIC.with(Style::UNDERLINE, true),
                text: "Hi".to_owned(),
            },
            Step::Delete(vec![Span {
                batch: a,
                from: 0,
                to: 1,
            }]),
            Step::Restyle {
                lamport: 2,
                attribute: Style::UNDERLINE,
                on: false,
                spans: vec![Span {
                    batch: a,
                    from: 1,
                    to: 2,
                }],
            },
            Step::Insert {
                lamport: 3,
                parent: NoteRef::Char(CharId { batch: a, index: 1 }),
                style: Style::BOLD,
                text: "é😀".to_owned(),
            },
        ],
    };
    assert_eq!(
        NoteFormat::decode(&named("header")),
        Some(Decoded::Header(header.clone()))
    );
    assert_eq!(encode_header(&header), Some(named("header")));
    assert_eq!(
        NoteFormat::decode(&named("edit")),
        Some(Decoded::Op(edit.clone()))
    );
    assert_eq!(encode_batch(&edit), Some(named("edit")));

    let malformed: Vec<&(&str, Vec<u8>)> = vectors
        .iter()
        .filter(|(name, _)| name.starts_with("malformed"))
        .collect();
    assert_eq!(malformed.len(), 18);
    for (name, bytes) in malformed {
        assert_eq!(NoteFormat::decode(bytes), None, "{name}");
    }
}

/// Each shared batch is read under the writer whose id its own starts with, and under no other.
#[test]
fn the_shared_batches_are_read_under_their_writer_alone() {
    let cases: Vec<Vec<&str>> = lines()
        .into_iter()
        .filter(|l| l[0].starts_with("by-"))
        .collect();
    assert_eq!(cases.len(), 2);
    for line in cases {
        let writer = <[u8; 32]>::try_from(hex(line[1])).unwrap();
        let batch = batch(&hex(line[2])).unwrap();
        assert_eq!(
            batch.id.is_by(pod_tools::PdnId::from_bytes(writer)),
            line[0] == "by-own",
            "{}",
            line[0]
        );
    }
}

/// Each shared fold shows its text and styles whichever order its edits arrive in.
#[test]
fn the_shared_note_folds_show_alike() {
    let folds: Vec<Vec<&str>> = lines().into_iter().filter(|l| l[0] == "fold").collect();
    assert_eq!(folds.len(), 6);
    for line in folds {
        let batches: Vec<Batch> = line[4].split(',').filter_map(|h| batch(&hex(h))).collect();
        assert_eq!(batches.len(), line[4].split(',').count(), "{}", line[1]);
        let text = String::from_utf8(hex(line[2])).unwrap();
        for order in [batches.clone(), batches.iter().rev().cloned().collect()] {
            let folded = Text::fold(&order);
            assert_eq!(folded.as_string(), text, "{}", line[1]);
            let styles: String = folded
                .chars
                .iter()
                .map(|c| c.style.bits().to_string())
                .collect();
            assert_eq!(styles, line[3], "{}", line[1]);
        }
    }
}

fn written(style: Style, text: &str) -> Batch {
    Batch {
        id: writers_batch_id(),
        at: 1,
        steps: vec![Step::Insert {
            lamport: 1,
            parent: NoteRef::Start,
            style,
            text: text.to_owned(),
        }],
    }
}

fn restyle(lamport: u64, attribute: Style, on: bool, of: &Batch, to: u32) -> Batch {
    Batch {
        id: writers_batch_id(),
        at: 2,
        steps: vec![Step::Restyle {
            lamport,
            attribute,
            on,
            spans: vec![Span {
                batch: of.id,
                from: 0,
                to,
            }],
        }],
    }
}

/// Bold from one writer and italic from another on the same characters, concurrently: both hold,
/// in either arrival order.
#[test]
fn concurrent_styles_on_one_text_both_hold() {
    let text = written(Style::PLAIN, "world");
    let alice = restyle(2, Style::BOLD, true, &text, 5);
    let bob = restyle(2, Style::ITALIC, true, &text, 5);
    for order in [[&text, &alice, &bob], [&text, &bob, &alice]] {
        let styles: Vec<Style> = Text::fold(order).chars.iter().map(|c| c.style).collect();
        assert_eq!(styles, vec![Style::BOLD.with(Style::ITALIC, true); 5]);
    }
}

/// Two steps on one attribute: the later by Lamport, batch and step wins, whichever arrived
/// first.
#[test]
fn the_later_step_on_one_attribute_wins() {
    let text = written(Style::BOLD, "ab");
    let off = restyle(3, Style::BOLD, false, &text, 2);
    let on = restyle(2, Style::BOLD, true, &text, 2);
    for order in [[&text, &off, &on], [&text, &on, &off]] {
        let styles: Vec<Style> = Text::fold(order).chars.iter().map(|c| c.style).collect();
        assert_eq!(styles, vec![Style::PLAIN; 2]);
    }
}

/// An encoder writes no operation its decoder refuses: an insert of no text, an empty span, a
/// batch of no step.
#[test]
fn what_would_not_decode_is_not_encoded() {
    let id = writers_batch_id();
    let empty_text = Batch {
        id,
        at: 0,
        steps: vec![Step::Insert {
            lamport: 1,
            parent: NoteRef::Start,
            style: Style::PLAIN,
            text: String::new(),
        }],
    };
    let empty_span = Batch {
        id,
        at: 0,
        steps: vec![Step::Delete(vec![Span {
            batch: id,
            from: 3,
            to: 3,
        }])],
    };
    let no_step = Batch {
        id,
        at: 0,
        steps: Vec::new(),
    };
    for batch in [empty_text, empty_span, no_step] {
        assert_eq!(encode_batch(&batch), None, "{batch:?}");
    }
    let long = Header {
        title: "x".repeat(201),
        at: 0,
    };
    assert_eq!(encode_header(&long), None);
}
