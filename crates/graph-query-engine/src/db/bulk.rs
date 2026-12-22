//! A bulk load: its rows, its `COPY` statements, and the `PendingLoad` row that marks it until it
//! finishes.

use lbug::Connection;

use crate::storage::Staging;

use super::csv::copy;
use super::faults::Faults;
use super::plan::{LinkPlan, Plan};
use super::schema::{key_id, zone, SEP};
use super::write::ValueStatements;
use super::{col, in_transaction, no_params, run, s, text};

/// A key as its row is written: where it is, and what it holds.
#[derive(Clone, Copy)]
pub(crate) struct BulkKey<'a> {
    pub(crate) partition: &'a str,
    pub(crate) kind: &'a str,
    pub(crate) record_key: &'a str,
    /// `None` for a key holding less than its write, so catch-up writes it again.
    pub(crate) revision: Option<&'a str>,
    pub(crate) fingerprint: &'a str,
}

/// Every row of a bulk load, worked out before anything is written.
pub(crate) struct BulkRows {
    pub(super) nodes: Vec<Vec<String>>,
    pub(super) links: Vec<Vec<String>>,
    pub(super) keys: Vec<Vec<String>>,
    pub(super) has_value: Vec<Vec<String>>,
    pub(super) value_type: Vec<Vec<String>>,
    pub(super) members: Vec<Vec<String>>,
    pub(super) items: Vec<Vec<String>>,
}

/// The rows of a bulk load of `plans`, `links` and `keys`.
#[allow(clippy::too_many_lines)] // every table's rows, worked out in one pass over the plans
pub(crate) fn bulk_rows(plans: &[Plan<'_>], links: &[LinkPlan], keys: &[BulkKey<'_>]) -> BulkRows {
    let mut out = BulkRows {
        nodes: Vec::new(),
        links: Vec::new(),
        keys: Vec::new(),
        has_value: Vec::new(),
        value_type: Vec::new(),
        members: Vec::new(),
        items: Vec::new(),
    };
    for plan in plans {
        let (n, partition) = (plan.node, plan.partition);
        out.nodes.push(vec![
            plan.node_key.clone(),
            partition.to_owned(),
            plan.kind.to_owned(),
            plan.zone.clone(),
            plan.record_key.to_owned(),
            n.node_id.clone(),
            n.name.clone(),
            n.author.clone(),
            n.at.clone(),
            n.device.clone().unwrap_or_default(),
            n.label.clone().unwrap_or_default(),
            n.about_key.clone().unwrap_or_default(),
        ]);
        out.has_value
            .push(vec![plan.node_key.clone(), plan.root.clone()]);
        out.value_type
            .push(vec![plan.root.clone(), n.type_id.clone()]);
        for m in &plan.members {
            out.members.push(vec![
                m.from.clone(),
                m.to.clone(),
                format!("{}->{}", m.from, m.to),
                m.field_id.clone(),
                m.member_key.clone(),
                m.ordinal.to_string(),
            ]);
        }
        for i in &plan.items {
            out.items.push(vec![
                i.from.clone(),
                i.to.clone(),
                format!("{}[{}]->{}", i.from, i.index, i.to),
                i.index.to_string(),
            ]);
        }
    }
    out.links = links
        .iter()
        .map(|l| {
            vec![
                l.link_key.clone(),
                l.partition.clone(),
                l.zone.clone(),
                l.record_key.clone(),
                l.from_key.clone(),
                l.name.clone(),
                l.to_key.clone(),
                l.to_type.clone(),
            ]
        })
        .collect();
    out.keys = keys
        .iter()
        .map(|k| {
            let zone = zone(k.partition, k.kind);
            vec![
                key_id(&zone, k.record_key),
                k.partition.to_owned(),
                zone,
                k.kind.to_owned(),
                k.record_key.to_owned(),
                k.revision.unwrap_or_default().to_owned(),
                k.fingerprint.to_owned(),
            ]
        })
        .collect();
    out
}

/// Load `rows`: node tables by `COPY`, value nodes by prepared `CREATE` in one transaction, edge
/// tables by `COPY`. Each `COPY` commits on its own, so a load that does not finish is taken out
/// by its caller, through the zones it wrote.
#[allow(clippy::too_many_lines)] // one bulk load, table by table, each before the edges that need it
pub(crate) fn bulk_copy(
    conn: &Connection<'_>,
    dir: &Staging,
    rows: &BulkRows,
    plans: &[Plan<'_>],
    faults: Faults,
) -> Result<(), String> {
    let copy = |table: &str, header: &[&str], rows: &[Vec<String>]| {
        faults.before_copy(table)?;
        copy(conn, dir, table, header, rows)
    };
    copy(
        "Node",
        &[
            "node_key",
            "partition_id",
            "kind",
            "zone",
            "record_key",
            "node_id",
            "name",
            "issued_by",
            "issued_at",
            "issued_on",
            "label",
            "about_key",
        ],
        &rows.nodes,
    )?;
    copy(
        "Link",
        &[
            "link_key",
            "partition_id",
            "zone",
            "record_key",
            "from_key",
            "name",
            "to_key",
            "to_type",
        ],
        &rows.links,
    )?;
    let mut values = ValueStatements::prepare(conn)?;
    in_transaction(conn, |conn| {
        for plan in plans {
            for row in &plan.values {
                values.insert(conn, plan, row)?;
            }
        }
        Ok(())
    })?;
    copy("NODE_HAS_VALUE", &["from", "to"], &rows.has_value)?;
    copy("VALUE_HAS_TYPE", &["from", "to"], &rows.value_type)?;
    copy(
        "VALUE_HAS_OBJECT_MEMBER",
        &[
            "from",
            "to",
            "containment_id",
            "field_id",
            "member_key",
            "ordinal",
        ],
        &rows.members,
    )?;
    copy(
        "VALUE_HAS_LIST_ITEM",
        &["from", "to", "containment_id", "index"],
        &rows.items,
    )?;
    // Last: a zone with key rows is no longer one that holds nothing yet.
    copy(
        "KeyRow",
        &[
            "key_id",
            "partition_id",
            "zone",
            "kind",
            "record_key",
            "revision",
            "fingerprint",
        ],
        &rows.keys,
    )?;
    Ok(())
}

/// A bulk load in progress, kept until it finishes: one found when the graph opens did not.
pub(crate) fn mark_pending(
    conn: &Connection<'_>,
    id: &str,
    zones: &[String],
) -> Result<(), String> {
    run(
        conn,
        "CREATE (:PendingLoad {id: $id, zones: $zones});",
        vec![("id", s(id)), ("zones", s(&zones.join(&SEP.to_string())))],
    )?;
    Ok(())
}

pub(crate) fn unmark_pending(conn: &Connection<'_>, id: &str) -> Result<(), String> {
    run(
        conn,
        "MATCH (p:PendingLoad) WHERE p.id = $id DELETE p;",
        vec![("id", s(id))],
    )?;
    Ok(())
}

/// A bulk load that did not finish: the zones it wrote.
pub(crate) struct Pending {
    pub(crate) id: String,
    pub(crate) zones: Vec<String>,
}

/// The bulk loads that did not finish.
pub(crate) fn pending(conn: &Connection<'_>) -> Result<Vec<Pending>, String> {
    let split = |text: String| -> Vec<String> {
        if text.is_empty() {
            Vec::new()
        } else {
            text.split(SEP).map(str::to_owned).collect()
        }
    };
    Ok(run(
        conn,
        "MATCH (p:PendingLoad) RETURN p.id, p.zones;",
        no_params(),
    )?
    .iter()
    .map(|r| Pending {
        id: text(col(r, 0)),
        zones: split(text(col(r, 1))),
    })
    .collect())
}
