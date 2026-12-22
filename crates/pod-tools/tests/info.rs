//! Info in a real pod: claims made by one member, read by another from their own graph.

mod common;

use std::sync::Arc;

use anyhow::{ensure, Result};
use common::{PodRecords, TwoMembers};
use graph_query_engine::{EntityQuery, Graph, Ontology};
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

/// A claim one member makes is read by the other from their own graph once it arrives, about
/// the same subject; a second claim about that subject by name is about the same subject.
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
        Ok(bob.get(&made.claim_id)?.is_some())
    })
    .await?;
    ensure!(arrived, "Bob never read Alice's claim");
    let found = bob.find(None, Some("ginger"))?;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].value, made.value);
    assert_eq!(found[0].issued_by, pod.owner.to_string());

    let same = bob.subject_for("  ginger ", None)?;
    assert_eq!(same.subject_id, ginger.subject_id);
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
    assert!(alice.get("big")?.is_none());
    Ok(())
}
