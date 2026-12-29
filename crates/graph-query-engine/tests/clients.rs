//! Clients held to their grants, and the materializations the engine calls on the events it is
//! given (spec `materialization-interface` and `queries`).

#![allow(clippy::expect_used)]

mod common;

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use common::*;
use graph_query_engine::materialize::{Report, ToolOntology};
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

/// Runs futures side by side, polling each in turn, the first of them first.
fn together<F: Future>(futures: impl IntoIterator<Item = F>) -> Vec<F::Output> {
    let mut runs: Vec<_> = futures.into_iter().map(|f| Some(Box::pin(f))).collect();
    let mut outputs: Vec<Option<F::Output>> = runs.iter().map(|_| None).collect();
    let mut context = Context::from_waker(Waker::noop());
    while runs.iter().any(Option::is_some) {
        for (run, output) in runs.iter_mut().zip(&mut outputs) {
            if let Some(Poll::Ready(out)) = run.as_mut().map(|r| r.as_mut().poll(&mut context)) {
                *output = Some(out);
                *run = None;
            }
        }
    }
    outputs.into_iter().flatten().collect()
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

    graph.revoke(NOTES);
    assert_eq!(
        client.write(NOTES, note(GINGER, "n4", "alice", 4, "vet again")),
        Err(GraphError::NotGranted {
            client: NOTES.into(),
            partition: GINGER.into()
        })
    );
    assert_eq!(notes(graph, &[GINGER]), 1);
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

#[test]
fn a_client_limited_to_one_partition_reaches_no_other() {
    let device = opened();
    let graph = &device.graph;
    graph
        .write(NOTES, note(GINGER, "n1", "alice", 1, "vet"))
        .expect("the call succeeds");
    graph
        .write(NOTES, note(TRAVEL, "n2", "alice", 2, "passport"))
        .expect("the call succeeds");
    graph.grant(NOTES, [GINGER, TRAVEL]);
    let client = graph
        .client(NOTES)
        .within(GINGER)
        .expect("the call succeeds");
    let handle = client.handle();
    let not_granted = |partition: &str| GraphError::NotGranted {
        client: NOTES.into(),
        partition: partition.into(),
    };

    assert_eq!(client.granted(), [GINGER]);
    assert_eq!(
        handle.count(&Find::default()).expect("the call succeeds"),
        1,
        "a query naming no partition reads the one alone"
    );
    assert_eq!(client.handle_in([TRAVEL]).err(), Some(not_granted(TRAVEL)));
    assert_eq!(
        handle.named(TRAVEL, NOTES, "n2", "n2").err(),
        Some(not_granted(TRAVEL))
    );
    assert_eq!(
        client.clone().within(TRAVEL).err(),
        Some(not_granted(TRAVEL))
    );
    assert_eq!(
        client.write(NOTES, note(TRAVEL, "n3", "alice", 3, "food")),
        Err(not_granted(TRAVEL))
    );
    assert_eq!(client.remove(NOTES, TRAVEL, "n2"), Err(not_granted(TRAVEL)));
    assert_eq!(client.keys(NOTES, TRAVEL), Err(not_granted(TRAVEL)));
    assert_eq!(
        now(client.deliver(&[event(RECORDS, TRAVEL)])).unwrap_err(),
        not_granted(TRAVEL)
    );
    assert_eq!(notes(graph, &[TRAVEL]), 1);

    graph.grant(NOTES, [TRAVEL]);
    assert_eq!(client.granted(), Vec::<String>::new());
    assert_eq!(
        handle.count(&Find::default()).err(),
        Some(not_granted(GINGER))
    );
}

/// A materialization that looks past the partition it was called for, keeping what it was told.
#[derive(Default)]
struct Peeks {
    seen: Mutex<Vec<(usize, Result<(), GraphError>)>>,
}

impl Materializer for Peeks {
    fn materialize<'a>(
        &'a self,
        client: &'a Client,
        _partition: &'a str,
        _events: &'a [Event],
    ) -> Materializing<'a> {
        Box::pin(async move {
            let count = client
                .handle()
                .count(&Find::default())
                .map_err(|e| e.to_string())?;
            let wrote = client.write(NOTES, note(TRAVEL, "n3", "alice", 3, "food"));
            self.seen
                .lock()
                .expect("what it saw")
                .push((count, wrote.map(|_| ())));
            Ok(Report::default())
        })
    }
}

#[test]
fn a_materialization_reaches_only_the_partition_it_is_called_for() {
    let device = opened();
    let graph = &device.graph;
    graph
        .write(NOTES, note(GINGER, "n1", "alice", 1, "vet"))
        .expect("the call succeeds");
    graph
        .write(NOTES, note(TRAVEL, "n2", "alice", 2, "passport"))
        .expect("the call succeeds");
    graph.grant(NOTES, [GINGER, TRAVEL]);
    let peeks = Arc::new(Peeks::default());
    graph
        .register_materializer(NOTES, &[RECORDS], peeks.clone())
        .expect("the call succeeds");

    together([graph.deliver(&[event(RECORDS, GINGER)])]);

    assert_eq!(
        *peeks.seen.lock().expect("what it saw"),
        [(
            1,
            Err(GraphError::NotGranted {
                client: NOTES.into(),
                partition: TRAVEL.into()
            })
        )]
    );
}

/// Answers `Pending` once, so that another delivery can be polled meanwhile.
struct Yield(bool);

impl Future for Yield {
    type Output = ();

    fn poll(mut self: std::pin::Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
        if std::mem::replace(&mut self.0, true) {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

/// A materialization that records how many of its runs were going at once.
#[derive(Default)]
struct Slow {
    running: Mutex<(usize, usize)>,
}

impl Materializer for Slow {
    fn materialize<'a>(&'a self, _: &'a Client, _: &'a str, _: &'a [Event]) -> Materializing<'a> {
        Box::pin(async move {
            {
                let mut running = self.running.lock().expect("the count");
                running.0 += 1;
                running.1 = running.1.max(running.0);
            }
            Yield(false).await;
            self.running.lock().expect("the count").0 -= 1;
            Ok(Report::default())
        })
    }
}

/// Two deliveries for one client and partition at once run its materialization one after the
/// other; two partitions run side by side.
#[test]
fn one_clients_materializations_of_one_partition_run_one_at_a_time() {
    let device = opened();
    let graph = &device.graph;
    graph.grant(CHAT, [GINGER, TRAVEL]);
    for (second, at_once) in [(GINGER, 1), (TRAVEL, 2)] {
        let slow = Arc::new(Slow::default());
        graph
            .register_materializer(CHAT, &[RECORDS], slow.clone())
            .expect("the call succeeds");
        let deliveries = [[event(RECORDS, GINGER)], [event(RECORDS, second)]];
        together(deliveries.iter().map(|events| graph.deliver(events)));
        assert_eq!(slow.running.lock().expect("the count").1, at_once);
    }
}

/// A materialization that waits once before it ends, keeping the event types of each call.
#[derive(Default)]
struct Gathers {
    calls: Mutex<Vec<Vec<String>>>,
}

impl Materializer for Gathers {
    fn materialize<'a>(
        &'a self,
        _: &'a Client,
        _: &'a str,
        events: &'a [Event],
    ) -> Materializing<'a> {
        Box::pin(async move {
            let types = events.iter().map(|e| e.event_type.clone()).collect();
            self.calls.lock().expect("the calls").push(types);
            Yield(false).await;
            Ok(Report::default())
        })
    }
}

/// Five deliveries while the first one's run is going: the other four share one run, which is
/// given their events once each.
#[test]
fn the_calls_that_wait_for_a_run_share_the_next_one() {
    let device = opened();
    let graph = &device.graph;
    graph.grant(CHAT, [GINGER]);
    let gathers = Arc::new(Gathers::default());
    graph
        .register_materializer(CHAT, &[RECORDS, CHAT_CHANGED], gathers.clone())
        .expect("the call succeeds");

    let events = [RECORDS, RECORDS, CHAT_CHANGED, RECORDS, CHAT_CHANGED]
        .map(|event_type| [event(event_type, GINGER)]);
    let delivered = together(events.iter().map(|events| graph.deliver(events)));

    let answered: Vec<bool> = delivered
        .iter()
        .map(|d| d.len() == 1 && d[0].result.is_ok())
        .collect();
    assert_eq!(answered, [true; 5]);
    assert_eq!(
        *gathers.calls.lock().expect("the calls"),
        [vec![RECORDS], vec![RECORDS, CHAT_CHANGED]]
    );
}

/// A materialization that waits, then writes a note and tries to deliver, keeping what each was
/// told.
#[derive(Default)]
struct Late {
    wrote: Mutex<Option<Result<(), GraphError>>>,
    delivered: Mutex<Option<Result<usize, GraphError>>>,
}

impl Materializer for Late {
    fn materialize<'a>(
        &'a self,
        client: &'a Client,
        partition: &'a str,
        events: &'a [Event],
    ) -> Materializing<'a> {
        Box::pin(async move {
            Yield(false).await;
            let wrote = client.write(NOTES, note(partition, "n1", "alice", 1, "vet"));
            *self.wrote.lock().expect("the write") = Some(wrote.map(|_| ()));
            let delivered = client.deliver(events).await.map(|d| d.len());
            *self.delivered.lock().expect("the delivery") = Some(delivered);
            Ok(Report::default())
        })
    }
}

#[test]
fn a_materialization_delivers_no_event() {
    let device = opened();
    let graph = &device.graph;
    graph.grant(NOTES, [GINGER]);
    let late = Arc::new(Late::default());
    graph
        .register_materializer(NOTES, &[RECORDS], late.clone())
        .expect("the call succeeds");

    together([graph.deliver(&[event(RECORDS, GINGER)])]);

    assert_eq!(*late.wrote.lock().expect("the write"), Some(Ok(())));
    assert_eq!(
        *late.delivered.lock().expect("the delivery"),
        Some(Err(GraphError::DeliveryInMaterialization(NOTES.into())))
    );
}

/// A client that unregisters and registers again while a materialization of the old registration
/// runs: that run writes nothing.
#[test]
fn a_run_of_a_registration_that_was_left_writes_nothing() {
    let device = opened();
    let graph = &device.graph;
    graph.grant(NOTES, [GINGER]);
    let late = Arc::new(Late::default());
    graph
        .register_materializer(NOTES, &[RECORDS], late.clone())
        .expect("the call succeeds");

    let events = [event(RECORDS, GINGER)];
    let mut run = Box::pin(graph.deliver(&events));
    let mut context = Context::from_waker(Waker::noop());
    assert!(run.as_mut().poll(&mut context).is_pending());
    graph.unregister(NOTES).expect("the call succeeds");
    graph.register(ontology(NOTES)).expect("the kind registers");
    together([run]);

    assert_eq!(
        *late.wrote.lock().expect("the write"),
        Some(Err(GraphError::UnregisteredClient(NOTES.into())))
    );
    assert_eq!(notes(graph, &[GINGER]), 0);
}

/// Clearing a client takes out the kinds registered under it too, their data and registrations,
/// and leaves a kind that only starts with its name.
#[test]
fn clearing_a_client_takes_out_the_kinds_under_it() {
    let device = opened();
    let graph = &device.graph;
    let under = format!("{NOTES}:drafts");
    let beside = format!("{NOTES}book");
    for kind in [&under, &beside] {
        graph
            .register(ToolOntology {
                kind: kind.clone(),
                ..ontology(NOTES)
            })
            .expect("the kind registers");
    }
    for kind in [NOTES, &under, &beside] {
        graph
            .write(kind, note(GINGER, "n1", "alice", 1, "vet"))
            .expect("the call succeeds");
    }
    graph
        .clear_and_unregister(NOTES)
        .expect("the call succeeds");
    let held: Vec<String> = graph.ontologies().into_iter().map(|o| o.kind).collect();
    assert!(!held.iter().any(|k| k == NOTES || *k == under), "{held:?}");
    assert_eq!(graph.keys(NOTES, GINGER).expect("the keys").len(), 0);
    assert_eq!(graph.keys(&under, GINGER).expect("the keys").len(), 0);
    assert_eq!(graph.keys(&beside, GINGER).expect("the keys").len(), 1);
}
