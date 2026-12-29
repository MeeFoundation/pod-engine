//! Notes in a real pod, read from each member's own graph.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{ensure, Result};
use common::{PodRecords, TwoMembers};
use graph_query_engine::materialize::KeyWrite;
use graph_query_engine::{Event, Graph, Ontology};
use pod_tools::notes::{
    self, encode_batch, encode_header, Batch, BatchId, Change, Header, NoteRef, Notes, NotesError,
    Step, Style, Text, Typing,
};
use pod_tools::{
    Newer, Operation, PdnId, RecordKind, RecordRef, Records, RecordsError, RECORDS_CHANGED,
};

const REGISTRY: &str = include_str!("../../graph-query-engine/tests/fixtures/mee-registry.json");
const HOST_TYPES: &str = include_str!("fixtures/host-types.json");

struct Device {
    graph: Arc<Graph>,
    newer: Arc<Newer>,
    _dir: tempfile::TempDir,
}

impl Device {
    fn new(pod: &TwoMembers, identity: PdnId) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let graph = Arc::new(Graph::open(
            dir.path(),
            &Ontology::layered(&[REGISTRY, HOST_TYPES])?,
        )?);
        let newer = notes::register(&graph, pod.pods(identity))?;
        graph.grant(notes::KIND, [pod.pod.to_string()]);
        Ok(Self {
            graph,
            newer,
            _dir: dir,
        })
    }

    fn notes<'a>(&self, records: &'a PodRecords) -> Result<Notes<'a, PodRecords>> {
        Ok(Notes::new(
            records,
            self.graph.client(notes::KIND),
            records.pod.to_string(),
        )?)
    }
}

/// A note one member writes is read by the other from their own graph, folded, once it arrives
/// and their notes catch up; the other's edit reaches the first the same way. Until a catch-up
/// the graph holds nothing of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_note_one_member_edits_is_read_by_the_other_from_their_graph() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let (alices_records, bobs_records) = (pod.records(pod.owner), pod.records(pod.member));
    let (alices, bobs) = (
        Device::new(&pod, pod.owner)?,
        Device::new(&pod, pod.member)?,
    );
    let (alice, bob) = (alices.notes(&alices_records)?, bobs.notes(&bobs_records)?);

    let trip = alice.create("Trip", 1_000).await?;
    assert_eq!(trip.text, "");
    let trip = alice.set_text(&trip.key, "", "Hello world", 2_000).await?;
    assert_eq!(
        (trip.title.as_str(), trip.text.as_str()),
        ("Trip", "Hello world")
    );
    assert_eq!(trip.author, pod.owner.to_string());
    assert_eq!(bob.list()?, []);

    let arrived = eventually(&bob, "Hello world").await?;
    ensure!(arrived, "Bob never read Alice's note");
    let edited = bob
        .set_text(&trip.key, "Hello world", "Hello brave world", 3_000)
        .await?;
    assert_eq!(edited.text, "Hello brave world");
    // The placer stays the author, whoever edits.
    assert_eq!(edited.author, pod.owner.to_string());
    assert_eq!(edited.edited_at, 3_000);
    ensure!(
        eventually(&alice, "Hello brave world").await?,
        "Alice never read Bob's edit"
    );

    assert!(matches!(
        alice.set_text("not a key", "", "x", 4_000).await,
        Err(NotesError::Unknown(_))
    ));
    Ok(())
}

async fn eventually(notes: &Notes<'_, PodRecords>, text: &str) -> Result<bool> {
    test_utils::eventually(|| async {
        notes.catch_up().await?;
        Ok(notes.list()?.first().map(|n| n.text.as_str()) == Some(text))
    })
    .await
}

/// One pod's records, with the last operation of a note read as another once `swapped` is set.
struct Swapping {
    records: PodRecords,
    swapped: AtomicBool,
    instead: Vec<u8>,
}

impl Records for Swapping {
    fn identity(&self) -> PdnId {
        self.records.identity
    }

    async fn place(&self, kind: RecordKind, payload: &[u8]) -> Result<RecordRef, RecordsError> {
        self.records.place(kind, payload).await
    }

    async fn append(&self, record: &RecordRef, operation: &[u8]) -> Result<(), RecordsError> {
        self.records.append(record, operation).await
    }

    async fn read(&self, record: &RecordRef) -> Result<Option<Vec<u8>>, RecordsError> {
        self.records.read(record).await
    }

    async fn operations(&self, record: &RecordRef) -> Result<Vec<Operation>, RecordsError> {
        let mut operations = self.records.operations(record).await?;
        if self.swapped.load(Ordering::SeqCst) {
            if let Some(last) = operations.last_mut() {
                last.payload.clone_from(&self.instead);
            }
        }
        Ok(operations)
    }

    async fn list(&self) -> Result<Vec<RecordRef>, RecordsError> {
        self.records.list().await
    }
}

/// A note one of whose operations is read in place of another, their number unchanged, is
/// written again.
#[tokio::test(flavor = "multi_thread")]
async fn a_note_with_another_operation_of_the_same_number_is_written_again() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let alice = device.notes(&records)?;
    let trip = alice.create("Trip", 1_000).await?;
    alice.set_text(&trip.key, "", "Monday", 2_000).await?;

    let mut typing = Typing::default();
    let change = Change::between(&Text::default(), "Friday").expect("a change");
    typing.change(&Text::default(), &change, || BatchId::by(pod.owner));
    let instead = encode_batch(&typing.take(3_000).expect("a batch")).expect("it encodes");
    let swapping = Swapping {
        records: pod.records(pod.owner),
        swapped: AtomicBool::new(false),
        instead,
    };
    let reading = Notes::new(
        &swapping,
        device.graph.client(notes::KIND),
        pod.pod.to_string(),
    )?;
    reading.catch_up().await?;
    assert_eq!(
        reading.list()?.first().map(|n| n.text.clone()),
        Some("Monday".into())
    );
    swapping.swapped.store(true, Ordering::SeqCst);
    reading.catch_up().await?;
    assert_eq!(
        reading.list()?.first().map(|n| n.text.clone()),
        Some("Friday".into())
    );
    Ok(())
}

/// A key of a note the pod does not hold is taken out by a catch-up, and the pod's note stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_no_note_stands_for_is_taken_out() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let alice = device.notes(&records)?;
    let trip = alice.create("Trip", 1_000).await?;
    device.graph.write(
        notes::KIND,
        KeyWrite::new(records.pod.to_string(), "gone").revision("1"),
    )?;
    let report = alice.catch_up().await?;
    assert_eq!(report.removed, 1, "{report:?}");
    let held: Vec<String> = alice.list()?.into_iter().map(|n| n.key).collect();
    assert_eq!(held, [trip.key]);
    Ok(())
}

/// A save over a note that changed since the editor read it is refused and writes nothing; it
/// answers the note as it reads now, and a save from that text is taken.
#[tokio::test(flavor = "multi_thread")]
async fn a_save_over_a_note_that_changed_is_refused() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let alice = device.notes(&records)?;
    let trip = alice.create("Trip", 1_000).await?;
    alice.set_text(&trip.key, "", "Hello world", 2_000).await?;
    // Another editor's save, since the first read "Hello world".
    alice
        .set_text(&trip.key, "Hello world", "Hello brave world", 3_000)
        .await?;

    let refused = alice
        .set_text(&trip.key, "Hello world", "Hello world!", 4_000)
        .await;
    let Err(NotesError::Changed(now)) = refused else {
        anyhow::bail!("a stale save was taken: {refused:?}");
    };
    assert_eq!(now.text, "Hello brave world");
    assert_eq!(now.edited_at, 3_000);

    let saved = alice
        .set_text(&trip.key, &now.text, "Hello brave world!", 5_000)
        .await?;
    assert_eq!(saved.text, "Hello brave world!");
    Ok(())
}

/// A save of a text longer than the graph holds is refused and writes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_longer_than_the_graph_holds_is_not_saved() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let alice = device.notes(&records)?;
    let trip = alice.create("Trip", 1_000).await?;
    let long = "a".repeat(notes::MAX_TEXT + 1);

    let refused = alice.set_text(&trip.key, "", &long, 2_000).await;
    assert!(
        matches!(refused, Err(NotesError::TooLong(len)) if len == long.len()),
        "{refused:?}"
    );
    assert_eq!(notes::list(&records).await?[0].batches, []);
    Ok(())
}

/// A note already longer than the graph holds, as edits merged from two members can make it, is
/// not saved from the part the graph holds, and is shortened from all of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_note_longer_than_the_graph_holds_is_shortened_from_all_of_it() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let alice = device.notes(&records)?;
    let trip = alice.create("Trip", 1_000).await?;
    let long = "a".repeat(notes::MAX_TEXT + 1);
    let empty = Text::fold([]);
    let change = Change::between(&empty, &long).expect("a change");
    let mut typing = Typing::default();
    typing.change(&empty, &change, || BatchId::by(pod.owner));
    let batch = typing.take(2_000).expect("a batch");
    let record = notes::list(&records).await?[0].record;
    notes::write(&records, &record, &batch).await?;
    alice.catch_up().await?;

    let shown = alice.get(&trip.key)?.expect("the note").text;
    assert_eq!(shown.len(), notes::MAX_TEXT);
    let refused = alice.set_text(&trip.key, &shown, "short", 3_000).await;
    assert!(
        matches!(refused, Err(NotesError::TooLong(len)) if len == long.len()),
        "{refused:?}"
    );

    let whole = alice.whole_text(&trip.key).await?;
    assert_eq!(whole, long);
    let saved = alice.set_text(&trip.key, &whole, "short", 4_000).await?;
    assert_eq!(saved.text, "short");
    Ok(())
}

/// A note whose header a newer version wrote reads as no note, and every operation of it is
/// counted for the pod.
#[tokio::test(flavor = "multi_thread")]
async fn a_newer_header_counts_every_operation_of_its_note() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let header = Header {
        title: "Trip".to_owned(),
        at: 1,
    };
    let mut newer = encode_header(&header).expect("a title");
    newer[4] += 1;
    let record = records.place(RecordKind::MergeableDocument, &newer).await?;
    let batch = Batch {
        id: BatchId::by(pod.owner),
        at: 2,
        steps: vec![Step::Insert {
            lamport: 1,
            parent: NoteRef::Start,
            style: Style::PLAIN,
            text: "vet".to_owned(),
        }],
    };
    notes::write(&records, &record, &batch).await?;

    let alice = device.notes(&records)?;
    device
        .graph
        .deliver(&[Event {
            event_type: RECORDS_CHANGED.to_owned(),
            partition: records.pod.to_string(),
        }])
        .await;
    assert_eq!(alice.list()?, []);
    assert_eq!(device.newer.count(&records.pod.to_string()), 2);
    Ok(())
}
