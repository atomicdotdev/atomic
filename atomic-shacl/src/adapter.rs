use atomic_core::{
    kg::{
        iri::is_asserted_class,
        ontology::{Class, Datatype, Predicate},
    },
    KgEdge, KgNode,
};
use oxrdf::{Literal, NamedNode};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::ValidationError;

const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const RDFS_SUBCLASS: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
const NON_SCALAR_DATATYPE: &str = "urn:atomic:kind:non-scalar";

const STRING_METADATA_FIELDS: &[(&str, Predicate, Datatype)] = &[
    ("status", Predicate::Status, Datatype::String),
    ("source_node", Predicate::SourceNode, Datatype::String),
    (
        "observation_role",
        Predicate::ObservationRole,
        Datatype::String,
    ),
    (
        "observation_kind",
        Predicate::ObservationKind,
        Datatype::String,
    ),
    (
        "source_reference",
        Predicate::SourceReference,
        Datatype::String,
    ),
    ("priority", Predicate::Priority, Datatype::String),
    ("required_kind", Predicate::RequiredKind, Datatype::String),
    (
        "verification_kind",
        Predicate::VerificationKind,
        Datatype::String,
    ),
    ("observed_state", Predicate::ObservedState, Datatype::String),
    ("reviewed_state", Predicate::ReviewedState, Datatype::String),
    (
        "reviewed_context",
        Predicate::ReviewedContext,
        Datatype::String,
    ),
    (
        "verification_reference",
        Predicate::VerificationReference,
        Datatype::String,
    ),
    ("evidence", Predicate::EvidenceText, Datatype::String),
    ("verified_by", Predicate::VerifiedByText, Datatype::String),
    ("finding_code", Predicate::FindingCode, Datatype::String),
    (
        "object_availability",
        Predicate::ObjectAvailability,
        Datatype::String,
    ),
    (
        "projection_completeness",
        Predicate::ProjectionCompleteness,
        Datatype::String,
    ),
    ("created_at", Predicate::DctermsCreated, Datatype::DateTime),
    ("updated_at", Predicate::DctermsModified, Datatype::DateTime),
    ("project_id", Predicate::ProjectId, Datatype::String),
];

const INTEGER_METADATA_FIELDS: &[(&str, Predicate)] = &[
    ("turn_number", Predicate::TurnNumber),
    ("schema_version", Predicate::SchemaVersion),
];

fn named(iri: &str) -> Result<String, ValidationError> {
    NamedNode::new(iri)
        .map(|node| node.to_string())
        .map_err(|e| ValidationError::Snapshot(e.to_string()))
}

fn insert_literal(
    triples: &mut BTreeSet<String>,
    subject: &str,
    predicate: Predicate,
    value: &str,
    datatype: Option<Datatype>,
) {
    let literal = match datatype {
        Some(datatype) => {
            Literal::new_typed_literal(value, NamedNode::new_unchecked(datatype.iri()))
        }
        None => Literal::new_simple_literal(value),
    };
    triples.insert(format!("{subject} <{}> {literal} .\n", predicate.iri()));
}

/// Export asserted workflow facts only. Unknown JSON metadata stays application
/// data. No domain/range, inverse, or property-chain inference is performed.
pub fn snapshot_ntriples(nodes: &[KgNode], edges: &[KgEdge]) -> Result<String, ValidationError> {
    let mut triples = BTreeSet::new();
    emit_ontology_axioms(&mut triples)?;

    // Map a kind instance's IRI to its extension class so its relation edges can
    // be emitted with the kind's own predicate as well as atomic:references.
    let mut kind_classes: BTreeMap<&str, &str> = BTreeMap::new();
    for node in nodes {
        let subject = named(&node.id)?;
        for class in &node.types {
            if !is_asserted_class(class) {
                return Err(ValidationError::Snapshot(format!(
                    "unknown asserted class: {class}"
                )));
            }
            triples.insert(format!("{subject} <{RDF_TYPE}> {} .\n", named(class)?));
        }
        insert_literal(
            &mut triples,
            &subject,
            Predicate::RdfsLabel,
            &node.label,
            None,
        );
        if let Some(summary) = &node.summary {
            insert_literal(
                &mut triples,
                &subject,
                Predicate::DctermsDescription,
                summary,
                None,
            );
        }
        if let Some(metadata) = &node.metadata {
            emit_workflow_metadata(&mut triples, &subject, &node.id, metadata)?;
        }
        if let Some(kind_class) = resolve_kind_class(node)? {
            kind_classes.insert(node.id.as_str(), kind_class);
            emit_kind_node_triples(&mut triples, &subject, kind_class, node.metadata.as_ref())?;
        }
    }

    for edge in edges {
        let from = named(&edge.from_id)?;
        let to = named(&edge.to_id)?;
        triples.insert(format!("{from} <{}> {to} .\n", edge.kind.iri()));
        emit_kind_edge_triples(&mut triples, edge, &from, &to, &kind_classes)?;
    }
    Ok(triples.into_iter().collect())
}

fn emit_ontology_axioms(triples: &mut BTreeSet<String>) -> Result<(), ValidationError> {
    for class in Class::ALL {
        for parent in class.parents() {
            triples.insert(format!(
                "{} <{RDFS_SUBCLASS}> {} .\n",
                named(class.iri())?,
                named(parent.iri())?
            ));
        }
    }
    for status in ["Verified", "Failed", "Unverifiable"] {
        triples.insert(format!(
            "<https://atomic.dev/ns/workflow#{status}> <{RDF_TYPE}> <{}> .\n",
            Class::VerificationStatus.iri()
        ));
    }
    Ok(())
}

fn emit_workflow_metadata(
    triples: &mut BTreeSet<String>,
    subject: &str,
    node_id: &str,
    metadata: &serde_json::Value,
) -> Result<(), ValidationError> {
    if let Some(kinds) = metadata.get("required_kinds") {
        let kinds = kinds
            .as_array()
            .ok_or_else(|| ValidationError::Snapshot("required_kinds must be an array".into()))?;
        for kind in kinds {
            let kind = kind.as_str().ok_or_else(|| {
                ValidationError::Snapshot("verification kind must be a string".into())
            })?;
            insert_literal(
                triples,
                subject,
                Predicate::RequiredKind,
                kind,
                Some(Datatype::String),
            );
        }
    }
    for &(key, predicate, datatype) in STRING_METADATA_FIELDS {
        if let Some(value) = metadata.get(key).filter(|value| !value.is_null()) {
            let value = value.as_str().ok_or_else(|| {
                ValidationError::Snapshot(format!("{key} must be a string on {node_id}"))
            })?;
            insert_literal(triples, subject, predicate, value, Some(datatype));
        }
    }
    for &(key, predicate) in INTEGER_METADATA_FIELDS {
        if let Some(value) = metadata.get(key).filter(|value| !value.is_null()) {
            let value = value.as_u64().ok_or_else(|| {
                ValidationError::Snapshot(format!(
                    "{key} must be a non-negative integer on {node_id}"
                ))
            })?;
            insert_literal(
                triples,
                subject,
                predicate,
                &value.to_string(),
                Some(Datatype::NonNegativeInteger),
            );
        }
    }
    Ok(())
}

/// Resolve a node's project-scoped custom-kind extension class.
///
/// Validates `metadata.kind_class` against the extension-class allowlist when
/// present; otherwise falls back to an extension class asserted in `node.types`.
fn resolve_kind_class(node: &KgNode) -> Result<Option<&str>, ValidationError> {
    if let Some(value) = node
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("kind_class"))
        .filter(|value| !value.is_null())
    {
        let kind_class = value.as_str().ok_or_else(|| {
            ValidationError::Snapshot(format!("kind_class must be a string on {}", node.id))
        })?;
        if !is_extension_class(kind_class) {
            return Err(ValidationError::Snapshot(format!(
                "unknown extension class: {kind_class}"
            )));
        }
        return Ok(Some(kind_class));
    }
    Ok(node
        .types
        .iter()
        .map(String::as_str)
        .find(|class| is_extension_class(class)))
}

/// Project custom-kind fields, uid/body, and diagnostic markers into the
/// project-scoped extension namespace. See `docs/adr/0001-kind-kg-conformance.md`.
fn emit_kind_node_triples(
    triples: &mut BTreeSet<String>,
    subject: &str,
    kind_class: &str,
    metadata: Option<&serde_json::Value>,
) -> Result<(), ValidationError> {
    // `triples` is a set, so this assertion is idempotent when `KgNode.types`
    // already carries the extension class and keeps metadata-only fixtures valid.
    triples.insert(format!("{subject} <{RDF_TYPE}> {} .\n", named(kind_class)?));
    let Some(metadata) = metadata else {
        return Ok(());
    };
    for (key, value) in metadata.as_object().into_iter().flatten() {
        if let Some(field) = key.strip_prefix("field.") {
            emit_kind_values(triples, subject, &format!("{kind_class}#{field}"), value)?;
        }
    }
    for (key, fragment) in [("kind_uid", "uid"), ("kind_body", "body")] {
        if let Some(value) = metadata.get(key).filter(|v| !v.is_null()) {
            emit_kind_values(triples, subject, &format!("{kind_class}#{fragment}"), value)?;
        }
    }
    emit_kind_undeclared_fields(triples, subject, kind_class, metadata)?;
    emit_kind_invalid_fields(triples, subject, kind_class, metadata)?;
    Ok(())
}

fn emit_kind_undeclared_fields(
    triples: &mut BTreeSet<String>,
    subject: &str,
    kind_class: &str,
    metadata: &serde_json::Value,
) -> Result<(), ValidationError> {
    let Some(fields) = metadata
        .get("kind_undeclared_fields")
        .filter(|value| !value.is_null())
    else {
        return Ok(());
    };
    let fields = fields.as_array().ok_or_else(|| {
        ValidationError::Snapshot("kind_undeclared_fields must be an array".into())
    })?;
    for key in fields {
        let key = key.as_str().ok_or_else(|| {
            ValidationError::Snapshot("kind_undeclared_fields entry must be a string".into())
        })?;
        let predicate = named(&format!("{kind_class}#{}", encode_fragment(key)))?;
        triples.insert(format!(
            "{subject} {predicate} {} .\n",
            Literal::new_simple_literal("")
        ));
    }
    Ok(())
}

fn emit_kind_invalid_fields(
    triples: &mut BTreeSet<String>,
    subject: &str,
    kind_class: &str,
    metadata: &serde_json::Value,
) -> Result<(), ValidationError> {
    let Some(fields) = metadata
        .get("kind_invalid_fields")
        .filter(|value| !value.is_null())
    else {
        return Ok(());
    };
    let fields = fields
        .as_array()
        .ok_or_else(|| ValidationError::Snapshot("kind_invalid_fields must be an array".into()))?;
    let non_scalar =
        Literal::new_typed_literal("non-scalar", NamedNode::new_unchecked(NON_SCALAR_DATATYPE));
    for field in fields {
        let field = field.as_str().ok_or_else(|| {
            ValidationError::Snapshot("kind_invalid_fields entry must be a string".into())
        })?;
        let predicate = named(&format!("{kind_class}#{field}"))?;
        triples.insert(format!("{subject} {predicate} {non_scalar} .\n"));
    }
    Ok(())
}

fn emit_kind_edge_triples(
    triples: &mut BTreeSet<String>,
    edge: &KgEdge,
    from: &str,
    to: &str,
    kind_classes: &BTreeMap<&str, &str>,
) -> Result<(), ValidationError> {
    let Some(metadata) = &edge.metadata else {
        return Ok(());
    };
    let Some(kind_class) = kind_classes.get(edge.from_id.as_str()) else {
        return Ok(());
    };
    if let Some(kind_edges) = metadata.get("kind_edges").filter(|value| !value.is_null()) {
        let kind_edges = kind_edges
            .as_array()
            .ok_or_else(|| ValidationError::Snapshot("kind_edges must be an array".into()))?;
        for kind_edge in kind_edges {
            let kind_edge = kind_edge.as_str().ok_or_else(|| {
                ValidationError::Snapshot("kind_edges entry must be a string".into())
            })?;
            let predicate = named(&format!("{kind_class}#{kind_edge}"))?;
            triples.insert(format!("{from} {predicate} {to} .\n"));
        }
    } else if let Some(kind_edge) = metadata.get("kind_edge").and_then(|value| value.as_str()) {
        let predicate = named(&format!("{kind_class}#{kind_edge}"))?;
        triples.insert(format!("{from} {predicate} {to} .\n"));
    }
    Ok(())
}

/// Percent-encode any non-unreserved byte so arbitrary frontmatter keys produce
/// valid IRI fragments without failing snapshot projection.
fn encode_fragment(fragment: &str) -> String {
    let mut encoded = String::with_capacity(fragment.len());
    for byte in fragment.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            write!(encoded, "%{byte:02X}").expect("write to string");
        }
    }
    encoded
}

/// A project-scoped extension class: `urn:atomic:project:<pid>:kind:<kind>`.
fn is_extension_class(iri: &str) -> bool {
    atomic_core::kg::iri::is_kind_class(iri)
}

/// Emit one triple per scalar value. Arrays fan out; objects and nulls are not
/// projectable kind values and are skipped.
fn emit_kind_values(
    triples: &mut BTreeSet<String>,
    subject: &str,
    predicate: &str,
    value: &serde_json::Value,
) -> Result<(), ValidationError> {
    let predicate = named(predicate)?;
    emit_kind_values_named(triples, subject, &predicate, value);
    Ok(())
}

fn emit_kind_values_named(
    triples: &mut BTreeSet<String>,
    subject: &str,
    predicate: &str,
    value: &serde_json::Value,
) {
    match value {
        serde_json::Value::Null | serde_json::Value::Object(_) => {}
        serde_json::Value::Array(items) => {
            for item in items {
                emit_kind_values_named(triples, subject, predicate, item);
            }
        }
        serde_json::Value::String(text) => {
            triples.insert(format!(
                "{subject} {predicate} {} .\n",
                Literal::new_simple_literal(text)
            ));
        }
        serde_json::Value::Bool(flag) => {
            triples.insert(format!(
                "{subject} {predicate} {} .\n",
                Literal::new_typed_literal(
                    flag.to_string(),
                    NamedNode::new_unchecked("http://www.w3.org/2001/XMLSchema#boolean")
                )
            ));
        }
        serde_json::Value::Number(number) => {
            let datatype = if number.is_i64() || number.is_u64() {
                "http://www.w3.org/2001/XMLSchema#integer"
            } else {
                "http://www.w3.org/2001/XMLSchema#double"
            };
            triples.insert(format!(
                "{subject} {predicate} {} .\n",
                Literal::new_typed_literal(number.to_string(), NamedNode::new_unchecked(datatype))
            ));
        }
    }
}
