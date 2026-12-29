//! Forms: a type's shape laid out for a person, one input per scalar field, a group per nested
//! type, a repeatable row per list; and a filled form read back as a value of the type, which a
//! claim's write then checks like any other. Spec `info`, "A form is a type's shape".

use serde::Serialize;
use serde_json::{Map, Value};

use graph_query_engine::{Cardinality, FieldInfo, Primitive, ShapeNode, TypeKind};

/// What kind of input a field wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Input {
    Text,
    Number,
    Integer,
    Date,
    DateTime,
    Checkbox,
    /// Points at a subject by name or id rather than holding a value.
    Reference,
    /// A nested type: its own fields, grouped.
    Group,
}

#[derive(Debug, Clone, Serialize)]
pub struct FormField {
    /// The member key the value is written under.
    pub key: String,
    pub label: String,
    /// What the field means, from the ontology's description of its type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    pub input: Input,
    pub required: bool,
    /// Repeatable: the field holds a list.
    pub many: bool,
    /// For a group, its own fields.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FormField>,
}

/// One type, as a form.
#[derive(Debug, Clone, Serialize)]
pub struct Form {
    pub type_id: String,
    pub type_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub fields: Vec<FormField>,
}

impl Form {
    pub fn derive(shape: &ShapeNode) -> Self {
        Self {
            type_id: shape.type_info.type_id.0.clone(),
            type_name: shape.type_info.name.clone(),
            description: shape.type_info.description.clone(),
            fields: shape.fields.iter().map(field).collect(),
        }
    }
}

fn field(info: &FieldInfo) -> FormField {
    let (input, fields) = match info.child_shape.as_deref() {
        Some(child) => (Input::Group, child.fields.iter().map(field).collect()),
        None if info.is_reference() => (Input::Reference, Vec::new()),
        None => (input_for(info.value_type.primitive), Vec::new()),
    };
    FormField {
        key: info.member_key.clone(),
        label: label(&info.member_key),
        help: info.value_type.description.clone(),
        input,
        required: info.required,
        many: info.cardinality == Cardinality::Many,
        fields,
    }
}

fn input_for(primitive: Primitive) -> Input {
    match primitive {
        Primitive::Int => Input::Integer,
        Primitive::Float | Primitive::Decimal => Input::Number,
        Primitive::Date => Input::Date,
        Primitive::Timestamp => Input::DateTime,
        Primitive::Bool => Input::Checkbox,
        Primitive::Reference => Input::Reference,
        Primitive::String => Input::Text,
    }
}

/// `active_ingredient` → "Active ingredient". The ontology's own display
/// names are source paths (`pets:hasActiveIngredient`), written for the
/// ontology and not for a person filling in a form.
pub fn label(member_key: &str) -> String {
    let spaced = member_key.replace(['_', '-'], " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Read a filled form back as a value of `shape`.
///
/// Blank inputs are dropped, so an optional field nobody filled in is
/// absent rather than an empty string; a group with nothing in it is
/// absent too, and so is a list with no filled items. A required field
/// left blank therefore arrives at validation missing, and is refused
/// there with its name.
pub fn value_from_inputs(shape: &ShapeNode, raw: &Value) -> Result<Value, String> {
    object(shape, raw, "").map(|o| Value::Object(o.unwrap_or_default()))
}

fn object(
    shape: &ShapeNode,
    raw: &Value,
    path: &str,
) -> Result<Option<Map<String, Value>>, String> {
    let empty = Map::new();
    let given = match raw {
        Value::Object(map) => map,
        Value::Null => &empty,
        _ => return Err(format!("{} must be a group of fields", display_path(path))),
    };
    if let Some(unknown) = given.keys().find(|k| shape.field(k).is_none()) {
        return Err(format!(
            "'{unknown}' is not a field of {} — it has: {}",
            shape.type_info.name,
            shape.member_keys().join(", ")
        ));
    }

    let mut out = Map::new();
    for info in &shape.fields {
        let Some(raw) = given.get(&info.member_key) else {
            continue;
        };
        let here = join(path, &info.member_key);
        let value = match info.cardinality {
            Cardinality::Many => {
                let items: Vec<&Value> = match raw {
                    Value::Array(items) => items.iter().collect(),
                    other => vec![other],
                };
                let mut kept = Vec::new();
                for (index, item) in items.into_iter().enumerate() {
                    if let Some(v) = one(info, item, &format!("{here}[{index}]"))? {
                        kept.push(v);
                    }
                }
                (!kept.is_empty()).then_some(Value::Array(kept))
            }
            Cardinality::One => one(info, raw, &here)?,
        };
        if let Some(value) = value {
            out.insert(info.member_key.clone(), value);
        }
    }
    Ok((!out.is_empty()).then_some(out))
}

fn one(info: &FieldInfo, raw: &Value, path: &str) -> Result<Option<Value>, String> {
    if let Some(child) = info.child_shape.as_deref() {
        return Ok(object(child, raw, path)?.map(Value::Object));
    }
    if info.is_reference() || info.value_type.kind != TypeKind::Scalar {
        return Ok(text(raw).map(Value::String));
    }
    let Some(input) = text(raw) else {
        // Blank, or not text: a value already of its type passes through
        // untouched, and validation decides whether it fits.
        return Ok(match raw {
            Value::Null | Value::String(_) => None,
            Value::Bool(_) | Value::Number(_) => Some(raw.clone()),
            _ => return Err(format!("{} must be a single value", display_path(path))),
        });
    };
    let parsed = match info.value_type.primitive {
        Primitive::Int => input.parse::<i64>().map(Value::from).map_err(|_| {
            format!(
                "{} must be a whole number, got '{input}'",
                display_path(path)
            )
        })?,
        Primitive::Float | Primitive::Decimal => input
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .ok_or_else(|| format!("{} must be a number, got '{input}'", display_path(path)))?,
        Primitive::Bool => match input.to_ascii_lowercase().as_str() {
            "true" | "on" | "yes" | "1" => Value::Bool(true),
            "false" | "off" | "no" | "0" => Value::Bool(false),
            _ => {
                return Err(format!(
                    "{} must be yes or no, got '{input}'",
                    display_path(path)
                ))
            }
        },
        Primitive::String | Primitive::Date | Primitive::Timestamp | Primitive::Reference => {
            Value::String(input)
        }
    };
    Ok(Some(parsed))
}

/// A non-blank string, trimmed. Blank means "not filled in".
fn text(raw: &Value) -> Option<String> {
    raw.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn display_path(path: &str) -> String {
    if path.is_empty() {
        "the form".into()
    } else {
        format!("'{path}'")
    }
}
