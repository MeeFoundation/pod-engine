//! Notes in a real pod: two members edit one note and read the same text.

mod common;

use anyhow::{ensure, Result};
use common::{PodRecords, TwoMembers};
use pod_tools::notes::{
    self, encode_header, Change, CharId, Header, Note, NoteRef, Style, Text, Typing,
};
use pod_tools::{RecordKind, Records as _};
use test_utils::eventually;

async fn note_reading(records: &PodRecords, text: &str) -> Result<Option<Note>> {
    let reads = |listed: &[Note]| listed.iter().any(|n| n.text([]).as_string() == text);
    let seen = eventually(|| async { Ok(reads(&notes::list(records).await?)) }).await?;
    if !seen {
        return Ok(None);
    }
    let listed = notes::list(records).await?;
    Ok(listed.into_iter().find(|n| n.text([]).as_string() == text))
}

fn after(text: &Text, scalar_index: usize) -> NoteRef {
    text.chars
        .get(scalar_index)
        .map_or(NoteRef::Start, |c| NoteRef::Char(c.id))
}

/// Two members edit one note at once, one making a word bold while the other inserts a word
/// before it, and both read the same text with both edits.
#[tokio::test(flavor = "multi_thread")]
async fn two_members_editing_one_note_read_the_same_text() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let (alice, bob) = (pod.records(pod.owner), pod.records(pod.member));
    let note = notes::create(&alice, "Trip", 1_000).await?;
    let mut typing = Typing::default();
    typing.change(
        &Text::default(),
        &Change::Replace {
            deleted: Vec::new(),
            after: NoteRef::Start,
            runs: vec![("Hello world".to_owned(), Style::PLAIN)],
        },
        || notes::BatchId::by(pod.owner),
    );
    notes::write(&alice, &note, &typing.take(1_001).unwrap()).await?;

    let Some(on_bobs) = note_reading(&bob, "Hello world").await? else {
        anyhow::bail!("Bob never read Alice's text");
    };
    ensure!(on_bobs.title == "Trip" && on_bobs.author() == pod.owner);
    let shown = on_bobs.text([]);
    let world: Vec<(CharId, Style)> = shown.chars[6..]
        .iter()
        .map(|c| (c.id, Style::BOLD))
        .collect();

    let mut alices = Typing::default();
    alices.change(&shown, &Change::Restyle(world), || {
        notes::BatchId::by(pod.owner)
    });
    let mut bobs = Typing::default();
    bobs.change(
        &shown,
        &Change::Replace {
            deleted: Vec::new(),
            after: after(&shown, 5),
            runs: vec![("brave ".to_owned(), Style::PLAIN)],
        },
        || notes::BatchId::by(pod.member),
    );
    notes::write(&alice, &note, &alices.take(2_000).unwrap()).await?;
    notes::write(&bob, &note, &bobs.take(2_000).unwrap()).await?;

    for records in [&alice, &bob] {
        let Some(read) = note_reading(records, "Hello brave world").await? else {
            anyhow::bail!("{} never read both edits", records.identity);
        };
        let bold: String = read
            .text([])
            .chars
            .iter()
            .filter(|c| c.style.contains(Style::BOLD))
            .map(|c| c.scalar)
            .collect();
        assert_eq!(bold, "world");
        assert_eq!((read.edited_at, read.malformed), (2_000, 0));
    }
    Ok(())
}

/// A document is a note only by its placer's header. Denied: a member who appends a note header
/// to another member's document of another format does not make it a note; a second header,
/// and an operation off the format, count for nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_document_is_a_note_only_by_its_placers_header() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let (alice, bob) = (pod.records(pod.owner), pod.records(pod.member));
    let header = |title: &str| {
        encode_header(&Header {
            title: title.to_owned(),
            at: 1,
        })
        .unwrap()
    };
    let list = alice
        .place(RecordKind::MergeableDocument, b"milk, eggs")
        .await?;
    let note = notes::create(&alice, "Groceries", 1).await?;
    alice.append(&note, b"not a note operation").await?;

    let both = eventually(|| async {
        let held = bob.list().await?;
        Ok(held.contains(&list) && held.contains(&note))
    })
    .await?;
    ensure!(both, "Bob never held Alice's documents");
    bob.append(&list, &header("Taken over")).await?;
    bob.append(&note, &header("Renamed")).await?;

    let settled = eventually(|| async {
        let ops = alice.operations(&note).await?.len() + alice.operations(&list).await?.len();
        Ok(ops == 5)
    })
    .await?;
    ensure!(settled, "Alice never read Bob's headers");
    let listed = notes::list(&alice).await?;
    let titles: Vec<(&str, usize)> = listed
        .iter()
        .map(|n| (n.title.as_str(), n.malformed))
        .collect();
    assert_eq!(titles, [("Groceries", 2)]);
    Ok(())
}

/// A batch over what one write takes is refused before anything is appended, and the note
/// reads as it did.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_over_one_write_is_refused() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let alice = pod.records(pod.owner);
    let note = notes::create(&alice, "Long", 1).await?;
    let mut typing = Typing::default();
    typing.change(
        &Text::default(),
        &Change::Replace {
            deleted: Vec::new(),
            after: NoteRef::Start,
            runs: vec![("x".repeat(pod_tools::MAX_ENTRY_PAYLOAD), Style::PLAIN)],
        },
        || notes::BatchId::by(pod.owner),
    );
    assert!(typing.is_due());
    let refused = notes::write(&alice, &note, &typing.take(2).unwrap()).await;
    assert!(matches!(refused, Err(notes::NoteError::TooLarge(_))));
    assert_eq!(alice.operations(&note).await?.len(), 1);
    Ok(())
}

/// A batch another member writes under the id of one of Alice's is not read, so it takes
/// nothing of hers out; and a writer is refused an id that is not its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_under_another_members_id_is_not_read() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let (alice, bob) = (pod.records(pod.owner), pod.records(pod.member));
    let note = notes::create(&alice, "Trip", 1_000).await?;
    let typed = |text: &str, writer| {
        let mut typing = Typing::default();
        typing.change(
            &Text::default(),
            &Change::Replace {
                deleted: Vec::new(),
                after: NoteRef::Start,
                runs: vec![(text.to_owned(), Style::PLAIN)],
            },
            || notes::BatchId::by(writer),
        );
        typing.take(2_000).expect("a batch")
    };
    let alices = typed("Hello", pod.owner);
    notes::write(&alice, &note, &alices).await?;
    let forged = notes::Batch {
        id: alices.id,
        ..typed("Bye", pod.member)
    };
    let refused = notes::write(&bob, &note, &forged).await;
    assert_eq!(refused, Err(notes::NoteError::NotYourBatch));
    let bytes = notes::encode_batch(&forged).expect("it encodes");
    let arrived = eventually(|| async { Ok(notes::list(&bob).await?.len() == 1) }).await?;
    ensure!(arrived, "Bob never read the note");
    bob.append(&note, &bytes).await?;

    let read = eventually(|| async {
        Ok(notes::list(&alice).await?.first().map(|n| n.malformed) == Some(1))
    })
    .await?;
    ensure!(read, "Alice never read Bob's operation");
    let listed = notes::list(&alice).await?;
    assert_eq!(listed[0].text([]).as_string(), "Hello");
    Ok(())
}
