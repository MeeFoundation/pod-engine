//! The corpus itself: every file holds the vectors its manifest counts, and every vector names
//! where it came from and what the crate is expected to answer.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use serde_json::Value;

/// The one file whose event another keripy commit than the oracle's pin wrote, with that commit:
/// release 1.3.6, whose native body the pinned keripy never writes.
const OTHER_COMMIT: (&str, &str) = (
    "event-keripy-1.3.6.jsonl",
    "3fb88ce9007d46415099972189cbaae784e14905",
);
const EXPECT: &[&str] = &["same", "unsupported", "refused"];

/// How a directory's vectors were taken.
fn hows(directory: &str) -> &'static [&'static str] {
    match directory {
        "crate" => &["crate"],
        _ => &["copied", "replayed", "generated"],
    }
}

/// Every corpus file holds as many vectors as its directory's manifest names, so a file emptied
/// or cut short fails here rather than passing as fewer cases.
#[test]
fn every_corpus_file_holds_the_count_its_manifest_names() {
    for directory in support::DIRECTORIES {
        let manifest = support::manifest(directory).unwrap();
        assert_ne!(
            manifest,
            BTreeMap::new(),
            "{directory}/MANIFEST lists no file"
        );
        for (file, count) in &manifest {
            let vectors = support::vectors(directory, file).unwrap();
            assert_eq!(
                vectors.len(),
                *count,
                "{directory}/{file}: vectors read against the manifest"
            );
            assert_ne!(*count, 0, "{directory}/{file} holds no vector");
        }
    }
}

/// Every vector names its source — the keripy commit the oracle pins, how it was taken, the file
/// and the test or generator — and its expected outcome, and no two vectors of a file share an id.
#[test]
fn every_vector_names_its_source_and_expected_outcome() {
    let pin = support::pin().unwrap();
    for directory in support::DIRECTORIES {
        for file in support::manifest(directory).unwrap().keys() {
            let commit = match OTHER_COMMIT {
                (other, commit) if other == file => commit,
                _ => &pin,
            };
            let mut ids = BTreeSet::new();
            for vector in support::vectors(directory, file).unwrap() {
                let id = vector["id"].as_str().unwrap_or_default().to_owned();
                let at = format!("{directory}/{file}: vector {id:?}");
                assert_ne!(id, "", "{at} has no id");
                assert!(ids.insert(id.clone()), "{at} repeats an id");
                check_source(&vector["source"], commit, hows(directory), &at);
                let expect = vector["expect"].as_str().unwrap_or_default();
                assert!(EXPECT.contains(&expect), "{at} expects {expect:?}");
                assert!(!vector["input"].is_null(), "{at} has no input");
                assert!(!vector["keripy"].is_null(), "{at} holds no keripy outcome");
            }
        }
    }
}

/// Every keripy test the oracle harvests passed at the pin: what a failing test built is missing
/// from the corpus, and `keripy/FAILED` names the test instead.
#[test]
fn every_harvested_keripy_test_passed_at_the_pin() {
    let failed = fs::read_to_string(support::corpus().join("keripy").join("FAILED")).unwrap();
    assert_eq!(failed, "", "keripy's tests that failed at the pin");
}

fn check_source(source: &Value, commit: &str, hows: &[&str], at: &str) {
    assert_eq!(source["keripy"], commit, "{at}: its keripy commit");
    let how = source["how"].as_str().unwrap_or_default();
    assert!(
        hows.contains(&how),
        "{at} names no way it was taken: {source}"
    );
    for field in ["file", "test"] {
        assert!(
            source[field].as_str().is_some_and(|s| !s.is_empty()),
            "{at} names no {field}: {source}"
        );
    }
}
