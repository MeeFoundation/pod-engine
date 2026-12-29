//! Info in a real pod: claims made by one member, read by another from their own graph.

mod common;

use std::sync::Arc;

use anyhow::{ensure, Result};
use common::{Interrupted, PodRecords, TwoMembers};
use graph_query_engine::materialize::KeyWrite;
use graph_query_engine::{EntityQuery, Graph, GraphError, Ontology};
use pod_tools::info::{
    self, ClaimRecord, Form, Info, InfoError, Input, NewClaim, SubjectRecord, Types, FORMAT,
};
use pod_tools::PdnId;
use pod_tools::{RecordKind, Records as _};
use serde_json::{json, Value};
use test_utils::eventually;

/// The engine's own test registry: a mee-shaped ontology with pets' medication records.
const REGISTRY: &str = include_str!("../../graph-query-engine/tests/fixtures/mee-registry.json");
const MEDICATION: &str = "mee:PetMedicationRecord:v1";
const SUBJECT: &str = "mee:Subject:v1";

struct Device {
    graph: Arc<Graph>,
    types: Types,
    _dir: tempfile::TempDir,
}

impl Device {
    fn new(pod: &TwoMembers, identity: PdnId) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let graph = Arc::new(Graph::open(
            dir.path(),
            &Ontology::from_registry_json(REGISTRY)?,
        )?);
        let types = Types::of(&graph, |t| t.starts_with("mee:"), SUBJECT)?;
        info::register(&graph, &types, pod.pods(identity))?;
        graph.grant(info::KIND, [pod.pod.to_string()]);
        Ok(Self {
            graph,
            types,
            _dir: dir,
        })
    }

    fn info<'a>(&'a self, records: &'a PodRecords) -> Result<Info<'a, PodRecords>> {
        Ok(Info::new(
            records,
            self.graph.client(info::KIND),
            records.pod.to_string(),
            &self.types,
        )?)
    }
}

fn medication(brand: &str) -> Value {
    json!({ "medication": [{
        "active_ingredient": ["Amoxicillin"],
        "brand_name": brand,
        "dose_form": "tablet",
        "dosage_amount": { "value": "62.5", "unit": "mg" },
        "administration": { "frequency": "twice a day", "start_date": "2026-10-01", "end_date": "2026-11-14" }
    }]})
}

/// A claim record as another app's Info would place it, under an id it chose.
fn stored(claim_id: &str, brand: &str, at: u64) -> Result<Vec<u8>> {
    let stored = ClaimRecord {
        format: FORMAT.to_owned(),
        claim_id: claim_id.to_owned(),
        subject: SubjectRecord {
            subject_id: "ginger".to_owned(),
            display_name: "Ginger".to_owned(),
            type_id: SUBJECT.to_owned(),
        },
        type_id: MEDICATION.to_owned(),
        value: medication(brand),
        at,
        device: None,
    };
    Ok(stored.encode()?)
}

fn claim(subject: info::Subject, brand: &str, at: u64) -> NewClaim {
    NewClaim {
        claim_id: None,
        subject,
        type_id: MEDICATION.to_owned(),
        value: medication(brand),
        at,
        device: Some("phone".to_owned()),
    }
}

/// A claim one member makes is read by the other from their own graph once it arrives; a
/// second claim on the picked subject is about the same subject.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_one_member_makes_is_read_by_the_other() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let (alices_records, bobs_records) = (pod.records(pod.owner), pod.records(pod.member));
    let (alices, bobs) = (
        Device::new(&pod, pod.owner)?,
        Device::new(&pod, pod.member)?,
    );
    let (alice, bob) = (alices.info(&alices_records)?, bobs.info(&bobs_records)?);

    let ginger = alice.subject_for("Ginger", None)?;
    let made = alice.make(claim(ginger.clone(), "Clavamox", 1_000)).await?;
    assert_eq!(made.issued_by, pod.owner.to_string());
    assert_eq!(made.subject, ginger);

    let arrived = eventually(|| async {
        bob.catch_up().await?;
        Ok(!bob.get(&made.claim_id)?.is_empty())
    })
    .await?;
    ensure!(arrived, "Bob never read Alice's claim");
    let found = bob.find(None, Some("ginger"))?;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].value, made.value);
    assert_eq!(found[0].issued_by, pod.owner.to_string());

    let same = bob.subject_for(&ginger.subject_id, None)?;
    assert_eq!(same, ginger);
    bob.make(claim(same, "Amoxil", 2_000)).await?;
    let both = eventually(|| async {
        alice.catch_up().await?;
        Ok(alice.subjects()?.first().map(|s| s.claims) == Some(2))
    })
    .await?;
    ensure!(both, "Alice never read Bob's claim about Ginger");
    let query = EntityQuery::new(alice.shape(MEDICATION)?).filter(
        &["medication", "brand_name"],
        graph_query_engine::FilterOp::Eq,
        json!("Amoxil"),
    )?;
    let amoxil = alice.find(Some(&query), None)?;
    assert_eq!(amoxil.len(), 1);
    assert_eq!(amoxil[0].issued_by, pod.member.to_string());
    Ok(())
}

/// A name typed without a pick reaches the writer's own subject of that name and never
/// another member's, also after the writer picked the other's.
#[tokio::test(flavor = "multi_thread")]
async fn a_typed_name_takes_only_the_writers_own_subject() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let (alices_records, bobs_records) = (pod.records(pod.owner), pod.records(pod.member));
    let (alices, bobs) = (
        Device::new(&pod, pod.owner)?,
        Device::new(&pod, pod.member)?,
    );
    let (alice, bob) = (alices.info(&alices_records)?, bobs.info(&bobs_records)?);

    let alices_ginger = alice.subject_for("Ginger", None)?;
    let made = alice
        .make(claim(alices_ginger.clone(), "Clavamox", 1_000))
        .await?;
    let arrived = eventually(|| async {
        bob.catch_up().await?;
        Ok(!bob.get(&made.claim_id)?.is_empty())
    })
    .await?;
    ensure!(arrived, "Bob never read Alice's claim");

    let bobs_ginger = bob.subject_for("  ginger ", None)?;
    assert_ne!(bobs_ginger.subject_id, alices_ginger.subject_id);
    bob.make(claim(alices_ginger.clone(), "Synulox", 2_000))
        .await?;
    bob.make(claim(bobs_ginger.clone(), "Amoxil", 3_000))
        .await?;
    assert_eq!(
        bob.subject_for("GINGER", None)?.subject_id,
        bobs_ginger.subject_id
    );

    let both = eventually(|| async {
        alice.catch_up().await?;
        Ok(alice.subjects()?.len() == 2)
    })
    .await?;
    ensure!(both, "Alice never read Bob's Ginger");
    assert_eq!(alice.subject_for("ginger", None)?, alices_ginger);
    assert_eq!(alice.find(None, Some("Ginger"))?.len(), 3);
    Ok(())
}

/// A claim is refused, and nothing is placed, for a value that does not fit its type, a type
/// Info does not carry, or an id already taken.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_that_does_not_fit_is_refused_and_nothing_is_placed() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let alice = device.info(&records)?;
    let ginger = alice.subject_for("Ginger", None)?;
    let held = records.list().await?.len();

    let mut misfit = claim(ginger.clone(), "Clavamox", 1);
    misfit.value = json!({ "medication": "not a list of medications" });
    let mut untyped = claim(ginger.clone(), "Clavamox", 1);
    untyped.type_id = SUBJECT.to_owned();
    for refused in [misfit, untyped] {
        assert!(matches!(
            alice.make(refused).await,
            Err(InfoError::Refused(_))
        ));
    }
    assert_eq!(records.list().await?.len(), held);

    let mut first = claim(ginger.clone(), "Clavamox", 1);
    first.claim_id = Some("c-7f3a".to_owned());
    alice.make(first.clone()).await?;
    assert!(matches!(
        alice.make(first).await,
        Err(InfoError::Refused(_))
    ));
    assert_eq!(records.list().await?.len(), held + 1);
    Ok(())
}

/// A claim record of another format in the pod is left alone: Info reads no meaning into it
/// and reflects nothing of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_of_another_format_is_left_alone() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let alice = device.info(&records)?;
    records
        .place(
            RecordKind::Claim,
            br#"{"at":1761670000000,"key":"site","value":"x"}"#,
        )
        .await?;
    alice.catch_up().await?;
    assert_eq!(alice.find(None, None)?.len(), 0);
    assert_eq!(alice.subjects()?.len(), 0);
    Ok(())
}

/// A form is its type's shape laid out for a person, and a filled form reads back as a value
/// the type takes, blanks dropped.
#[tokio::test(flavor = "multi_thread")]
async fn a_filled_form_makes_a_claim() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let alice = device.info(&records)?;
    let form: Form = alice.form("PetMedicationRecord")?;
    assert_eq!(form.type_id, MEDICATION);
    let medication = form.fields.iter().find(|f| f.key == "medication").unwrap();
    assert!(medication.many && medication.input == Input::Group);

    let shape = alice.shape(MEDICATION)?;
    let filled = json!({ "medication": [{
        "brand_name": "Clavamox",
        "active_ingredient": ["Amoxicillin", ""],
        "dose_form": " tablet ",
        "dosage_amount": { "value": "62.5", "unit": "mg" },
        "administration": { "frequency": "twice a day", "start_date": "2026-10-01", "end_date": "" }
    }]});
    let value = info::value_from_inputs(&shape, &filled).map_err(anyhow::Error::msg)?;
    assert_eq!(
        value["medication"][0]["active_ingredient"],
        json!(["Amoxicillin"])
    );
    assert_eq!(value["medication"][0]["dose_form"], "tablet");
    assert!(value["medication"][0]["administration"]
        .get("end_date")
        .is_none());
    let ginger = alice.subject_for("Ginger", None)?;
    let mut made = claim(ginger, "", 1);
    made.value = value;
    alice.make(made).await?;
    Ok(())
}

fn subject(id: &str, label: &str) -> graph_query_engine::SubjectView {
    graph_query_engine::SubjectView {
        subject_id: format!("node-{id}"),
        kind: info::SUBJECTS_KIND.to_owned(),
        key: id.to_owned(),
        name: id.to_owned(),
        label: Some(label.to_owned()),
        type_id: SUBJECT.to_owned(),
        partition: "p".to_owned(),
        claims: 1,
        types: Vec::new(),
    }
}

/// A subject is found by its id, or by its name with case and spacing ignored, and where no
/// name matches, by a name of three characters or more that contains the other or is contained
/// in it.
#[test]
fn a_subject_is_found_by_the_name_a_person_says() {
    let held = [subject("s1", "Ginger the cat"), subject("s2", "Pepper")];
    assert_eq!(info::subjects_about(&held, "s2"), ["node-s2"]);
    assert_eq!(info::subjects_about(&held, "  ginger THE cat"), ["node-s1"]);
    assert_eq!(info::subjects_about(&held, "Ginger"), ["node-s1"]);
    assert_eq!(info::subjects_about(&held, "Gi"), Vec::<String>::new());
    assert_eq!(info::subjects_about(&held, "Saffron"), Vec::<String>::new());
}

/// A claim over the bound that reaches the pod by another way than `make`, as a modified app
/// would write it, is left out of the graph and reported; the claims beside it are read.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_over_the_bound_is_left_out_of_the_graph() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let big = "a".repeat(info::MAX_VALUE);
    for (id, brand) in [("small", "Clavamox"), ("big", big.as_str())] {
        let stored = ClaimRecord {
            format: FORMAT.to_owned(),
            claim_id: id.to_owned(),
            subject: SubjectRecord {
                subject_id: "ginger".to_owned(),
                display_name: "Ginger".to_owned(),
                type_id: SUBJECT.to_owned(),
            },
            type_id: MEDICATION.to_owned(),
            value: medication(brand),
            at: 1,
            device: None,
        };
        records.place(RecordKind::Claim, &stored.encode()?).await?;
    }
    let alice = device.info(&records)?;
    let report = alice.catch_up().await?;
    assert_eq!(report.left_out.len(), 1, "{report:?}");
    assert_eq!(alice.find(None, None)?.len(), 1);
    assert_eq!(alice.get("big")?, []);
    Ok(())
}

/// A claim made while a catch-up is reading the records stays in the graph, with its subject.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_made_during_a_catch_up_stays_in_the_graph() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let alice = device.info(&records)?;
    let ginger = alice.subject_for("Ginger", None)?;
    alice.make(claim(ginger, "Clavamox", 1)).await?;

    let (graph, types) = (Arc::clone(&device.graph), device.types.clone());
    let making = pod.records(pod.owner);
    let interrupted = Interrupted::new(
        pod.records(pod.owner),
        Box::pin(async move {
            let client = graph.client(info::KIND);
            let info =
                Info::new(&making, client, making.pod.to_string(), &types).expect("info opens");
            let pepper = info.subject_for("Pepper", None).expect("a subject");
            info.make(claim(pepper, "Amoxil", 2))
                .await
                .expect("the claim is made");
        }),
    );
    let catching_up = Info::new(
        &interrupted,
        device.graph.client(info::KIND),
        pod.pod.to_string(),
        &device.types,
    )?;
    catching_up.catch_up().await?;
    ensure!(interrupted.happened(), "no claim was made during the read");
    assert_eq!(catching_up.find(None, None)?.len(), 2);
    assert_eq!(catching_up.subjects()?.len(), 2);
    Ok(())
}

/// A claim whose subject names a type that is no subject type gets a subject of the default
/// subject type.
#[tokio::test(flavor = "multi_thread")]
async fn a_subject_of_no_subject_type_takes_the_default() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let stored = ClaimRecord {
        format: FORMAT.to_owned(),
        claim_id: "c1".to_owned(),
        subject: SubjectRecord {
            subject_id: "ginger".to_owned(),
            display_name: "Ginger".to_owned(),
            type_id: MEDICATION.to_owned(),
        },
        type_id: MEDICATION.to_owned(),
        value: medication("Clavamox"),
        at: 1,
        device: None,
    };
    records.place(RecordKind::Claim, &stored.encode()?).await?;
    let alice = device.info(&records)?;
    alice.catch_up().await?;
    let found = alice.get("c1")?;
    assert_eq!(found[0].subject.type_id, SUBJECT);
    Ok(())
}

/// Keys of a claim and of a subject no record stands for are taken out by a catch-up, and the
/// pod's claim and subject stay.
#[tokio::test(flavor = "multi_thread")]
async fn keys_no_claim_record_stands_for_are_taken_out() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    let alice = device.info(&records)?;
    let ginger = alice.subject_for("Ginger", None)?;
    alice.make(claim(ginger, "Clavamox", 1)).await?;
    let subjects = format!("{}:subjects", info::KIND);
    for zone in [info::KIND, subjects.as_str()] {
        device.graph.write(
            zone,
            KeyWrite::new(records.pod.to_string(), "gone").revision("1"),
        )?;
    }
    alice.catch_up().await?;
    let client = device.graph.client(info::KIND);
    for zone in [info::KIND, subjects.as_str()] {
        let held = client.keys(zone, &records.pod.to_string())?;
        assert_eq!(held.len(), 1, "{zone}");
        assert!(held.iter().all(|k| k.key != "gone"), "{zone}");
    }
    Ok(())
}

/// Of the records one member places under one claim id, the one with the earliest time stands,
/// whichever was placed first: a claim is not updated.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_record_of_one_claim_id_stands() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let records = pod.records(pod.owner);
    let device = Device::new(&pod, pod.owner)?;
    for (brand, at) in [("Amoxil", 2), ("Clavamox", 1), ("Synulox", 3)] {
        records
            .place(RecordKind::Claim, &stored("c1", brand, at)?)
            .await?;
    }
    let alice = device.info(&records)?;
    alice.catch_up().await?;
    let found = alice.get("c1")?;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].value, medication("Clavamox"));
    Ok(())
}

/// A claim another member places under the same id stands beside the first member's and takes
/// nothing from it, whatever its time.
#[tokio::test(flavor = "multi_thread")]
async fn another_members_claim_under_the_same_id_displaces_nothing() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let (alices_records, bobs_records) = (pod.records(pod.owner), pod.records(pod.member));
    let device = Device::new(&pod, pod.owner)?;
    alices_records
        .place(RecordKind::Claim, &stored("c1", "Clavamox", 2)?)
        .await?;
    for at in [1, 3] {
        bobs_records
            .place(RecordKind::Claim, &stored("c1", "Amoxil", at)?)
            .await?;
    }
    let alice = device.info(&alices_records)?;
    let arrived = eventually(|| async {
        alice.catch_up().await?;
        Ok(alice.get("c1")?.len() == 2)
    })
    .await?;
    ensure!(arrived, "both members' claims never stood");
    let held: Vec<(String, Value)> = alice
        .get("c1")?
        .into_iter()
        .map(|c| (c.issued_by, c.value))
        .collect();
    assert!(held.contains(&(pod.owner.to_string(), medication("Clavamox"))));
    assert!(held.contains(&(pod.member.to_string(), medication("Amoxil"))));
    Ok(())
}

/// An app that names other types for Info registers another version of it, so the host sees
/// one it can take over.
#[tokio::test(flavor = "multi_thread")]
async fn other_types_register_another_version_of_info() -> Result<()> {
    let pod = TwoMembers::new().await?;
    let device = Device::new(&pod, pod.owner)?;
    let mut fewer = device.types.clone();
    fewer.claims.pop();
    let refused = info::register(&device.graph, &fewer, pod.pods(pod.owner));
    let Err(GraphError::Registered { kind, version }) = refused else {
        anyhow::bail!("another type list registered over the first");
    };
    device.graph.clear_and_unregister(&kind)?;
    info::register(&device.graph, &fewer, pod.pods(pod.owner))?;
    let now: Vec<String> = device
        .graph
        .ontologies()
        .into_iter()
        .filter(|o| o.kind == info::KIND)
        .map(|o| o.version)
        .collect();
    assert_eq!(now.len(), 1);
    assert_ne!(now, [version]);
    Ok(())
}
