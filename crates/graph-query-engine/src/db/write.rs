//! A key's write in one transaction, and what `LadybugDB` refuses of it tried alone.

use std::collections::BTreeMap;

use lbug::{Connection, PreparedStatement, Value as Lv};

use super::bulk::BulkKey;
use super::cleanup::remove_key;
use super::faults::Faults;
use super::plan::{LinkPlan, Payload, Plan, ValueRow};
use super::schema::{key_id, zone};
use super::{db_err, exec, opt, run, s};

/// The statements a key is written with.
pub(super) struct Statements {
    pub(super) node: PreparedStatement,
    pub(super) node_value: PreparedStatement,
    pub(super) value_type: PreparedStatement,
    pub(super) member: PreparedStatement,
    pub(super) item: PreparedStatement,
    pub(super) link: PreparedStatement,
}

impl Statements {
    fn prepare(conn: &Connection<'_>) -> Result<Self, String> {
        let p = |q: &str| conn.prepare(q).map_err(|e| format!("{e} — in: {q}"));
        Ok(Self {
            node: p(
                "CREATE (:Node {node_key: $key, partition_id: $partition, kind: $kind, zone: $zone, record_key: $record, node_id: $id, name: $name, issued_by: $by, issued_at: $at, issued_on: $device, label: $label, about_key: $about});",
            )?,
            node_value: p(
                "MATCH (c:Node), (v:ValueNode) WHERE c.node_key = $from AND v.value_id = $to CREATE (c)-[:NODE_HAS_VALUE]->(v);",
            )?,
            value_type: p(
                "MATCH (v:ValueNode), (t:TypeDef) WHERE v.value_id = $from AND t.type_id = $to CREATE (v)-[:VALUE_HAS_TYPE]->(t);",
            )?,
            member: p(
                "MATCH (a:ValueNode), (b:ValueNode) WHERE a.value_id = $from AND b.value_id = $to
                 CREATE (a)-[:VALUE_HAS_OBJECT_MEMBER {containment_id: $cid, field_id: $field, member_key: $key, ordinal: $ordinal}]->(b);",
            )?,
            item: p(
                "MATCH (a:ValueNode), (b:ValueNode) WHERE a.value_id = $from AND b.value_id = $to
                 CREATE (a)-[:VALUE_HAS_LIST_ITEM {containment_id: $cid, `index`: $item}]->(b);",
            )?,
            link: p(
                "CREATE (:Link {link_key: $key, partition_id: $partition, zone: $zone, record_key: $record, from_key: $from, name: $name, to_key: $to, to_type: $to_type});",
            )?,
        })
    }
}

/// Value nodes, one prepared `CREATE` per union arm, since a `UNION`
/// column cannot be `COPY`d.
pub(super) struct ValueStatements {
    pub(super) none: PreparedStatement,
    pub(super) string: PreparedStatement,
    pub(super) boolean: PreparedStatement,
    pub(super) int: PreparedStatement,
    pub(super) float: PreparedStatement,
    pub(super) decimal: PreparedStatement,
    pub(super) date: PreparedStatement,
    pub(super) timestamp: PreparedStatement,
    pub(super) reference: PreparedStatement,
}

impl ValueStatements {
    pub(super) fn prepare(conn: &Connection<'_>) -> Result<Self, String> {
        let p = |arm: &str| {
            let value = if arm.is_empty() {
                "NULL".to_owned()
            } else {
                format!("union_value({arm})")
            };
            let q = format!(
                "CREATE (:ValueNode {{value_id: $id, partition_id: $partition, zone: $zone, record_key: $record, representation_kind: $kind, value: {value}}});"
            );
            conn.prepare(&q).map_err(|e| format!("{e} — in: {q}"))
        };
        Ok(Self {
            none: p("")?,
            string: p("string_value := $v")?,
            boolean: p("bool_value := $v")?,
            int: p("int_value := $v")?,
            float: p("float_value := $v")?,
            decimal: p("decimal_value := CAST($v AS DECIMAL(38, 10))")?,
            date: p("date_value := $v")?,
            timestamp: p("timestamp_value := $v")?,
            reference: p("ref_subject_id := $v")?,
        })
    }

    pub(super) fn insert(
        &mut self,
        conn: &Connection<'_>,
        plan: &Plan<'_>,
        row: &ValueRow,
    ) -> Result<(), String> {
        let mut params = vec![
            ("id", s(&row.value_id)),
            ("partition", s(plan.partition)),
            ("zone", s(&plan.zone)),
            ("record", s(plan.record_key)),
            ("kind", s(row.kind)),
        ];
        let statement = match &row.payload {
            Payload::None => &mut self.none,
            Payload::String(v) => {
                params.push(("v", s(v)));
                &mut self.string
            }
            Payload::Bool(b) => {
                params.push(("v", Lv::Bool(*b)));
                &mut self.boolean
            }
            Payload::Int(i) => {
                params.push(("v", Lv::Int64(*i)));
                &mut self.int
            }
            Payload::Float(f) => {
                params.push(("v", Lv::Double(*f)));
                &mut self.float
            }
            Payload::Decimal(v) => {
                params.push(("v", s(v)));
                &mut self.decimal
            }
            Payload::Date(v) => {
                params.push(("v", Lv::Date(*v)));
                &mut self.date
            }
            Payload::Timestamp(v) => {
                params.push(("v", Lv::Timestamp(*v)));
                &mut self.timestamp
            }
            Payload::Reference(v) => {
                params.push(("v", s(v)));
                &mut self.reference
            }
        };
        conn.execute(statement, params).map_err(db_err)?;
        Ok(())
    }
}

/// One node: its row, its value tree and their edges, in order.
pub(super) fn append_one(
    conn: &Connection<'_>,
    st: &mut Statements,
    values: &mut ValueStatements,
    plan: &Plan<'_>,
) -> Result<(), String> {
    let (node, partition) = (plan.node, plan.partition);
    exec(
        conn,
        &mut st.node,
        vec![
            ("key", s(&plan.node_key)),
            ("partition", s(partition)),
            ("kind", s(plan.kind)),
            ("zone", s(&plan.zone)),
            ("record", s(plan.record_key)),
            ("id", s(&node.node_id)),
            ("name", s(&node.name)),
            ("by", s(&node.author)),
            ("at", s(&node.at)),
            ("device", opt(node.device.as_deref())),
            ("label", opt(node.label.as_deref())),
            ("about", opt(node.about_key.as_deref())),
        ],
    )?;
    for row in &plan.values {
        values.insert(conn, plan, row)?;
    }
    exec(
        conn,
        &mut st.node_value,
        vec![("from", s(&plan.node_key)), ("to", s(&plan.root))],
    )?;
    exec(
        conn,
        &mut st.value_type,
        vec![("from", s(&plan.root)), ("to", s(&node.type_id))],
    )?;
    for m in &plan.members {
        exec(
            conn,
            &mut st.member,
            vec![
                ("from", s(&m.from)),
                ("to", s(&m.to)),
                ("cid", s(&format!("{}->{}", m.from, m.to))),
                ("field", s(&m.field_id)),
                ("key", s(&m.member_key)),
                ("ordinal", Lv::Int64(m.ordinal)),
            ],
        )?;
    }
    for i in &plan.items {
        exec(
            conn,
            &mut st.item,
            vec![
                ("from", s(&i.from)),
                ("to", s(&i.to)),
                ("cid", s(&format!("{}[{}]->{}", i.from, i.index, i.to))),
                ("item", Lv::Int64(i.index)),
            ],
        )?;
    }
    Ok(())
}

/// Run `work` in a transaction that is rolled back whatever `work` returns: what `LadybugDB`
/// would refuse, found without writing it.
pub(super) fn rolled_back<T>(
    conn: &Connection<'_>,
    work: impl FnOnce(&Connection<'_>) -> Result<T, String>,
) -> Result<T, String> {
    conn.query("BEGIN TRANSACTION;").map_err(db_err)?;
    let out = work(conn);
    let _ = conn.query("ROLLBACK;");
    out
}

/// One key's write, in the caller's transaction: what it held is taken out, and its nodes, its
/// relations and its row go in.
pub(crate) fn write_key(
    conn: &Connection<'_>,
    key: &BulkKey<'_>,
    plans: &[Plan<'_>],
    links: &[LinkPlan],
    faults: Faults,
) -> Result<(), String> {
    let BulkKey {
        partition,
        kind,
        record_key,
        revision,
        fingerprint,
    } = *key;
    remove_key(conn, partition, kind, record_key)?;
    let mut st = Statements::prepare(conn)?;
    let mut values = ValueStatements::prepare(conn)?;
    for (n, plan) in plans.iter().enumerate() {
        append_one(conn, &mut st, &mut values, plan)
            .map_err(|e| format!("node {}: {e}", plan.node.name))?;
        if n == 0 {
            faults.after_first_node();
        }
    }
    for link in links {
        append_link(conn, &mut st, link)?;
    }
    let zone = zone(partition, kind);
    run(
        conn,
        "CREATE (:KeyRow {key_id: $id, partition_id: $partition, zone: $zone, kind: $kind, record_key: $record, revision: $revision, fingerprint: $fingerprint});",
        vec![
            ("id", s(&key_id(&zone, record_key))),
            ("partition", s(partition)),
            ("zone", s(&zone)),
            ("kind", s(kind)),
            ("record", s(record_key)),
            ("revision", opt(revision)),
            ("fingerprint", s(fingerprint)),
        ],
    )?;
    Ok(())
}

/// The nodes, and the relations from the nodes that are not, that `LadybugDB` refuses to write
/// (a date it cannot parse, a decimal out of range), each tried alone and rolled back, with why.
pub(crate) fn refused(
    conn: &Connection<'_>,
    partition: &str,
    kind: &str,
    record_key: &str,
    plans: &[Plan<'_>],
    links: &[LinkPlan],
) -> (BTreeMap<String, String>, BTreeMap<usize, String>) {
    let mut nodes = BTreeMap::new();
    for plan in plans {
        let tried = rolled_back(conn, |conn| {
            remove_key(conn, partition, kind, record_key)?;
            let mut st = Statements::prepare(conn)?;
            let mut values = ValueStatements::prepare(conn)?;
            append_one(conn, &mut st, &mut values, plan)
        });
        if let Err(reason) = tried {
            nodes.insert(plan.node.name.clone(), reason);
        }
    }
    let mut out_links = BTreeMap::new();
    for (index, link) in links.iter().enumerate() {
        let tried = rolled_back(conn, |conn| {
            remove_key(conn, partition, kind, record_key)?;
            let mut st = Statements::prepare(conn)?;
            append_link(conn, &mut st, link)
        });
        if let Err(reason) = tried {
            out_links.insert(index, reason);
        }
    }
    (nodes, out_links)
}

pub(super) fn append_link(
    conn: &Connection<'_>,
    st: &mut Statements,
    link: &LinkPlan,
) -> Result<(), String> {
    exec(
        conn,
        &mut st.link,
        vec![
            ("key", s(&link.link_key)),
            ("partition", s(&link.partition)),
            ("zone", s(&link.zone)),
            ("record", s(&link.record_key)),
            ("from", s(&link.from_key)),
            ("name", s(&link.name)),
            ("to", s(&link.to_key)),
            ("to_type", s(&link.to_type)),
        ],
    )
}
