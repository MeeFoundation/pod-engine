//! The graph on `LadybugDB`: its schema, the Cypher behind a [`crate::Handle`]'s reads, and the
//! statements a write is made of. Spec: the queries and materialization-interface capabilities of
//! pod-docs' `graph-query-engine`.

mod bulk;
mod cleanup;
mod csv;
mod faults;
mod keys;
mod plan;
mod read;
mod registry;
mod schema;
mod write;

use std::collections::HashMap;
use std::sync::LazyLock;

use lbug::{Connection, LogicalType, PreparedStatement, Value as Lv};
use time::macros::format_description;
use time::{OffsetDateTime, UtcOffset};

use crate::shape::{ShapeNode, TypeId};

pub(crate) use bulk::{
    bulk_copy, bulk_rows, mark_pending, pending, unmark_pending, BulkKey, Pending,
};
pub(crate) use cleanup::{clear_partition, clear_zone, remove_key, zones_of};
pub(crate) use faults::Faults;
pub(crate) use keys::{held_ids, held_keys, set_revision};
pub(crate) use plan::{link_rows, plan_key, KeyRows, LinkRow, NodeRow};
pub(crate) use read::{
    count, entity_types, get_type_by_name, present_types, related_keys, select, subject_types,
    subjects, Scope,
};
pub(crate) use registry::{generalizations, get_type, load_registry, shape_for};
pub(crate) use schema::{key_id, node_key, zone, SCHEMA_DDL, SCHEMA_VERSION};
pub(crate) use write::{refused, write_key};

/// How deep a value tree is walked when it is read back. The registry's
/// deepest type is a few levels; this only stops a malformed graph.
const MAX_DEPTH: usize = 32;

/// UTC to the microsecond, `2026-11-21T10:00:00.000000Z`: one width, so
/// that `issued_at` orders as text the way it orders as time.
pub(crate) fn rfc3339(at: &OffsetDateTime) -> String {
    at.to_offset(UtcOffset::UTC)
        .format(format_description!(
            "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:6]Z"
        ))
        .unwrap_or_else(|_| at.to_string())
}

/// UTC with the fractional digits it needs, in threes: `2026-11-21T10:00:00Z`,
/// `2026-11-21T10:00:00.250Z`.
fn time_as_read(at: &OffsetDateTime) -> String {
    let at = at.to_offset(UtcOffset::UTC);
    let nanos = at.nanosecond();
    let fraction = if nanos == 0 {
        String::new()
    } else if nanos.is_multiple_of(1_000_000) {
        format!(".{:03}", nanos / 1_000_000)
    } else if nanos.is_multiple_of(1_000) {
        format!(".{:06}", nanos / 1_000)
    } else {
        format!(".{nanos:09}")
    };
    at.format(format_description!(
        "[year]-[month]-[day]T[hour]:[minute]:[second]"
    ))
    .map_or_else(|_| at.to_string(), |whole| format!("{whole}{fraction}Z"))
}

#[allow(clippy::needless_pass_by_value)] // the shape `map_err` hands an error over in
pub(crate) fn db_err(e: lbug::Error) -> String {
    e.to_string()
}

/// What is read from the registry once and kept: shapes, and each type's generalizations.
#[derive(Default)]
pub(crate) struct Cache {
    pub(crate) shapes: HashMap<TypeId, ShapeNode>,
    generalizations: HashMap<String, Vec<String>>,
}

impl Cache {
    /// Whether `type_id` is `ancestor` or extends it. A failed read is not cached.
    pub(crate) fn is_a(
        &mut self,
        conn: &Connection<'_>,
        type_id: &str,
        ancestor: &str,
    ) -> Result<bool, String> {
        if type_id == ancestor {
            return Ok(true);
        }
        if !self.generalizations.contains_key(type_id) {
            let found = generalizations(conn, type_id)?;
            self.generalizations.insert(type_id.to_owned(), found);
        }
        Ok(self
            .generalizations
            .get(type_id)
            .is_some_and(|general| general.iter().any(|t| t == ancestor)))
    }
}

fn opt(value: Option<&str>) -> Lv {
    value.map_or(Lv::Null(LogicalType::String), s)
}

/// Read where a column is missing: no value.
static NULL: LazyLock<Lv> = LazyLock::new(|| Lv::Null(LogicalType::Any));

/// Column `i` of a result row, or no value where the row has none.
pub(crate) fn col(row: &[Lv], i: usize) -> &Lv {
    row.get(i).unwrap_or(&NULL)
}

pub(crate) fn text(value: &Lv) -> String {
    optional_text(value).unwrap_or_default()
}

pub(crate) fn optional_text(value: &Lv) -> Option<String> {
    match value {
        Lv::Null(_) => None,
        Lv::String(s) if s.is_empty() => None,
        Lv::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

pub(crate) fn int(value: &Lv) -> i64 {
    match value {
        Lv::Int64(i) => *i,
        Lv::Int32(i) => (*i).into(),
        Lv::UInt64(i) => i64::try_from(*i).unwrap_or(i64::MAX),
        _ => 0,
    }
}

fn boolean(value: &Lv) -> bool {
    matches!(value, Lv::Bool(true))
}

pub(crate) fn list(items: &[String]) -> Lv {
    Lv::List(LogicalType::String, items.iter().map(|p| s(p)).collect())
}

pub(crate) fn s(value: &str) -> Lv {
    Lv::String(value.to_owned())
}

pub(crate) fn no_params() -> Vec<(&'static str, Lv)> {
    Vec::new()
}

pub(crate) fn run(
    conn: &Connection<'_>,
    cypher: &str,
    params: Vec<(impl AsRef<str>, Lv)>,
) -> Result<Vec<Vec<Lv>>, String> {
    let mut statement = conn
        .prepare(cypher)
        .map_err(|e| format!("{e} — in: {cypher}"))?;
    let params: Vec<(String, Lv)> = params
        .into_iter()
        .map(|(k, v)| (k.as_ref().to_owned(), v))
        .collect();
    let borrowed: Vec<(&str, Lv)> = params
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();
    let result = conn.execute(&mut statement, borrowed).map_err(db_err)?;
    result.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

fn exec(
    conn: &Connection<'_>,
    statement: &mut PreparedStatement,
    params: Vec<(&str, Lv)>,
) -> Result<(), String> {
    conn.execute(statement, params).map(|_| ()).map_err(db_err)
}

/// Run `work` in one transaction: all of it, or none.
pub(crate) fn in_transaction<T>(
    conn: &Connection<'_>,
    work: impl FnOnce(&Connection<'_>) -> Result<T, String>,
) -> Result<T, String> {
    conn.query("BEGIN TRANSACTION;").map_err(db_err)?;
    match work(conn) {
        Ok(out) => {
            conn.query("COMMIT;").map_err(db_err)?;
            Ok(out)
        }
        Err(e) => {
            let _ = conn.query("ROLLBACK;");
            Err(e)
        }
    }
}
