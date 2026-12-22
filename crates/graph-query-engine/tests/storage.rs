//! Storage: the graph and its vector indexes kept in the directory the library client names, and
//! what survives a restart (pod-docs, `graph-query-engine/storage`).

// Helpers too: clippy's `allow-expect-in-tests` misses one outside a `#[test]` function.
#![allow(clippy::expect_used)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::*;
use graph_query_engine::materialize::{KeyState, KeyWrite, Node, Relation};
use graph_query_engine::vector::Entry;
use graph_query_engine::{Direction, Find, Graph, GraphError};
use serde_json::json;

fn every_file(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)
        .expect("the test's arrangement holds")
        .flatten()
    {
        let path = entry.path();
        if path.is_dir() {
            out.extend(every_file(&path));
        }
        out.push(path);
    }
    out
}

/// Everything the engine writes, the graph, a bulk load's staging and an index, is in the named
/// directory, and the process's temporary directory holds none of it.
#[test]
fn everything_the_engine_writes_is_in_the_named_directory() {
    if let Some(dir) = child() {
        let g = Arc::new(open_in(&dir).with_bulk_threshold(10));
        register_all(&g);
        assert_eq!(g.write_many(MEDS, meds(GINGER, 40)).unwrap().bulk, 40);
        let index = g.index("notes", 3).unwrap();
        index
            .add(
                vec![Entry {
                    id: "n1".into(),
                    partition: GINGER.into(),
                    kind: "note".into(),
                    reference: "n1".into(),
                    text: "vet on Friday".into(),
                }],
                &[[1.0_f32, 0.0, 0.0]],
            )
            .unwrap();
        return;
    }
    let (dir, tmp) = (Scratch::new(), Scratch::new());
    assert!(run_child(
        "everything_the_engine_writes_is_in_the_named_directory",
        dir.path(),
        Some(tmp.path())
    )
    .success());
    assert_eq!(every_file(tmp.path()), Vec::<PathBuf>::new());
    let written = every_file(dir.path());
    assert!(written.contains(&dir.path().join("graph")), "{written:?}");
    assert!(
        written.contains(&dir.path().join("indexes").join("notes")),
        "{written:?}"
    );
}

/// A graph closed and opened again in its directory reads as before, and its client writes with
/// no new registration.
#[test]
fn a_graph_opened_again_reads_as_before() {
    let dir = Scratch::new();
    let read = |g: &Arc<Graph>| {
        let h = g.handle([GINGER]);
        (
            h.find(&Find::default()).unwrap(),
            h.subjects().unwrap(),
            h.related(
                GINGER,
                CHAT,
                &id_of(&h, GINGER, CHAT, "m10"),
                "follows",
                Direction::Out,
            )
            .unwrap(),
            g.keys(MEDS, GINGER).unwrap(),
        )
    };
    let before = {
        let g = Arc::new(open_in(dir.path()).with_bulk_threshold(10));
        register_all(&g);
        write_pets(&g, GINGER);
        assert_eq!(g.write_many(MEDS, meds(GINGER, 25)).unwrap().bulk, 25);
        for n in 0..25 {
            let id = format!("m{n:02}");
            let previous = (n > 0).then(|| format!("m{:02}", n - 1));
            g.write(
                CHAT,
                message(GINGER, &id, "bob", 100 + n, "hello", previous.as_deref()),
            )
            .unwrap();
        }
        read(&g)
    };
    let g = Arc::new(open_in(dir.path()));
    assert_eq!(read(&g), before);
    assert_eq!(before.1.len(), 5);
    g.write(NOTES, note(GINGER, "n1", "alice", 200, "vet on Friday"))
        .unwrap();
    assert!(g
        .handle([GINGER])
        .named(GINGER, NOTES, "n1", "n1")
        .unwrap()
        .is_some());
}

/// A bulk load into a directory whose path holds a quote and a backslash loads all 40 records.
#[test]
fn a_bulk_load_into_a_directory_named_with_a_quote_loads() {
    let scratch = Scratch::new();
    let dir = scratch.path().join("Alice's \\ graph");
    let g = Arc::new(open_in(&dir).with_bulk_threshold(10));
    register_all(&g);
    let report = g.write_many(MEDS, meds(GINGER, 40)).unwrap();
    assert_eq!((report.bulk, report.appended), (40, 0));
}

/// Keys a failed bulk load wrote one at a time instead read as written after the graph is opened
/// again.
#[test]
fn keys_written_one_at_a_time_after_a_failed_bulk_load_are_kept() {
    let dir = Scratch::new();
    let before = {
        let g = Arc::new(
            open_in(dir.path())
                .with_bulk_threshold(10)
                .with_bulk_failing_at("NODE_HAS_VALUE"),
        );
        register_all(&g);
        let report = g.write_many(MEDS, meds(GINGER, 40)).unwrap();
        assert_eq!((report.bulk, report.appended), (0, 40));
        g.keys(MEDS, GINGER).unwrap()
    };
    let g = Arc::new(open_in(dir.path()));
    assert_eq!(g.keys(MEDS, GINGER).unwrap(), before);
    assert_eq!(before.len(), 40);
    assert_eq!(g.handle([GINGER]).count(&Find::default()).unwrap(), 40);
}

/// A bulk load cut short by the process's end, after writing some of its tables, leaves none of its
/// keys, and the keys written again read as written once.
#[test]
fn a_bulk_load_cut_short_leaves_nothing() {
    if let Some(dir) = child() {
        let g = Arc::new(
            open_in(&dir)
                .with_bulk_threshold(10)
                .with_bulk_aborting_at("NODE_HAS_VALUE"),
        );
        register_all(&g);
        if let Err(e) = g.write_many(MEDS, meds(GINGER, 40)) {
            unreachable!("before the fault: {e}");
        }
        unreachable!("the bulk load ends the process");
    }
    let (dir, tmp) = (Scratch::new(), Scratch::new());
    assert!(aborted(run_child(
        "a_bulk_load_cut_short_leaves_nothing",
        dir.path(),
        Some(tmp.path())
    )));
    // The load's files were staged in the named directory, and nowhere else.
    assert_eq!(every_file(tmp.path()), Vec::<PathBuf>::new());
    let staged = |dir: &Scratch| {
        every_file(&dir.path().join("staging"))
            .into_iter()
            .filter(|f| f.extension().is_some_and(|e| e == "csv"))
            .count()
    };
    assert_ne!(staged(&dir), 0);
    let g = Arc::new(open_in(dir.path()).with_bulk_threshold(10));
    assert!(!dir.path().join("staging").exists());
    let h = g.handle([GINGER]);
    assert_eq!(h.count(&Find::default()).unwrap(), 0);
    assert_eq!(h.subjects().unwrap(), []);
    assert_eq!(g.keys(MEDS, GINGER).unwrap(), []);
    assert_eq!(g.partitions().unwrap(), Vec::<String>::new());
    // The registration was kept, and the zone holds nothing: the keys load in bulk again.
    assert_eq!(g.write_many(MEDS, meds(GINGER, 40)).unwrap().bulk, 40);
    let once = open();
    once.write_many(MEDS, meds(GINGER, 40)).unwrap();
    assert_eq!(
        without_ids(h.find(&Find::default()).unwrap()),
        without_ids(once.handle([GINGER]).find(&Find::default()).unwrap())
    );
    assert_eq!(
        h.subjects().unwrap(),
        once.handle([GINGER]).subjects().unwrap()
    );
}

fn three_messages(revision: &str) -> KeyWrite {
    let node = |id: &str| Node::new(id, MESSAGE, json!({ "content": id }), "alice", at(1));
    KeyWrite::new(GINGER, "thread")
        .node(node("t1"))
        .node(node("t2"))
        .node(node("t3"))
        .relation(Relation::new("follows", "t2", "t1"))
        .relation(Relation::new("follows", "t3", "t2"))
        .revision(revision)
}

/// A key's write cut short by the process's end, after its first node, leaves the key as it was
/// before the write.
#[test]
fn a_keys_write_cut_short_is_kept_whole_or_not_at_all() {
    if let Some(dir) = child() {
        {
            let g = Arc::new(open_in(&dir));
            register_all(&g);
            g.write(
                CHAT,
                message(GINGER, "thread", "bob", 0, "before", None).revision("1"),
            )
            .unwrap();
        }
        let g = open_in(&dir).with_key_write_aborting();
        if let Err(e) = g.write(CHAT, three_messages("2")) {
            unreachable!("before the fault: {e}");
        }
        unreachable!("the key's write ends the process");
    }
    let dir = Scratch::new();
    assert!(aborted(run_child(
        "a_keys_write_cut_short_is_kept_whole_or_not_at_all",
        dir.path(),
        None
    )));
    let g = Arc::new(open_in(dir.path()));
    let nodes = g.handle([GINGER]).find(&Find::default()).unwrap();
    assert_eq!(names(&nodes), ["thread"]);
    assert_eq!(nodes[0].value, json!({ "content": "before" }));
    assert_eq!(
        g.keys(CHAT, GINGER).unwrap(),
        [KeyState {
            key: "thread".into(),
            revision: Some("1".into())
        }]
    );
    // Written again in full, the key holds all of it.
    g.write(CHAT, three_messages("2")).unwrap();
    let h = g.handle([GINGER]);
    assert_eq!(
        names(&h.find(&Find::default()).unwrap()),
        ["t1", "t2", "t3"]
    );
    assert_eq!(
        names(
            &h.related(
                GINGER,
                CHAT,
                &h.named(GINGER, CHAT, "thread", "t3")
                    .unwrap()
                    .unwrap()
                    .node_id,
                "follows",
                Direction::Out
            )
            .unwrap()
        ),
        ["t2"]
    );
}

/// A graph whose file cannot be read is reported when opened, and left as it was rather than made
/// again: repairing it is its library client's choice.
#[test]
fn a_graph_that_cannot_be_read_is_reported_and_left_as_it_was() {
    let dir = Scratch::new();
    {
        let g = open_in(dir.path());
        register_all(&g);
        g.write_many(MEDS, meds(GINGER, 5)).unwrap();
    }
    let file = dir.path().join("graph");
    let mut bytes = std::fs::read(&file).unwrap();
    let head = bytes.len().min(4_096);
    bytes.get_mut(..head).unwrap().fill(0xA5);
    std::fs::write(&file, &bytes).unwrap();

    let opened = Graph::open(dir.path(), &platform());
    assert!(
        matches!(opened, Err(GraphError::Unavailable(_))),
        "opened: {:?}",
        opened.as_ref().err()
    );
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
}

/// A second open of a directory an open graph holds is refused, and the first reads and writes as
/// before.
#[test]
fn a_second_open_of_a_held_directory_is_refused() {
    let first = open();
    first
        .write(NOTES, note(GINGER, "n1", "alice", 1, "vet"))
        .unwrap();
    assert_eq!(
        Graph::open(first.dir.path(), &platform()).err(),
        Some(GraphError::DirectoryHeld)
    );
    first
        .write(NOTES, note(GINGER, "n2", "alice", 2, "food"))
        .unwrap();
    assert_eq!(first.handle([GINGER]).count(&Find::default()).unwrap(), 2);
}

/// A rebuild cut short by the process's end, after the old graph is gone and before the new one
/// holds its clients, keeps them: the next open finishes the rebuild and they write with no new
/// registration.
#[test]
fn a_rebuild_cut_short_keeps_its_clients() {
    if let Some(dir) = child() {
        if let Err(e) = Graph::open_aborting_in_rebuild(&dir, &mee()) {
            unreachable!("before the fault: {e}");
        }
        return;
    }
    let dir = Scratch::new();
    {
        let g = Arc::new(open_in(dir.path()));
        register_all(&g);
        g.write_many(MEDS, meds(GINGER, 5)).unwrap();
    }
    assert!(aborted(run_child(
        "a_rebuild_cut_short_keeps_its_clients",
        dir.path(),
        None
    )));
    // The child ended inside the rebuild, its clients saved.
    assert!(dir.path().join("clients.json").exists());
    let g = Arc::new(Graph::open(dir.path(), &mee()).unwrap());
    let mut kinds: Vec<String> = g.ontologies().into_iter().map(|o| o.kind).collect();
    kinds.sort();
    assert_eq!(kinds, [CALENDAR, CHAT, MEDS, NOTES, OCR, PETS, PHOTOS]);
    assert_eq!(g.write_many(MEDS, meds(GINGER, 5)).unwrap().left_out, []);
    assert!(!dir.path().join("clients.json").exists());
}

/// A graph opened with another registry than it was made with is made again: no nodes, its
/// clients still registered.
#[test]
fn a_graph_opened_with_another_registry_is_made_again() {
    let dir = Scratch::new();
    {
        let g = Arc::new(open_in(dir.path()));
        register_all(&g);
        g.write_many(MEDS, meds(GINGER, 5)).unwrap();
    }
    let g = Arc::new(Graph::open(dir.path(), &mee()).unwrap());
    assert_eq!(g.handle([GINGER]).count(&Find::default()).unwrap(), 0);
    assert_eq!(g.keys(MEDS, GINGER).unwrap(), []);
    assert!(g.ontologies().iter().any(|o| o.kind == MEDS));
    assert_eq!(g.write_many(MEDS, meds(GINGER, 5)).unwrap().left_out, []);
}
