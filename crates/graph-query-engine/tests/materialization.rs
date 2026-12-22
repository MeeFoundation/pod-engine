//! The materialization interface: how a client registers and writes its data into the engine, and
//! what the engine does with it (pod-docs, `graph-query-engine/materialization-interface`).

// Helpers too: clippy's `allow-expect-in-tests` misses one outside a `#[test]` function.
#![allow(clippy::expect_used)]

mod common;

use common::*;
use graph_query_engine::materialize::{About, KeyState, KeyWrite, Node, Relation, ToolOntology};
use graph_query_engine::{Direction, EntityQuery, Find, GraphError, TypeId};
use serde_json::json;

/// A client registered while the app runs is read beside the other clients' data.
#[test]
fn a_client_registered_while_the_app_runs_is_read_like_any_other() {
    let g = open();
    g.write(MEDS, med(GINGER, 0)).unwrap();
    g.register(ontology(NOTES)).unwrap();
    let report = g
        .write(
            NOTES,
            note(
                GINGER,
                "n1",
                "alice",
                1,
                "Ginger's flea treatment is due on the 3rd",
            ),
        )
        .unwrap();
    assert_eq!(report.left_out, []);
    let nodes = g.handle([GINGER]).find(&Find::default()).unwrap();
    assert_eq!(names(&nodes), ["claim000", "n1"]);
    assert_eq!(nodes[1].kind, NOTES);
}

/// A reader is told every registered client's ontology, with its types and relations.
#[test]
fn a_reader_is_told_every_registered_clients_ontology() {
    let g = open();
    let told = g.handle([GINGER]).ontologies();
    let chat = told.iter().find(|o| o.kind == CHAT).unwrap();
    assert_eq!(chat, &ontology(CHAT));
    assert_eq!(
        told.iter().map(|o| o.kind.as_str()).collect::<Vec<_>>(),
        [CALENDAR, CHAT, MEDS, NOTES, OCR, PETS, PHOTOS]
    );
}

/// A write from a kind no client registered is refused, and the graph holds nothing of it.
#[test]
fn a_write_from_an_unregistered_kind_is_refused() {
    let dir = Scratch::new();
    let g = std::sync::Arc::new(open_in(dir.path()));
    let refused = g.write(NOTES, note(GINGER, "n1", "alice", 1, "vet"));
    assert_eq!(refused, Err(GraphError::UnregisteredClient(NOTES.into())));
    g.register(ontology(MEDS)).unwrap();
    assert_eq!(
        g.write(NOTES, note(GINGER, "n1", "alice", 1, "vet")),
        Err(GraphError::UnregisteredClient(NOTES.into()))
    );
    assert_eq!(g.handle([GINGER]).count(&Find::default()).unwrap(), 0);
}

/// A key written again holds its new nodes alone: the relation it held is gone.
#[test]
fn a_key_written_again_is_replaced_whole() {
    let g = open();
    g.write(
        CHAT,
        message(GINGER, "m1", "alice", 1, "vet on Friday?", None),
    )
    .unwrap();
    g.write(
        CHAT,
        message(GINGER, "m2", "bob", 2, "I'll take her", Some("m1")),
    )
    .unwrap();
    let report = g
        .write(
            CHAT,
            message(GINGER, "m2", "bob", 3, "I'll take her on Saturday", None),
        )
        .unwrap();
    assert_eq!(report.replaced, 1);
    let h = g.handle([GINGER]);
    let m2 = h.named(GINGER, CHAT, "m2", "m2").unwrap().unwrap();
    assert_eq!(m2.value, json!({ "content": "I'll take her on Saturday" }));
    assert_eq!(
        h.related(
            GINGER,
            CHAT,
            &id_of(&h, GINGER, CHAT, "m2"),
            "follows",
            Direction::Out
        )
        .unwrap(),
        []
    );
}

/// A removed key holds nothing, and everything else in its zone stays.
#[test]
fn a_removed_key_takes_out_what_it_held() {
    let g = open();
    g.write(NOTES, note(GINGER, "n1", "alice", 1, "vet on Saturday"))
        .unwrap();
    g.write(NOTES, note(GINGER, "n2", "alice", 2, "wet food at 07:30"))
        .unwrap();
    assert_eq!(g.remove(NOTES, GINGER, "n2").unwrap().removed, 1);
    assert_eq!(g.remove(NOTES, GINGER, "n2").unwrap().removed, 0);
    let nodes = g.handle([GINGER]).find(&Find::default()).unwrap();
    assert_eq!(names(&nodes), ["n1"]);
    assert_eq!(
        g.keys(NOTES, GINGER).unwrap(),
        [KeyState {
            key: "n1".into(),
            revision: None
        }]
    );
}

/// A key written with the nodes and relations it holds changes nothing.
#[test]
fn the_same_write_twice_changes_nothing() {
    let g = open();
    let write = || message(GINGER, "m2", "bob", 2, "I'll take her", Some("m1"));
    g.write(CHAT, write()).unwrap();
    let again = g.write(CHAT, write()).unwrap();
    assert_eq!(
        (again.unchanged, again.appended, again.replaced, again.bulk),
        (1, 0, 0, 0)
    );
}

/// Messages about no subject are found by their type and followed, and make no subject.
#[test]
fn messages_are_read_with_no_subject() {
    let g = open();
    g.write(
        CHAT,
        message(GINGER, "m1", "alice", 1, "vet on Friday?", None),
    )
    .unwrap();
    g.write(
        CHAT,
        message(GINGER, "m2", "bob", 2, "I'll take her", Some("m1")),
    )
    .unwrap();
    let h = g.handle([GINGER]);
    let query = EntityQuery::new(g.shape(&TypeId::new(MESSAGE)).unwrap());
    let found = h
        .find(&Find {
            query: Some(&query),
            ..Find::default()
        })
        .unwrap();
    assert_eq!(names(&found), ["m1", "m2"]);
    assert!(found.iter().all(|n| !n.is_claim()));
    assert_eq!(
        names(
            &h.related(
                GINGER,
                CHAT,
                &id_of(&h, GINGER, CHAT, "m2"),
                "follows",
                Direction::Out
            )
            .unwrap()
        ),
        ["m1"]
    );
    assert_eq!(h.subjects().unwrap(), []);
}

/// A relation into another client's zone of the partition is followed by a reader of it.
#[test]
fn a_relation_leads_into_another_clients_zone() {
    let g = open();
    g.write(
        PHOTOS,
        KeyWrite::new(GINGER, "p7").node(Node::new(
            "p7",
            ATTACHMENT,
            json!({ "content": "the vet's invoice", "title": "invoice.jpg" }),
            "alice",
            at(1),
        )),
    )
    .unwrap();
    g.write(
        OCR,
        KeyWrite::new(GINGER, "t1")
            .node(Node::new(
                "t1",
                TEXT,
                json!({ "content": "Total: 80" }),
                "alice",
                at(2),
            ))
            .relation(Relation::into_zone("read-from", "t1", PHOTOS, "p7", "p7")),
    )
    .unwrap();
    let followed = g
        .handle([GINGER])
        .related(
            GINGER,
            OCR,
            &id_of(&g.handle([GINGER]), GINGER, OCR, "t1"),
            "read-from",
            Direction::Out,
        )
        .unwrap();
    assert_eq!(names(&followed), ["p7"]);
    assert_eq!(followed[0].kind, PHOTOS);
}

/// A node's author is the one its client names, and its kind the client that wrote it.
#[test]
fn the_author_is_the_one_the_client_names() {
    let g = open();
    g.write(NOTES, note(GINGER, "n1", "bob", 1, "vet on Friday"))
        .unwrap();
    let n1 = g
        .handle([GINGER])
        .named(GINGER, NOTES, "n1", "n1")
        .unwrap()
        .unwrap();
    assert_eq!((n1.author.as_str(), n1.kind.as_str()), ("bob", NOTES));
}

/// A client reads its own zone's keys with the revisions it wrote them with, and no other zone's.
#[test]
fn a_client_reads_its_keys_and_their_revisions() {
    let g = open();
    g.write(NOTES, note(GINGER, "n1", "alice", 1, "vet").revision("3"))
        .unwrap();
    g.write(NOTES, note(GINGER, "n2", "alice", 2, "food").revision("2"))
        .unwrap();
    g.write(CHAT, message(GINGER, "m1", "alice", 3, "hi", None))
        .unwrap();
    // A new revision of the same nodes is kept, the nodes left as they are.
    let report = g
        .write(NOTES, note(GINGER, "n2", "alice", 2, "food").revision("5"))
        .unwrap();
    assert_eq!(report.unchanged, 1);
    assert_eq!(
        g.keys(NOTES, GINGER).unwrap(),
        [
            KeyState {
                key: "n1".into(),
                revision: Some("3".into())
            },
            KeyState {
                key: "n2".into(),
                revision: Some("5".into())
            },
        ]
    );
    assert_eq!(g.keys(NOTES, TRAVEL).unwrap(), []);
}

/// Of 12 keys, a value that does not fit its type and a type the registry does not hold are left
/// out and reported, and the other 10 are stored.
#[test]
fn two_nodes_that_do_not_fit_are_left_out_and_the_other_ten_are_stored() {
    for threshold in [10, 1_000] {
        let g = open_with(|g| g.with_bulk_threshold(threshold));
        g.clear_and_unregister(MEDS).unwrap();
        g.register(graph_query_engine::materialize::ToolOntology {
            version: "1.0".into(),
            types: vec![
                graph_query_engine::materialize::ToolType {
                    type_id: PET_MEDS.into(),
                    extends: None,
                    embeddable: false,
                },
                graph_query_engine::materialize::ToolType {
                    type_id: NO_SUCH_TYPE.into(),
                    extends: None,
                    embeddable: false,
                },
            ],
            ..ontology(MEDS)
        })
        .unwrap();
        let mut writes = meds(GINGER, 12);
        writes[5].nodes[0].value = json!({ "medication": "not a list" });
        writes[6].nodes[0].type_id = NO_SUCH_TYPE.into();
        let report = g.write_many(MEDS, writes).unwrap();
        let out: Vec<&str> = report.left_out.iter().map(|l| l.node.as_str()).collect();
        assert_eq!(
            out,
            ["claim005", "claim006"],
            "at a threshold of {threshold}"
        );
        assert!(
            report.left_out[0].reason.contains("must be a list"),
            "{report:?}"
        );
        assert!(
            report.left_out[1].reason.contains("registry holds no type"),
            "{report:?}"
        );
        assert_eq!(g.handle([GINGER]).count(&Find::default()).unwrap(), 10);
    }
}

/// A start time that is not a time costs its own event alone, in bulk and key by key, and the
/// event written again with a time is stored.
#[test]
fn a_time_that_is_not_a_time_costs_its_own_node_alone() {
    for threshold in [10, 1_000] {
        let g = open_with(|g| g.with_bulk_threshold(threshold));
        let event = |n: usize, starts: &str| {
            let id = format!("e{n:02}");
            KeyWrite::new(GINGER, &id).node(Node::new(
                &id,
                EVENT,
                json!({ "title": format!("event {n}"), "starts_at": starts }),
                "alice",
                at(i64::try_from(n).unwrap()),
            ))
        };
        let writes = (0..12)
            .map(|n| {
                if n == 5 {
                    event(n, "next Tuesday")
                } else {
                    event(n, "2026-11-28T10:00:00Z")
                }
            })
            .collect();
        let report = g.write_many(CALENDAR, writes).unwrap();
        assert_eq!(
            report
                .left_out
                .iter()
                .map(|l| l.node.as_str())
                .collect::<Vec<_>>(),
            ["e05"],
            "at a threshold of {threshold}"
        );
        let h = g.handle([GINGER]);
        assert_eq!(h.count(&Find::default()).unwrap(), 11);
        g.write(CALENDAR, event(5, "2026-11-28T10:00:00Z")).unwrap();
        assert_eq!(h.count(&Find::default()).unwrap(), 12);
    }
}

/// A relation to a node not yet written is kept, leads to nothing, and leads to the node once it is
/// written.
#[test]
fn a_relation_to_a_node_not_yet_written_leads_to_nothing_until_it_is() {
    let g = open();
    let report = g
        .write(
            OCR,
            KeyWrite::new(GINGER, "t1")
                .node(Node::new(
                    "t1",
                    TEXT,
                    json!({ "content": "Total: 80" }),
                    "alice",
                    at(2),
                ))
                .relation(Relation::into_zone("read-from", "t1", PHOTOS, "p7", "p7")),
        )
        .unwrap();
    assert_eq!(report.left_out, []);
    let h = g.handle([GINGER]);
    assert_eq!(
        h.related(
            GINGER,
            OCR,
            &id_of(&h, GINGER, OCR, "t1"),
            "read-from",
            Direction::Out
        )
        .unwrap(),
        []
    );
    g.write(
        PHOTOS,
        KeyWrite::new(GINGER, "p7").node(Node::new(
            "p7",
            ATTACHMENT,
            json!({ "content": "the vet's invoice", "title": "invoice.jpg" }),
            "alice",
            at(1),
        )),
    )
    .unwrap();
    assert_eq!(
        names(
            &h.related(
                GINGER,
                OCR,
                &id_of(&h, GINGER, OCR, "t1"),
                "read-from",
                Direction::Out
            )
            .unwrap()
        ),
        ["p7"]
    );
}

/// The same name under two keys of a zone is two nodes, each with an id of its own and found by
/// its key: a member who reuses another member's name in a record of their own keeps nothing out.
#[test]
fn the_same_name_under_two_keys_is_two_nodes() {
    let g = open();
    g.write(
        NOTES,
        KeyWrite::new(GINGER, "a").node(note_node("n1", "alice", 1, "vet on Friday")),
    )
    .unwrap();
    let report = g
        .write(
            NOTES,
            KeyWrite::new(GINGER, "b").node(note_node("n1", "bob", 2, "vet on Monday")),
        )
        .unwrap();
    assert_eq!(report.left_out, []);
    let h = g.handle([GINGER]);
    let (a, b) = (
        h.named(GINGER, NOTES, "a", "n1").unwrap().unwrap(),
        h.named(GINGER, NOTES, "b", "n1").unwrap().unwrap(),
    );
    assert_eq!(a.value, json!({ "content": "vet on Friday" }));
    assert_eq!(b.value, json!({ "content": "vet on Monday" }));
    assert_ne!(a.node_id, b.node_id);
    g.remove(NOTES, GINGER, "b").unwrap();
    assert_eq!(names(&h.find(&Find::default()).unwrap()), ["n1"]);
    assert_eq!(h.named(GINGER, NOTES, "a", "n1").unwrap(), Some(a));
}

/// A node keeps the id the graph gave it when its key is written again, a node new to its key
/// gets a new one, and another graph gives the same node an id of its own.
#[test]
fn a_node_keeps_its_id_while_its_key_holds_it() {
    let g = open();
    let id = |name: &str| {
        g.handle([GINGER])
            .named(GINGER, NOTES, "a", name)
            .unwrap()
            .map(|n| n.node_id)
    };
    let write = |nodes: Vec<Node>| {
        let mut key = KeyWrite::new(GINGER, "a");
        key.nodes = nodes;
        g.write(NOTES, key).unwrap()
    };
    write(vec![note_node("n1", "alice", 1, "vet on Friday")]);
    let first = id("n1").unwrap();
    write(vec![
        note_node("n1", "alice", 2, "vet on Monday"),
        note_node("n2", "alice", 3, "flea treatment"),
    ]);
    assert_eq!(id("n1").unwrap(), first);
    let n2 = id("n2").unwrap();
    assert_ne!(n2, first);
    // n1 leaves its key, and comes back as a new node.
    write(vec![note_node("n2", "alice", 3, "flea treatment")]);
    assert_eq!(id("n1"), None);
    assert_eq!(id("n2").unwrap(), n2);
    write(vec![
        note_node("n1", "alice", 4, "vet on Tuesday"),
        note_node("n2", "alice", 3, "flea treatment"),
    ]);
    assert_ne!(id("n1").unwrap(), first);

    let other = open();
    other
        .write(
            NOTES,
            KeyWrite::new(GINGER, "a").node(note_node("n2", "alice", 3, "flea treatment")),
        )
        .unwrap();
    let theirs = other
        .handle([GINGER])
        .named(GINGER, NOTES, "a", "n2")
        .unwrap()
        .unwrap();
    assert_ne!(theirs.node_id, n2);
}

/// A relation into another key leads to its target by key and name, so it still leads there
/// after the target's key is removed and written again and the target has another id.
#[test]
fn a_relation_into_another_key_follows_its_target_written_again() {
    let g = open();
    g.write_many(
        CHAT,
        vec![
            message(GINGER, "m1", "alice", 1, "Ginger has a cough", None),
            message(
                GINGER,
                "m2",
                "bob",
                2,
                "I'll take her on Saturday",
                Some("m1"),
            ),
        ],
    )
    .unwrap();
    let h = g.handle([GINGER]);
    let before = id_of(&h, GINGER, CHAT, "m1");
    g.remove(CHAT, GINGER, "m1").unwrap();
    let m2 = id_of(&h, GINGER, CHAT, "m2");
    assert_eq!(
        h.related(GINGER, CHAT, &m2, "follows", Direction::Out)
            .unwrap(),
        []
    );
    g.write(
        CHAT,
        message(GINGER, "m1", "alice", 1, "Ginger has a cough", None),
    )
    .unwrap();
    let followed = h
        .related(GINGER, CHAT, &m2, "follows", Direction::Out)
        .unwrap();
    assert_eq!(names(&followed), ["m1"]);
    assert_ne!(followed[0].node_id, before);
}

/// A bulk load whose cleanup fails too is taken out before the next write, not after a restart
/// over what was written since: a key of its zone written again and a note about the subject one
/// of its claims was about both stay.
#[test]
fn a_bulk_load_left_unfinished_is_taken_out_before_the_next_write() {
    let dir = Scratch::new();
    let note_about_cat = KeyWrite::new(GINGER, "n1").node(
        Node::new(
            "n1",
            NOTE,
            json!({ "content": "Cat 0 is due" }),
            "alice",
            at(1),
        )
        .about(About::in_zone(PETS, "subject-0", "subject-0")),
    );
    {
        let g = std::sync::Arc::new(
            open_in(dir.path())
                .with_bulk_threshold(10)
                .with_bulk_failing_at("NODE_HAS_VALUE")
                .with_bulk_cleanup_failing(),
        );
        register_all(&g);
        write_pets(&g, GINGER);
        assert!(g.write_many(MEDS, meds(GINGER, 40)).is_err());
        g.write(NOTES, note_about_cat).unwrap();
        g.write(MEDS, med(GINGER, 0)).unwrap();
    }
    let g = std::sync::Arc::new(open_in(dir.path()));
    assert_eq!(
        g.keys(MEDS, GINGER)
            .unwrap()
            .into_iter()
            .map(|k| k.key)
            .collect::<Vec<_>>(),
        ["claim000"]
    );
    let h = g.handle([GINGER]);
    assert_eq!(subject_names(&h), ["subject-0"]);
    let about = [id_of(&h, GINGER, PETS, "subject-0")];
    let find = Find {
        subjects: Some(&about),
        ..Find::default()
    };
    assert_eq!(names(&h.find(&find).unwrap()), ["claim000", "n1"]);
}

/// A write is held to the same rule as `check`: an event with no start time, or a `null` one, is
/// left out because the ontology requires a start; a `null` end, an optional field, is no time
/// either; and an event with a start and no end is stored.
#[test]
fn a_write_and_check_agree_on_what_fits() {
    let g = open();
    let shape = g.shape(&TypeId::new(EVENT)).unwrap();
    let event = |id: &str, value: serde_json::Value| {
        KeyWrite::new(GINGER, id).node(Node::new(id, EVENT, value, "alice", at(1)))
    };
    let cases = [
        ("no-start", json!({ "title": "vet" }), "value.starts_at"),
        (
            "null-start",
            json!({ "title": "vet", "starts_at": null }),
            "value.starts_at",
        ),
        (
            "null-end",
            json!({ "title": "vet", "starts_at": "2026-12-03T10:00:00Z", "ends_at": null }),
            "value.ends_at",
        ),
    ];
    for (id, value, field) in cases {
        let refused = graph_query_engine::check(&shape, &value)
            .unwrap_err()
            .to_string();
        assert!(refused.contains(field), "check, {id}: {refused}");
        let report = g.write(CALENDAR, event(id, value)).unwrap();
        assert_eq!(report.left_out.len(), 1, "{id}: {report:?}");
        assert!(
            report.left_out[0].reason.contains(field),
            "{id}: {report:?}"
        );
    }
    let fits = json!({ "title": "vet", "starts_at": "2026-12-03T10:00:00Z" });
    graph_query_engine::check(&shape, &fits).unwrap();
    assert_eq!(g.write(CALENDAR, event("fits", fits)).unwrap().left_out, []);
    assert_eq!(
        names(&g.handle([GINGER]).find(&Find::default()).unwrap()),
        ["fits"]
    );
}

/// A backlog of 40 keys into an empty zone loads in one bulk load and reads back oldest first.
#[test]
fn a_backlog_loads_in_bulk() {
    let g = open_with(|g| g.with_bulk_threshold(10));
    let report = g.write_many(MEDS, meds(GINGER, 40)).unwrap();
    assert_eq!((report.bulk, report.appended), (40, 0));
    let nodes = g.handle([GINGER]).find(&Find::default()).unwrap();
    assert_eq!(
        names(&nodes),
        (0..40).map(|n| format!("claim{n:03}")).collect::<Vec<_>>()
    );
    assert_eq!(nodes[7].value, medication(7));
}

/// Four keys each into five empty zones, too few alone, load together in one bulk load, and each
/// zone reads as it does when its keys are written one at a time.
#[test]
fn many_small_zones_load_together() {
    let pods = ["p1", "p2", "p3", "p4", "p5"];
    let writes = || pods.iter().flat_map(|p| meds(p, 4)).collect::<Vec<_>>();
    let bulk = open_with(|g| g.with_bulk_threshold(10));
    assert_eq!(bulk.write_many(MEDS, writes()).unwrap().bulk, 20);
    let one_by_one = open();
    for write in writes() {
        one_by_one.write(MEDS, write).unwrap();
    }
    for pod in pods {
        assert_eq!(
            without_ids(bulk.handle([pod]).find(&Find::default()).unwrap()),
            without_ids(one_by_one.handle([pod]).find(&Find::default()).unwrap())
        );
    }
}

/// The 40 keys with relations between their nodes give the same graph in bulk as one at a time.
#[test]
fn bulk_loaded_and_key_by_key_are_the_same_graph() {
    let writes = || {
        (0..40)
            .map(|n| {
                let id = format!("m{n:02}");
                let previous = (n > 0).then(|| format!("m{:02}", n - 1));
                message(
                    GINGER,
                    &id,
                    "alice",
                    n,
                    &format!("message {n}"),
                    previous.as_deref(),
                )
            })
            .chain(meds(GINGER, 0))
            .collect::<Vec<_>>()
    };
    let bulk = open_with(|g| g.with_bulk_threshold(10));
    assert_eq!(bulk.write_many(CHAT, writes()).unwrap().bulk, 40);
    bulk.write_many(MEDS, meds(GINGER, 40)).unwrap();
    let one_by_one = open();
    for write in writes() {
        one_by_one.write(CHAT, write).unwrap();
    }
    for write in meds(GINGER, 40) {
        one_by_one.write(MEDS, write).unwrap();
    }
    let (b, o) = (bulk.handle([GINGER]), one_by_one.handle([GINGER]));
    assert_eq!(
        without_ids(b.find(&Find::default()).unwrap()),
        without_ids(o.find(&Find::default()).unwrap())
    );
    assert_eq!(b.subjects().unwrap(), o.subjects().unwrap());
    assert_eq!(
        without_ids(
            b.related(
                GINGER,
                CHAT,
                &id_of(&b, GINGER, CHAT, "m20"),
                "follows",
                Direction::In
            )
            .unwrap()
        ),
        without_ids(
            o.related(
                GINGER,
                CHAT,
                &id_of(&o, GINGER, CHAT, "m20"),
                "follows",
                Direction::In
            )
            .unwrap()
        )
    );
    let query = EntityQuery::new(bulk.shape(&TypeId::new(PET_MEDS)).unwrap());
    assert_eq!(
        b.count(&Find {
            query: Some(&query),
            ..Find::default()
        })
        .unwrap(),
        o.count(&Find {
            query: Some(&query),
            ..Find::default()
        })
        .unwrap()
    );
}

/// A bulk load that fails after its nodes are written leaves nothing of it: the keys are written
/// one at a time, each claim read once, and the 5 subjects read with their types.
#[test]
fn a_bulk_load_that_fails_after_writing_leaves_nothing() {
    let failing = open_with(|g| {
        g.with_bulk_threshold(10)
            .with_bulk_failing_at("NODE_HAS_VALUE")
    });
    write_pets(&failing, GINGER);
    let report = failing.write_many(MEDS, meds(GINGER, 40)).unwrap();
    assert_eq!((report.bulk, report.appended), (0, 40));
    let one_by_one = open();
    write_pets(&one_by_one, GINGER);
    for write in meds(GINGER, 40) {
        one_by_one.write(MEDS, write).unwrap();
    }
    let (f, o) = (failing.handle([GINGER]), one_by_one.handle([GINGER]));
    assert_eq!(
        without_ids(f.find(&Find::default()).unwrap()),
        without_ids(o.find(&Find::default()).unwrap())
    );
    let subjects = subjects_without_ids(f.subjects().unwrap());
    assert_eq!(subjects, subjects_without_ids(o.subjects().unwrap()));
    assert_eq!(subjects.len(), 5);
    assert!(subjects.iter().all(|s| s.type_id == SUBJECT));
}

/// A bulk load whose files cannot be staged, as on a full disk, falls back to one key at a time.
#[test]
fn a_bulk_load_that_cannot_stage_its_files_falls_back_to_one_key_at_a_time() {
    let g = open_with(|g| g.with_bulk_threshold(10));
    // A file where the staging directory would be: nothing can be staged under it.
    let staging = g.dir.path().join("staging");
    std::fs::remove_dir_all(&staging).unwrap();
    std::fs::write(&staging, b"").unwrap();
    let writes = (0..40)
        .map(|n| note(GINGER, &format!("n{n:02}"), "alice", n, "a note"))
        .collect();
    let report = g.write_many(NOTES, writes).unwrap();
    assert_eq!((report.bulk, report.appended), (0, 40));
    assert_eq!(g.handle([GINGER]).count(&Find::default()).unwrap(), 40);
}

/// The same node id in two partitions is two nodes, and removing one leaves the other.
#[test]
fn the_same_node_id_in_two_partitions_is_two_nodes() {
    let g = open();
    g.write(NOTES, note("a", "n1", "alice", 1, "in a")).unwrap();
    g.write(NOTES, note("b", "n1", "alice", 2, "in b")).unwrap();
    g.remove(NOTES, "a", "n1").unwrap();
    assert_eq!(g.handle(["a"]).count(&Find::default()).unwrap(), 0);
    let b = g.handle(["b"]).find(&Find::default()).unwrap();
    assert_eq!(b[0].value, json!({ "content": "in b" }));
}

/// With no client registered, the engine gives a type's shape and finds no nodes.
#[test]
fn the_engine_answers_with_no_client_registered() {
    let dir = Scratch::new();
    let g = std::sync::Arc::new(open_in(dir.path()));
    assert_eq!(g.ontologies(), []);
    let shape = g.shape(&TypeId::new(PET_MEDS)).unwrap();
    assert!(shape.field("medication").is_some());
    let query = EntityQuery::new(shape);
    let h = g.handle([GINGER]);
    assert_eq!(
        h.find(&Find {
            query: Some(&query),
            ..Find::default()
        })
        .unwrap(),
        []
    );
    assert_eq!(
        h.count(&Find {
            query: Some(&query),
            ..Find::default()
        })
        .unwrap(),
        0
    );
}

/// A node of a type its client does not declare, a relation its client does not declare, and a
/// relation from a node of another type than it declares are left out, and the rest is stored.
#[test]
fn what_its_clients_ontology_does_not_declare_is_left_out() {
    let g = open();
    let report = g
        .write(
            CHAT,
            KeyWrite::new(GINGER, "k")
                .node(Node::new(
                    "m1",
                    MESSAGE,
                    json!({ "content": "hi" }),
                    "alice",
                    at(1),
                ))
                .node(note_node("n1", "alice", 2, "a note"))
                .relation(Relation::new("mentions", "m1", "m0"))
                .relation(Relation::new("follows", "m1", "m0")),
        )
        .unwrap();
    let out: Vec<(&str, Option<&str>)> = report
        .left_out
        .iter()
        .map(|l| (l.node.as_str(), l.relation.as_deref()))
        .collect();
    assert_eq!(out, [("m1", Some("mentions")), ("n1", None)]);
    let ocr = g
        .write(
            OCR,
            KeyWrite::new(GINGER, "t")
                .node(Node::new(
                    "t1",
                    TEXT,
                    json!({ "content": "x" }),
                    "alice",
                    at(3),
                ))
                .relation(Relation::new("read-from", "t9", "p7")),
        )
        .unwrap();
    assert_eq!(ocr.left_out.len(), 1, "{ocr:?}");
    assert_eq!(
        names(&g.handle([GINGER]).find(&Find::default()).unwrap()),
        ["m1", "t1"]
    );
}

/// A subject stays until its client removes it: the claims about it going leave it written and
/// about by no claim, and its own client's removal takes it out.
#[test]
fn a_subject_stays_until_its_client_removes_it() {
    let g = open();
    write_pets(&g, GINGER);
    g.write(NOTES, note(GINGER, "n1", "alice", 1, "flea treatment"))
        .unwrap();
    let h = g.handle([GINGER]);
    assert_eq!(subject_names(&h), ["ginger"]);
    g.remove(NOTES, GINGER, "n1").unwrap();
    assert_eq!(h.subjects().unwrap(), []);
    assert!(h.named(GINGER, PETS, "ginger", "ginger").unwrap().is_some());
    for key in g.keys(PETS, GINGER).unwrap() {
        g.remove(PETS, GINGER, &key.key).unwrap();
    }
    assert_eq!(g.partitions().unwrap(), Vec::<String>::new());
}

/// A claim about a subject not written is about nothing until its subject is written, and reads
/// it then with no write of its own.
#[test]
fn a_claim_about_a_subject_not_written_is_about_nothing_until_it_is() {
    let g = open();
    g.write(NOTES, note(GINGER, "n1", "alice", 1, "flea treatment"))
        .unwrap();
    let h = g.handle([GINGER]);
    let subject = |h: &graph_query_engine::graph::Handle| {
        h.named(GINGER, NOTES, "n1", "n1")
            .unwrap()
            .expect("the note is under its key")
            .subject
            .map(|s| s.label)
    };
    assert_eq!(subject(&h), None);
    assert_eq!(h.subjects().unwrap(), []);
    g.write(PETS, pet(GINGER, "ginger", "Ginger")).unwrap();
    assert_eq!(subject(&h), Some(Some("Ginger".to_owned())));
    assert_eq!(subject_names(&h), ["ginger"]);
}

/// A subject is named by its own node: a rename by its client is read by every claim about it, with
/// no claim written again, and the subject keeps its id.
#[test]
fn a_subject_is_named_by_its_own_node() {
    let g = open();
    write_pets(&g, GINGER);
    g.write(NOTES, note(GINGER, "n1", "alice", 1, "a note"))
        .unwrap();
    g.write(NOTES, note(GINGER, "n2", "alice", 2, "a note"))
        .unwrap();
    let h = g.handle([GINGER]);
    let named = |h: &graph_query_engine::graph::Handle| {
        let subjects = h.subjects().unwrap();
        let claims = h
            .find(&Find {
                kind: Some(NOTES),
                ..Find::default()
            })
            .unwrap();
        (
            subjects
                .iter()
                .map(|s| {
                    (
                        s.subject_id.clone(),
                        s.label.clone(),
                        s.type_id.clone(),
                        s.claims,
                    )
                })
                .collect::<Vec<_>>(),
            claims
                .iter()
                .map(|n| n.subject.as_ref().and_then(|s| s.label.clone()))
                .collect::<Vec<_>>(),
        )
    };
    let id = id_of(&h, GINGER, PETS, "ginger");
    let label = |l: &str| Some(l.to_owned());
    assert_eq!(
        named(&h),
        (
            vec![(id.clone(), label("Ginger"), SUBJECT.to_owned(), 2)],
            vec![label("Ginger"), label("Ginger")]
        )
    );
    g.write(PETS, pet(GINGER, "ginger", "Ginger Snap")).unwrap();
    assert_eq!(
        named(&h),
        (
            vec![(id, label("Ginger Snap"), SUBJECT.to_owned(), 2)],
            vec![label("Ginger Snap"), label("Ginger Snap")]
        )
    );
}

/// The same version and ontology registered again changes nothing; anything else is refused,
/// naming the version held, until the client has left, and the new one starts with nothing.
#[test]
fn another_version_waits_for_the_old_one_to_leave() {
    let g = open();
    g.write_many(MEDS, meds(GINGER, 3)).unwrap();
    g.register(ontology(MEDS)).unwrap();
    assert_eq!(g.write_many(MEDS, meds(GINGER, 3)).unwrap().unchanged, 3);

    let newer = ToolOntology {
        version: "1.1".into(),
        ..ontology(MEDS)
    };
    let mut changed = ontology(MEDS);
    changed.types[0].embeddable = !changed.types[0].embeddable;
    for refused in [newer.clone(), changed] {
        assert_eq!(
            g.register(refused),
            Err(GraphError::Registered {
                kind: MEDS.into(),
                version: "1.0".into()
            })
        );
    }
    assert_eq!(g.keys(MEDS, GINGER).unwrap().len(), 3);
    g.clear_and_unregister(MEDS).unwrap();
    g.register(newer.clone()).unwrap();
    assert_eq!(g.keys(MEDS, GINGER).unwrap(), []);
    assert_eq!(
        g.ontologies().into_iter().find(|o| o.kind == MEDS),
        Some(newer)
    );
}

/// A key stored with less than it was written keeps no revision, so a catch-up writes it again,
/// loaded in bulk or key by key.
#[test]
fn a_partly_written_key_has_no_revision() {
    for threshold in [1, 1_000] {
        let g = open_with(|g| g.with_bulk_threshold(threshold));
        let mut partial = note(GINGER, "n1", "alice", 1, "vet");
        partial.revision = Some("4".into());
        let mut extra = partial.nodes[0].clone();
        extra.name = "extra".into();
        extra.type_id = "no:Such:v1".into();
        partial.nodes.push(extra);
        let report = g.write(NOTES, partial).unwrap();
        assert_eq!(report.left_out.len(), 1, "at {threshold}: {report:?}");
        assert_eq!(
            g.keys(NOTES, GINGER).unwrap(),
            [KeyState {
                key: "n1".into(),
                revision: None
            }],
            "at {threshold}"
        );
    }
}

/// A client cleared and unregistered leaves nothing in any partition, and every other client's
/// data stays, the subjects its claims were about included.
#[test]
fn a_client_cleared_and_unregistered_leaves_nothing_anywhere() {
    let g = open();
    write_pets(&g, GINGER);
    g.write_many(MEDS, meds(GINGER, 5)).unwrap();
    g.write_many(MEDS, meds(TRAVEL, 5)).unwrap();
    g.write(NOTES, note(GINGER, "n1", "alice", 1, "vet"))
        .unwrap();
    g.clear_and_unregister(MEDS).unwrap();
    let h = g.handle([GINGER, TRAVEL]);
    let of = |kind| Find {
        kind: Some(kind),
        ..Find::default()
    };
    assert_eq!(h.count(&of(MEDS)).unwrap(), 0);
    assert_eq!(h.count(&of(PETS)).unwrap(), 6);
    assert_eq!(subject_names(&h), ["ginger"]);
    assert_eq!(g.keys(MEDS, GINGER).unwrap(), []);
    // Travel held meds' data alone.
    assert_eq!(g.partitions().unwrap(), [GINGER]);
    assert_eq!(
        g.write(MEDS, med(GINGER, 0)),
        Err(GraphError::UnregisteredClient(MEDS.into()))
    );
}

/// A client unregistered keeps what it wrote until that is removed: one that removes its keys
/// before it unregisters leaves nothing, and what one left is taken out by clearing it.
#[test]
fn an_unregistered_client_leaves_what_it_did_not_remove() {
    let g = open();
    g.write_many(MEDS, meds(GINGER, 3)).unwrap();
    g.write(NOTES, note(GINGER, "n1", "alice", 1, "vet"))
        .unwrap();
    for key in g.keys(NOTES, GINGER).unwrap() {
        g.remove(NOTES, GINGER, &key.key).unwrap();
    }
    g.unregister(NOTES).unwrap();
    g.unregister(MEDS).unwrap();
    let h = g.handle([GINGER]);
    assert_eq!(
        names(&h.find(&Find::default()).unwrap()),
        ["claim000", "claim001", "claim002"]
    );
    assert_eq!(g.keys(NOTES, GINGER).unwrap(), []);
    g.clear_and_unregister(MEDS).unwrap();
    assert_eq!(h.count(&Find::default()).unwrap(), 0);
    assert_eq!(g.partitions().unwrap(), Vec::<String>::new());
}

/// The graph names the partitions it holds anything in; a removed partition leaves nothing of it
/// and is named no more, and every other partition and every client's registration stays.
#[test]
fn a_removed_partition_leaves_nothing() {
    let g = open();
    g.write_many(MEDS, meds(GINGER, 5)).unwrap();
    g.write(NOTES, note(GINGER, "n1", "alice", 1, "vet"))
        .unwrap();
    g.write(NOTES, note(TRAVEL, "n2", "alice", 2, "passport"))
        .unwrap();
    assert_eq!(g.partitions().unwrap(), [GINGER, TRAVEL]);
    g.remove_partition(GINGER).unwrap();
    assert_eq!(g.partitions().unwrap(), [TRAVEL]);
    assert_eq!(g.handle([GINGER]).count(&Find::default()).unwrap(), 0);
    assert_eq!(g.handle([GINGER]).subjects().unwrap(), []);
    assert_eq!(g.keys(MEDS, GINGER).unwrap(), []);
    assert_eq!(
        names(&g.handle([TRAVEL]).find(&Find::default()).unwrap()),
        ["n2"]
    );
    assert_eq!(
        g.write(NOTES, note(GINGER, "n3", "alice", 3, "back"))
            .unwrap()
            .appended,
        1
    );
}
