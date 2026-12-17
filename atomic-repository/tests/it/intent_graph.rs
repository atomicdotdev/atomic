use atomic_core::{
    kg::{
        iri,
        ontology::{Class as C, Predicate as P, VERSION_IRI},
        project_id::ProjectId,
    },
    types::Hash,
    KgEdge, KgNode,
};
use atomic_repository::{intent_graph::IntentGraph, repository::WorkflowSnapshot};

fn fixture() -> (WorkflowSnapshot, String, String, String, String) {
    let project = ProjectId::from_base32(&"A".repeat(52)).unwrap();
    let root = iri::mint_intent(&project, "01ARZ3NDEKTSV4RRFFQ69G5FAV").unwrap();
    let other = iri::mint_intent(&project, "01ARZ3NDEKTSV4RRFFQ69G5FAW").unwrap();
    let change = iri::mint_change(&Hash::of(b"implementation"));
    let dependency = iri::mint_change(&Hash::of(b"dependency"));
    let unrelated = iri::mint_change(&Hash::of(b"unrelated"));
    let mut nodes = vec![];
    for (id, class) in [
        (root.as_str(), C::FeatureIntent),
        (other.as_str(), C::WorkIntent),
        (change.as_str(), C::Change),
        (dependency.as_str(), C::Change),
        (unrelated.as_str(), C::Change),
        ("urn:turn:one", C::SessionTurn),
        ("urn:turn:two", C::SessionTurn),
        ("urn:session:shared", C::Session),
        ("urn:file:shared", C::File),
        ("urn:author:shared", C::Identity),
        ("urn:attestation:shared", C::Attestation),
        ("urn:provenance:one", C::ProvenanceGraph),
        ("urn:view:child", C::View),
        ("urn:view:parent", C::View),
        ("urn:task:one", C::Task),
        ("urn:ac:one", C::AcceptanceCriterion),
        ("urn:finding:gap", C::Finding),
    ] {
        nodes.push(KgNode::new(id, class, id, "fixture"));
    }
    let mut edges = vec![];
    for (from, to, p) in [
        (change.as_str(), root.as_str(), P::Implements),
        (
            change.as_str(),
            dependency.as_str(),
            P::DirectlyDependsOnChange,
        ),
        (
            dependency.as_str(),
            change.as_str(),
            P::DirectlyDependsOnChange,
        ), // cycle safety
        ("urn:turn:one", root.as_str(), P::HasPlan),
        ("urn:turn:one", change.as_str(), P::GeneratedChange),
        ("urn:turn:two", other.as_str(), P::HasPlan),
        ("urn:turn:two", unrelated.as_str(), P::GeneratedChange),
        ("urn:session:shared", "urn:turn:one", P::HasTurn),
        ("urn:session:shared", "urn:turn:two", P::HasTurn),
        (change.as_str(), "urn:file:shared", P::ModifiesFile),
        (unrelated.as_str(), "urn:file:shared", P::ModifiesFile),
        (change.as_str(), "urn:author:shared", P::AuthoredBy),
        (unrelated.as_str(), "urn:author:shared", P::AuthoredBy),
        ("urn:attestation:shared", change.as_str(), P::CoversChange),
        (
            "urn:attestation:shared",
            unrelated.as_str(),
            P::CoversChange,
        ),
        (
            "urn:attestation:shared",
            "https://atomic.dev/ns/workflow#Verified",
            P::VerificationResult,
        ),
        ("urn:turn:one", "urn:provenance:one", P::TurnExplainedBy),
        (change.as_str(), "urn:view:child", P::DirectlyOnView),
        ("urn:view:child", "urn:view:parent", P::ChildViewOf),
        (root.as_str(), "urn:task:one", P::HasTask),
        (root.as_str(), "urn:ac:one", P::HasAcceptanceCriterion),
        ("urn:task:one", "urn:ac:one", P::Satisfies),
        ("urn:finding:gap", dependency.as_str(), P::AboutResource),
    ] {
        edges.push(KgEdge::new(from, to, p));
    }
    (
        WorkflowSnapshot {
            generation: atomic_core::kg::KG_GENERATION,
            ontology_version: VERSION_IRI,
            identity: "consistent-snapshot".into(),
            nodes,
            edges,
        },
        root,
        change,
        dependency,
        unrelated,
    )
}

#[test]
fn selects_semantic_lineage_without_acquiring_shared_resource_neighbors() {
    let (snapshot, root, change, dependency, unrelated) = fixture();
    let graph = IntentGraph::from_snapshot(&snapshot, &root, 100).unwrap();
    assert_eq!(graph.implementing_changes, vec![change]);
    assert_eq!(graph.dependency_changes, vec![dependency]);
    for id in [
        "urn:session:shared",
        "urn:provenance:one",
        "urn:attestation:shared",
        "urn:finding:gap",
        "urn:ac:one",
        "urn:view:parent",
        "https://atomic.dev/ns/workflow#Verified",
    ] {
        assert!(graph.nodes.iter().any(|n| n.id == id), "missing {id}");
    }
    assert!(!graph
        .nodes
        .iter()
        .any(|n| n.id == unrelated || n.id == "urn:turn:two"));
    assert!(!graph.truncated);
    assert!(graph.missing_resources.is_empty());
    assert!(graph.edges.iter().any(|e| e.kind == P::Satisfies));
    assert_eq!(graph.snapshot_identity, "consistent-snapshot");
    assert!(graph
        .diagnostics
        .iter()
        .any(|d| d.contains("object unknown")));
}

#[test]
fn selection_and_limits_are_deterministic_and_explicit() {
    let (mut snapshot, root, _, _, _) = fixture();
    let graph = IntentGraph::from_snapshot(&snapshot, &root, 8).unwrap();
    assert!(graph.truncated);
    assert_eq!(graph.nodes.len(), 8);
    assert!(graph.nodes.iter().any(|n| n.id == root));
    snapshot.nodes.reverse();
    snapshot.edges.reverse();
    let reversed = IntentGraph::from_snapshot(&snapshot, &root, 8).unwrap();
    assert_eq!(
        serde_json::to_value(graph).unwrap(),
        serde_json::to_value(reversed).unwrap()
    );
    for limit in [0, 10001] {
        assert!(IntentGraph::from_snapshot(&snapshot, &root, limit).is_err());
    }
    assert!(IntentGraph::from_snapshot(&snapshot, "intent:abbreviated", 100).is_err());
    snapshot.generation = 0;
    assert!(IntentGraph::from_snapshot(&snapshot, &root, 100).is_err());
}

#[test]
fn missing_resources_and_empty_implementation_are_not_silent_success_claims() {
    let (mut snapshot, root, _, _, _) = fixture();
    snapshot.edges.retain(|e| e.from_id == root);
    snapshot
        .edges
        .push(KgEdge::new(&root, "urn:missing:task", P::HasTask));
    let graph = IntentGraph::from_snapshot(&snapshot, &root, 100).unwrap();
    assert!(graph.implementing_changes.is_empty());
    assert_eq!(graph.missing_resources, vec!["urn:missing:task"]);
    assert!(graph.diagnostics.iter().any(|d| d.contains("not proof")));
    snapshot.nodes.retain(|n| n.id != root);
    assert!(IntentGraph::from_snapshot(&snapshot, &root, 100).is_err());
}

#[test]
fn authoritative_turn_path_seeds_changes_without_requiring_shortcuts() {
    let (mut snapshot, root, change, dependency, _) = fixture();
    snapshot.edges.retain(|e| e.kind != P::Implements);
    let graph = IntentGraph::from_snapshot(&snapshot, &root, 100).unwrap();
    assert_eq!(graph.implementing_changes, vec![change]);
    assert_eq!(graph.dependency_changes, vec![dependency]);
}

fn review_fixture() -> (WorkflowSnapshot, String, String, String) {
    let (mut snapshot, root, _, _, unrelated) = fixture();
    let (project, _) = iri::parse_intent(&root).unwrap();
    let reviewer_intent = iri::mint_intent(&project, "01ARZ3NDEKTSV4RRFFQ69G5FAX").unwrap();
    let reviewed_change = iri::mint_change(&Hash::of(b"reviewed but not implemented by root"));
    for (id, class) in [
        (reviewer_intent.as_str(), C::ReviewIntent),
        (reviewed_change.as_str(), C::Change),
        ("urn:review:one", C::PublicationReview),
        ("urn:subject:one", C::ReviewSubject),
        ("urn:observation:one", C::IntentObservation),
        ("urn:judgment:one", C::CriterionJudgment),
        ("urn:verification:one", C::VerificationRecord),
        ("urn:evaluation:one", C::ReviewEvaluation),
        ("urn:finding:review", C::ReviewFinding),
        ("urn:review:unrelated", C::PublicationReview),
        ("urn:subject:unrelated", C::ReviewSubject),
        ("urn:observation:unrelated", C::IntentObservation),
    ] {
        snapshot.nodes.push(KgNode::new(id, class, id, "fixture"));
    }
    for (from, to, p) in [
        (reviewer_intent.as_str(), root.as_str(), P::Reviews),
        (
            "urn:review:one",
            reviewer_intent.as_str(),
            P::HasReviewIntent,
        ),
        ("urn:review:one", "urn:subject:one", P::ReviewsClosure),
        ("urn:subject:one", root.as_str(), P::IncludesIntent),
        (
            "urn:subject:one",
            reviewed_change.as_str(),
            P::ReviewsChange,
        ),
        (
            reviewed_change.as_str(),
            "urn:observation:one",
            P::HasReviewEvidence,
        ),
        ("urn:observation:one", root.as_str(), P::ObservedIntent),
        ("urn:subject:one", "urn:observation:one", P::SubjectEvidence),
        (
            "urn:subject:unrelated",
            "urn:observation:unrelated",
            P::SubjectEvidence,
        ),
        (
            reviewed_change.as_str(),
            "urn:observation:unrelated",
            P::HasReviewEvidence,
        ),
        // A common dependency/change must not route into another review scope.
        (
            "urn:subject:unrelated",
            reviewed_change.as_str(),
            P::ReviewsChange,
        ),
        (
            "urn:observation:one",
            "urn:provenance:one",
            P::EvidenceSource,
        ),
        ("urn:observation:one", "urn:turn:one", P::EvidenceTurn),
        ("urn:review:one", "urn:judgment:one", P::HasJudgment),
        ("urn:judgment:one", "urn:ac:one", P::JudgesCriterion),
        ("urn:judgment:one", "urn:verification:one", P::SupportedBy),
        ("urn:ac:one", "urn:verification:one", P::HasVerification),
        ("urn:evaluation:one", "urn:review:one", P::EvaluatesReview),
        ("urn:finding:review", "urn:evaluation:one", P::AboutResource),
        ("urn:review:one", "urn:author:shared", P::SignedBy),
        ("urn:review:unrelated", "urn:author:shared", P::SignedBy),
        (
            "urn:review:unrelated",
            "urn:subject:unrelated",
            P::ReviewsClosure,
        ),
        (
            "urn:subject:unrelated",
            unrelated.as_str(),
            P::ReviewsChange,
        ),
    ] {
        snapshot.edges.push(KgEdge::new(from, to, p));
    }
    (snapshot, root, reviewer_intent, reviewed_change)
}

#[test]
fn review_evidence_extends_intent_selection_without_shared_resource_expansion() {
    let (snapshot, root, reviewer, reviewed_change) = review_fixture();
    for root in [&root, &reviewer] {
        let graph = IntentGraph::from_snapshot(&snapshot, root, 1000).unwrap();
        for id in [
            "urn:review:one",
            "urn:subject:one",
            "urn:observation:one",
            "urn:judgment:one",
            "urn:verification:one",
            "urn:evaluation:one",
            "urn:finding:review",
        ] {
            assert!(graph.nodes.iter().any(|node| node.id == id), "missing {id}");
        }
        assert_eq!(graph.reviewed_changes, vec![reviewed_change.clone()]);
        assert!(!graph.implementing_changes.contains(&reviewed_change));
        assert!(!graph
            .nodes
            .iter()
            .any(|node| node.id == "urn:review:unrelated"
                || node.id == "urn:subject:unrelated"
                || node.id == "urn:turn:two"));
        assert!(graph.missing_resources.is_empty());
    }
}

#[test]
fn review_selection_keeps_deterministic_caps_and_missing_evidence_diagnostics() {
    let (mut snapshot, root, _, _) = review_fixture();
    let graph = IntentGraph::from_snapshot(&snapshot, &root, 12).unwrap();
    assert!(graph.truncated);
    snapshot.nodes.reverse();
    snapshot.edges.reverse();
    let reverse = IntentGraph::from_snapshot(&snapshot, &root, 12).unwrap();
    assert_eq!(
        serde_json::to_value(graph).unwrap(),
        serde_json::to_value(reverse).unwrap()
    );
    snapshot
        .nodes
        .retain(|node| node.id != "urn:provenance:one");
    let graph = IntentGraph::from_snapshot(&snapshot, &root, 1000).unwrap();
    assert!(graph
        .missing_resources
        .contains(&"urn:provenance:one".into()));
}

fn recording_fixture() -> (WorkflowSnapshot, String, String, String, String, String) {
    let (mut snapshot, root, change, dependency, unrelated) = fixture();
    snapshot
        .edges
        .retain(|e| !matches!(e.kind, P::Implements | P::HasPlan | P::GovernsTurn));
    let (project, uid) = iri::parse_intent(&root).unwrap();
    let path = format!("intents/{uid}/intent.md");
    snapshot
        .nodes
        .iter_mut()
        .find(|n| n.id == root)
        .unwrap()
        .metadata = Some(serde_json::json!({"vault_path": path}));
    let artifact = iri::mint_file(&project, &format!(".vault/{path}"));
    let other_artifact = iri::mint_file(
        &project,
        ".vault/intents/01ARZ3NDEKTSV4RRFFQ69G5FAW/intent.md",
    );
    for file in [&artifact, &other_artifact] {
        snapshot.nodes.push(KgNode::new(file, C::File, file, "vcs"));
    }
    snapshot
        .edges
        .push(KgEdge::new(&change, &artifact, P::ModifiesFile));
    snapshot
        .edges
        .push(KgEdge::new(&unrelated, &other_artifact, P::ModifiesFile));
    (snapshot, root, change, dependency, unrelated, artifact)
}

#[test]
fn exposes_recorded_intent_evidence_without_inventing_implementation() {
    let (snapshot, root, change, dependency, unrelated, artifact) = recording_fixture();
    let graph = IntentGraph::from_snapshot(&snapshot, &root, 100).unwrap();
    assert_eq!(graph.recording_changes, vec![change.clone()]);
    assert_eq!(graph.intent_artifact.as_ref(), Some(&artifact));
    assert_eq!(graph.dependency_changes, vec![dependency]);
    assert!(graph.implementing_changes.is_empty());
    assert!(graph.captured_changes.is_empty());
    assert!(graph.declared_changes.is_empty());
    for id in [
        &change,
        &artifact,
        "urn:turn:one",
        "urn:provenance:one",
        "urn:file:shared",
    ] {
        assert!(graph.nodes.iter().any(|n| n.id == id), "missing {id}");
    }
    assert!(!graph
        .nodes
        .iter()
        .any(|n| n.id == unrelated || n.id == "urn:turn:two"));
    assert!(
        graph.edges.iter().all(|edge| snapshot.edges.contains(edge)),
        "the read must not synthesize semantic edges"
    );
    assert!(graph
        .diagnostics
        .iter()
        .any(|d| d.contains("recording evidence")));
    assert!(!graph
        .diagnostics
        .iter()
        .any(|d| d.starts_with("No implementing changes")));
}

#[test]
fn recording_evidence_never_fans_out_from_shared_files_or_other_projects() {
    let (mut snapshot, root, change, _, _, _) = recording_fixture();
    snapshot.edges.retain(|edge| {
        !(edge.from_id == change && edge.kind == P::ModifiesFile && edge.to_id.contains(".vault/"))
    });
    let (project, uid) = iri::parse_intent(&root).unwrap();
    let foreign = ProjectId::from_base32(&format!("B{}", "A".repeat(51))).unwrap();
    assert_ne!(project, foreign);
    let foreign_artifact = iri::mint_file(&foreign, &format!(".vault/intents/{uid}/intent.md"));
    snapshot.nodes.push(KgNode::new(
        &foreign_artifact,
        C::File,
        "same path, other project",
        "vcs",
    ));
    snapshot
        .edges
        .push(KgEdge::new(&change, &foreign_artifact, P::ModifiesFile));
    let graph = IntentGraph::from_snapshot(&snapshot, &root, 100).unwrap();
    assert!(graph.recording_changes.is_empty());
    assert!(!graph
        .nodes
        .iter()
        .any(|node| node.id == change || node.id == foreign_artifact));
}

#[test]
fn recording_evidence_limits_are_deterministic_and_primary_changes_are_not_dependency_only() {
    let (mut snapshot, root, change, dependency, _, artifact) = recording_fixture();
    snapshot
        .edges
        .push(KgEdge::new(&dependency, &artifact, P::ModifiesFile));
    let graph = IntentGraph::from_snapshot(&snapshot, &root, 100).unwrap();
    assert_eq!(graph.recording_changes.len(), 2);
    assert!(graph.recording_changes.contains(&change));
    assert!(graph.recording_changes.contains(&dependency));
    assert!(graph.dependency_changes.is_empty());
    for limit in [1, 2, 5, 10] {
        let capped = IntentGraph::from_snapshot(&snapshot, &root, limit).unwrap();
        assert!(capped.truncated);
        assert_eq!(capped.nodes.len(), limit);
        let mut reversed = snapshot.clone();
        reversed.nodes.reverse();
        reversed.edges.reverse();
        assert_eq!(
            serde_json::to_value(capped).unwrap(),
            serde_json::to_value(IntentGraph::from_snapshot(&reversed, &root, limit).unwrap())
                .unwrap()
        );
    }
}

#[test]
fn dependency_traversal_stops_at_direct_dependencies_and_never_expands_history() {
    let (mut snapshot, root, _change, dependency, _unrelated) = fixture();
    let (project, _) = iri::parse_intent(&root).unwrap();
    let other_intent = iri::mint_intent(&project, "01ARZ3NDEKTSV4RRFFQ69G5FAW").unwrap();
    let transitive_ancestor = iri::mint_change(&Hash::of(b"transitive ancestor"));
    for (id, class) in [
        (transitive_ancestor.as_str(), C::Change),
        ("urn:author:dep-only", C::Identity),
        ("urn:file:dep-only", C::File),
        ("urn:view:dep-only", C::View),
        ("urn:turn:dep-only", C::SessionTurn),
    ] {
        snapshot.nodes.push(KgNode::new(id, class, id, "fixture"));
    }
    for (from, to, p) in [
        (
            dependency.as_str(),
            transitive_ancestor.as_str(),
            P::DirectlyDependsOnChange,
        ),
        (dependency.as_str(), "urn:author:dep-only", P::AuthoredBy),
        (dependency.as_str(), "urn:file:dep-only", P::ModifiesFile),
        (dependency.as_str(), "urn:view:dep-only", P::DirectlyOnView),
        (dependency.as_str(), "urn:turn:dep-only", P::GeneratedBy),
        (dependency.as_str(), other_intent.as_str(), P::Implements),
    ] {
        snapshot.edges.push(KgEdge::new(from, to, p));
    }
    let graph = IntentGraph::from_snapshot(&snapshot, &root, 100).unwrap();
    assert_eq!(graph.dependency_changes, vec![dependency]);
    assert!(graph.nodes.iter().any(|n| n.id == "urn:finding:gap"));
    for excluded in [
        transitive_ancestor.as_str(),
        "urn:author:dep-only",
        "urn:file:dep-only",
        "urn:view:dep-only",
        "urn:turn:dep-only",
        other_intent.as_str(),
    ] {
        assert!(
            !graph.nodes.iter().any(|n| n.id == excluded),
            "dependency-only change must not expand {excluded}"
        );
    }
}

#[test]
fn review_change_dependencies_do_not_inflate_reviewed_changes_or_pull_transitive_history() {
    let (mut snapshot, root, _reviewer, reviewed_change) = review_fixture();
    let review_dep = iri::mint_change(&Hash::of(b"direct dep of reviewed change"));
    let review_grandparent = iri::mint_change(&Hash::of(b"transitive dep of reviewed change"));
    for id in [&review_dep, &review_grandparent] {
        snapshot
            .nodes
            .push(KgNode::new(id, C::Change, id, "fixture"));
    }
    snapshot.edges.push(KgEdge::new(
        &reviewed_change,
        &review_dep,
        P::DirectlyDependsOnChange,
    ));
    snapshot.edges.push(KgEdge::new(
        &review_dep,
        &review_grandparent,
        P::DirectlyDependsOnChange,
    ));
    let graph = IntentGraph::from_snapshot(&snapshot, &root, 1000).unwrap();
    assert_eq!(graph.reviewed_changes, vec![reviewed_change]);
    assert!(graph.dependency_changes.contains(&review_dep));
    assert!(!graph.dependency_changes.contains(&review_grandparent));
    assert!(!graph.nodes.iter().any(|n| n.id == review_grandparent));
}
