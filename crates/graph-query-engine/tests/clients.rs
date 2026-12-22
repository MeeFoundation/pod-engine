//! Clients held to their grants, and the materializations the engine calls on the events it is
//! given (spec `materialization-interface` and `queries`).

#![allow(clippy::expect_used)]

mod common;

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use common::*;
use graph_query_engine::materialize::Report;
use graph_query_engine::{Client, Event, Find, Graph, GraphError, Materializer, Materializing};

const RECORDS: &str = "records-changed";
const CHAT_CHANGED: &str = "chat-changed";

/// Runs a future that never waits for anything, as the engine's dispatch of these tests'
/// materializations is.
fn now<T>(future: impl Future<Output = T>) -> T {
    let mut future = std::pin::pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(out) = future.as_mut().poll(&mut context) {
            return out;
        }
    }
}

struct Opened {
    graph: Arc<Graph>,
    _dir: Scratch,
}

fn opened() -> Opened {
    let dir = Scratch::new();
    let graph = Arc::new(Graph::open(dir.path(), &platform()).expect("the graph opens"));
    register_all(&graph);
    Opened { graph, _dir: dir }
}

/// A materialization that writes one note into `notes` for each call, or fails.
struct Writes {
    calls: Mutex<Vec<(String, Vec<Event>)>>,
    fails: bool,
}

impl Writes {
    fn new(fails: bool) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::default(),
            fails,
        })
    }

    fn calls(&self) -> Vec<String> {
        let calls = self.calls.lock().expect("the calls");
        calls
            .iter()
            .map(|(partition, _)| partition.clone())
            .collect()
    }
}

impl Materializer for Writes {
    fn materialize<'a>(
        &'a self,
        client: &'a Client,
        partition: &'a str,
        events: &'a [Event],
    ) -> Materializing<'a> {
        Box::pin(async move {
            self.calls
                .lock()
                .expect("the call succeeds")
                .push((partition.to_owned(), events.to_vec()));
            if self.fails {
                return Err("the record store is away".into());
            }
            if client.name() == NOTES {
                return client
                    .write(NOTES, note(partition, "n1", "alice", 1, "vet on Friday"))
                    .map_err(|e| e.to_string());
            }
            Ok(Report::default())
        })
    }
}

fn event(event_type: &str, partition: &str) -> Event {
    Event {
        event_type: event_type.into(),
        partition: partition.into(),
    }
}

fn notes(graph: &Arc<Graph>, partitions: &[&str]) -> usize {
    graph
        .handle(partitions.iter().copied())
        .count(&Find {
            kind: Some(NOTES),
            ..Find::default()
        })
        .expect("the call succeeds")
}

#[test]
fn an_event_calls_the_materializations_of_its_type_and_one_failure_stops_no_other() {
    let device = opened();
    let graph = &device.graph;
    let (chat, writing) = (Writes::new(true), Writes::new(false));
    graph
        .register_materializer(CHAT, &[RECORDS, CHAT_CHANGED], chat.clone())
        .expect("the call succeeds");
    graph
        .register_materializer(NOTES, &[RECORDS], writing.clone())
        .expect("the call succeeds");
    graph.grant(CHAT, [GINGER, TRAVEL]);
    graph.grant(NOTES, [GINGER]);

    let delivered = now(graph.deliver(&[event(CHAT_CHANGED, GINGER)]));
    assert_eq!(
        (chat.calls(), writing.calls()),
        (vec![GINGER.to_owned()], vec![])
    );
    assert_eq!(delivered.len(), 1);

    // Both listen for records; chat fails and notes still writes, in the one partition it is
    // granted.
    let delivered = now(graph.deliver(&[event(RECORDS, GINGER), event(RECORDS, TRAVEL)]));
    let failed: Vec<&str> = delivered
        .iter()
        .filter(|d| d.result.is_err())
        .map(|d| d.kind.as_str())
        .collect();
    assert_eq!(failed, [CHAT, CHAT]);
    assert_eq!(writing.calls(), [GINGER]);
    assert_eq!(notes(graph, &[GINGER, TRAVEL]), 1);
}

#[test]
fn an_unregistered_client_is_not_called() {
    let device = opened();
    let graph = &device.graph;
    let chat = Writes::new(false);
    graph
        .register_materializer(CHAT, &[RECORDS], chat.clone())
        .expect("the call succeeds");
    graph.grant(CHAT, [GINGER]);
    graph.unregister(CHAT).expect("the call succeeds");
    assert!(now(graph.deliver(&[event(RECORDS, GINGER)])).is_empty());
    assert_eq!(chat.calls(), Vec::<String>::new());
    assert_eq!(
        graph.register_materializer(CHAT, &[RECORDS], chat),
        Err(GraphError::UnregisteredClient(CHAT.into()))
    );
}

#[test]
fn a_client_writes_and_announces_only_within_its_grant() {
    let device = opened();
    let graph = &device.graph;
    graph.grant(NOTES, [GINGER]);
    let client = graph.client(NOTES);
    let not_granted = GraphError::NotGranted {
        client: NOTES.into(),
        partition: TRAVEL.into(),
    };

    client
        .write(NOTES, note(GINGER, "n1", "alice", 1, "vet"))
        .expect("the call succeeds");
    assert_eq!(
        client.write_many(
            NOTES,
            vec![
                note(GINGER, "n2", "alice", 2, "food"),
                note(TRAVEL, "n3", "alice", 3, "passport")
            ]
        ),
        Err(not_granted.clone())
    );
    assert_eq!(
        notes(graph, &[GINGER, TRAVEL]),
        1,
        "nothing of a refused write is stored"
    );
    assert_eq!(client.remove(NOTES, TRAVEL, "n1"), Err(not_granted.clone()));
    assert_eq!(client.keys(NOTES, TRAVEL), Err(not_granted.clone()));
    assert_eq!(
        client.write(CHAT, note(GINGER, "m1", "alice", 1, "hi")),
        Err(GraphError::NotItsZone {
            client: NOTES.into(),
            kind: CHAT.into()
        })
    );
    assert_eq!(
        now(client.deliver(&[event(RECORDS, TRAVEL)])).unwrap_err(),
        not_granted
    );
}

#[test]
fn a_clients_handle_is_held_to_its_grant_when_each_query_runs() {
    let device = opened();
    let graph = &device.graph;
    graph
        .write(NOTES, note(GINGER, "n1", "alice", 1, "vet"))
        .expect("the call succeeds");
    graph
        .write(NOTES, note(TRAVEL, "n2", "alice", 2, "passport"))
        .expect("the call succeeds");
    graph.grant("assistant", [GINGER]);
    let client = graph.client("assistant");
    let (all, narrowed) = (
        client.handle(),
        client.handle_in([GINGER]).expect("the call succeeds"),
    );
    let not_granted = |partition: &str| GraphError::NotGranted {
        client: "assistant".into(),
        partition: partition.into(),
    };

    assert_eq!(all.count(&Find::default()).expect("the call succeeds"), 1);
    assert_eq!(client.handle_in([TRAVEL]).err(), Some(not_granted(TRAVEL)));
    assert_eq!(
        all.named(TRAVEL, NOTES, "n2", "n2").err(),
        Some(not_granted(TRAVEL))
    );

    graph.revoke("assistant");
    assert_eq!(all.count(&Find::default()).expect("the call succeeds"), 0);
    assert_eq!(
        narrowed.count(&Find::default()).err(),
        Some(not_granted(GINGER))
    );
}
