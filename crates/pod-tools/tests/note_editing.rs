//! An editor's changes, gathered into batches, and the text they fold into.

use pod_tools::notes::{BatchId, Change, CharId, NoteRef, Step, Style, Text, Typing};

fn typed(typing: &mut Typing, shown: &Text, after: NoteRef, text: &str) {
    typing.change(
        shown,
        &Change::Replace {
            deleted: Vec::new(),
            after,
            runs: vec![(text.to_owned(), Style::PLAIN)],
        },
        pod_tools::notes::BatchId::random,
    );
}

/// Keys typed one after another, with nothing newer seen, make one insert step: one step per
/// word rather than per key.
#[test]
fn keys_typed_in_a_row_extend_one_step() {
    let mut typing = Typing::default();
    let shown = Text::default();
    typed(&mut typing, &shown, NoteRef::Start, "H");
    let batch = typing.batch().unwrap().id;
    for (index, key) in ["e", "l", "l", "o"].into_iter().enumerate() {
        let after = NoteRef::Char(CharId {
            batch,
            index: u32::try_from(index).unwrap(),
        });
        typed(&mut typing, &shown, after, key);
    }
    let batch = typing.take(7).unwrap();
    assert_eq!(batch.at, 7);
    assert_eq!(
        batch.steps,
        vec![Step::Insert {
            lamport: 1,
            parent: NoteRef::Start,
            style: Style::PLAIN,
            text: "Hello".to_owned(),
        }]
    );
    assert_eq!(Text::fold([&batch]).as_string(), "Hello");
    assert!(typing.batch().is_none());
}

/// A key typed after a remote edit arrived takes a Lamport above it, so it sorts as newer.
#[test]
fn a_step_after_a_remote_edit_takes_a_greater_lamport() {
    let mut remote = Typing::default();
    let mut clock = Text::default();
    for _ in 0..4 {
        typed(&mut remote, &clock, NoteRef::Start, "x");
        clock = Text::fold([remote.batch().unwrap()]);
    }
    let remote = remote.take(1).unwrap();
    let shown = Text::fold([&remote]);
    let mut typing = Typing::default();
    typed(&mut typing, &shown, NoteRef::Start, "y");
    assert!(matches!(
        typing.batch().unwrap().steps.first(),
        Some(Step::Insert { lamport, .. }) if *lamport > shown.max_lamport
    ));
    // Newest first at the start: the later "y" comes before every "x".
    let both = Text::fold([&remote, &typing.take(2).unwrap()]);
    assert!(both.as_string().starts_with('y'));
}

/// A restyle writes one step per attribute and value that changed, and none for an attribute
/// the editor left alone.
#[test]
fn a_restyle_writes_only_what_changed() {
    let mut typing = Typing::default();
    typed(&mut typing, &Text::default(), NoteRef::Start, "ab");
    let first = typing.take(1).unwrap();
    let shown = Text::fold([&first]);
    let bold = Style::BOLD;
    let changed = shown.chars.iter().map(|c| (c.id, bold)).collect();
    typing.change(
        &shown,
        &Change::Restyle(changed),
        pod_tools::notes::BatchId::random,
    );
    let second = typing.take(2).unwrap();
    assert_eq!(second.steps.len(), 1, "{:?}", second.steps);
    assert!(matches!(
        second.steps.first(),
        Some(Step::Restyle { attribute, on: true, .. }) if *attribute == Style::BOLD
    ));
    let styles: Vec<Style> = Text::fold([&first, &second])
        .chars
        .iter()
        .map(|c| c.style)
        .collect();
    assert_eq!(styles, vec![bold; 2]);
}

/// A replaced range becomes a delete step for what it held and an insert after the character
/// before it.
#[test]
fn a_replacement_deletes_and_inserts() {
    let mut typing = Typing::default();
    typed(&mut typing, &Text::default(), NoteRef::Start, "cat");
    let first = typing.take(1).unwrap();
    let shown = Text::fold([&first]);
    let ids: Vec<CharId> = shown.chars.iter().map(|c| c.id).collect();
    typing.change(
        &shown,
        &Change::Replace {
            deleted: vec![ids[1]],
            after: NoteRef::Char(ids[0]),
            runs: vec![("u".to_owned(), Style::PLAIN)],
        },
        pod_tools::notes::BatchId::random,
    );
    let second = typing.take(2).unwrap();
    assert_eq!(Text::fold([&first, &second]).as_string(), "cut");
    assert_eq!(Text::fold([&second, &first]).as_string(), "cut");
}

/// An editor's whole new text becomes one replace of what changed: the middle of the old text
/// deleted and the new middle put after the character before it, in that character's style.
#[test]
fn a_new_text_becomes_one_replace_of_what_changed() {
    let mut typing = Typing::default();
    let empty = Text::default();
    let start = Change::between(&empty, "Hello world").expect("a change");
    typing.change(&empty, &start, BatchId::random);
    let first = typing.take(1).expect("a batch");
    let shown = Text::fold([&first]);
    assert_eq!(shown.as_string(), "Hello world");
    assert_eq!(Change::between(&shown, "Hello world"), None);

    assert_eq!(
        Change::between(&shown, "Hello brave new world"),
        Some(Change::Replace {
            deleted: Vec::new(),
            after: NoteRef::Char(shown.chars[5].id),
            runs: vec![("brave new ".to_owned(), Style::PLAIN)],
        })
    );

    let shorter = Change::between(&shown, "Help world").expect("a change");
    typing.change(&shown, &shorter, BatchId::random);
    let second = typing.take(2).expect("a batch");
    assert_eq!(Text::fold([&first, &second]).as_string(), "Help world");
}
