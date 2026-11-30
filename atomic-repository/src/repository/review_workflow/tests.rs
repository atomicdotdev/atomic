use super::*;
use crate::{IntentCreateOptions, IntentUpdateOptions};

fn setup(
    count: usize,
    high: bool,
) -> (
    Repository,
    tempfile::TempDir,
    Identity,
    KeyPair,
    ReviewSubject,
) {
    setup_fixture(count, high, false)
}

fn setup_fixture(
    count: usize,
    high: bool,
    draft: bool,
) -> (
    Repository,
    tempfile::TempDir,
    Identity,
    KeyPair,
    ReviewSubject,
) {
    let dir = tempfile::tempdir().unwrap();
    let mut repo = Repository::init(dir.path()).unwrap();
    repo.init_vault().unwrap();
    if draft {
        let base = repo.current_view().to_string();
        repo.create_draft_view("candidate", &base).unwrap();
        repo.switch_view(repo.require_working_copy_id().unwrap(), "candidate")
            .unwrap();
        std::fs::write(dir.path().join("lib.rs"), "pub fn answer() -> u8 { 42 }\n").unwrap();
        record_path(&repo, "lib.rs");
    }
    let pair = KeyPair::generate();
    let identity = Identity::new("reviewer", &pair);
    atomic_identity::IdentityStore::open(&repo.dot_dir().join("identities"))
        .unwrap()
        .save(&identity)
        .unwrap();
    let mut criteria = Vec::new();
    for i in 0..count {
        let work = repo
            .vault_intent_create(IntentCreateOptions {
                title: format!("Work {i}"),
                priority: None,
                assignee: None,
                labels: vec![],
                session_id: None,
                turn_id: None,
                kind: Some(if i == 0 { "feature" } else { "bug" }.into()),
            })
            .unwrap();
        let body = format!(":::why\nWork {i} matters.\n:::\n\n:::acceptance-criterion{{#{}-ac-1 status=met verifiedBy=test evidence=observed}}\nBehavior {i} works.\n:::\n\n:::task{{#{}-task-1 status=done criteria={}-ac-1}}\nImplement behavior.\n:::\n", work.uid, work.uid, work.uid);
        repo.vault_intent_update(
            &work.id,
            IntentUpdateOptions {
                status: Some("needs-review".into()),
                content: Some(body),
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        let inputs = bridge::read_intent(&repo, &work.id).unwrap();
        let signed =
            atomic_canonical::lift_and_attest(&inputs.frontmatter, &inputs.body, &identity, &pair)
                .unwrap();
        repo.vault_store(
            &bridge::attestation_vault_path(&repo, &work.id).unwrap(),
            VaultEntryType::Attestation,
            serde_json::to_vec(&signed).unwrap(),
            json!({"sourceContentHash":bridge::source_content_hash(&inputs)}).to_string(),
        )
        .unwrap();
        repo.vault_materialize(&bridge::attestation_vault_path(&repo, &work.id).unwrap())
            .unwrap();
        criteria.push(json!({"id":format!("urn:atomic:ac:{}-ac-1",work.uid),"intent":signed.id,"text":format!("Behavior {i} works."),"declared_status":"met","review_assessment":"unknown"}));
    }
    let members: Vec<_> = repo
        .effective_history(None)
        .unwrap()
        .iter()
        .map(|entry| entry.hash.to_base32())
        .collect();
    let scope = json!({"project":repo.project_id().unwrap().to_urn(),"view":repo.current_view(),"view_state":repo.get_view_info(repo.current_view()).unwrap().state.to_base32(),"selected_roots":[],"dependency_closure":members,"source_membership_hash":digest(&members).unwrap(),"intent_sources":{}});
    let findings = if high {
        json!([{"number":2,"id":"finding:high-example","passes":["blast_radius_risk"],"finding":{"severity":"high","summary":"An affected consumer needs migration."}}])
    } else {
        json!([])
    };
    let report = json!({"schema_version":3,"selection":{"kind":"view"},"graph":{"scope":scope,"passes":[{"pass":"anti_slop","status":"partial","detail":"Static evidence only"},{"pass":"intent_conformance","status":"pending","detail":"Assess evidence"},{"pass":"blast_radius_risk","status":"partial","detail":"Bounded caller context"}],"criteria":criteria,"findings":findings,"diagnostics":["One check unavailable"]}});
    let subject = repo.prepare_review_subject(report).unwrap();
    (repo, dir, identity, pair, subject)
}

fn finish_agent_checks(repo: &Repository, opened: &OpenReview) {
    let inputs = bridge::read_intent(repo, &opened.intent).unwrap();
    let mut body = String::new();
    for line in inputs.body.lines() {
        let human = line.contains("-ac-approval ")
            || line.contains("-task-approval ")
            || line.contains("-ac-finding-")
            || line.contains("-task-finding-");
        if line.starts_with(":::acceptance-criterion") && !human {
            body.push_str(&line.replace(
                "status=unmet",
                "status=met verifiedBy=agent evidence=inspected-recorded-evidence",
            ));
        } else if line.starts_with(":::task") && !human {
            body.push_str(&line.replace("status=open", "status=done"));
        } else {
            body.push_str(line);
        }
        body.push('\n');
    }
    repo.vault_intent_update(
        &opened.intent,
        IntentUpdateOptions {
            content: Some(body),
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
}

#[test]
fn publication_creates_minimal_review_without_claiming_human_approval() {
    let (repo, _dir, _, _, subject) = setup(2, true);
    let opened = repo.open_review_intent(&subject).unwrap();
    let inputs = bridge::read_intent(&repo, &opened.intent).unwrap();
    let node = bridge::lift(&inputs).unwrap();
    assert_eq!(node.kind, "review");
    assert_eq!(node.status, "in_progress");
    assert!(node.why.is_none());
    assert!(
        node.has_scope_in.is_empty()
            && node.has_scope_out.is_empty()
            && node.has_constraint.is_empty()
    );
    assert_eq!(
        node.depends_on
            .iter()
            .filter(|r| r.edge == "reviews")
            .count(),
        2
    );
    assert!(inputs.body.contains("F2 [high]"));
    assert!(inputs.frontmatter.get("approvedBy").is_none());
    assert!(node.has_task.iter().all(|t| t.task_status == "open"));
    assert_eq!(
        repo.open_review_intent(&subject).unwrap().intent,
        opened.intent
    );
}

#[test]
fn explicit_approval_completes_review_and_multiple_work_intents_with_fresh_signatures() {
    let (repo, _dir, identity, pair, subject) = setup(2, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let result = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert_eq!(result.completed.len(), 3);
    let did = atomic_canonical::did::did_for_public_key(&identity.public_key);
    for key in &result.completed {
        let inputs = bridge::read_intent(&repo, key).unwrap();
        assert_eq!(inputs.frontmatter["status"], "done");
        match bridge::load_attestation(&repo, key, &inputs).unwrap() {
            bridge::Attestation::Fresh(node) => {
                assert!(atomic_canonical::validate_intent(&node).conforms);
                atomic_canonical::verify(&node, &identity.public_key).unwrap();
            }
            _ => panic!("completion must leave a fresh signature for {key}"),
        }
    }
    let review = bridge::read_intent(&repo, &opened.intent).unwrap();
    assert_eq!(review.frontmatter["assignee"], did);
    assert_eq!(review.frontmatter["approvedBy"], did);
    let entry = repo
        .vault_retrieve(&format!(
            "{PREFIX}approvals/{}/approval.md",
            result.approval
        ))
        .unwrap()
        .unwrap();
    let approval: Value = serde_json::from_slice(&entry.content_bytes).unwrap();
    atomic_canonical::proof::verify_value(&approval, &identity.public_key).unwrap();
    assert_eq!(approval["subject"], subject.urn().unwrap());
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&opened.intent].status,
        "done"
    );
}

#[test]
fn high_findings_require_separate_exact_acceptance_even_if_markdown_claims_approval() {
    let (repo, _dir, identity, pair, subject) = setup(2, true);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let inputs = bridge::read_intent(&repo, &opened.intent).unwrap();
    repo.vault_intent_update(
        &opened.intent,
        IntentUpdateOptions {
            content: Some(
                inputs
                    .body
                    .replace(
                        "status=unmet",
                        "status=met verifiedBy=agent evidence=not-human-consent",
                    )
                    .replace("status=open", "status=done"),
            ),
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    let error = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap_err();
    assert!(error.to_string().contains("additional acceptance"));
    assert!(subject.work.iter().all(|w| bridge::lift(
        &bridge::read_intent(&repo, &w.key).unwrap()
    )
    .unwrap()
    .status
        == "needs-review"));
    let accepted = BTreeMap::from([(
        "F2".into(),
        "Compatibility migration is scheduled and exposure is accepted.".into(),
    )]);
    let result = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &accepted)
        .unwrap();
    let entry = repo
        .vault_retrieve(&format!(
            "{PREFIX}approvals/{}/approval.md",
            result.approval
        ))
        .unwrap()
        .unwrap();
    let approval: Value = serde_json::from_slice(&entry.content_bytes).unwrap();
    assert_eq!(approval["acceptedFindings"]["F2"], accepted["F2"]);
    assert_eq!(
        repo.review_intent_subject(&opened.intent)
            .unwrap()
            .priority_findings()[0]["finding"]["severity"],
        "high"
    );
}

#[test]
fn a_freshness_label_cannot_substitute_a_different_signed_implementation() {
    let (repo, _dir, identity, pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let inputs = bridge::read_intent(&repo, &subject.work[0].key).unwrap();
    let mut other = bridge::lift(&inputs).unwrap();
    other.title = "A different signed revision".into();
    let signed = atomic_canonical::proof::attest(other, &identity, &pair);
    repo.vault_store(
        &bridge::attestation_vault_path(&repo, &subject.work[0].key).unwrap(),
        VaultEntryType::Attestation,
        serde_json::to_vec(&signed).unwrap(),
        json!({"sourceContentHash":bridge::source_content_hash(&inputs)}).to_string(),
    )
    .unwrap();
    let error = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("does not describe the linked source"));
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&opened.intent].status,
        "in_progress"
    );
}

#[test]
fn incomplete_checklist_and_stale_link_never_partially_complete_work() {
    let (repo, _dir, identity, pair, subject) = setup(2, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    assert!(repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap_err()
        .to_string()
        .contains("incomplete"));
    finish_agent_checks(&repo, &opened);
    repo.vault_intent_update(
        &subject.work[1].key,
        IntentUpdateOptions {
            title: Some("Changed after review".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap_err()
        .to_string()
        .contains("changed since review"));
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&opened.intent].status,
        "in_progress"
    );
    for work in &subject.work {
        assert_eq!(
            repo.vault_manifest().unwrap().intents[&work.key].status,
            "needs-review"
        );
    }
}

#[test]
fn source_removal_of_required_review_checks_and_foreign_subject_are_rejected() {
    let (repo, _dir, identity, pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let mut inputs = bridge::read_intent(&repo, &opened.intent).unwrap();
    inputs.body = inputs
        .body
        .replace("Assess the anti_slop", "Silently ignore the anti_slop");
    repo.vault_intent_update(
        &opened.intent,
        IntentUpdateOptions {
            content: Some(inputs.body),
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap_err()
        .to_string()
        .contains("definitions changed"));
    let mut foreign = subject;
    foreign.scope.project = "foreign".into();
    assert!(repo
        .open_review_intent(&foreign)
        .unwrap_err()
        .to_string()
        .contains("foreign"));
}

#[test]
fn approval_preserves_unsynced_editor_work() {
    let (repo, _dir, identity, pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let file = repo.vault_dir().join(&subject.work[0].path);
    let mut text = std::fs::read_to_string(&file).unwrap();
    text.push_str("\nUser's unsynced note.\n");
    std::fs::write(&file, &text).unwrap();
    assert!(repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap_err()
        .to_string()
        .contains("unsynced"));
    assert_eq!(std::fs::read_to_string(file).unwrap(), text);
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&opened.intent].status,
        "in_progress"
    );
}

#[test]
fn batch_lease_rejection_rolls_back_every_status_and_attestation() {
    let (repo, _dir, _, _, subject) = setup(2, false);
    let first = repo.vault_intent_show(&subject.work[0].key).unwrap();
    let second = repo.vault_intent_show(&subject.work[1].key).unwrap();
    let mut stale = second.clone();
    stale.frontmatter_json = "{}".into();
    let mut done = first.clone();
    done.frontmatter_json = "{\"status\":\"done\"}".into();
    let before = repo.vault_manifest().unwrap().merkle;
    assert!(repo
        .vault_review_batch(&[
            (subject.work[0].path.clone(), Some(first.clone()), done),
            (subject.work[1].path.clone(), Some(stale), second)
        ])
        .is_err());
    assert_eq!(
        repo.vault_intent_show(&subject.work[0].key)
            .unwrap()
            .frontmatter_json,
        first.frontmatter_json
    );
    assert_eq!(repo.vault_manifest().unwrap().merkle, before);
}

#[test]
fn approval_roundtrips_through_sync_and_retries_without_new_signatures() {
    let (repo, _dir, identity, pair, subject) = setup(2, false);
    for work in &subject.work {
        repo.vault_materialize(&bridge::attestation_vault_path(&repo, &work.key).unwrap())
            .unwrap();
    }
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    // The retained subject has no disk export and must not be deleted by sync.
    repo.vault_record_working_copy().unwrap();
    let result = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    let before = repo.vault_manifest().unwrap().merkle;
    repo.vault_record_working_copy().unwrap();
    assert_eq!(repo.vault_manifest().unwrap().merkle, before);
    let retry = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert_eq!(result.approval, retry.approval);
    assert_eq!(repo.review_workflow_approvals().unwrap().len(), 1);
    assert_eq!(repo.vault_manifest().unwrap().merkle, before);

    // Simulate a crash after the database commit but before some disk effects.
    let approval = &repo.review_workflow_approvals().unwrap()[0];
    let leases: Vec<MaterializationLease> =
        serde_json::from_value(approval["materializations"].clone()).unwrap();
    for lease in leases {
        let path = repo.vault_dir().join(lease.path);
        match lease.expected_old {
            Some(bytes) => std::fs::write(path, bytes).unwrap(),
            None => std::fs::remove_file(path).unwrap(),
        }
    }
    let recovered = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert_eq!(recovered.approval, result.approval);
    assert!(repo.vault_scan_working_copy().unwrap().is_empty());
}

#[test]
fn selected_approver_is_assigned_without_rewriting_work_authorship() {
    let (repo, _dir, author, _, subject) = setup(2, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let pair = KeyPair::generate();
    let approver = Identity::new("different-human", &pair);
    let result = repo
        .approve_review_intent(&opened.intent, &approver, &pair, &BTreeMap::new())
        .unwrap();
    assert_eq!(
        result.approved_by,
        atomic_canonical::did::did_for_public_key(&approver.public_key)
    );
    for work in &subject.work {
        let inputs = bridge::read_intent(&repo, &work.key).unwrap();
        let bridge::Attestation::Fresh(node) =
            bridge::load_attestation(&repo, &work.key, &inputs).unwrap()
        else {
            panic!("expected fresh completion signature")
        };
        assert_eq!(
            node.attributed_to.as_deref(),
            Some(atomic_canonical::did::did_for_public_key(&author.public_key).as_str())
        );
        atomic_canonical::verify(&node, &approver.public_key).unwrap();
    }
    let snapshot = repo.workflow_snapshot().unwrap();
    assert!(snapshot
        .edges
        .iter()
        .any(|e| e.kind == atomic_core::kg::ontology::Predicate::ApprovedBy));
    assert!(snapshot
        .edges
        .iter()
        .any(|e| e.kind == atomic_core::kg::ontology::Predicate::ReviewSubjectLink));
}

#[test]
fn approval_accepts_file_edits_after_vault_sync_without_rematerializing_headers() {
    let (repo, _dir, identity, pair, subject) = setup(2, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let file = repo.vault_dir().join(&opened.path);
    let text = std::fs::read_to_string(&file).unwrap().replace(
        "evidence=inspected-recorded-evidence",
        "evidence=inspected-and-synced-recorded-evidence",
    );
    std::fs::write(&file, &text).unwrap();
    assert!(repo
        .vault_record_working_copy()
        .unwrap()
        .contains(&opened.path));
    assert!(repo.vault_scan_working_copy().unwrap().is_empty());
    let stored = repo.vault_intent_show(&opened.intent).unwrap();
    assert_ne!(text, super::super::vault::render_entry_to_markdown(&stored));
    let observed = std::fs::read(&file).unwrap();
    let result = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert_eq!(result.completed.len(), 3);
    let approval = &repo.review_workflow_approvals().unwrap()[0];
    let leases: Vec<MaterializationLease> =
        serde_json::from_value(approval["materializations"].clone()).unwrap();
    let lease = leases
        .iter()
        .find(|lease| lease.path == opened.path)
        .unwrap();
    assert_eq!(
        lease.expected_old.as_ref(),
        Some(&observed),
        "retain the real disk bytes, not a normalized or regenerated lease"
    );
    assert!(repo.vault_scan_working_copy().unwrap().is_empty());
}

#[test]
fn generated_metadata_and_equivalent_frontmatter_formatting_do_not_block_approval() {
    let (repo, _dir, identity, pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    for path in [
        &opened.path,
        &subject.work[0].path,
        &bridge::attestation_vault_path(&repo, &subject.work[0].key).unwrap(),
    ] {
        let file = repo.vault_dir().join(path);
        let original = std::fs::read_to_string(&file).unwrap();
        let (header, body) = original
            .strip_prefix("---\n")
            .unwrap()
            .split_once("\n---\n")
            .unwrap();
        let header = header
            .lines()
            .map(|line| {
                if line.starts_with("created_at:") {
                    "created_at: 2000-01-01T00:00:00Z"
                } else if line.starts_with("updated_at:") {
                    "updated_at: 2000-01-01T00:00:00Z"
                } else if line == "priority: medium" {
                    "priority: \"medium\""
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(
            file,
            format!("---\n# Editor formatting, not authored metadata.\n{header}\n---\n{body}"),
        )
        .unwrap();
    }
    assert!(repo.vault_scan_working_copy().unwrap().is_empty());
    repo.approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
}

#[test]
fn approval_still_rejects_unsynced_authored_frontmatter_with_unchanged_body() {
    let (repo, _dir, identity, pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let file = repo.vault_dir().join(&subject.work[0].path);
    let text = std::fs::read_to_string(&file)
        .unwrap()
        .replace("priority: medium", "priority: high");
    std::fs::write(&file, &text).unwrap();
    let error = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap_err();
    assert!(error.to_string().contains("unsynced edits"), "{error}");
    assert_eq!(std::fs::read_to_string(file).unwrap(), text);
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&opened.intent].status,
        "in_progress"
    );
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&subject.work[0].key].status,
        "needs-review"
    );
}

#[test]
fn approval_still_rejects_unsynced_attestation_body_edits() {
    let (repo, _dir, identity, pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let file = repo
        .vault_dir()
        .join(bridge::attestation_vault_path(&repo, &subject.work[0].key).unwrap());
    let text = format!(
        "{}\nUnsynced signature note.\n",
        std::fs::read_to_string(&file).unwrap()
    );
    std::fs::write(&file, &text).unwrap();
    let error = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap_err();
    assert!(
        error.to_string().contains("unsynced attestation edits"),
        "{error}"
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), text);
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&opened.intent].status,
        "in_progress"
    );
}

fn record_path(repo: &Repository, path: &str) {
    repo.add(
        repo.require_working_copy_id().unwrap(),
        path,
        crate::tracking::TrackingOptions::default(),
    )
    .unwrap();
    repo.record(
        repo.require_working_copy_id().unwrap(),
        atomic_core::change::ChangeHeader::new("review workflow fixture"),
        crate::record::RecordOptions::new()
            .with_all(true)
            .save_to_store(true)
            .apply_after_record(true)
            .enrich_kg(false),
    )
    .unwrap();
}

#[test]
fn publish_approval_records_new_and_modified_vault_files_and_is_repeatable() {
    let (repo, _dir, identity, pair, subject) = setup(2, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    // Track existing vault files so approval exercises modifications as well as
    // the newly authored vault file left by review preparation.
    record_path(&repo, ".vault");
    std::fs::write(
        repo.vault_dir().join("notes.md"),
        "Review preparation notes.\n",
    )
    .unwrap();
    let before = repo.effective_history(None).unwrap().len();
    let result = repo
        .publish_review_approval(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert!(repo.review_vault_pending_paths().unwrap().is_empty());
    assert!(repo.vault_retrieve("notes.md").unwrap().is_some());
    assert_eq!(repo.effective_history(None).unwrap().len(), before + 1);
    let repeated = repo
        .publish_review_approval(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert_eq!(repeated.approval, result.approval);
    assert_eq!(repo.effective_history(None).unwrap().len(), before + 1);
}

#[test]
fn publish_approval_refuses_mixed_changes_before_completing_review() {
    for (path, tracked) in [
        ("lib.rs", false),
        ("lib.rs", true),
        (".vault-lookalike.md", false),
    ] {
        let (repo, dir, identity, pair, subject) = setup_fixture(1, false, tracked);
        let opened = repo.open_review_intent(&subject).unwrap();
        finish_agent_checks(&repo, &opened);
        std::fs::write(dir.path().join(path), "unrelated user work\n").unwrap();
        let before = repo.effective_history(None).unwrap().len();
        let error = repo
            .publish_review_approval(&opened.intent, &identity, &pair, &BTreeMap::new())
            .unwrap_err();
        assert!(error.to_string().contains("outside .vault"), "{error}");
        assert_eq!(repo.effective_history(None).unwrap().len(), before);
        assert!(repo.review_workflow_approvals().unwrap().is_empty());
        assert_eq!(
            bridge::read_intent(&repo, &opened.intent)
                .unwrap()
                .frontmatter["status"],
            "in_progress"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(path)).unwrap(),
            "unrelated user work\n"
        );
    }
}

#[test]
fn publish_approval_finishes_recording_an_already_retained_approval() {
    let (repo, _dir, identity, pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let approved = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    let published = repo
        .publish_review_approval(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert_eq!(approved.approval, published.approval);
    assert!(repo.review_vault_pending_paths().unwrap().is_empty());
    assert_eq!(repo.review_workflow_approvals().unwrap().len(), 1);
}

struct NativeFixture {
    repo: Repository,
    _dir: tempfile::TempDir,
    target: String,
    review: OpenReview,
    approval: Option<ApprovalResult>,
}

fn native_fixture(approved: bool) -> NativeFixture {
    let (repo, dir, identity, pair, subject) = setup_fixture(2, false, true);
    let target = repo
        .get_view_info(repo.current_view())
        .unwrap()
        .parent_name
        .unwrap();
    let mut report = subject.report;
    let members: Vec<_> = repo
        .effective_history(Some(&target))
        .unwrap()
        .iter()
        .map(|entry| entry.hash.to_base32())
        .collect();
    report["view_comparison"] = json!({"to":{"view":target,"state":repo.get_view_info(&target).unwrap().state.to_base32(),"membership_hash":digest(&members).unwrap()}});
    let subject = repo.prepare_review_subject(report).unwrap();
    let review = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &review);
    let approval = if approved {
        Some(
            repo.approve_review_intent(&review.intent, &identity, &pair, &BTreeMap::new())
                .unwrap(),
        )
    } else {
        None
    };
    assert!(
        !repo.dot_dir().join("sessions").exists(),
        "native review must not create an agent session"
    );
    NativeFixture {
        repo,
        _dir: dir,
        target,
        review,
        approval,
    }
}

#[test]
fn native_approved_changes_allow_unrelated_target_content_to_advance() {
    let mut f = native_fixture(true);
    f.repo
        .switch_view(f.repo.require_working_copy_id().unwrap(), &f.target)
        .unwrap();
    std::fs::write(
        f.repo.root().join("unrelated.txt"),
        "Unrelated target change.\n",
    )
    .unwrap();
    record_path(&f.repo, "unrelated.txt");
    let result = f
        .repo
        .insert_from_view(crate::CrossViewInsertOptions::new("candidate", &f.target))
        .unwrap();
    assert_eq!(
        result.review_approval.unwrap().approval,
        f.approval.unwrap().approval
    );
    assert_eq!(
        f.repo
            .get_file_content_on_view("unrelated.txt", &f.target)
            .unwrap()
            .unwrap(),
        b"Unrelated target change.\n"
    );
}

#[test]
fn native_snapshot_approvals_without_new_transition_fields_remain_usable() {
    let (repo, _dir, identity, pair, subject) = setup_fixture(1, false, true);
    // Snapshot approvals intentionally retain the original whole-content form.
    let target = repo
        .get_view_info(repo.current_view())
        .unwrap()
        .parent_name
        .unwrap();
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    repo.approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert!(repo.review_workflow_approvals().unwrap()[0]["content_acceptance"].is_null());
    assert!(repo
        .insert_from_view(crate::CrossViewInsertOptions::new("candidate", target))
        .unwrap()
        .review_approval
        .is_some());
}

#[test]
fn publish_approval_leaves_clean_source_ready_for_explicit_insertion() {
    let (repo, _dir, identity, pair, subject) = setup_fixture(1, false, true);
    let target = repo
        .get_view_info(repo.current_view())
        .unwrap()
        .parent_name
        .unwrap();
    let before = repo.get_view_info(&target).unwrap().state;
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let approval = repo
        .publish_review_approval(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert!(repo.review_vault_pending_paths().unwrap().is_empty());
    assert_eq!(repo.get_view_info(&target).unwrap().state, before);
    let inserted = repo
        .insert_from_view(crate::CrossViewInsertOptions::new("candidate", &target))
        .unwrap();
    assert_eq!(
        inserted.review_approval.unwrap().approval,
        approval.approval
    );
    assert_eq!(
        repo.get_file_content_on_view("lib.rs", &target)
            .unwrap()
            .unwrap(),
        b"pub fn answer() -> u8 { 42 }\n"
    );
}

#[test]
fn native_approved_content_inserts_without_sessions_or_signer_authority_configuration() {
    use atomic_core::pristine::OperationTxnT;
    let f = native_fixture(true);
    // The approval carries its verification key; insertion need not resolve
    // original authors, grants or local identity-store/agent-session artifacts.
    std::fs::remove_dir_all(f.repo.dot_dir().join("identities")).unwrap();
    let result = f
        .repo
        .insert_from_view(crate::CrossViewInsertOptions::new("candidate", &f.target))
        .unwrap();
    let evidence = result.review_approval.unwrap();
    assert_eq!(evidence.approval, f.approval.unwrap().approval);
    assert_eq!(
        f.repo
            .get_file_content_on_view("lib.rs", &f.target)
            .unwrap()
            .unwrap(),
        b"pub fn answer() -> u8 { 42 }\n"
    );
    assert!(!f.repo.dot_dir().join("sessions").exists());
    let hash = Hash::from_base32(evidence.approval.as_bytes()).unwrap();
    assert!(f
        .repo
        .pristine()
        .read_txn()
        .unwrap()
        .list_operations()
        .unwrap()
        .iter()
        .any(|operation| {
            operation.payload().kind == atomic_core::operation::OperationKind::Insert
                && operation.payload().evidence.contains(&hash)
        }));
}

#[test]
fn native_insertion_accepts_recorded_review_metadata_and_reworded_changes() {
    let mut f = native_fixture(true);
    let original = f.repo.get_view_changes(None).unwrap().last().unwrap().1;
    let reworded = f
        .repo
        .reword_change(
            &original,
            "Equivalent content, different recorded structure",
            None,
        )
        .unwrap();
    assert_ne!(original, reworded.new_hash);
    let note = f.repo.vault_dir().join("scratch/review-note.md");
    std::fs::create_dir_all(note.parent().unwrap()).unwrap();
    std::fs::write(note, "Review metadata only.\n").unwrap();
    record_path(&f.repo, ".vault/scratch/review-note.md");
    let result = f
        .repo
        .insert_from_view(crate::CrossViewInsertOptions::new("candidate", &f.target))
        .unwrap();
    assert_eq!(
        result.review_approval.unwrap().approval,
        f.approval.unwrap().approval
    );
}

#[test]
fn native_change_and_hash_set_routes_consume_content_approval() {
    for recursive in [false, true] {
        let f = native_fixture(true);
        let hash = f.repo.get_view_changes(None).unwrap().last().unwrap().1;
        let options = crate::InsertOptions::default().view(&f.target);
        let result = if recursive {
            f.repo.insert_change_rec(&hash, options)
        } else {
            f.repo.insert_change(&hash, options)
        }
        .unwrap();
        assert_eq!(
            result.review_approval.unwrap().approval,
            f.approval.unwrap().approval
        );
    }
    let f = native_fixture(true);
    let hashes: Vec<_> = f
        .repo
        .get_view_changes(None)
        .unwrap()
        .iter()
        .map(|(_, hash)| *hash)
        .collect();
    let result = f.repo.cherry_pick(&hashes, "", Some(&f.target)).unwrap();
    assert!(result.review_approval.is_some());
}

#[test]
fn native_content_drift_is_not_an_authority_or_session_error() {
    let f = native_fixture(true);
    let before = f.repo.get_view_info(&f.target).unwrap().state;
    std::fs::write(
        f.repo.root().join("lib.rs"),
        "pub fn answer() -> u8 { 99 }\n",
    )
    .unwrap();
    record_path(&f.repo, "lib.rs");
    let error = f
        .repo
        .insert_from_view(crate::CrossViewInsertOptions::new("candidate", &f.target))
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("approved content does not match"),
        "{error}"
    );
    assert_eq!(f.repo.get_view_info(&f.target).unwrap().state, before);
}

#[cfg(unix)]
#[test]
fn native_approval_does_not_cover_changed_file_modes_or_paths() {
    use std::os::unix::fs::PermissionsExt;
    for rename in [false, true] {
        let f = native_fixture(true);
        let before = f.repo.get_view_info(&f.target).unwrap().state;
        let file = f.repo.root().join("lib.rs");
        if rename {
            std::fs::rename(&file, f.repo.root().join("renamed.rs")).unwrap();
            record_path(&f.repo, "renamed.rs");
        } else {
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode ^ 0o100)).unwrap();
            record_path(&f.repo, "lib.rs");
        }
        assert!(f
            .repo
            .insert_from_view(crate::CrossViewInsertOptions::new("candidate", &f.target))
            .unwrap_err()
            .to_string()
            .contains("approved content does not match"));
        assert_eq!(f.repo.get_view_info(&f.target).unwrap().state, before);
    }
}

#[test]
fn native_approval_does_not_authorize_an_incomplete_selected_result() {
    let (repo, _dir, identity, pair, subject) = setup_fixture(1, false, true);
    let first = repo.get_view_changes(None).unwrap().last().unwrap().1;
    let target = repo
        .get_view_info(repo.current_view())
        .unwrap()
        .parent_name
        .unwrap();
    std::fs::write(repo.root().join("second.rs"), "pub fn second() {}\n").unwrap();
    record_path(&repo, "second.rs");
    let members: Vec<_> = repo
        .effective_history(None)
        .unwrap()
        .iter()
        .map(|entry| entry.hash.to_base32())
        .collect();
    let mut report = subject.report;
    report["graph"]["scope"]["view_state"] = json!(repo
        .get_view_info(repo.current_view())
        .unwrap()
        .state
        .to_base32());
    report["graph"]["scope"]["source_membership_hash"] = json!(digest(&members).unwrap());
    report["graph"]["scope"]["dependency_closure"] = json!(members);
    let subject = repo.prepare_review_subject(report).unwrap();
    let review = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &review);
    repo.approve_review_intent(&review.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    let before = repo.get_view_info(&target).unwrap().state;
    assert!(repo
        .insert_from_view(
            crate::CrossViewInsertOptions::new("candidate", &target).only_changes(vec![first])
        )
        .unwrap_err()
        .to_string()
        .contains("approved content does not match"));
    assert_eq!(repo.get_view_info(&target).unwrap().state, before);
}

#[test]
fn published_native_review_requires_explicit_approval_but_plain_native_vcs_does_not_require_a_session(
) {
    let f = native_fixture(false);
    let before = f.repo.get_view_info(&f.target).unwrap().state;
    let error = f
        .repo
        .insert_from_view(crate::CrossViewInsertOptions::new("candidate", &f.target))
        .unwrap_err();
    assert!(
        error.to_string().contains("review is not approved"),
        "{error}"
    );
    assert_eq!(
        f.repo.vault_manifest().unwrap().intents[&f.review.intent].status,
        "in_progress"
    );
    assert_eq!(f.repo.get_view_info(&f.target).unwrap().state, before);
    let (repo, _dir, _, _, _) = setup_fixture(1, false, true);
    let target = repo
        .get_view_info(repo.current_view())
        .unwrap()
        .parent_name
        .unwrap();
    assert!(repo
        .insert_from_view(crate::CrossViewInsertOptions::new("candidate", target))
        .is_ok());
    assert!(!repo.dot_dir().join("sessions").exists());
}

#[test]
fn native_foreign_or_tampered_approvals_cannot_mutate_target_membership() {
    for foreign in [false, true] {
        let f = native_fixture(true);
        let before = f.repo.get_view_info(&f.target).unwrap().state;
        let mut approval = if foreign {
            native_fixture(true)
                .repo
                .review_workflow_approvals()
                .unwrap()
                .remove(0)
        } else {
            f.repo.review_workflow_approvals().unwrap().remove(0)
        };
        if !foreign {
            approval["reportHash"] = json!("tampered signed evidence");
        }
        let path = format!(
            "{PREFIX}approvals/{}/approval.md",
            digest(&approval).unwrap()
        );
        f.repo
            .vault_store(
                &path,
                VaultEntryType::Attestation,
                serde_json::to_vec(&approval).unwrap(),
                "{}".into(),
            )
            .unwrap();
        assert!(f
            .repo
            .insert_from_view(crate::CrossViewInsertOptions::new("candidate", &f.target))
            .is_err());
        assert_eq!(f.repo.get_view_info(&f.target).unwrap().state, before);
    }
}

#[test]
fn recording_only_selected_review_lifecycle_does_not_require_review_of_itself() {
    let (repo, _dir, identity, pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    record_path(&repo, &format!(".vault/{}", opened.path));
    repo.approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
}

#[test]
fn recorded_code_drift_blocks_completion() {
    let (repo, dir, identity, pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    std::fs::write(dir.path().join("new.rs"), "pub fn new_code() {}\n").unwrap();
    record_path(&repo, "new.rs");
    let error = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap_err();
    assert!(
        error.to_string().contains("recorded source bytes"),
        "{error}"
    );
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&opened.intent].status,
        "in_progress"
    );
}
