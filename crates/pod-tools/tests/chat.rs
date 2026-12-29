//! Chat in a real pod: messages one member sends, read by another from their own graph.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{ensure, Result};
use common::{Interrupted, PodRecords, TwoMembers};
use graph_query_engine::{Event, Graph, Ontology};
use pod_tools::chat::{
    self, encode_header, encode_message, Chat, ChatError, Header, MessageId, Posted,
};
use pod_tools::{
    key_of, Newer, Operation, PdnId, Pods, RecordKind, RecordRef, Records, RecordsError,
    RECORDS_CHANGED,
};
use test_utils::eventually;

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
        let newer = chat::register(&graph, pod.pods(identity))?;
        graph.grant(chat::KIND, [pod.pod.to_string()]);
        Ok(Self {
            graph,
            newer,
            _dir: dir,
        })
    }

    fn chat<'a>(&self, records: &'a PodRecords) -> Result<Chat<'a, PodRecords>> {
        Ok(Chat::new(
            records,
            self.graph.client(chat::KIND),
            records.pod.to_string(),
        )?)
    }
}

fn texts(window: &chat::Window) -> Vec<&str> {
    window.messages.iter().map(|m| m.text.as_str()).collect()
}

/// A message one member sends is read by the other from their own graph, once it arrives and
/// their chat catches up, under the sender's name; until then the other's graph holds none.
/// Denied: a member appending into another member's chat document writes under their own name.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_one_member_sends_is_read_by_the_other_from_their_graph() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let (alices_records, bobs_records) = (pod.records(pod.owner), pod.records(pod.member));
    let (alices, bobs) = (
        Device::new(&pod, pod.owner)?,
        Device::new(&pod, pod.member)?,
    );
    let (alice, bob) = (alices.chat(&alices_records)?, bobs.chat(&bobs_records)?);

    let sent = alice.send("Ginger had her pill", None, 1_000).await?;
    assert_eq!(sent.author, pod.owner.to_string());
    assert_eq!(texts(&alice.window(10, 0)?), ["Ginger had her pill"]);
    // Read from the graph: Bob's holds nothing before his chat catches up.
    assert_eq!(bob.window(10, 0)?.total, 0);

    let arrived = eventually(|| async {
        bob.catch_up().await?;
        Ok(bob.window(10, 0)?.total == 1)
    })
    .await?;
    ensure!(arrived, "Bob never read Alice's message");
    let read = bob.window(10, 0)?;
    assert_eq!(read.messages, std::slice::from_ref(&sent));

    let reply_to = MessageId::parse(&sent.id).expect("a message id");
    let answer = bob.send("Thanks!", Some(reply_to), 2_000).await?;
    // Paired denial: Bob's message, in Alice's document, is Bob's.
    assert_eq!(answer.chat, sent.chat);
    assert_eq!(answer.author, pod.member.to_string());
    assert_eq!(answer.reply_to.as_deref(), Some(sent.id.as_str()));
    let both = eventually(|| async {
        alice.catch_up().await?;
        Ok(alice.window(10, 0)?.total == 2)
    })
    .await?;
    ensure!(both, "Alice never read Bob's answer");
    assert_eq!(
        texts(&alice.window(10, 0)?),
        ["Ginger had her pill", "Thanks!"]
    );
    Ok(())
}

/// Two members who each start the chat before seeing the other's read one chat: both
/// documents' messages, in the order of their writers' clocks.
#[tokio::test(flavor = "multi_thread")]
async fn two_chats_started_at_once_read_as_one() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let (alices_records, bobs_records) = (pod.records(pod.owner), pod.records(pod.member));
    let (alices, bobs) = (
        Device::new(&pod, pod.owner)?,
        Device::new(&pod, pod.member)?,
    );
    for (records, text, at) in [
        (&alices_records, "from Alice", 2_000),
        (&bobs_records, "from Bob", 1_000),
    ] {
        let document = records
            .place(
                RecordKind::MergeableDocument,
                &encode_header(&Header { at }),
            )
            .await?;
        let message = Posted {
            id: MessageId::random(),
            at,
            reply_to: None,
            text: text.to_owned(),
        };
        records
            .append(&document, &encode_message(&message).expect("a message"))
            .await?;
    }
    for (device, records) in [(&alices, &alices_records), (&bobs, &bobs_records)] {
        let chat = device.chat(records)?;
        let merged = eventually(|| async {
            chat.catch_up().await?;
            Ok(texts(&chat.window(10, 0)?) == ["from Bob", "from Alice"])
        })
        .await?;
        ensure!(merged, "the two chats never read as one");
    }
    Ok(())
}

/// A window holds the newest messages before its offset, oldest first, and the total; a blank
/// message is not sent, and an operation off the format or a second header is shown as nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_window_reads_the_newest_messages_oldest_first() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let alice = device.chat(&records)?;
    for at in 1..=5 {
        alice
            .send(&format!("message {at}"), None, at * 1_000)
            .await?;
    }
    assert!(matches!(
        alice.send("  \n", None, 9_000).await,
        Err(ChatError::Blank)
    ));

    let newest = alice.window(2, 0)?;
    assert_eq!(texts(&newest), ["message 4", "message 5"]);
    assert_eq!(newest.total, 5);
    assert_eq!(texts(&alice.window(2, 2)?), ["message 2", "message 3"]);

    let document = pod_tools::record_of(&newest.messages[0].chat, RecordKind::MergeableDocument)
        .expect("a chat key");
    assert_eq!(key_of(&document), newest.messages[0].chat);
    records.append(&document, b"not a chat operation").await?;
    records
        .append(&document, &encode_header(&Header { at: 7_000 }))
        .await?;
    alice.catch_up().await?;
    assert_eq!(alice.window(10, 0)?.total, 5);
    Ok(())
}

/// Each message is a key of its own: a catch-up after one new message writes that message's key
/// alone and replaces none, and a catch-up with nothing new writes nothing. Denied: a key of a
/// whole chat document, as an older chat wrote it, is taken out, and its messages stay readable.
#[tokio::test(flavor = "multi_thread")]
async fn a_catch_up_writes_only_the_messages_that_are_new() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let alice = device.chat(&records)?;
    for at in 1..=5 {
        alice
            .send(&format!("message {at}"), None, at * 1_000)
            .await?;
    }
    let chat_key = alice.window(1, 0)?.messages[0].chat.clone();
    let document =
        pod_tools::record_of(&chat_key, RecordKind::MergeableDocument).expect("a chat key");

    let message = Posted {
        id: MessageId::random(),
        at: 6_000,
        reply_to: None,
        text: "message 6".to_owned(),
    };
    records
        .append(&document, &encode_message(&message).expect("a message"))
        .await?;
    let report = alice.catch_up().await?;
    assert_eq!(report.replaced, 0, "a catch-up replaced a message's key");
    assert_eq!(report.appended + report.bulk, 1, "{report:?}");
    assert_eq!(alice.window(10, 0)?.total, 6);

    let idle = alice.catch_up().await?;
    assert_eq!(
        (idle.appended, idle.bulk, idle.replaced, idle.removed),
        (0, 0, 0, 0)
    );

    device.graph.write(
        chat::KIND,
        graph_query_engine::materialize::KeyWrite::new(records.pod.to_string(), &chat_key)
            .revision("6"),
    )?;
    let cleaned = alice.catch_up().await?;
    assert_eq!(cleaned.removed, 1, "{cleaned:?}");
    assert_eq!(texts(&alice.window(10, 0)?).len(), 6);
    let author = pod.owner.to_string();
    assert!(alice
        .get(&chat_key, &author, &message.id.to_string())?
        .is_some());
    Ok(())
}

/// Records that arrived reach the graph when the engine is given the event, with no catch-up
/// called; an operation of a newer version of the format is counted for the pod, and the
/// messages beside it are read.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_materializes_chat_and_a_newer_message_is_counted() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let chat_record = records
        .place(
            RecordKind::MergeableDocument,
            &encode_header(&Header { at: 1 }),
        )
        .await?;
    let posted = Posted {
        id: MessageId([7; 16]),
        at: 2,
        reply_to: None,
        text: "Ginger had her pill".into(),
    };
    let payload = encode_message(&posted).expect("not blank");
    records.append(&chat_record, &payload).await?;
    let mut newer = payload.clone();
    newer[4] += 1;
    records.append(&chat_record, &newer).await?;

    let chat = device.chat(&records)?;
    ensure!(chat.window(10, 0)?.total == 0, "read before any event");
    let delivered = device
        .graph
        .deliver(&[Event {
            event_type: RECORDS_CHANGED.into(),
            partition: records.pod.to_string(),
        }])
        .await;
    ensure!(delivered.iter().all(|d| d.result.is_ok()), "{delivered:?}");
    assert_eq!(texts(&chat.window(10, 0)?), ["Ginger had her pill"]);
    assert_eq!(device.newer.count(&records.pod.to_string()), 1);
    Ok(())
}

/// A message longer than the graph holds is refused before anything is written.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_over_the_bound_is_not_sent() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let chat = device.chat(&records)?;
    let long = "a".repeat(chat::MAX_TEXT + 1);
    assert!(matches!(
        chat.send(&long, None, 1).await,
        Err(ChatError::TooLarge(_))
    ));
    assert_eq!(records.list().await?, []);
    Ok(())
}

/// A message sent while a catch-up is reading the records stays in the window.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_sent_during_a_catch_up_stays_in_the_window() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    device.chat(&records)?.send("m1", None, 1_000).await?;

    let (graph, sending) = (Arc::clone(&device.graph), pod.records(pod.owner));
    let interrupted = Interrupted::new(
        pod.records(pod.owner),
        Box::pin(async move {
            let client = graph.client(chat::KIND);
            let chat = Chat::new(&sending, client, sending.pod.to_string()).expect("chat opens");
            chat.send("m2", None, 2_000).await.expect("m2 is sent");
        }),
    );
    let catching_up = Chat::new(
        &interrupted,
        device.graph.client(chat::KIND),
        pod.pod.to_string(),
    )?;
    let report = catching_up.catch_up().await?;
    ensure!(interrupted.happened(), "nothing was sent during the read");
    assert_eq!(report.removed, 0);
    assert_eq!(texts(&catching_up.window(10, 0)?), ["m1", "m2"]);
    Ok(())
}

/// A message another member writes under the id of one of Alice's stands beside hers and takes
/// nothing from it.
#[tokio::test(flavor = "multi_thread")]
async fn another_members_message_under_the_same_id_displaces_nothing() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let (alices_records, bobs_records) = (pod.records(pod.owner), pod.records(pod.member));
    let device = Device::new(&pod, pod.owner)?;
    let alice = device.chat(&alices_records)?;
    let sent = alice.send("vet on Friday", None, 1_000).await?;
    let copy = encode_message(&Posted {
        id: MessageId(std::array::from_fn(|i| {
            u8::from_str_radix(&sent.id[2 * i..2 * i + 2], 16).expect("a hex id")
        })),
        at: 500,
        reply_to: None,
        text: "vet cancelled".to_owned(),
    })
    .expect("it encodes");
    let arrived = eventually(|| async { Ok(!bobs_records.list().await?.is_empty()) }).await?;
    ensure!(arrived, "Bob never read Alice's chat");
    let records = bobs_records.list().await?;
    bobs_records.append(&records[0], &copy).await?;

    let both = eventually(|| async {
        alice.catch_up().await?;
        Ok(alice.window(10, 0)?.total == 2)
    })
    .await?;
    ensure!(both, "Bob's message never reached Alice beside hers");
    let kept = alice
        .get(&sent.chat, &sent.author, &sent.id)?
        .expect("Alice's message is held");
    assert_eq!(kept.text, "vet on Friday");
    Ok(())
}

/// Pods that reach no record store, so a materialization writes nothing.
struct NoPods;

impl Pods for NoPods {
    type Records = PodRecords;

    fn records(&self, _: &str) -> Option<PodRecords> {
        None
    }
}

/// A send whose record is written and cannot be shown says so and names the message: the pod
/// holds it, so the host does not send it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_written_and_not_shown_says_it_was_written() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let dir = tempfile::tempdir()?;
    let graph = Arc::new(Graph::open(
        dir.path(),
        &Ontology::layered(&[REGISTRY, HOST_TYPES])?,
    )?);
    chat::register(&graph, Arc::new(NoPods))?;
    graph.grant(chat::KIND, [pod.pod.to_string()]);
    let chat = Chat::new(&records, graph.client(chat::KIND), pod.pod.to_string())?;

    let sent = chat.send("vet on Friday", None, 1_000).await;
    let Err(ChatError::Unshown { id, .. }) = sent else {
        anyhow::bail!("the send answered {sent:?}");
    };

    chat.catch_up().await?;
    let window = chat.window(10, 0)?;
    assert_eq!(window.total, 1);
    assert_eq!(window.messages[0].id, id);
    Ok(())
}

/// One pod's records, with the first message of a document not received until `arrived` is set.
struct Missing {
    records: PodRecords,
    arrived: AtomicBool,
}

impl Records for Missing {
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
        if !self.arrived.load(Ordering::SeqCst) && operations.len() > 1 {
            operations.remove(1);
        }
        Ok(operations)
    }

    async fn list(&self) -> Result<Vec<RecordRef>, RecordsError> {
        self.records.list().await
    }
}

/// Of one writer's two messages under one id the first in the store's order stands, on a device
/// that showed the second before the first arrived too.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_message_under_an_id_stands_whichever_arrived_first() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let document = records
        .place(
            RecordKind::MergeableDocument,
            &encode_header(&Header { at: 1 }),
        )
        .await?;
    for text in ["vet on Friday", "vet cancelled"] {
        let posted = Posted {
            id: MessageId([7; 16]),
            at: 2,
            reply_to: None,
            text: text.to_owned(),
        };
        records
            .append(&document, &encode_message(&posted).expect("not blank"))
            .await?;
    }
    let missing = Missing {
        records: pod.records(pod.owner),
        arrived: AtomicBool::new(false),
    };
    let chat = Chat::new(
        &missing,
        device.graph.client(chat::KIND),
        pod.pod.to_string(),
    )?;

    chat.catch_up().await?;
    assert_eq!(texts(&chat.window(10, 0)?), ["vet cancelled"]);
    missing.arrived.store(true, Ordering::SeqCst);
    chat.catch_up().await?;
    assert_eq!(texts(&chat.window(10, 0)?), ["vet on Friday"]);
    Ok(())
}
