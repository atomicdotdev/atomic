//! Conformance tests for the generated custom-kind SHACL shapes.
//!
//! `kind_shapes::shape_for` turns a recorded `KindSpec` into a closed
//! `sh:NodeShape`, and `snapshot_ntriples` projects the knowledge graph into
//! the N-Triples the shape runs over. These tests pin the contract between the
//! two: a valid instance conforms, and each spec construct (required, datatype,
//! enum, list, cardinality, closed, ref class, SPARQL constraints) fails
//! exactly when it should. See `docs/adr/0001-kind-kg-conformance.md`.

use atomic_canonical::kind_spec::KindSpec;
use atomic_core::{
    kg::{
        iri,
        ontology::{Class as C, Predicate as P},
        project_id::ProjectId,
    },
    KgEdge, KgNode,
};
use atomic_shacl::{
    kind_shapes::{kind_class, shape_for},
    snapshot_ntriples, validate_ntriples, Profile, ShapeBundle, ValidationError, ValidationOutput,
    ValidationRequest,
};
use serde_json::{json, Value};

const UID: &str = "01JD8ZK3M6W2Q4V7X9B5N1C3TR";
const TARGET_UID: &str = "01JD8ZK3M6W2Q4V7X9B5N1C3TS";
const TARGET_UID_2: &str = "01JD8ZK3M6W2Q4V7X9B5N1C3TT";
const INTENT_UID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

const SHACL: &str = "http://www.w3.org/ns/shacl#";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
const DCTERMS_CREATED: &str = "http://purl.org/dc/terms/created";
const DCTERMS_MODIFIED: &str = "http://purl.org/dc/terms/modified";
const DCTERMS_DESCRIPTION: &str = "http://purl.org/dc/terms/description";
const ATOMIC_REFERENCES: &str = "https://atomic.dev/ns/workflow#references";
const WORK_INTENT: &str = "https://atomic.dev/ns/workflow#WorkIntent";
const MEMORY_CLASS: &str = "https://atomic.dev/ns/workflow#Memory";

fn parse_spec(name: &str, frontmatter: Value) -> KindSpec {
    KindSpec::from_frontmatter(name, frontmatter.as_object().unwrap()).expect("kind spec parses")
}

/// Default kind spec under test: required string, optional integer, boolean,
/// enum, required edge-less ref to a built-in intent, required ref to a custom
/// kind, and required body.
fn adr_spec() -> KindSpec {
    parse_spec(
        "adr",
        json!({
            "name": "adr",
            "specVersion": 1,
            "title": "Architecture Decision Record",
            "fields": {
                "owner": { "type": "string", "required": true },
                "priority": { "type": "integer" },
                "archived": { "type": "boolean" },
                "status": {
                    "type": "enum",
                    "values": ["proposed", "accepted"],
                    "required": true
                },
                "intent": { "type": "ref", "target": ["intent"], "required": true },
                "supersedes": { "type": "ref", "target": ["rfc"], "edge": "supersedes", "required": true }
            },
            "body": { "required": true }
        }),
    )
}

/// A generated project, its kind class IRIs, and valid fixture nodes.
struct Fixture {
    project: ProjectId,
    base: String,
    class: String,
    rfc_class: String,
    instance: String,
    rfc: String,
    intent: String,
    spec: KindSpec,
}

impl Fixture {
    fn new() -> Self {
        Self::with_spec(adr_spec())
    }

    fn with_spec(spec: KindSpec) -> Self {
        let project = ProjectId::generate();
        let base = project.to_urn();
        let class = kind_class(&base, &spec.name);
        let rfc_class = kind_class(&base, "rfc");
        let instance = iri::mint_concept(&project, &format!("{}.{UID}", spec.name));
        let rfc = iri::mint_concept(&project, &format!("rfc.{TARGET_UID}"));
        let intent = iri::mint_intent(&project, INTENT_UID).expect("intent IRI");
        Self {
            project,
            base,
            class,
            rfc_class,
            instance,
            rfc,
            intent,
            spec,
        }
    }

    fn shape(&self) -> String {
        shape_for(&self.spec, &self.base).expect("shape generates")
    }

    fn pred(&self, field: &str) -> String {
        format!("{}#{field}", self.class)
    }

    fn valid(&self) -> (Vec<KgNode>, Vec<KgEdge>) {
        let instance = KgNode::new(&self.instance, C::Concept, "ADR instance", "test")
            .with_metadata(json!({
                "kind_name": self.spec.name,
                "kind_class": self.class,
                "kind_uid": UID,
                "kind_body": "We chose redb.\n",
                "uid": UID,
                "vault_path": "kinds/adr/01JD8ZK3M6W2Q4V7X9B5N1C3TR.md",
                "derived_from_vault_path": "kinds/adr/01JD8ZK3M6W2Q4V7X9B5N1C3TR.md",
                "created_at": "2026-11-24T00:00:00Z",
                "updated_at": "2026-11-24T00:00:00Z",
                "field.owner": "alice",
                "field.priority": 42,
                "field.archived": false,
                "field.status": "accepted"
            }));

        let rfc = KgNode::new(&self.rfc, C::Concept, "RFC 1", "test").with_metadata(json!({
            "kind_class": self.rfc_class
        }));
        let intent = KgNode::new(&self.intent, C::WorkIntent, "Intent 1", "test");
        let hub = KgNode::new(
            iri::mint_concept(&self.project, &format!("kind.{}", self.spec.name)),
            C::Concept,
            "ADR",
            "test",
        );

        let edges = vec![
            KgEdge::new(&self.instance, &hub.id, P::References)
                .with_metadata(json!({"edges": ["@kind"]})),
            KgEdge::new(&self.instance, &self.rfc, P::References)
                .with_metadata(json!({"kind_edge": "supersedes"})),
            KgEdge::new(&self.instance, &self.intent, P::References)
                .with_metadata(json!({"kind_edge": "intent"})),
        ];
        (vec![instance, rfc, intent, hub], edges)
    }

    fn run(&self, nodes: &[KgNode], edges: &[KgEdge]) -> ValidationOutput {
        run(&self.shape(), nodes, edges)
    }

    fn run_mut(&self, mutate: impl FnOnce(&mut Vec<KgNode>, &mut Vec<KgEdge>)) -> ValidationOutput {
        let (mut nodes, mut edges) = self.valid();
        mutate(&mut nodes, &mut edges);
        self.run(&nodes, &edges)
    }

    fn assert_conforms(
        &self,
        mutate: impl FnOnce(&mut Vec<KgNode>, &mut Vec<KgEdge>),
    ) -> ValidationOutput {
        let report = self.run_mut(mutate);
        assert!(report.conforms, "{}", report.report_ntriples);
        assert!(report.results.is_empty(), "{:?}", report.results);
        report
    }

    fn assert_violations(
        &self,
        mutate: impl FnOnce(&mut Vec<KgNode>, &mut Vec<KgEdge>),
        expected: &[(&str, &str)],
    ) {
        let report = self.run_mut(mutate);
        assert!(!report.conforms, "{}", report.report_ntriples);
        let mut expected: Vec<(String, String)> = expected
            .iter()
            .map(|(component, field)| {
                let path = if field.is_empty() {
                    String::new()
                } else {
                    self.pred(field)
                };
                ((*component).to_string(), path)
            })
            .collect();
        expected.sort();
        assert_eq!(violations(&report), expected, "{}", report.report_ntriples);
    }

    fn coverage<'a>(&self, report: &'a ValidationOutput) -> &'a atomic_shacl::TargetCoverage {
        report
            .target_coverage
            .iter()
            .find(|coverage| coverage.shape == self.class)
            .unwrap_or_else(|| panic!("the kind shape did not run: {report:?}"))
    }
}

fn run(shape: &str, nodes: &[KgNode], edges: &[KgEdge]) -> ValidationOutput {
    let data = snapshot_ntriples(nodes, edges).expect("snapshot projects");
    validate_ntriples(
        &data,
        "kind-shapes-test",
        &ValidationRequest {
            profile: Profile::Kind,
            custom: vec![ShapeBundle {
                iri: "urn:atomic:kind-shapes".into(),
                turtle: shape.into(),
            }],
            ..Default::default()
        },
    )
    .expect("shape parses")
}

fn component_name(iri: &str) -> &str {
    let short = iri.strip_prefix(SHACL).unwrap_or(iri);
    short.strip_suffix("ConstraintComponent").unwrap_or(short)
}

fn violations(report: &ValidationOutput) -> Vec<(String, String)> {
    let mut violations: Vec<(String, String)> = report
        .results
        .iter()
        .map(|result| {
            (
                component_name(result["source_constraint_component"].as_str().unwrap()).to_string(),
                result["result_path"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    violations.sort();
    violations
}

fn metadata_of(node: &mut KgNode) -> &mut serde_json::Map<String, Value> {
    node.metadata.as_mut().unwrap().as_object_mut().unwrap()
}

fn minimal_instance(fixture: &Fixture, extra_fields: Value) -> KgNode {
    let mut meta = json!({
        "kind_name": fixture.spec.name,
        "kind_class": fixture.class,
        "kind_uid": UID,
        "kind_body": "Body.\n",
    });
    for (k, v) in extra_fields.as_object().unwrap() {
        meta.as_object_mut().unwrap().insert(k.clone(), v.clone());
    }
    KgNode::new(&fixture.instance, C::Concept, "Instance", "test").with_metadata(meta)
}

#[test]
fn valid_instance_projected_through_the_adapter_conforms() {
    let fixture = Fixture::new();
    let report = fixture.assert_conforms(|_, _| {});
    let coverage = fixture.coverage(&report);
    assert_eq!(coverage.applicable, 1, "{report:?}");
    assert_eq!(coverage.evaluated, 1, "{report:?}");
    assert!(
        report.diagnostics.iter().all(|m| !m.contains("vacuous")),
        "{:?}",
        report.diagnostics
    );
}

#[test]
fn profile_kind_target_coverage_contains_only_generated_kind_shapes() {
    let fixture = Fixture::new();
    let report = fixture.assert_conforms(|_, _| {});
    assert_eq!(
        report.target_coverage.len(),
        1,
        "{:?}",
        report.target_coverage
    );
    assert_eq!(report.target_coverage[0].shape, fixture.class);
}

#[test]
fn missing_required_field_is_a_min_count_violation() {
    Fixture::new().assert_violations(
        |nodes, _| {
            metadata_of(&mut nodes[0]).remove("field.owner");
        },
        &[("MinCount", "owner")],
    );
}

#[test]
fn wrong_datatype_is_a_datatype_violation() {
    Fixture::new().assert_violations(
        |nodes, _| {
            metadata_of(&mut nodes[0]).insert("field.priority".into(), json!("high"));
        },
        &[("Datatype", "priority")],
    );
}

#[test]
fn enum_value_outside_the_allowed_set_is_an_in_violation() {
    Fixture::new().assert_violations(
        |nodes, _| {
            metadata_of(&mut nodes[0]).insert("field.status".into(), json!("maybe"));
        },
        &[("In", "status")],
    );
}

#[test]
fn closed_shape_rejects_an_undeclared_extension_field() {
    Fixture::new().assert_violations(
        |nodes, _| {
            metadata_of(&mut nodes[0]).insert("field.extra".into(), json!("not in the spec"));
        },
        &[("Closed", "extra")],
    );
}

#[test]
fn scalar_field_cardinality_rejects_multiple_values() {
    Fixture::new().assert_violations(
        |nodes, _| {
            metadata_of(&mut nodes[0]).insert("field.owner".into(), json!(["alice", "bob"]));
        },
        &[("MaxCount", "owner")],
    );
}

#[test]
fn kind_edge_and_edge_less_ref_project_custom_relation_predicates() {
    let fixture = Fixture::new();
    let (nodes, edges) = fixture.valid();
    let data = snapshot_ntriples(&nodes, &edges).unwrap();

    for (field, target) in [("supersedes", &fixture.rfc), ("intent", &fixture.intent)] {
        let triple = format!(
            "<{}> <{}> <{}>",
            fixture.instance,
            fixture.pred(field),
            target
        );
        assert!(data.contains(&triple), "missing {triple}\n{data}");
    }
    fixture.assert_conforms(|_, _| {});
}

#[test]
fn required_ref_without_a_matching_edge_is_a_min_count_violation() {
    Fixture::new().assert_violations(
        |_, edges| {
            edges.retain(|edge| {
                edge.metadata
                    .as_ref()
                    .and_then(|m| m.get("kind_edge"))
                    .and_then(Value::as_str)
                    != Some("intent")
            });
        },
        &[("MinCount", "intent")],
    );
}

#[test]
fn generated_turtle_uses_the_custom_kind_and_builtin_intent_classes() {
    let fixture = Fixture::new();
    let shape = fixture.shape();
    for expected in [
        format!("sh:class <{}>", fixture.rfc_class),
        format!("sh:class <{WORK_INTENT}>"),
        format!("sh:path <{}>", fixture.pred("supersedes")),
        format!("sh:path <{}>", fixture.pred("intent")),
    ] {
        assert!(shape.contains(&expected), "missing {expected}\n{shape}");
    }
}

#[test]
fn custom_ref_target_must_carry_the_custom_extension_class() {
    Fixture::new().assert_violations(
        |nodes, _| {
            nodes[1].types = vec![C::Concept.iri().to_owned()];
            nodes[1].metadata = None;
        },
        &[("Class", "supersedes")],
    );
}

#[test]
fn builtin_intent_ref_target_must_carry_the_work_intent_class() {
    Fixture::new().assert_violations(
        |nodes, _| {
            nodes[2].types = vec![C::Concept.iri().to_owned()];
        },
        &[("Class", "intent")],
    );
}

#[test]
fn malformed_shape_is_an_error_not_a_vacuous_pass() {
    let fixture = Fixture::new();
    let (nodes, edges) = fixture.valid();
    let data = snapshot_ntriples(&nodes, &edges).unwrap();
    let malformed = format!(
        "@prefix sh: <{SHACL}> .\n<{}> a sh:NodeShape ; sh:targetClass <{}> ; sh:property [ sh:path <{}> ; sh:minCount \"one\" ] .",
        fixture.class,
        fixture.class,
        fixture.pred("owner"),
    );

    let error = validate_ntriples(
        &data,
        "kind-shapes-test",
        &ValidationRequest {
            profile: Profile::Kind,
            custom: vec![ShapeBundle {
                iri: "urn:atomic:kind-shapes".into(),
                turtle: malformed,
            }],
            ..Default::default()
        },
    )
    .expect_err("a malformed shape must fail to parse");
    assert!(matches!(error, ValidationError::Shapes(_)), "{error}");
}

#[test]
fn ignored_properties_cover_the_adapter_bookkeeping() {
    let fixture = Fixture::new();
    let shape = fixture.shape();
    let start = shape
        .find("sh:ignoredProperties (")
        .expect("ignoredProperties emitted")
        + "sh:ignoredProperties (".len();
    let end = shape[start..].find(')').expect("ignoredProperties closed");
    let ignored: Vec<String> = shape[start..start + end]
        .split_whitespace()
        .map(|term| {
            term.trim_start_matches('<')
                .trim_end_matches('>')
                .to_string()
        })
        .collect();

    assert_eq!(
        ignored,
        vec![
            RDF_TYPE,
            RDFS_LABEL,
            DCTERMS_DESCRIPTION,
            DCTERMS_CREATED,
            DCTERMS_MODIFIED,
            ATOMIC_REFERENCES,
        ]
    );
    fixture.assert_conforms(|nodes, _| {
        nodes[0].summary = Some("Use redb".into());
    });
}

#[test]
fn uid_must_match_the_instance_concept_suffix_and_be_a_ulid() {
    let fixture = Fixture::new();
    fixture.assert_violations(
        |nodes, _| {
            metadata_of(&mut nodes[0]).insert("kind_uid".into(), json!(TARGET_UID));
        },
        &[("SPARQL", "")],
    );
    fixture.assert_violations(
        |nodes, _| {
            metadata_of(&mut nodes[0]).insert("kind_uid".into(), json!("not-a-ulid"));
        },
        &[("Pattern", "uid"), ("SPARQL", "")],
    );
}

#[test]
fn conflict_marker_rejects_column_zero_and_allows_inline_prose() {
    let fixture = Fixture::new();
    for bad_body in [
        "<<<<<<< ours\nredb\n=======\nsqlite\n>>>>>>> theirs\n",
        "intro\n<<<<<<< ours\nredb\n",
        "intro\n>>>>>>> theirs\n",
    ] {
        fixture.assert_violations(
            |nodes, _| {
                metadata_of(&mut nodes[0]).insert("kind_body".into(), json!(bad_body));
            },
            &[("SPARQL", "")],
        );
    }
    fixture.assert_conforms(|nodes, _| {
        metadata_of(&mut nodes[0]).insert(
            "kind_body".into(),
            json!("We detect `<<<<<<<` and `>>>>>>>` markers in prose.\n  <<<<<<< indented\n"),
        );
    });
}

#[test]
fn extension_class_in_types_alone_conforms_and_is_targeted() {
    let fixture = Fixture::new();
    let report = fixture.assert_conforms(|nodes, _| {
        metadata_of(&mut nodes[0]).remove("kind_class");
        nodes[0].types.push(fixture.class.clone());
        nodes[1].metadata = None;
        nodes[1].types.push(fixture.rfc_class.clone());
    });
    let coverage = fixture.coverage(&report);
    assert_eq!(coverage.applicable, 1);
    assert_eq!(coverage.evaluated, 1);
}

#[test]
fn non_extension_kind_class_metadata_and_injected_predicates_are_rejected() {
    let fixture = Fixture::new();
    for bad_class in [WORK_INTENT, "http://example.com/evil"] {
        let (mut nodes, edges) = fixture.valid();
        metadata_of(&mut nodes[0]).insert("kind_class".into(), json!(bad_class));
        let err = snapshot_ntriples(&nodes, &edges).expect_err("non-extension class rejected");
        assert!(matches!(err, ValidationError::Snapshot(_)), "{err}");
    }

    let (mut nodes, edges) = fixture.valid();
    metadata_of(&mut nodes[0]).insert("field.bad>key".into(), json!("x"));
    assert!(matches!(
        snapshot_ntriples(&nodes, &edges),
        Err(ValidationError::Snapshot(_))
    ));

    let (nodes, mut edges) = fixture.valid();
    edges[1].metadata = Some(json!({"kind_edge": "bad>edge"}));
    assert!(matches!(
        snapshot_ntriples(&nodes, &edges),
        Err(ValidationError::Snapshot(_))
    ));
}

#[test]
fn list_fields_accept_multiple_values_and_reject_invalid_elements() {
    let spec = parse_spec(
        "note",
        json!({
            "name": "note",
            "specVersion": 1,
            "fields": {
                "tags": { "type": "string[]" },
                "labels": { "type": "enum[]", "values": ["a", "b"] },
                "related": { "type": "ref[]", "target": ["rfc"] }
            },
            "body": { "required": true }
        }),
    );
    let fixture = Fixture::with_spec(spec);
    let rfc2 = iri::mint_concept(&fixture.project, &format!("rfc.{TARGET_UID_2}"));
    let base_nodes = || {
        vec![
            minimal_instance(
                &fixture,
                json!({
                    "field.tags": ["x", "y"],
                    "field.labels": ["a", "b"]
                }),
            ),
            KgNode::new(&fixture.rfc, C::Concept, "RFC 1", "test")
                .with_metadata(json!({"kind_class": fixture.rfc_class})),
            KgNode::new(&rfc2, C::Concept, "RFC 2", "test")
                .with_metadata(json!({"kind_class": fixture.rfc_class})),
        ]
    };
    let base_edges = || {
        vec![
            KgEdge::new(&fixture.instance, &fixture.rfc, P::References)
                .with_metadata(json!({"kind_edge": "related"})),
            KgEdge::new(&fixture.instance, &rfc2, P::References)
                .with_metadata(json!({"kind_edge": "related"})),
        ]
    };

    let report = fixture.run(&base_nodes(), &base_edges());
    assert!(report.conforms, "{}", report.report_ntriples);

    let mut nodes = base_nodes();
    metadata_of(&mut nodes[0]).insert("field.tags".into(), json!(["x", 123]));
    assert_eq!(
        violations(&fixture.run(&nodes, &base_edges())),
        [("Datatype".into(), fixture.pred("tags"))]
    );

    let mut nodes = base_nodes();
    metadata_of(&mut nodes[0]).insert("field.labels".into(), json!(["a", "c"]));
    assert_eq!(
        violations(&fixture.run(&nodes, &base_edges())),
        [("In".into(), fixture.pred("labels"))]
    );

    let mut nodes = base_nodes();
    nodes[2].metadata = None;
    assert_eq!(
        violations(&fixture.run(&nodes, &base_edges())),
        [("Class".into(), fixture.pred("related"))]
    );
}

#[test]
fn multi_target_ref_accepts_either_class_and_rejects_a_third() {
    let spec = parse_spec(
        "link",
        json!({
            "name": "link",
            "specVersion": 1,
            "fields": {
                "target": { "type": "ref", "target": ["rfc", "intent"], "required": true }
            },
            "body": { "required": true }
        }),
    );
    let fixture = Fixture::with_spec(spec);
    let shape = fixture.shape();
    assert!(
        shape.contains(&format!(
            "sh:or ( [ sh:class <{}> ] [ sh:class <{WORK_INTENT}> ] )",
            fixture.rfc_class
        )),
        "{shape}"
    );

    let rfc = KgNode::new(&fixture.rfc, C::Concept, "RFC", "test")
        .with_metadata(json!({"kind_class": fixture.rfc_class}));
    let intent = KgNode::new(&fixture.intent, C::WorkIntent, "Intent", "test");
    let third = KgNode::new(
        iri::mint_memory(&fixture.project, "mem-1"),
        C::Memory,
        "Memory",
        "test",
    );

    for target_node in [&rfc, &intent] {
        let nodes = vec![minimal_instance(&fixture, json!({})), target_node.clone()];
        let edges = vec![
            KgEdge::new(&fixture.instance, &target_node.id, P::References)
                .with_metadata(json!({"kind_edge": "target"})),
        ];
        let report = fixture.run(&nodes, &edges);
        assert!(report.conforms, "{}", report.report_ntriples);
    }

    let nodes = vec![minimal_instance(&fixture, json!({})), third.clone()];
    let edges = vec![KgEdge::new(&fixture.instance, &third.id, P::References)
        .with_metadata(json!({"kind_edge": "target"}))];
    assert_eq!(
        violations(&fixture.run(&nodes, &edges)),
        [("Or".into(), fixture.pred("target"))]
    );
}

#[test]
fn builtin_memory_ref_target_uses_memory_class() {
    let spec = parse_spec(
        "memo",
        json!({
            "name": "memo",
            "specVersion": 1,
            "fields": {
                "source": { "type": "ref", "target": ["memory"], "required": true }
            },
            "body": { "required": true }
        }),
    );
    let fixture = Fixture::with_spec(spec);
    assert!(fixture
        .shape()
        .contains(&format!("sh:class <{MEMORY_CLASS}>")));

    let mem_id = iri::mint_memory(&fixture.project, "mem-1");
    let edge = vec![KgEdge::new(&fixture.instance, &mem_id, P::References)
        .with_metadata(json!({"kind_edge": "source"}))];

    let ok_nodes = vec![
        minimal_instance(&fixture, json!({})),
        KgNode::new(&mem_id, C::Memory, "Mem", "test"),
    ];
    assert!(fixture.run(&ok_nodes, &edge).conforms);

    let bad_nodes = vec![
        minimal_instance(&fixture, json!({})),
        KgNode::new(&mem_id, C::Concept, "Not a memory", "test"),
    ];
    assert_eq!(
        violations(&fixture.run(&bad_nodes, &edge)),
        [("Class".into(), fixture.pred("source"))]
    );
}

#[test]
fn optional_body_allows_missing_body() {
    let spec = parse_spec(
        "stub",
        json!({
            "name": "stub",
            "specVersion": 1,
            "fields": {},
            "body": { "required": false }
        }),
    );
    let fixture = Fixture::with_spec(spec);
    let mut node = minimal_instance(&fixture, json!({}));
    metadata_of(&mut node).remove("kind_body");
    let report = fixture.run(&[node], &[]);
    assert!(report.conforms, "{}", report.report_ntriples);
}

#[test]
fn multiple_kind_edges_on_single_edge_emit_all_predicates() {
    let spec = parse_spec(
        "dual",
        json!({
            "name": "dual",
            "specVersion": 1,
            "fields": {
                "supersedes": { "type": "ref", "target": ["rfc"], "edge": "supersedes", "required": true },
                "relates_to": { "type": "ref", "target": ["rfc"], "edge": "relates_to", "required": true }
            },
            "body": { "required": true }
        }),
    );
    let fixture = Fixture::with_spec(spec);
    let nodes = vec![
        minimal_instance(&fixture, json!({})),
        KgNode::new(&fixture.rfc, C::Concept, "RFC", "test")
            .with_metadata(json!({"kind_class": fixture.rfc_class})),
    ];
    let edges = vec![KgEdge::new(&fixture.instance, &fixture.rfc, P::References)
        .with_metadata(json!({"kind_edges": ["supersedes", "relates_to"]}))];

    let data = snapshot_ntriples(&nodes, &edges).expect("snapshot projects");
    for edge_name in ["supersedes", "relates_to"] {
        let triple = format!(
            "<{}> <{}> <{}>",
            fixture.instance,
            fixture.pred(edge_name),
            fixture.rfc
        );
        assert!(data.contains(&triple), "missing {triple}\n{data}");
    }
    let report = fixture.run(&nodes, &edges);
    assert!(report.conforms, "{}", report.report_ntriples);
}

#[test]
fn kind_undeclared_fields_triggers_closed_including_iri_unsafe_keys() {
    Fixture::new().assert_violations(
        |nodes, _| {
            metadata_of(&mut nodes[0]).insert(
                "kind_undeclared_fields".into(),
                json!(["extra", "bad key >"]),
            );
        },
        &[("Closed", "extra"), ("Closed", "bad%20key%20%3E")],
    );
}

#[test]
fn kind_invalid_fields_triggers_datatype_violation_on_optional_field() {
    Fixture::new().assert_violations(
        |nodes, _| {
            let meta = metadata_of(&mut nodes[0]);
            meta.remove("field.priority");
            meta.insert("kind_invalid_fields".into(), json!(["priority"]));
        },
        &[("Datatype", "priority")],
    );
}

#[test]
fn shape_for_fails_closed_on_invalid_project_base_iri() {
    let spec = adr_spec();
    for bad_project in ["not-a-project-urn", "urn:atomic:project:bad id>"] {
        let err = shape_for(&spec, bad_project).expect_err("invalid project IRI must fail");
        assert!(matches!(err, ValidationError::Shapes(_)), "{err}");
    }
}
