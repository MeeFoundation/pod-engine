//! Notes in a real pod, read from each member's own graph.

mod common;

use std::sync::Arc;

use anyhow::{ensure, Result};
use common::{PodRecords, TwoMembers};
use graph_query_engine::{Graph, Ontology};
use pod_tools::notes::{self, Notes, NotesError};
use pod_tools::PdnId;

const REGISTRY: &str = include_str!("../../graph-query-engine/tests/fixtures/mee-registry.json");
const HOST_TYPES: &str = include_str!("fixtures/host-types.json");

struct Device {
    graph: Arc<Graph>,
    _dir: tempfile::TempDir,
}

impl Device {
    fn new(pod: &TwoMembers, identity: PdnId) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let graph = Arc::new(Graph::open(
            dir.path(),
            &Ontology::layered(&[REGISTRY, HOST_TYPES])?,
        )?);
        notes::register(&graph, pod.pods(identity))?;
        graph.grant(notes::KIND, [pod.pod.to_string()]);
        Ok(Self { graph, _dir: dir })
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
    let trip = alice.set_text(&trip.key, "Hello world", 2_000).await?;
    assert_eq!(
        (trip.title.as_str(), trip.text.as_str()),
        ("Trip", "Hello world")
    );
    assert_eq!(trip.author, pod.owner.to_string());
    assert_eq!(bob.list()?, []);

    let arrived = eventually(&bob, "Hello world").await?;
    ensure!(arrived, "Bob never read Alice's note");
    let edited = bob.set_text(&trip.key, "Hello brave world", 3_000).await?;
    assert_eq!(edited.text, "Hello brave world");
    // The placer stays the author, whoever edits.
    assert_eq!(edited.author, pod.owner.to_string());
    assert_eq!(edited.edited_at, 3_000);
    ensure!(
        eventually(&alice, "Hello brave world").await?,
        "Alice never read Bob's edit"
    );

    assert!(matches!(
        alice.set_text("not a key", "x", 4_000).await,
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
