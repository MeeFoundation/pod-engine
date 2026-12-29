//! The vector index: `LadybugDB`'s vector extension, linked into the engine, made and searched with
//! nothing downloaded or installed at run time, and kept by name in the graph's directory
//! (pod-docs, `graph-query-engine/vector-index`).

// Helpers too: clippy's `allow-expect-in-tests` misses one outside a `#[test]` function.
#![allow(clippy::expect_used)]

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use common::*;
use graph_query_engine::vector::{Entry, VectorIndex};
use graph_query_engine::{Graph, GraphError};

fn entry(id: &str, partition: &str, text: &str) -> Entry {
    Entry {
        id: id.into(),
        partition: partition.into(),
        kind: "fact".into(),
        reference: id.into(),
        text: text.into(),
    }
}

fn unit(i: usize) -> Vec<f32> {
    (0..8).map(|j| if j == i { 1.0 } else { 0.01 }).collect()
}

/// A search through the application's handle on every partition these tests use.
fn nearest(g: &Arc<Graph>, index: &VectorIndex, vector: &[f32], k: usize) -> Vec<(Entry, f64)> {
    g.handle(["p", "Travel", "Ginger"])
        .nearest(index.name(), vector, k)
        .expect("the search runs")
}

fn ids(found: Vec<(Entry, f64)>) -> Vec<String> {
    found.into_iter().map(|(e, _)| e.id).collect()
}

/// An index holding `travel` entries of "Travel" close to `unit(0)` and 3 of "Ginger" far from it.
fn crowded(g: &Arc<Graph>, travel: usize) -> VectorIndex {
    let index = g.index("facts", 8).expect("the index opens");
    let close: Vec<Vec<f32>> = (0..travel)
        .map(|i| {
            let mut v = unit(0);
            if let Some(x) = v.get_mut(1 + i % 7) {
                *x += f32::from(u8::try_from(i % 50).expect("small")) / 1000.0;
            }
            v
        })
        .collect();
    index
        .add(
            (0..travel)
                .map(|i| entry(&format!("t{i}"), "Travel", "travel"))
                .collect(),
            &close,
        )
        .expect("the entries are added");
    index
        .add(
            (0..3)
                .map(|i| entry(&format!("g{i}"), "Ginger", "ginger"))
                .collect(),
            &[unit(5), unit(6), unit(7)],
        )
        .expect("the entries are added");
    index
}

/// An index is made and searched with nothing installed, and returns the two nearest entries,
/// nearest first, as they were given.
#[test]
fn an_hnsw_index_is_made_and_queried_with_nothing_installed() {
    let g = open();
    let index = g.index("facts", 3).unwrap();
    index
        .add(
            vec![
                entry("passport", "Travel", "Alice's passport expires 2027-09-01"),
                entry("licence", "Travel", "Alice's licence expires 2026-12-15"),
                entry("ginger", "Ginger", "Ginger takes amoxicillin"),
            ],
            &[[0.9f32, 0.1, 0.0], [0.8, 0.3, 0.1], [0.0, 0.2, 0.9]],
        )
        .unwrap();
    let found = nearest(&g, &index, &[1.0, 0.1, 0.0], 2);
    let ids: Vec<&str> = found.iter().map(|(e, _)| e.id.as_str()).collect();
    assert_eq!(ids, ["passport", "licence"]);
    assert_eq!(
        found[0].0,
        entry("passport", "Travel", "Alice's passport expires 2027-09-01")
    );
    assert!(found[0].1 <= found[1].1);
}

/// An entry added after an index of 200 was made is found first for its vector, and an index made
/// empty takes its first entry.
#[test]
fn an_entry_added_after_the_index_was_made_is_found() {
    let g = open();
    let index = g.index("old", 8).unwrap();
    index
        .add(
            (0..200)
                .map(|i| entry(&format!("old{i}"), "p", "old"))
                .collect(),
            &(0..200).map(|i| unit(i % 7)).collect::<Vec<_>>(),
        )
        .unwrap();
    index
        .add(vec![entry("new", "p", "new")], &[unit(7)])
        .unwrap();
    assert_eq!(nearest(&g, &index, &unit(7), 1)[0].0.id, "new");
    assert_eq!(index.len(), 201);

    let empty = g.index("empty", 8).unwrap();
    empty
        .add(vec![entry("first", "p", "first")], &[unit(3)])
        .unwrap();
    assert_eq!(nearest(&g, &empty, &unit(3), 1)[0].0.id, "first");
}

/// An entry added with an id the index holds replaces it, and a removed entry is found no more.
#[test]
fn an_entry_is_replaced_by_its_id_and_removed() {
    let g = open();
    let index = g.index("facts", 8).unwrap();
    index
        .add(
            vec![entry("a", "p", "old"), entry("b", "p", "b")],
            &[unit(1), unit(2)],
        )
        .unwrap();
    index.add(vec![entry("a", "p", "new")], &[unit(3)]).unwrap();
    assert_eq!(index.len(), 2);
    let found = nearest(&g, &index, &unit(3), 1);
    assert_eq!(
        (found[0].0.id.as_str(), found[0].0.text.as_str()),
        ("a", "new")
    );
    index
        .remove(&["a".to_owned(), "missing".to_owned()])
        .unwrap();
    assert_eq!(index.len(), 1);
    let left: Vec<String> = nearest(&g, &index, &unit(3), 5)
        .into_iter()
        .map(|(e, _)| e.id)
        .collect();
    assert_eq!(left, ["b"]);
}

/// An add of 2 entries with 1 vector is refused as an invalid argument, and adds nothing.
#[test]
fn an_add_with_fewer_vectors_than_entries_is_refused() {
    let g = open();
    let index = g.index("facts", 8).unwrap();
    assert!(matches!(
        index.add(vec![entry("a", "p", "a"), entry("b", "p", "b")], &[unit(1)]),
        Err(GraphError::InvalidArgument(_))
    ));
    assert_eq!(index.len(), 0);
}

/// An index with no entries finds nothing.
#[test]
fn an_empty_index_finds_nothing() {
    let g = open();
    let empty = g.index("empty", 8).unwrap();
    assert_eq!(nearest(&g, &empty, &unit(0), 5), []);
}

/// An index of 200 entries, its graph closed and opened again, is opened by its name with the 200
/// and finds them as before; opened for another dimension, it is refused.
#[test]
fn a_kept_index_is_opened_after_a_restart() {
    let dir = Scratch::new();
    let before = {
        let g = Arc::new(open_in(dir.path()));
        let index = g.index("facts", 8).unwrap();
        index
            .add(
                (0..200)
                    .map(|i| entry(&format!("e{i}"), "p", "kept"))
                    .collect(),
                &(0..200).map(|i| unit(i % 8)).collect::<Vec<_>>(),
            )
            .unwrap();
        nearest(&g, &index, &unit(5), 3)
    };
    let g = Arc::new(open_in(dir.path()));
    let index = g.index("facts", 8).unwrap();
    assert_eq!(index.len(), 200);
    assert_eq!(nearest(&g, &index, &unit(5), 3), before);
    drop(index);
    assert_eq!(
        g.index("facts", 16).err(),
        Some(GraphError::DimensionMismatch {
            index: 8,
            given: 16
        })
    );
}

/// An index open already is refused a second open, and opens again once let go of.
#[test]
fn an_index_open_already_is_refused() {
    let g = open();
    let index = g.index("facts", 8).unwrap();
    assert_eq!(
        g.index("facts", 8).err(),
        Some(GraphError::IndexHeld("facts".into()))
    );
    drop(index);
    assert!(g.index("facts", 8).is_ok());
}

/// An index made, searched and deleted leaves nothing of it on the device.
#[test]
fn a_deleted_index_leaves_no_files_behind() {
    let g = open();
    let index = g.index("facts", 8).unwrap();
    index.add(vec![entry("a", "p", "a")], &[unit(1)]).unwrap();
    assert_eq!(nearest(&g, &index, &unit(1), 1).len(), 1);
    index.delete().unwrap();
    let left: Vec<PathBuf> = std::fs::read_dir(g.dir.path().join("indexes"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(left, Vec::<PathBuf>::new());
    assert_eq!(g.index("facts", 8).unwrap().len(), 0);
}

/// An add of 3 entries cut short by the process's end, after its first, leaves none of them.
#[test]
fn an_add_cut_short_is_kept_whole_or_not_at_all() {
    if let Some(dir) = child() {
        let g = Arc::new(open_in(&dir));
        let index = g.index("facts", 8).unwrap();
        index
            .add(vec![entry("before", "p", "before")], &[unit(0)])
            .unwrap();
        let index = index.with_add_aborting();
        let added = index.add(
            vec![
                entry("a", "p", "a"),
                entry("b", "p", "b"),
                entry("c", "p", "c"),
            ],
            &[unit(1), unit(2), unit(3)],
        );
        unreachable!("before the fault: {added:?}");
    }
    let dir = Scratch::new();
    assert!(aborted(run_child(
        "an_add_cut_short_is_kept_whole_or_not_at_all",
        dir.path(),
        None
    )));
    let g = Arc::new(open_in(dir.path()));
    let index = g.index("facts", 8).unwrap();
    assert_eq!(index.len(), 1);
    assert_eq!(nearest(&g, &index, &unit(0), 1)[0].0.id, "before");
}

/// An index cut short in its making, its tables made and its dimension not kept, opens as a new
/// empty index, and takes and finds entries.
#[test]
fn an_index_cut_short_in_its_making_opens_as_new() {
    if let Some(dir) = child() {
        let g = open_in(&dir).with_index_making_aborting();
        let made = g.index("facts", 8).map(|_| ());
        unreachable!("before the fault: {made:?}");
    }
    let dir = Scratch::new();
    assert!(aborted(run_child(
        "an_index_cut_short_in_its_making_opens_as_new",
        dir.path(),
        None
    )));
    let g = Arc::new(open_in(dir.path()));
    let index = g.index("facts", 8).unwrap();
    assert_eq!(index.len(), 0);
    index.add(vec![entry("a", "p", "a")], &[unit(1)]).unwrap();
    assert_eq!(nearest(&g, &index, &unit(1), 1)[0].0.id, "a");
}

/// Removing a partition takes its entries out of every index, one open and one not, and its
/// nodes out of the graph; another partition's stay.
#[test]
fn removing_a_partition_takes_its_entries_out_of_every_index() {
    let dir = Scratch::new();
    let g = Arc::new(open_in(dir.path()));
    register_all(&g);
    g.write(NOTES, note("Travel", "n1", "alice", 1, "passport"))
        .unwrap();
    assert_eq!(g.partitions().unwrap(), ["Travel"]);
    let held = || {
        vec![
            entry("t", "Travel", "Alice's passport expires 2027-09-01"),
            entry("g", "Ginger", "Ginger takes amoxicillin"),
        ]
    };
    let open = g.index("open", 8).unwrap();
    open.add(held(), &[unit(1), unit(2)]).unwrap();
    let closed = g.index("closed", 8).unwrap();
    closed.add(held(), &[unit(1), unit(2)]).unwrap();
    // A search builds the HNSW index, so the removal deletes out of a built one.
    for index in [&open, &closed] {
        assert_eq!(ids(nearest(&g, index, &unit(1), 2)), ["t", "g"]);
    }
    drop(closed);

    g.remove_partition("Travel").unwrap();
    // Nothing is left to take, and the call succeeds again.
    g.remove_partition("Travel").unwrap();

    assert_eq!(g.partitions().unwrap(), Vec::<String>::new());
    assert_eq!(open.len(), 1);
    assert_eq!(ids(nearest(&g, &open, &unit(1), 2)), ["g"]);
    let closed = g.index("closed", 8).unwrap();
    assert_eq!(closed.len(), 1);
    assert_eq!(ids(nearest(&g, &closed, &unit(1), 2)), ["g"]);
    drop((open, closed));
    drop(g);
    let g = Arc::new(open_in(dir.path()));
    assert_eq!(g.index("open", 8).unwrap().len(), 1);
    assert_eq!(g.index("closed", 8).unwrap().len(), 1);
}

/// An index whose making was cut short holds nothing, and does not stop a partition's removal.
#[test]
fn removing_a_partition_passes_over_an_index_never_finished() {
    if let Some(dir) = child() {
        let g = open_in(&dir).with_index_making_aborting();
        let made = g.index("facts", 8).map(|_| ());
        unreachable!("before the fault: {made:?}");
    }
    let dir = Scratch::new();
    assert!(aborted(run_child(
        "removing_a_partition_passes_over_an_index_never_finished",
        dir.path(),
        None
    )));
    let g = Arc::new(open_in(dir.path()));
    g.remove_partition("Travel").unwrap();
    assert_eq!(g.index("facts", 8).unwrap().len(), 0);
}

/// An index is deleted by its name without being opened, leaving nothing of it; one open is not.
#[test]
fn an_index_is_deleted_by_its_name() {
    let g = open();
    let index = g.index("facts", 8).unwrap();
    index.add(vec![entry("a", "p", "a")], &[unit(1)]).unwrap();
    assert_eq!(
        g.delete_index("facts").err(),
        Some(GraphError::IndexHeld("facts".into()))
    );
    drop(index);
    g.delete_index("facts").unwrap();
    let left: Vec<PathBuf> = std::fs::read_dir(g.dir.path().join("indexes"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(left, Vec::<PathBuf>::new());
    g.delete_index("never-made").unwrap();
}

/// A graph's directory stays held while an index of it is open: the graph closed and opened again
/// is refused until the index is let go of.
#[test]
fn a_graph_is_not_opened_again_while_an_index_of_it_is_open() {
    let dir = Scratch::new();
    let index = open_in(dir.path()).index("facts", 8).unwrap();
    let reopen = || Graph::open(dir.path(), &platform()).map(|_| ());
    assert_eq!(reopen().err(), Some(GraphError::DirectoryHeld));
    drop(index);
    reopen().unwrap();
}

/// Adds from 8 threads at once all land, each after the one before it.
#[test]
fn adds_from_many_threads_at_once_all_land() {
    let g = open();
    let index = g.index("facts", 8).unwrap();
    std::thread::scope(|scope| {
        for t in 0..8 {
            let index = &index;
            scope.spawn(move || {
                for i in 0..10 {
                    index
                        .add(vec![entry(&format!("t{t}-{i}"), "p", "x")], &[unit(t)])
                        .unwrap();
                }
            });
        }
    });
    assert_eq!(index.len(), 80);
    assert_eq!(nearest(&g, &index, &unit(3), 10).len(), 10);
}

/// A client granted one partition of an index gets the nearest entries of that partition, however
/// many nearer ones the index holds in another. Denied: every entry of the other partition.
#[test]
fn a_search_picks_the_nearest_among_the_granted_entries() {
    let g = open();
    let _index = crowded(&g, 500);
    g.grant("assistant", ["Ginger"]);
    let handle = g.client("assistant").handle();
    let mut found = ids(handle.nearest("facts", &unit(0), 3).unwrap());
    found.sort();
    assert_eq!(found, ["g0", "g1", "g2"]);
    let more = ids(handle.nearest("facts", &unit(0), 50).unwrap());
    assert_eq!(more.len(), 3, "{more:?}");
}

/// A client granted 200 of 2,000 entries spread over 10 partitions gets the 50 it asks for, all of
/// its own partition.
#[test]
fn a_search_under_a_narrow_grant_returns_as_many_as_asked_for() {
    let g = open();
    let index = g.index("facts", 8).unwrap();
    let vector = |i: usize| -> Vec<f32> {
        (0..8)
            .map(|j| f32::from(u8::try_from((i * 31 + j * 17) % 97).unwrap()) / 97.0)
            .collect()
    };
    index
        .add(
            (0..2000)
                .map(|i| entry(&format!("e{i}"), &format!("pod{}", i % 10), "x"))
                .collect(),
            &(0..2000).map(vector).collect::<Vec<_>>(),
        )
        .unwrap();
    g.grant("assistant", ["pod3"]);
    let found = g
        .client("assistant")
        .handle()
        .nearest("facts", &vector(4), 50)
        .unwrap();
    assert_eq!(found.len(), 50);
    let others: Vec<&Entry> = found
        .iter()
        .map(|(e, _)| e)
        .filter(|e| e.partition != "pod3")
        .collect();
    assert_eq!(others, Vec::<&Entry>::new());
}

/// A grant taken back applies to the next search through a handle made before it, and a handle
/// narrowed to the revoked partition fails. A client granted nothing finds nothing.
#[test]
fn a_revocation_applies_to_the_next_search() {
    let g = open();
    let _index = crowded(&g, 5);
    g.grant("assistant", ["Travel", "Ginger"]);
    let client = g.client("assistant");
    let handle = client.handle();
    let narrowed = client.handle_in(["Travel"]).unwrap();
    assert_eq!(narrowed.nearest("facts", &unit(0), 10).unwrap().len(), 5);
    g.grant("assistant", ["Ginger"]);
    let mut left = ids(handle.nearest("facts", &unit(0), 10).unwrap());
    left.sort();
    assert_eq!(left, ["g0", "g1", "g2"]);
    assert_eq!(
        narrowed.nearest("facts", &unit(0), 10).err(),
        Some(GraphError::NotGranted {
            client: "assistant".into(),
            partition: "Travel".into(),
        })
    );
    assert_eq!(
        g.client("stranger")
            .handle()
            .nearest("facts", &unit(0), 10)
            .unwrap(),
        []
    );
}

/// A partition named with quotes and backslashes is searched by that name alone.
#[test]
fn a_partition_name_is_never_read_as_query_text() {
    let g = open();
    let index = g.index("facts", 8).unwrap();
    let odd = r"a'] RETURN c //\";
    index
        .add(
            vec![entry("odd", odd, "odd"), entry("other", "p", "other")],
            &[unit(1), unit(1)],
        )
        .unwrap();
    let found = g.handle([odd]).nearest("facts", &unit(1), 5).unwrap();
    assert_eq!(found[0].0, entry("odd", odd, "odd"));
    assert_eq!(found.len(), 1);
}

/// A client granted 3 partitions searches exactly the 1 or 2 of them it names. Denied: naming a
/// partition outside its grant.
#[test]
fn a_client_searches_the_partitions_it_names_among_its_grant() {
    let g = open();
    let index = g.index("facts", 8).unwrap();
    index
        .add(
            vec![
                entry("a", "Ginger", "a"),
                entry("b", "Travel", "b"),
                entry("c", "Rio", "c"),
                entry("d", "Taxes", "d"),
            ],
            &[unit(1), unit(1), unit(1), unit(1)],
        )
        .unwrap();
    g.grant("assistant", ["Ginger", "Travel", "Rio"]);
    let client = g.client("assistant");
    let search = |named: &[&str]| {
        let handle = client.handle_in(named.iter().copied()).unwrap();
        let mut found = ids(handle.nearest("facts", &unit(1), 10).unwrap());
        found.sort();
        found
    };
    assert_eq!(search(&["Travel"]), ["b"]);
    assert_eq!(search(&["Ginger", "Rio"]), ["a", "c"]);
    assert_eq!(
        client.handle_in(["Travel", "Taxes"]).err(),
        Some(GraphError::NotGranted {
            client: "assistant".into(),
            partition: "Taxes".into(),
        })
    );
}

/// A search naming an index that is not open, never made or let go of, is refused.
#[test]
fn a_search_of_an_index_not_open_is_refused() {
    let g = open();
    let handle = g.handle(["p"]);
    let none = Some(GraphError::NoIndex("facts".into()));
    assert_eq!(handle.nearest("facts", &unit(0), 1).err(), none);
    let index = g.index("facts", 8).unwrap();
    assert_eq!(handle.nearest("facts", &unit(0), 1).unwrap(), []);
    drop(index);
    assert_eq!(handle.nearest("facts", &unit(0), 1).err(), none);
}

/// Searches running while the owner deletes the index each return its entry or find no index, and
/// nothing of it is left.
#[test]
fn an_index_is_deleted_under_running_searches() {
    let g = open();
    let index = g.index("facts", 8).unwrap();
    index.add(vec![entry("a", "p", "a")], &[unit(1)]).unwrap();
    let started = std::sync::Barrier::new(5);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let handle = g.handle(["p"]);
                assert_eq!(handle.nearest("facts", &unit(1), 1).unwrap().len(), 1);
                started.wait();
                loop {
                    match handle.nearest("facts", &unit(1), 1) {
                        Ok(found) => assert_eq!(ids(found), ["a"]),
                        Err(e) => break assert_eq!(e, GraphError::NoIndex("facts".into())),
                    }
                }
            });
        }
        started.wait();
        index.delete().unwrap();
    });
    let left: Vec<PathBuf> = std::fs::read_dir(g.dir.path().join("indexes"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(left, Vec::<PathBuf>::new());
}

/// What an index of `n` vectors costs in memory: run by hand,
/// `cargo test --release --test vector_index index_memory -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, run by hand"]
fn index_memory() {
    let rss = || {
        std::fs::read_to_string("/proc/self/status")
            .unwrap()
            .lines()
            .find(|l| l.starts_with("VmRSS:"))
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u64>()
            .unwrap()
            / 1024
    };
    let g = open();
    for n in [500usize, 5000] {
        let before = rss();
        let entries: Vec<Entry> = (0..n)
            .map(|i| {
                entry(
                    &format!("c{i}"),
                    "p",
                    &format!("text number {i} about something"),
                )
            })
            .collect();
        let vectors: Vec<Vec<f32>> = (0..n)
            .map(|i| {
                (0..768)
                    .map(|j| f32::from(u8::try_from((i * 31 + j * 17) % 97).unwrap()) / 97.0)
                    .collect()
            })
            .collect();
        let index = g.index(&format!("memory{n}"), 768).unwrap();
        index.add(entries, &vectors).unwrap();
        let built = rss();
        index
            .add(vec![entry("x", "p", "x")], &[vec![0.5f32; 768]])
            .unwrap();
        println!(
            "{n} vectors: {} MB before, {} MB built (+{}), {} MB after one add",
            before,
            built,
            built - before,
            rss()
        );
        index.delete().unwrap();
        println!("  {} MB deleted", rss());
    }
}
