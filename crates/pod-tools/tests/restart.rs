//! The graph of a pod's pod-tools after a restart and after they take over: the same keys, from
//! one event for the pod.

mod common;

use std::sync::Arc;

use anyhow::{ensure, Result};
use common::{PodRecords, TwoMembers};
use graph_query_engine::{Event, Graph, Ontology};
use pod_tools::chat::{self, Chat};
use pod_tools::info::{self, Info, NewClaim, Types};
use pod_tools::notes::{self, Notes};
use pod_tools::RECORDS_CHANGED;
use serde_json::json;

const REGISTRY: &str = include_str!("../../graph-query-engine/tests/fixtures/mee-registry.json");
const HOST_TYPES: &str = include_str!("fixtures/host-types.json");
const ZONES: [&str; 4] = ["notes", "chat", "info", "info:subjects"];

fn opened(dir: &tempfile::TempDir) -> Result<Arc<Graph>> {
    let ontology = Ontology::layered(&[REGISTRY, HOST_TYPES])?;
    Ok(Arc::new(Graph::open(dir.path(), &ontology)?))
}

/// Registers and grants the three pod-tools, as a host does at start.
fn hosted(graph: &Graph, pod: &TwoMembers) -> Result<Types> {
    let types = Types::of(graph, |t| t.starts_with("mee:"), "mee:Subject:v1")?;
    notes::register(graph, pod.pods(pod.owner))?;
    chat::register(graph, pod.pods(pod.owner))?;
    info::register(graph, &types, pod.pods(pod.owner))?;
    for kind in [notes::KIND, chat::KIND, info::KIND] {
        graph.grant(kind, [pod.pod.to_string()]);
    }
    Ok(types)
}

async fn records_changed(graph: &Arc<Graph>, records: &PodRecords) -> Result<()> {
    let delivered = graph
        .deliver(&[Event {
            event_type: RECORDS_CHANGED.into(),
            partition: records.pod.to_string(),
        }])
        .await;
    ensure!(delivered.iter().all(|d| d.result.is_ok()), "{delivered:?}");
    Ok(())
}

fn keys(graph: &Arc<Graph>, records: &PodRecords) -> Result<Vec<Vec<String>>> {
    let pod = records.pod.to_string();
    ZONES
        .iter()
        .map(|zone| {
            let kind = zone.split(':').next().unwrap_or(zone);
            let mut keys: Vec<String> = graph
                .client(kind)
                .keys(zone, &pod)?
                .into_iter()
                .map(|k| k.key)
                .collect();
            keys.sort();
            Ok(keys)
        })
        .collect()
}

/// After the graph is opened again, and after every pod-tool is cleared and registered anew,
/// one records-changed event leaves each zone holding the keys it held: one for each note,
/// message, claim and subject.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_and_a_takeover_leave_the_same_keys() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let dir = tempfile::tempdir()?;
    let written = {
        let graph = opened(&dir)?;
        let types = hosted(&graph, &pod)?;
        let partition = records.pod.to_string();
        let notes = Notes::new(&records, graph.client(notes::KIND), partition.clone())?;
        notes.create("Trip", 1_000).await?;
        let chat = Chat::new(&records, graph.client(chat::KIND), partition.clone())?;
        chat.send("Ginger had her pill", None, 2_000).await?;
        chat.send("and her food", None, 3_000).await?;
        let info = Info::new(&records, graph.client(info::KIND), partition, &types)?;
        let subject = info.subject_for("Ginger", None)?;
        info.make(NewClaim {
            claim_id: None,
            subject,
            type_id: "mee:PetMedicationRecord:v1".to_owned(),
            value: json!({ "medication": [{
                "active_ingredient": ["Amoxicillin"],
                "brand_name": "Clavamox",
            }] }),
            at: 4_000,
            device: None,
        })
        .await?;
        keys(&graph, &records)?
    };
    assert_eq!(
        written.iter().map(Vec::len).collect::<Vec<_>>(),
        [1, 2, 1, 1]
    );

    let graph = opened(&dir)?;
    for takeover in [false, true] {
        if takeover {
            for kind in [notes::KIND, chat::KIND, info::KIND] {
                graph.clear_and_unregister(kind)?;
            }
        }
        hosted(&graph, &pod)?;
        if takeover {
            assert!(keys(&graph, &records)?.iter().all(Vec::is_empty));
        }
        records_changed(&graph, &records).await?;
        assert_eq!(keys(&graph, &records)?, written, "takeover: {takeover}");
    }
    Ok(())
}
