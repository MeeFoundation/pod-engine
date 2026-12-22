//! The vector index: `LadybugDB`'s vector extension, linked into the engine, made and searched with
//! nothing downloaded or installed at run time, and kept by name in the graph's directory
//! (pod-docs, `graph-query-engine/vector-index`).

// Helpers too: clippy's `allow-expect-in-tests` misses one outside a `#[test]` function.
#![allow(clippy::expect_used)]

mod common;

use std::path::PathBuf;

use common::*;
use graph_query_engine::vector::Entry;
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
    let found = index.nearest(&[1.0, 0.1, 0.0], 2).unwrap();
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
    assert_eq!(index.nearest(&unit(7), 1).unwrap()[0].0.id, "new");
    assert_eq!(index.len(), 201);

    let empty = g.index("empty", 8).unwrap();
    empty
        .add(vec![entry("first", "p", "first")], &[unit(3)])
        .unwrap();
    assert_eq!(empty.nearest(&unit(3), 1).unwrap()[0].0.id, "first");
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
    let nearest = index.nearest(&unit(3), 1).unwrap();
    assert_eq!(
        (nearest[0].0.id.as_str(), nearest[0].0.text.as_str()),
        ("a", "new")
    );
    index
        .remove(&["a".to_owned(), "missing".to_owned()])
        .unwrap();
    assert_eq!(index.len(), 1);
    let left: Vec<String> = index
        .nearest(&unit(3), 5)
        .unwrap()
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
    assert_eq!(empty.nearest(&unit(0), 5).unwrap(), []);
}

/// An index of 200 entries, its graph closed and opened again, is opened by its name with the 200
/// and finds them as before; opened for another dimension, it is refused.
#[test]
fn a_kept_index_is_opened_after_a_restart() {
    let dir = Scratch::new();
    let before = {
        let g = open_in(dir.path());
        let index = g.index("facts", 8).unwrap();
        index
            .add(
                (0..200)
                    .map(|i| entry(&format!("e{i}"), "p", "kept"))
                    .collect(),
                &(0..200).map(|i| unit(i % 8)).collect::<Vec<_>>(),
            )
            .unwrap();
        index.nearest(&unit(5), 3).unwrap()
    };
    let g = open_in(dir.path());
    let index = g.index("facts", 8).unwrap();
    assert_eq!(index.len(), 200);
    assert_eq!(index.nearest(&unit(5), 3).unwrap(), before);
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
    assert_eq!(index.nearest(&unit(1), 1).unwrap().len(), 1);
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
        let g = open_in(&dir);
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
    let g = open_in(dir.path());
    let index = g.index("facts", 8).unwrap();
    assert_eq!(index.len(), 1);
    assert_eq!(index.nearest(&unit(0), 1).unwrap()[0].0.id, "before");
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
    let g = open_in(dir.path());
    let index = g.index("facts", 8).unwrap();
    assert_eq!(index.len(), 0);
    index.add(vec![entry("a", "p", "a")], &[unit(1)]).unwrap();
    assert_eq!(index.nearest(&unit(1), 1).unwrap()[0].0.id, "a");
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
    assert_eq!(index.nearest(&unit(3), 10).unwrap().len(), 10);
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
