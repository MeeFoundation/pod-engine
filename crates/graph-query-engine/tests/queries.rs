//! Queries: what the engine answers through a handle, and within which partitions (pod-docs,
//! `graph-query-engine/queries`).

// Helpers too: clippy's `allow-expect-in-tests` misses one outside a `#[test]` function.
#![allow(clippy::expect_used)]

mod common;

use common::*;
use graph_query_engine::materialize::{KeyWrite, Node, Relation};
use graph_query_engine::{Direction, EntityQuery, FilterOp, Find, Graph, PageRequest, TypeId};
use serde_json::json;

fn query(g: &Graph, type_id: &str) -> EntityQuery {
    EntityQuery::new(
        g.shape(&TypeId::new(type_id))
            .expect("the test's arrangement holds"),
    )
}

/// Alice's graph with "Ginger" (Bob's note, Dan's medication record) and "Travel" (Alice's note).
fn pods() -> Opened {
    let g = open();
    g.write(NOTES, note(GINGER, "n1", "bob", 1, "vet on Friday"))
        .expect("the test's arrangement holds");
    let mut record = med(GINGER, 0);
    if let Some(node) = record.nodes.first_mut() {
        node.author = "dan".into();
    }
    g.write(MEDS, record).expect("the test's arrangement holds");
    g.write(
        NOTES,
        note(TRAVEL, "n2", "alice", 2, "passport in the top drawer"),
    )
    .expect("the test's arrangement holds");
    g
}

// ------------------------------------------------- partitions

/// Alice in pod "Ginger" reads that pod's nodes and subjects alone; "Travel" contributes nothing.
#[test]
fn a_handle_on_one_pod_reads_that_pod_alone() {
    let g = pods();
    let ginger = g.handle([GINGER]);
    let nodes = ginger.find(&Find::default()).unwrap();
    assert_eq!(names(&nodes), ["claim000", "n1"]);
    assert!(nodes.iter().all(|n| n.partition == GINGER));
    // Denied: the other pod's node, by id.
    assert_eq!(ginger.named(TRAVEL, NOTES, "n2", "n2").unwrap(), None);
    let travel = g.handle([TRAVEL]).find(&Find::default()).unwrap();
    assert_eq!(names(&travel), ["n2"]);
    write_pets(&g, GINGER);
    write_pets(&g, TRAVEL);
    let subjects = ginger.subjects().unwrap();
    assert_ne!(subjects, []);
    assert!(subjects.iter().all(|s| s.partition == GINGER));
}

/// A question across Alice's pods reads the partitions its handle was made for, each node with its
/// partition, and nothing of a third partition of her graph.
#[test]
fn a_handle_across_pods_reads_the_partitions_it_was_made_for_and_no_other() {
    let g = pods();
    g.write(NOTES, note("work", "n3", "alice", 3, "meeting at 9"))
        .unwrap();
    let across = g.handle([GINGER, TRAVEL]);
    let nodes = across.find(&Find::default()).unwrap();
    assert_eq!(
        nodes
            .iter()
            .map(|n| (n.name.as_str(), n.partition.as_str()))
            .collect::<Vec<_>>(),
        [("claim000", GINGER), ("n1", GINGER), ("n2", TRAVEL)]
    );
    // Denied: the third partition, by id and in every count.
    assert_eq!(across.named("work", NOTES, "n3", "n3").unwrap(), None);
    assert_eq!(across.count(&Find::default()).unwrap(), 3);
}

/// A client reading in pod "Ginger" reads another client's note there, though it is not in its own
/// zone.
#[test]
fn a_client_reads_every_clients_zone_in_its_pod() {
    let g = pods();
    let read = g
        .handle([GINGER])
        .named(GINGER, NOTES, "n1", "n1")
        .unwrap()
        .unwrap();
    assert_eq!(read.value, json!({ "content": "vet on Friday" }));
    assert_eq!(read.kind, NOTES);
}

/// Two partitions holding nodes of the same ids each read their own nodes and subjects alone.
#[test]
fn two_partitions_with_the_same_node_ids_keep_them_apart() {
    let g = open();
    g.write_many(MEDS, meds("a", 40)).unwrap();
    g.write_many(MEDS, meds("b", 20)).unwrap();
    write_pets(&g, "a");
    write_pets(&g, "b");
    let (a, b) = (g.handle(["a"]), g.handle(["b"]));
    let claims = Find {
        kind: Some(MEDS),
        ..Find::default()
    };
    assert_eq!(a.count(&claims).unwrap(), 40);
    assert_eq!(b.count(&claims).unwrap(), 20);
    assert!(a
        .named("a", MEDS, "claim020", "claim020")
        .unwrap()
        .is_some());
    assert_eq!(b.named("b", MEDS, "claim020", "claim020").unwrap(), None);
    assert!(b.subjects().unwrap().iter().all(|s| s.partition == "b"));
    assert_eq!(
        b.subjects()
            .unwrap()
            .iter()
            .map(|s| s.claims)
            .sum::<usize>(),
        20
    );
}

// ------------------------------------------------- finding and counting

/// Finds and counts by a field's value, a list holding a value, a date at least a given one, a
/// subject, the client that wrote them and a limit return exactly what matches, oldest first.
#[test]
#[allow(clippy::too_many_lines)] // one partition, every kind of filter in turn
fn filters_subjects_clients_and_limits_are_applied_in_the_graph() {
    let g = open();
    g.write_many(MEDS, meds("p", 40)).unwrap();
    write_pets(&g, "p");
    g.write(CHAT, message("p", "m1", "alice", 50, "vet?", None))
        .unwrap();
    g.write(CHAT, message("p", "m2", "bob", 51, "yes", Some("m1")))
        .unwrap();
    let h = g.handle(["p"]);
    let clavamox = query(&g, PET_MEDS)
        .filter(
            &["medication", "brand_name"],
            FilterOp::Eq,
            json!("Clavamox"),
        )
        .unwrap();
    assert_eq!(
        h.count(&Find {
            query: Some(&clavamox),
            ..Find::default()
        })
        .unwrap(),
        20
    );
    assert!(h
        .find(&Find {
            query: Some(&clavamox),
            ..Find::default()
        })
        .unwrap()
        .iter()
        .all(|n| n.value["medication"][0]["brand_name"] == "Clavamox"));

    let ingredient = query(&g, PET_MEDS)
        .filter(
            &["medication", "active_ingredient"],
            FilterOp::Contains,
            json!("Ingredient 7"),
        )
        .unwrap();
    assert_eq!(
        names(
            &h.find(&Find {
                query: Some(&ingredient),
                ..Find::default()
            })
            .unwrap()
        ),
        ["claim007"]
    );

    let late = query(&g, PET_MEDS)
        .filter(
            &["medication", "administration", "start_date"],
            FilterOp::Gte,
            json!("2026-10-25"),
        )
        .unwrap();
    let late = h
        .find(&Find {
            query: Some(&late),
            ..Find::default()
        })
        .unwrap();
    assert_ne!(late, []);
    assert!(late
        .iter()
        .all(|n| n.value["medication"][0]["administration"]["start_date"]
            .as_str()
            .unwrap()
            >= "2026-10-25"));

    let subject = [id_of(&h, "p", PETS, "subject-3")];
    assert_eq!(
        h.find(&Find {
            subjects: Some(&subject),
            ..Find::default()
        })
        .unwrap()
        .len(),
        8
    );
    assert_eq!(
        h.count(&Find {
            kind: Some(CHAT),
            ..Find::default()
        })
        .unwrap(),
        2
    );
    // 40 records, 2 messages and the 6 subjects.
    assert_eq!(h.count(&Find::default()).unwrap(), 48);
    let first_three = query(&g, PET_MEDS).limit(3);
    assert_eq!(
        names(
            &h.find(&Find {
                query: Some(&first_three),
                ..Find::default()
            })
            .unwrap()
        ),
        ["claim000", "claim001", "claim002"]
    );
}

/// Messages about no subject are found by their type, and a find by any subject returns neither.
#[test]
fn nodes_about_no_subject_are_found_by_their_type() {
    let g = open();
    g.write(CHAT, message("p", "m1", "alice", 1, "vet?", None))
        .unwrap();
    g.write(CHAT, message("p", "m2", "bob", 2, "yes", Some("m1")))
        .unwrap();
    let h = g.handle(["p"]);
    let messages = query(&g, MESSAGE);
    assert_eq!(
        names(
            &h.find(&Find {
                query: Some(&messages),
                ..Find::default()
            })
            .unwrap()
        ),
        ["m1", "m2"]
    );
    write_pets(&g, "p");
    let any = [id_of(&h, "p", PETS, "ginger"), id_of(&h, "p", CHAT, "m1")];
    assert_eq!(
        h.find(&Find {
            subjects: Some(&any),
            ..Find::default()
        })
        .unwrap(),
        []
    );
}

// ------------------------------------------------- relations

/// `follows` is followed from `m2` to `m1`, and to `m1` from `m2`.
#[test]
fn a_relation_is_followed_both_ways() {
    let g = open();
    g.write(CHAT, message(GINGER, "m1", "alice", 1, "vet?", None))
        .unwrap();
    g.write(CHAT, message(GINGER, "m2", "bob", 2, "yes", Some("m1")))
        .unwrap();
    let h = g.handle([GINGER]);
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
    assert_eq!(
        names(
            &h.related(
                GINGER,
                CHAT,
                &id_of(&h, GINGER, CHAT, "m1"),
                "follows",
                Direction::In
            )
            .unwrap()
        ),
        ["m2"]
    );
    // Denied: a handle on another partition follows nothing from it.
    assert_eq!(
        g.handle([TRAVEL])
            .related(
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

/// A reader of "Ginger" follows `read-from` from the text of the zone `ocr` to the photo of the zone
/// `photos`.
#[test]
fn a_relation_into_another_clients_zone_is_followed() {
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
    assert_eq!(
        names(
            &g.handle([GINGER])
                .related(
                    GINGER,
                    OCR,
                    &id_of(&g.handle([GINGER]), GINGER, OCR, "t1"),
                    "read-from",
                    Direction::Out
                )
                .unwrap()
        ),
        ["p7"]
    );
}

// ------------------------------------------------- types, subjects, pages

/// A handle on two of three partitions counts each type in each of its partitions, and lists no
/// type only the third holds.
#[test]
fn the_types_present_are_counted_per_partition_within_the_handle() {
    let g = open();
    for (pod, n) in [(GINGER, 1), (GINGER, 2), (GINGER, 3), (TRAVEL, 4)] {
        g.write(NOTES, note(pod, &format!("n{n}"), "alice", n, "a note"))
            .unwrap();
    }
    g.write_many(MEDS, meds(GINGER, 2)).unwrap();
    g.write(CHAT, message("work", "m1", "alice", 9, "meeting", None))
        .unwrap();
    let present = g.handle([GINGER, TRAVEL]).present_types().unwrap();
    let counted: Vec<(String, Vec<(String, usize)>)> = present
        .into_iter()
        .map(|(t, counts)| (t.type_id.0, counts))
        .collect();
    assert_eq!(
        counted,
        [
            (
                NOTE.to_owned(),
                vec![(GINGER.to_owned(), 3), (TRAVEL.to_owned(), 1)]
            ),
            (PET_MEDS.to_owned(), vec![(GINGER.to_owned(), 2)]),
        ]
    );
}

/// Three claims of two types about Ginger read as one subject with its partition, 3 claims, and the
/// two type names in the order of each type's oldest claim.
#[test]
fn a_subject_carries_its_claim_count_and_its_types() {
    let g = open();
    g.write(NOTES, note(GINGER, "n1", "alice", 1, "flea treatment"))
        .unwrap();
    write_pets(&g, GINGER);
    let mut record = med(GINGER, 0);
    record.nodes[0].about = Some(ginger());
    record.nodes[0].at = at(2);
    g.write(MEDS, record).unwrap();
    g.write(NOTES, note(GINGER, "n2", "alice", 3, "vet on Friday"))
        .unwrap();
    let subjects = g.handle([GINGER]).subjects().unwrap();
    assert_eq!(subjects.len(), 1);
    let s = &subjects[0];
    assert_eq!(
        (s.name.as_str(), s.partition.as_str(), s.claims),
        ("ginger", GINGER, 3)
    );
    assert_eq!(s.types, ["Note", "PetMedicationRecord"]);
}

/// 50 notes are read 20 at a time, newest first, and each page says 50 in all.
#[test]
fn a_list_of_50_is_read_20_at_a_time_newest_first() {
    let g = open();
    let notes = (0..50)
        .map(|n| note(GINGER, &format!("note {n:02}"), "alice", n, "a note"))
        .collect();
    g.write_many(NOTES, notes).unwrap();
    // Paired denial: a newer note in another partition is on no page and in no total.
    g.write(NOTES, note(TRAVEL, "note 99", "alice", 99, "elsewhere"))
        .unwrap();
    let h = g.handle([GINGER]);
    let page = |offset| {
        h.page(&PageRequest {
            kind: Some(NOTES.into()),
            newest_first: true,
            offset,
            limit: 20,
            ..PageRequest::default()
        })
        .unwrap()
    };
    let (first, second) = (page(0), page(20));
    assert_eq!((first.total, second.total), (50, 50));
    assert_eq!(
        names(&first.nodes).first().map(String::as_str),
        Some("note 49")
    );
    assert_eq!(
        names(&first.nodes).last().map(String::as_str),
        Some("note 30")
    );
    assert_eq!(
        names(&second.nodes).first().map(String::as_str),
        Some("note 29")
    );
    assert_eq!(second.nodes.len(), 20);
}

/// A limit of 0 finds nothing: a query's and a page's, the page still counting all 50.
#[test]
fn a_limit_of_0_finds_nothing() {
    let g = open();
    let notes = (0..50)
        .map(|n| note(GINGER, &format!("note {n:02}"), "alice", n, "a note"))
        .collect();
    g.write_many(NOTES, notes).unwrap();
    let h = g.handle([GINGER]);
    let page = h
        .page(&PageRequest {
            kind: Some(NOTES.into()),
            limit: 0,
            ..PageRequest::default()
        })
        .unwrap();
    assert_eq!((page.nodes, page.total), (Vec::new(), 50));
    let q = query(&g, NOTE).limit(0);
    let found = h
        .find(&Find {
            query: Some(&q),
            ..Find::default()
        })
        .unwrap();
    assert_eq!(found, []);
    assert_eq!(q.limit_value(), 0);
}

// ------------------------------------------------- where it is from

/// A calendar event reads back with its title and start time as written, its kind and its device.
#[test]
fn an_event_with_a_time_comes_back_as_it_went_in() {
    let g = open();
    let value = json!({ "title": "vet", "starts_at": "2026-11-21T10:00:00Z", "place": "Linden Street clinic" });
    g.write(
        CALENDAR,
        KeyWrite::new(GINGER, "e1").node(
            Node::new("e1", EVENT, value.clone(), "alice", at(1))
                .about(ginger())
                .on("phone"),
        ),
    )
    .unwrap();
    let read = g.handle([GINGER]).find(&Find::default()).unwrap();
    assert_eq!(read[0].value, value);
    assert_eq!(
        (read[0].kind.as_str(), read[0].device.as_deref()),
        (CALENDAR, Some("phone"))
    );
}

/// A start time written with an offset reads back as the same instant in UTC; one finer than a
/// microsecond, which the graph cannot hold, is left out rather than cut.
#[test]
fn a_time_with_an_offset_reads_back_as_the_same_instant_and_a_finer_one_is_left_out() {
    let g = open();
    let report = g
        .write(
            CALENDAR,
            KeyWrite::new(GINGER, "e1")
                .node(
                    Node::new(
                        "e1",
                        EVENT,
                        json!({ "title": "vet", "starts_at": "2026-11-21T12:00:00.25+02:00" }),
                        "alice",
                        at(1),
                    )
                    .about(ginger()),
                )
                .node(
                    Node::new(
                        "e2",
                        EVENT,
                        json!({ "title": "groomer", "starts_at": "2026-11-21T10:00:00.0000005Z" }),
                        "alice",
                        at(2),
                    )
                    .about(ginger()),
                ),
        )
        .unwrap();
    let out: Vec<&str> = report.left_out.iter().map(|l| l.node.as_str()).collect();
    assert_eq!(out, ["e2"]);
    let read = g.handle([GINGER]).find(&Find::default()).unwrap();
    assert_eq!(
        read[0].value,
        json!({ "title": "vet", "starts_at": "2026-11-21T10:00:00.250Z" })
    );
    let refused = query(&g, EVENT)
        .filter(
            &["starts_at"],
            FilterOp::Eq,
            json!("2026-11-21T10:00:00.0000005Z"),
        )
        .unwrap_err()
        .to_string();
    assert!(refused.contains("starts_at"), "{refused}");
}

/// Each of 40 claims reads back with its value tree, author, time, subject and root value id.
#[test]
fn a_node_reads_back_exactly_as_it_was_written() {
    let g = open();
    g.write_many(MEDS, meds("p", 40)).unwrap();
    write_pets(&g, "p");
    for (n, node) in g
        .handle(["p"])
        .find(&Find {
            kind: Some(MEDS),
            ..Find::default()
        })
        .unwrap()
        .into_iter()
        .enumerate()
    {
        let written = &med("p", n).nodes[0];
        assert_eq!(node.value, medication(n));
        assert_eq!(node.author, written.author);
        assert_eq!(
            node.at,
            written
                .at
                .format(time::macros::format_description!(
                    "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:6]Z"
                ))
                .unwrap()
        );
        let subject = node.subject.as_ref().expect("its subject is written");
        assert_eq!(
            (subject.name.clone(), subject.label.clone()),
            (format!("subject-{}", n % 5), Some(format!("Cat {}", n % 5)))
        );
        assert_eq!(node.root_value_id, format!("{}/value", node.node_id));
        let key = format!("claim{n:03}");
        assert_eq!(
            (node.key.as_str(), node.name.as_str()),
            (key.as_str(), key.as_str())
        );
        assert_eq!((node.partition.as_str(), node.kind.as_str()), ("p", MEDS));
    }
}

/// A chat message reads with its partition, kind, author, time, type and value, and no subject.
#[test]
fn a_message_reads_with_no_subject() {
    let g = open();
    g.write(
        CHAT,
        message(GINGER, "m1", "alice", 1, "vet on Friday?", None),
    )
    .unwrap();
    let m1 = g
        .handle([GINGER])
        .named(GINGER, CHAT, "m1", "m1")
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            m1.partition.as_str(),
            m1.kind.as_str(),
            m1.author.as_str(),
            m1.type_id.as_str()
        ),
        (GINGER, CHAT, "alice", MESSAGE)
    );
    assert_eq!(m1.value, json!({ "content": "vet on Friday?" }));
    assert_eq!(m1.subject, None);
    assert!(m1.at.starts_with("2026-"), "{}", m1.at);
}

/// A filter value the field could not hold is refused when the query is built, naming the field: a
/// start time that is no time, and a size past the largest the graph stores. One that fits is
/// taken.
#[test]
fn a_filter_value_the_field_could_not_hold_is_refused() {
    let g = open();
    let refused = query(&g, EVENT)
        .filter(&["starts_at"], FilterOp::Gt, json!("next Tuesday"))
        .unwrap_err()
        .to_string();
    assert!(refused.contains("starts_at"), "{refused}");
    let refused = query(&g, ATTACHMENT)
        .filter(
            &["byte_size"],
            FilterOp::Gte,
            json!(9_223_372_036_854_775_808_u64),
        )
        .unwrap_err()
        .to_string();
    assert!(refused.contains("byte_size"), "{refused}");
    query(&g, EVENT)
        .filter(&["starts_at"], FilterOp::Gt, json!("2026-12-03T10:00:00Z"))
        .unwrap();
}

/// A filter on a start time keeps the same events in the graph as `EntityQuery::matches` keeps
/// among the written values: both compare instants, so an offset or a fraction does not reorder
/// them.
#[test]
fn a_time_filter_keeps_the_same_events_in_the_graph_as_in_matches() {
    let g = open();
    let starts = [
        ("e1", "2026-11-21T10:00:00Z"),
        ("e2", "2026-11-21T12:00:00+02:00"),
        ("e3", "2026-11-21T09:30:00-01:00"),
        ("e4", "2026-11-21T10:00:00.5Z"),
        ("e5", "2026-11-21 09:59:59"),
    ];
    let mut values = Vec::new();
    for (second, (id, starts_at)) in (1..).zip(starts) {
        let value = json!({ "title": id, "starts_at": starts_at });
        g.write(
            CALENDAR,
            KeyWrite::new(GINGER, id)
                .node(Node::new(id, EVENT, value.clone(), "alice", at(second)).about(ginger())),
        )
        .expect("the test's arrangement holds");
        values.push((id, value));
    }
    let handle = g.handle([GINGER]);
    for target in [
        "2026-11-21T10:00:00Z",
        "2026-11-21T11:00:00+01:00",
        "2026-11-21T10:30:00Z",
    ] {
        for op in [
            FilterOp::Eq,
            FilterOp::Gt,
            FilterOp::Gte,
            FilterOp::Lt,
            FilterOp::Lte,
        ] {
            let q = query(&g, EVENT)
                .filter(&["starts_at"], op, json!(target))
                .expect("the test's arrangement holds");
            let mut in_graph: Vec<String> = handle
                .find(&Find {
                    query: Some(&q),
                    ..Find::default()
                })
                .expect("the find answers")
                .into_iter()
                .map(|node| node.name)
                .collect();
            in_graph.sort();
            let in_matches: Vec<String> = values
                .iter()
                .filter(|(_, value)| q.matches(value))
                .map(|(id, _)| (*id).to_owned())
                .collect();
            assert_eq!(in_graph, in_matches, "{op:?} {target}");
        }
    }
}
