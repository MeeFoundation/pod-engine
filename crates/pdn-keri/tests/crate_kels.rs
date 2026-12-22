//! The KELs the crate drafts, as committed under `tests/corpus/crate/` with keripy's answers:
//! a fresh run writes the same bytes, and keripy accepts every message with the key state
//! `kerita` reaches (rotations spec, "The KELs the crate drafts are accepted by keripy"). With
//! `PDN_KERI_WRITE_CORPUS=1` the first test writes them instead, for `just keri-oracle` to have
//! keripy fold.

// A helper of the tests fails by panicking, as a test does.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod support;

#[path = "support/crate_kels.rs"]
mod crate_kels;

use std::fs;
use std::path::{Path, PathBuf};

use kerita::message::Message;
use kerita::primitive::Primitive;
use kerita::state::{KeyState, fold};
use kerita::threshold::Threshold;
use serde_json::{Value, json};
use support::LIMITS;

const FILE: &str = "kels.jsonl";

fn directory() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/crate")
}

fn committed() -> Vec<Value> {
    let path = directory().join(FILE);
    fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The vectors of the crate's KELs, without keripy's outcome, which the oracle adds.
fn written() -> Vec<Value> {
    crate_kels::cases()
        .into_iter()
        .enumerate()
        .map(|(n, case)| {
            let steps: Vec<Value> = case
                .messages
                .iter()
                .map(|m| json!({"message": m.to_text().unwrap(), "validator": "remote"}))
                .collect();
            json!({
                "id": format!("crate/{n}"),
                "kind": "kel",
                "expect": "same",
                "source": {
                    "how": "crate",
                    "file": "crates/pdn-keri/tests/support/crate_kels.rs",
                    "test": case.name,
                },
                "input": {"steps": steps},
            })
        })
        .collect()
}

fn sith(threshold: &Threshold) -> Value {
    match threshold {
        Threshold::Count(n) => Value::from(format!("{n:x}")),
        Threshold::Weighted(clauses) => match clauses.as_slice() {
            [one] => one.iter().map(|w| Value::from(w.to_string())).collect(),
            many => many
                .iter()
                .map(|c| c.iter().map(|w| Value::from(w.to_string())).collect())
                .collect::<Vec<Value>>()
                .into(),
        },
    }
}

fn texts(items: &[Primitive]) -> Value {
    items.iter().map(|p| Value::from(p.to_text())).collect()
}

/// The fields of keripy's key state that `kerita`'s key state holds, as keripy writes them.
fn state(s: &KeyState) -> Value {
    json!({
        "i": s.prefix().to_text(), "s": format!("{:x}", s.sn()), "d": s.said().to_text(),
        "et": s.ilk().tag(), "kt": sith(s.key_threshold()), "k": texts(s.keys()),
        "nt": sith(s.next_threshold()), "n": texts(s.next_digests()),
        "bt": format!("{:x}", s.witness_threshold()), "b": texts(s.witnesses()),
        "c": if s.establishment_only() { json!(["EO"]) } else { json!([]) },
        "di": s.delegator().map_or("", Primitive::to_text),
    })
}

/// The KELs the tests draft today are the ones committed for keripy, byte for byte: a change
/// to how the crate drafts, signs or attaches shows here before the oracle folds them again.
#[test]
fn crate_kels_are_the_committed_ones() {
    let fresh = written();
    if std::env::var("PDN_KERI_WRITE_CORPUS").as_deref() == Ok("1") {
        fs::create_dir_all(directory()).unwrap();
        let lines: String = fresh
            .iter()
            .flat_map(|v| [v.to_string(), "\n".to_owned()])
            .collect();
        fs::write(directory().join(FILE), lines).unwrap();
        return;
    }
    let committed = committed();
    assert_eq!(
        committed.len(),
        fresh.len(),
        "KELs committed against KELs written"
    );
    for (ours, theirs) in fresh.iter().zip(&committed) {
        assert_eq!(ours["input"], theirs["input"], "{}: messages", ours["id"]);
    }
}

/// keripy accepts every message of the committed KELs, and its key state after each is the
/// one `kerita` reaches; the identity's KEL holds the rotation that removes all 3 witnesses
/// with 2 indexed signatures and 2 couples, which keripy accepts on the indexed ones.
#[test]
fn keripy_accepts_every_drafted_message() {
    let committed = committed();
    assert_ne!(committed, Vec::<Value>::new());
    let mut couples = 0;
    for vector in &committed {
        let id = &vector["id"];
        let steps = vector["input"]["steps"].as_array().unwrap();
        let answers = vector["keripy"]["steps"]
            .as_array()
            .unwrap_or_else(|| panic!("{id} holds no answer of keripy: run `just keri-oracle`"));
        assert_eq!(steps.len(), answers.len(), "{id}: steps against answers");
        let messages: Vec<Message> = steps
            .iter()
            .map(|step| {
                let text = step["message"].as_str().unwrap();
                let (message, used) = Message::read(text.as_bytes(), &LIMITS).unwrap();
                assert_eq!(used, text.len(), "{id}: a message read whole");
                message
            })
            .collect();
        for (n, answer) in answers.iter().enumerate() {
            assert_eq!(answer["outcome"], "accepted", "{id} step {n}");
            let (ours, _) = fold(&messages[..=n], &[]).unwrap();
            let theirs = &answer["state"];
            for (field, value) in state(&ours).as_object().unwrap() {
                assert_eq!(value, &theirs[field], "{id} step {n}: {field}");
            }
        }
        couples += messages.iter().filter(|m| m.receipts().len() >= 2).count();
    }
    assert!(couples >= 2, "rotations that carry 2 couples: {couples}");
}
