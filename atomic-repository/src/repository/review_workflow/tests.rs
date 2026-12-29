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
        let body = format!(":::why\nWork {i} matters.\n:::\n\n:::acceptance-criterion{{#{}-ac-1 status=met verifiedBy=test evidence=check:fixture}}\nBehavior {i} works.\n:::\n\n:::task{{#{}-task-1 status=done criteria={}-ac-1}}\nImplement behavior.\n:::\n", work.uid, work.uid, work.uid);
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
    let report = json!({"schema_version":3,"selection":{"kind":"intent"},"graph":{"scope":scope,"passes":[{"pass":"anti_slop","status":"partial","detail":"Static evidence only"},{"pass":"intent_conformance","status":"pending","detail":"Assess evidence"},{"pass":"blast_radius_risk","status":"partial","detail":"Bounded caller context"}],"criteria":criteria,"findings":findings,"diagnostics":["One check unavailable"]}});
    let mut report = report;
    report["graph"]["nodes"] = json!([{"id":"check:fixture","kind":"check","properties":{"change":"fixture:recorded","path":"lib.rs","rule":"structural.syntax","status":"completed","detail":"synthetic producer control for workflow tests"}}]);
    report["graph"]["findings"].as_array_mut().unwrap().push(json!({"id":"finding:syntax-fixture","number":1,"finding":{"analyzer":"synthetic-producer","change":"fixture:recorded","summary":"A concrete synthetic observation","locations":[{"path":"lib.rs","side":"after","start_line":1,"end_line":1}],"requirement_or_rule":{"id":"structural.syntax","explanation":"workflow protocol control"},"evidence":[{"kind":"source","reference":"fixture:recorded/lib.rs:1","observation":"synthetic observed syntax"}],"introduced_by_change":{"status":"unknown","rationale":"protocol fixture"},"severity":"info","confidence":"low","proposed_correction":"inspect the fixture"}}));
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
        } else if line.starts_with("::review-card{") {
            body.push_str(&line.replace("outcome=pending", "outcome=met rationale=\"Inspected this exact criterion against its retained result\" evidence=\"check:fixture\""));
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
fn unavailable_machine_evidence_does_not_remove_original_criterion_judgments() {
    for status in ["skipped", "error"] {
        let (repo, _dir, _, _, subject) = setup(1, false);
        let mut report = subject.report;
        report["graph"]["nodes"][0]["properties"]["status"] = json!(status);
        let subject = repo.prepare_review_subject(report).unwrap();
        let plan = subject.criterion_review.as_ref().unwrap();
        assert_eq!(plan.cards.len(), 1);
        assert!(plan.cards[0].result["observations"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(!plan.diagnostics.is_empty());
        let markdown = subject.markdown("EMPTY").unwrap();
        assert_eq!(markdown.matches(":::task{").count(), 1);
        assert!(!markdown.contains("ac-approval"));
        repo.open_review_intent(&subject).unwrap();
    }
}

#[test]
fn new_generation_rejects_view_and_multi_source_reports_without_creating_work() {
    let (repo, _dir, _, _, subject) = setup(1, false);
    let before = repo.vault_manifest().unwrap().intents.len();
    let mut view = subject.report.clone();
    view["selection"]["kind"] = json!("view");
    assert!(repo
        .prepare_review_subject(view)
        .unwrap_err()
        .to_string()
        .contains("view review"));
    let other = repo
        .vault_intent_create(IntentCreateOptions {
            title: "Another source".into(),
            priority: None,
            assignee: None,
            labels: vec![],
            session_id: None,
            turn_id: None,
            kind: None,
        })
        .unwrap();
    let original = bridge::read_intent(&repo, &subject.work[0].key).unwrap();
    let original_uid = original.frontmatter["uid"].as_str().unwrap();
    repo.vault_intent_update(
        &other.id,
        IntentUpdateOptions {
            status: Some("needs-review".into()),
            content: Some(original.body.replace(original_uid, &other.uid)),
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut report = subject.report;
    let mut criterion = report["graph"]["criteria"][0].clone();
    criterion["intent"] = json!(format!("urn:atomic:intent:{}", other.uid));
    criterion["id"] = json!(format!("urn:atomic:ac:{}-ac-1", other.uid));
    report["graph"]["criteria"]
        .as_array_mut()
        .unwrap()
        .push(criterion);
    assert!(repo
        .prepare_review_subject(report)
        .unwrap_err()
        .to_string()
        .contains("exactly one source intent"));
    assert_eq!(repo.vault_manifest().unwrap().intents.len(), before + 1);
}

#[test]
fn every_original_ac_has_one_judgment_regardless_of_observation_count() {
    let (repo, _dir, _, _, subject) = setup(1, false);
    let source = bridge::read_intent(&repo, &subject.work[0].key).unwrap();
    let uid = source.frontmatter["uid"].as_str().unwrap();
    let body = format!("{}\n:::acceptance-criterion{{#{uid}-ac-2 status=met verifiedBy=fixture evidence=no-machine-observation}}\nA second original requirement.\n:::\n", source.body.replace("evidence=check:fixture", "evidence=lib.rs"));
    repo.vault_intent_update(
        &subject.work[0].key,
        IntentUpdateOptions {
            content: Some(body),
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut report = subject.report;
    let mut observation = report["graph"]["nodes"][0].clone();
    observation["id"] = json!("check:second-observation");
    report["graph"]["nodes"]
        .as_array_mut()
        .unwrap()
        .push(observation);
    let subject = repo.prepare_review_subject(report).unwrap();
    let plan = subject.criterion_review.as_ref().unwrap();
    assert_eq!(plan.criteria.len(), 2);
    assert_eq!(plan.cards.len(), 2);
    assert_eq!(
        plan.cards
            .iter()
            .map(|card| card.result["observations"].as_array().unwrap().len())
            .sum::<usize>(),
        2
    );
    let markdown = subject.markdown("REVIEW").unwrap();
    assert_eq!(markdown.matches(":::task{").count(), 2);
    assert!(!markdown.contains(":::acceptance-criterion{"));
    assert!(!markdown.contains("-task-approval"));
    let opened = repo.open_review_intent(&subject).unwrap();
    assert_eq!(
        repo.open_review_intent(&subject).unwrap().intent,
        opened.intent
    );
    let mut report = subject.report;
    report["graph"]["diagnostics"] = json!(["changed report"]);
    let changed = repo.prepare_review_subject(report).unwrap();
    assert!(repo
        .open_review_intent(&changed)
        .unwrap_err()
        .to_string()
        .contains("already has open review"));
}

#[test]
fn view_coverage_reuses_signed_judgments_and_invalidates_intent_or_content_drift() {
    let (repo, dir, identity, pair, subject) = setup_fixture(1, false, true);
    let source = subject.work[0].intent.clone();
    let sources = vec![source.clone()];
    assert!(repo.review_coverage(repo.current_view(), &sources).unwrap()[&source].is_empty());
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let result = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert_eq!(
        repo.review_coverage(repo.current_view(), &sources).unwrap()[&source],
        vec![result.approval]
    );
    let inventory = repo.vault_manifest().unwrap().intents.len();
    repo.review_coverage(repo.current_view(), &sources).unwrap();
    assert_eq!(repo.vault_manifest().unwrap().intents.len(), inventory);
    std::fs::write(dir.path().join("lib.rs"), "pub fn answer() -> u8 { 0 }\n").unwrap();
    record_path(&repo, "lib.rs");
    assert!(repo.review_coverage(repo.current_view(), &sources).unwrap()[&source].is_empty());
}

#[test]
fn one_source_approval_cannot_authorize_unreviewed_neighbour_intents() {
    let (repo, _dir, identity, pair, subject) = setup_fixture(1, false, true);
    let other = repo
        .vault_intent_create(IntentCreateOptions {
            title: "Another included source".into(),
            priority: None,
            assignee: None,
            labels: vec![],
            session_id: None,
            turn_id: None,
            kind: None,
        })
        .unwrap();
    let original = bridge::read_intent(&repo, &subject.work[0].key).unwrap();
    let uid = original.frontmatter["uid"].as_str().unwrap();
    repo.vault_intent_update(
        &other.id,
        IntentUpdateOptions {
            content: Some(original.body.replace(uid, &other.uid)),
            status: Some("needs-review".into()),
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    let inputs = bridge::read_intent(&repo, &other.id).unwrap();
    let signed =
        atomic_canonical::lift_and_attest(&inputs.frontmatter, &inputs.body, &identity, &pair)
            .unwrap();
    let path = bridge::attestation_vault_path(&repo, &other.id).unwrap();
    repo.vault_store(
        &path,
        VaultEntryType::Attestation,
        serde_json::to_vec(&signed).unwrap(),
        json!({"sourceContentHash":bridge::source_content_hash(&inputs)}).to_string(),
    )
    .unwrap();
    repo.vault_materialize(&path).unwrap();
    let mut report = subject.report.clone();
    report["graph"]["criteria"][0]["id"] = json!(format!("urn:atomic:ac:{}-ac-1", other.uid));
    report["graph"]["criteria"][0]["intent"] = json!(signed.id);
    report["graph"]["scope"]["intent_sources"][subject.work[0].intent.as_str()] =
        json!(bridge::source_content_hash(&original));
    report["graph"]["scope"]["intent_sources"][signed.id.as_str()] =
        json!(bridge::source_content_hash(&inputs));
    let second_subject = repo.prepare_review_subject(report).unwrap();
    let second = repo.open_review_intent(&second_subject).unwrap();
    let first = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &first);
    repo.approve_review_intent(&first.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    let target = repo
        .get_view_info(repo.current_view())
        .unwrap()
        .parent_name
        .unwrap();
    let selected = repo.effective_history(None).unwrap()[0].hash;
    assert!(repo
        .native_review_for_insert(&target, &[selected])
        .err()
        .unwrap()
        .to_string()
        .contains("review coverage"));
    // First-source completion changed shared snapshot context, not the second
    // source's implementation or judgment. It must not trigger another review.
    finish_agent_checks(&repo, &second);
    repo.approve_review_intent(&second.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert!(repo
        .native_review_for_insert(&target, &[selected])
        .unwrap()
        .approval
        .is_some());
}

#[test]
fn approval_binds_each_original_criterion_task_card_result_and_human_identity() {
    let (repo, _dir, identity, pair, subject) = setup(1, false);
    let plan = subject.criterion_review.as_ref().unwrap();
    let opened = repo.open_review_intent(&subject).unwrap();
    let draft = bridge::lift(&bridge::read_intent(&repo, &opened.intent).unwrap()).unwrap();
    let task = draft
        .has_task
        .iter()
        .find(|task| task.review_card.is_some())
        .unwrap();
    assert_eq!(
        task.satisfies.as_slice(),
        std::slice::from_ref(&plan.criteria[0].criterion)
    );
    assert_eq!(
        task.review_card.as_ref().unwrap().outcome,
        CardOutcome::Pending
    );
    assert!(task.review_card.as_ref().unwrap().approved_by.is_none());
    assert!(!draft
        .has_acceptance_criterion
        .iter()
        .any(|ac| ac.id == plan.criteria[0].criterion));
    finish_agent_checks(&repo, &opened);
    repo.approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    let approvals = repo.review_workflow_approvals().unwrap();
    let approval = &approvals[0];
    assert_eq!(approval["schema"], "atomic.review-approval.v2");
    assert_eq!(approval["criterionReviews"].as_array().unwrap().len(), 1);
    assert_eq!(
        approval["criterionReviews"][0]["criterion"],
        plan.criteria[0].criterion
    );
    assert_eq!(approval["criterionReviews"][0]["task"], task.id);
    assert_eq!(
        approval["criterionReviews"][0]["result"],
        plan.cards[0].result
    );
    let done = bridge::lift(&bridge::read_intent(&repo, &opened.intent).unwrap()).unwrap();
    let did = atomic_canonical::did::did_for_public_key(&identity.public_key);
    let card = done
        .has_task
        .iter()
        .find_map(|task| task.review_card.as_ref())
        .unwrap();
    assert_eq!(card.approved_by.as_deref(), Some(did.as_str()));
    let mut forged = approval.clone();
    forged["criterionReviews"][0]["result"] = json!({"forged":true});
    assert!(verified_approval(&serde_json::to_vec(&forged).unwrap()).is_err());
    let mut wrong_criterion = approval.clone();
    wrong_criterion["criterionReviews"][0]["criterion"] = json!("urn:atomic:ac:FOREIGN-ac-1");
    let resigned = atomic_canonical::proof::attest_value(wrong_criterion, &identity, &pair);
    verified_approval(&serde_json::to_vec(&resigned).unwrap()).unwrap();
    assert!(subject.validate_card_approval(&resigned).is_err());
    let snapshot = repo.workflow_snapshot().unwrap();
    assert!(snapshot
        .nodes
        .iter()
        .any(|node| node.metadata.as_ref().is_some_and(|meta| {
            meta["reviewCard"]["reviewedCriterion"] == plan.criteria[0].criterion
                && meta["reviewCard"]["approvedBy"] == did
        })));
}

#[test]
fn altered_foreign_unevidenced_unmet_and_prefilled_card_judgments_refuse_approval() {
    for mutation in 0..5 {
        let (repo, _dir, identity, pair, subject) = setup(1, false);
        let opened = repo.open_review_intent(&subject).unwrap();
        finish_agent_checks(&repo, &opened);
        let inputs = bridge::read_intent(&repo, &opened.intent).unwrap();
        let mut body = String::new();
        for line in inputs.body.lines() {
            let mut line = line.to_owned();
            if line.starts_with("::review-card{") {
                line = match mutation {
                    0 => line.replace(
                        &format!(
                            "card={}",
                            subject.criterion_review.as_ref().unwrap().cards[0]
                                .assessment
                                .card
                        ),
                        "card=check:foreign",
                    ),
                    1 => line.replace(
                        &format!(
                            "criterion={}",
                            subject.criterion_review.as_ref().unwrap().criteria[0].criterion
                        ),
                        "criterion=urn:atomic:ac:FOREIGN-ac-1",
                    ),
                    2 => line.replace("outcome=met", "outcome=unmet"),
                    3 => line.replace("evidence=\"check:fixture\"", "evidence=\"\""),
                    _ => line.replacen('}', " approvedBy=did:atomic:FORGED}", 1),
                };
            }
            body.push_str(&line);
            body.push('\n');
        }
        assert_ne!(body, inputs.body);
        repo.vault_intent_update(
            &opened.intent,
            IntentUpdateOptions {
                content: Some(body),
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            repo.approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
                .is_err(),
            "mutation {mutation} was approved"
        );
        assert!(repo.review_workflow_approvals().unwrap().is_empty());
        assert_eq!(
            repo.vault_manifest().unwrap().intents[&subject.work[0].key].status,
            "needs-review"
        );
    }
}

#[test]
fn missing_machine_observations_require_an_explicit_criterion_judgment() {
    let (repo, _dir, identity, pair, subject) = setup_fixture(1, false, true);
    let uncovered = subject.work[0].key.clone();
    let old = bridge::read_intent(&repo, &uncovered).unwrap();
    repo.vault_intent_update(
        &uncovered,
        IntentUpdateOptions {
            content: Some(
                old.body
                    .replace("evidence=check:fixture", "evidence=check:unavailable"),
            ),
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    let subject = repo.prepare_review_subject(subject.report).unwrap();
    assert_eq!(subject.criterion_review.as_ref().unwrap().cards.len(), 1);
    assert!(
        subject.criterion_review.as_ref().unwrap().cards[0].result["observations"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let opened = repo.open_review_intent(&subject).unwrap();
    assert!(repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .is_err());
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&uncovered].status,
        "needs-review"
    );
    assert!(repo.review_workflow_approvals().unwrap().is_empty());
    let target = repo
        .get_view_info(repo.current_view())
        .unwrap()
        .parent_name
        .unwrap();
    let selected = repo.effective_history(None).unwrap()[0].hash;
    assert!(repo.native_review_for_insert(&target, &[selected]).is_err());
}

#[test]
fn retained_v1_subjects_remain_readable_but_cannot_generate_new_reviews() {
    let (repo, _dir, _, _, mut subject) = setup(1, false);
    subject.schema = SCHEMA.into();
    subject.criterion_review = None;
    let before = serde_json::to_vec(&subject).unwrap();
    assert!(!String::from_utf8_lossy(&before).contains("criterion_review"));
    let hash = subject.hash().unwrap();
    repo.vault_store(
        &format!("{PREFIX}{hash}/subject.md"),
        VaultEntryType::ToolResult,
        before.clone(),
        "{}".into(),
    )
    .unwrap();
    let retained = repo
        .retained_review_subject(&subject.urn().unwrap())
        .unwrap();
    assert_eq!(serde_json::to_vec(&retained).unwrap(), before);
    assert!(repo
        .open_review_intent(&retained)
        .unwrap_err()
        .to_string()
        .contains("historical"));
}

#[test]
fn historical_signed_v1_and_v2_artifacts_keep_their_bytes_and_verification() {
    for schema in [SCHEMA, CRITERION_SCHEMA] {
        let (repo, _dir, identity, pair, mut subject) = setup(1, false);
        subject.schema = schema.into();
        subject.criterion_review = if schema == SCHEMA {
            None
        } else {
            let source =
                bridge::lift(&bridge::read_intent(&repo, &subject.work[0].key).unwrap()).unwrap();
            Some(ReviewWorklist::construct(
                &subject.report,
                criterion_sources(&source, &subject.scope.view_state),
            ))
        };
        let bytes = serde_json::to_vec(&subject).unwrap();
        repo.vault_store(
            &format!("{PREFIX}{}/subject.md", subject.hash().unwrap()),
            VaultEntryType::ToolResult,
            bytes.clone(),
            "{}".into(),
        )
        .unwrap();
        let did = atomic_canonical::did::did_for_public_key(&identity.public_key);
        let bindings: Vec<_> = subject
            .criterion_review
            .iter()
            .flat_map(|plan| &plan.cards)
            .map(|card| {
                json!({
                    "task":format!("urn:atomic:task:HISTORICAL-task-card-{}", card.id),
                    "intent":card.assessment.intent,"criterion":card.assessment.criterion,
                    "card":card.assessment.card,"resultHash":card.assessment.result_hash,
                    "result":card.result,"outcome":"met","rationale":"Historical fixture judgment",
                    "evidence":"Historical recorded evidence","approvedBy":did,
                })
            })
            .collect();
        let approval = atomic_canonical::proof::attest_value(
            json!({
                "schema":if schema == SCHEMA {"atomic.review-approval.v1"} else {"atomic.review-approval.v2"},
                "project":subject.scope.project,"subject":subject.urn().unwrap(),"reportHash":subject.report_hash,
                "outcome":"approved","approvedBy":did,"signedBy":did,"publicKey":identity.public_key.to_base32(),
                "coverageComplete":true,"criterionReviews":bindings,
            }),
            &identity,
            &pair,
        );
        let signed_bytes = serde_json::to_vec(&approval).unwrap();
        repo.vault_store(
            &format!(
                "{PREFIX}approvals/{}/approval.md",
                digest(&approval).unwrap()
            ),
            VaultEntryType::Attestation,
            signed_bytes.clone(),
            "{}".into(),
        )
        .unwrap();
        assert_eq!(
            repo.review_workflow_approvals().unwrap(),
            vec![approval.clone()]
        );
        let retained = repo
            .retained_review_subject(&subject.urn().unwrap())
            .unwrap();
        assert_eq!(serde_json::to_vec(&retained).unwrap(), bytes);
        retained
            .validate_card_approval(&verified_approval(&signed_bytes).unwrap())
            .unwrap();
        assert!(repo.open_review_intent(&retained).is_err());
    }
}

#[test]
fn publication_creates_minimal_review_without_claiming_human_approval() {
    let (repo, _dir, _, _, subject) = setup(1, true);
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
        1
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
fn explicit_approval_completes_review_and_one_source_intent_with_fresh_signatures() {
    let (repo, _dir, identity, pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let result = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert_eq!(result.completed.len(), 2);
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
    let (repo, _dir, identity, pair, subject) = setup(1, true);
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
    let (repo, _dir, identity, pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    assert!(repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap_err()
        .to_string()
        .contains("incomplete"));
    finish_agent_checks(&repo, &opened);
    repo.vault_intent_update(
        &subject.work[0].key,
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
    assert!(inputs.body.contains("Behavior 0 works."));
    inputs.body = inputs.body.replace(
        "Behavior 0 works.",
        "Silently ignore the original criterion",
    );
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
    let (repo, _dir, _, _, subject) = setup(1, false);
    let review = repo.open_review_intent(&subject).unwrap();
    let first = repo.vault_intent_show(&subject.work[0].key).unwrap();
    let second = repo.vault_intent_show(&review.intent).unwrap();
    let mut stale = second.clone();
    stale.frontmatter_json = "{}".into();
    let mut done = first.clone();
    done.frontmatter_json = "{\"status\":\"done\"}".into();
    let before = repo.vault_manifest().unwrap().merkle;
    assert!(repo
        .vault_review_batch(&[
            (subject.work[0].path.clone(), Some(first.clone()), done),
            (review.path.clone(), Some(stale), second)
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
    let (repo, _dir, identity, pair, subject) = setup(1, false);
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
    let (repo, _dir, author, _, subject) = setup(1, false);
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
    let (repo, _dir, identity, pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let file = repo.vault_dir().join(&opened.path);
    let text = std::fs::read_to_string(&file).unwrap().replace(
        "evidence=\"check:fixture\"",
        "evidence=\"check:fixture synced inspection\"",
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
    assert_eq!(result.completed.len(), 2);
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
fn approval_does_not_auto_record_or_synchronize_unrelated_vault_files() {
    let (repo, _dir, identity, pair, subject) = setup(1, false);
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
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert!(repo.vault_retrieve("notes.md").unwrap().is_none());
    assert_eq!(repo.effective_history(None).unwrap().len(), before);
    let repeated = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert_eq!(repeated.approval, result.approval);
    assert_eq!(repo.effective_history(None).unwrap().len(), before);
}

#[test]
fn approval_preserves_unrelated_work_without_recording_it() {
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
        repo.approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
            .unwrap();
        assert_eq!(repo.effective_history(None).unwrap().len(), before);
        assert_eq!(repo.review_workflow_approvals().unwrap().len(), 1);
        assert_eq!(
            bridge::read_intent(&repo, &opened.intent)
                .unwrap()
                .frontmatter["status"],
            "done"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(path)).unwrap(),
            "unrelated user work\n"
        );
    }
}

#[test]
fn repeated_approval_reuses_an_already_retained_signature() {
    let (repo, _dir, identity, pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let approved = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    let published = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert_eq!(approved.approval, published.approval);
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
    let (repo, dir, identity, pair, subject) = setup_fixture(1, false, true);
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
fn approval_leaves_target_unchanged_until_explicit_insertion() {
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
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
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

fn force_unsigned_done(repo: &Repository, key: &str) {
    use atomic_core::pristine::{MutTxnT, VaultMutTxnT, VaultTxnT};

    let path = repo.vault_intent_path(key).unwrap().unwrap();
    let entry = repo.vault_intent_show(key).unwrap();
    let mut fm: serde_json::Map<String, Value> =
        serde_json::from_str(&entry.frontmatter_json).unwrap();
    fm.insert("status".into(), json!("done"));
    fm.insert("doneSubstanceHash".into(), json!("blake3:deadbeef"));
    let new_fm = serde_json::to_string(&fm).unwrap();
    repo.vault_store(&path, VaultEntryType::Intent, entry.content_bytes, new_fm)
        .unwrap();
    {
        let mut txn = repo.pristine.write_txn().unwrap();
        let mut manifest = txn.get_vault_manifest().unwrap();
        if let Some(summary) = manifest.intents.get_mut(key) {
            summary.status = "done".into();
            summary.done_substance_hash = Some("blake3:deadbeef".into());
        }
        txn.put_vault_manifest(&manifest).unwrap();
        txn.commit().unwrap();
    }
    repo.vault_materialize(&path).unwrap();
}

#[test]
fn a_done_status_edited_on_disk_cannot_ride_in_on_an_update_that_names_no_status() {
    let (repo, _dir, _identity, _pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    let source_key = subject.work[0].key.clone();
    finish_agent_checks(&repo, &opened);

    // The file says `done`, but no gate has seen that transition yet.
    for (key, path, from) in [
        (&source_key, &subject.work[0].path, "status: needs-review"),
        (&opened.intent, &opened.path, "status: in_progress"),
    ] {
        let disk = repo.vault_dir().join(path);
        let original = std::fs::read_to_string(&disk).unwrap();
        std::fs::write(&disk, original.replacen(from, "status: done", 1)).unwrap();

        let err = repo
            .vault_intent_update(
                key,
                IntentUpdateOptions {
                    priority: Some("high".into()),
                    ..Default::default()
                },
            )
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("--approve"),
            "an update without a status must not store an unsigned done for {key}: {err}"
        );
        assert_ne!(
            repo.vault_manifest().unwrap().intents[key].status,
            "done",
            "{key}"
        );
        let stored = repo.vault_intent_show(key).unwrap();
        assert!(
            !stored.frontmatter_json.contains("\"status\":\"done\""),
            "{key}: {}",
            stored.frontmatter_json
        );
        std::fs::write(&disk, &original).unwrap();
    }
}

#[test]
fn one_refused_intent_does_not_stop_the_rest_of_the_vault_from_syncing() {
    let (repo, _dir, _identity, _pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    finish_agent_checks(&repo, &opened);
    let refused_key = subject.work[0].key.clone();

    // The source intent is marked done by hand; the review intent gets an ordinary edit.
    let refused_disk = repo.vault_dir().join(&subject.work[0].path);
    let refused_text = std::fs::read_to_string(&refused_disk).unwrap();
    std::fs::write(
        &refused_disk,
        refused_text.replacen("status: needs-review", "status: done", 1),
    )
    .unwrap();
    let other_disk = repo.vault_dir().join(&opened.path);
    let other_text = std::fs::read_to_string(&other_disk).unwrap();
    assert!(other_text.contains("priority: medium"), "{other_text}");
    std::fs::write(
        &other_disk,
        other_text.replacen("priority: medium", "priority: high", 1),
    )
    .unwrap();

    // The refusal is still reported, and names the intent.
    let err = repo.vault_record_working_copy().unwrap_err().to_string();
    assert!(
        err.contains(&refused_key) && err.contains("--approve"),
        "{err}"
    );
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&refused_key].status,
        "needs-review"
    );
    // The ordinary edit reached the vault whichever order the two were scanned in.
    let stored = repo.vault_intent_show(&opened.intent).unwrap();
    assert!(
        stored.frontmatter_json.contains("\"priority\":\"high\""),
        "{}",
        stored.frontmatter_json
    );
}

#[test]
fn unsigned_done_transitions_are_refused_by_update_and_vault_sync() {
    let (repo, _dir, _identity, _pair, subject) = setup(1, false);
    let opened = repo.open_review_intent(&subject).unwrap();
    let source_key = subject.work[0].key.clone();
    finish_agent_checks(&repo, &opened);

    // `atomic intent update <REVIEW> --status done` is refused.
    let err = repo
        .vault_intent_update(
            &opened.intent,
            IntentUpdateOptions {
                status: Some("done".into()),
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("--approve"),
        "expected approval guidance for review intent: {err}"
    );
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&opened.intent].status,
        "in_progress"
    );

    // `atomic intent update <SOURCE> --status done` is refused while review workflow is active.
    let err = repo
        .vault_intent_update(
            &source_key,
            IntentUpdateOptions {
                status: Some("done".into()),
                ..Default::default()
            },
        )
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("--approve") && err.contains(&source_key),
        "expected approval guidance for source intent: {err}"
    );
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&source_key].status,
        "needs-review"
    );

    // Manual edit of review intent `.vault/.../intent.md` to `status: done` + `vault sync` is refused.
    let rev_disk = repo.vault_dir().join(&opened.path);
    let original_rev = std::fs::read_to_string(&rev_disk).unwrap();
    let edited_rev = original_rev.replacen("status: in_progress", "status: done", 1);
    std::fs::write(&rev_disk, &edited_rev).unwrap();
    let err = repo.vault_record_working_copy().unwrap_err().to_string();
    assert!(
        err.contains("--approve"),
        "manual disk edit of review intent to done must be refused by vault sync: {err}"
    );
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&opened.intent].status,
        "in_progress"
    );
    std::fs::write(&rev_disk, &original_rev).unwrap();

    // Manual edit of source intent `.vault/.../intent.md` to `status: done` + `vault sync` is refused.
    let src_disk = repo.vault_dir().join(&subject.work[0].path);
    let original_src = std::fs::read_to_string(&src_disk).unwrap();
    let edited_src = original_src.replacen("status: needs-review", "status: done", 1);
    std::fs::write(&src_disk, &edited_src).unwrap();
    let err = repo.vault_record_working_copy().unwrap_err().to_string();
    assert!(
        err.contains("--approve"),
        "manual disk edit of source intent to done must be refused by vault sync: {err}"
    );
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&source_key].status,
        "needs-review"
    );
}

#[test]
fn reopen_recovers_unsigned_done_review_and_source_and_unblocks_approve_and_insert() {
    let (repo, _dir, identity, pair, subject) = setup_fixture(1, false, true);
    let target = repo
        .get_view_info(repo.current_view())
        .unwrap()
        .parent_name
        .unwrap();
    let opened = repo.open_review_intent(&subject).unwrap();
    let source_key = subject.work[0].key.clone();
    finish_agent_checks(&repo, &opened);

    // Simulate a pre-existing deadlocked repository where BOTH review and source
    // intents were marked `done` unsigned.
    force_unsigned_done(&repo, &source_key);
    force_unsigned_done(&repo, &opened.intent);

    // All three workflow endpoints refuse with explicit `--reopen` guidance.
    let approve_err = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap_err()
        .to_string();
    assert!(
        approve_err.contains(&format!("--reopen {}", opened.intent)),
        "expected reopen hint from approve: {approve_err}"
    );

    let source_err = repo
        .prepare_source_review_subject(&source_key, subject.report.clone())
        .unwrap_err()
        .to_string();
    assert!(
        source_err.contains(&format!("--reopen {source_key}")),
        "expected reopen hint from prepare_source_review_subject: {source_err}"
    );

    let insert_err = repo
        .insert_from_view(crate::CrossViewInsertOptions::new("candidate", &target))
        .unwrap_err()
        .to_string();
    assert!(
        insert_err.contains("--reopen"),
        "expected reopen hint from insert_from_view: {insert_err}"
    );

    // Reopen the source intent first: returns to needs-review, clears doneSubstanceHash,
    // restores attestation freshness, and points to reopening the review intent.
    let reopened_src = repo.reopen_unsigned_done_intent(&source_key).unwrap();
    assert_eq!(reopened_src.status, "needs-review");
    assert!(
        reopened_src.attestation_fresh,
        "reopening an untouched unsigned-done source must restore fresh attestation"
    );
    assert!(
        reopened_src
            .next_steps
            .iter()
            .any(|s| s.contains(&format!("--reopen {}", opened.intent))),
        "expected next step to reopen review: {:?}",
        reopened_src.next_steps
    );
    let src_inputs = bridge::read_intent(&repo, &source_key).unwrap();
    assert!(src_inputs.frontmatter.get("doneSubstanceHash").is_none());

    // Reopen the review intent: returns to in_progress and points straight to --approve.
    let reopened_rev = repo.reopen_unsigned_done_intent(&opened.intent).unwrap();
    assert_eq!(reopened_rev.status, "in_progress");
    assert!(
        reopened_rev
            .next_steps
            .iter()
            .any(|s| s.contains(&format!("{} --approve", opened.intent))),
        "expected next step to approve review: {:?}",
        reopened_rev.next_steps
    );

    // Approval and cross-view insertion now both succeed cleanly.
    let approved = repo
        .approve_review_intent(&opened.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    assert_eq!(approved.completed.len(), 2);
    repo.insert_from_view(crate::CrossViewInsertOptions::new("candidate", &target))
        .unwrap();

    // Legitimately signed-approved intents can NEVER be reopened.
    let err = repo
        .reopen_unsigned_done_intent(&opened.intent)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("verified signed review approval"),
        "signed-approved review must not reopen: {err}"
    );
    let err = repo
        .reopen_unsigned_done_intent(&source_key)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("verified signed review approval"),
        "signed-approved source must not reopen: {err}"
    );
}

#[test]
fn sequential_intent_modifying_same_file_after_insertion_is_not_blocked_by_historical_done_intent()
{
    // Round 1: approve and insert source intent 1 (which created/modified lib.rs) into target.
    let (repo, dir, identity, pair, first_subject) = setup_fixture(1, false, true);
    let target = repo
        .get_view_info(repo.current_view())
        .unwrap()
        .parent_name
        .unwrap();
    let first_review = repo.open_review_intent(&first_subject).unwrap();
    finish_agent_checks(&repo, &first_review);
    repo.approve_review_intent(&first_review.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    record_path(&repo, ".vault");
    repo.insert_from_view(crate::CrossViewInsertOptions::new("candidate", &target))
        .unwrap();

    // Round 2: create a second intent on the same view that modifies lib.rs again.
    let second = repo
        .vault_intent_create(IntentCreateOptions {
            title: "Follow-up edit to lib.rs".into(),
            priority: None,
            assignee: None,
            labels: vec![],
            session_id: None,
            turn_id: None,
            kind: None,
        })
        .unwrap();
    let first_inputs = bridge::read_intent(&repo, &first_subject.work[0].key).unwrap();
    let first_uid = first_inputs.frontmatter["uid"].as_str().unwrap();
    repo.vault_intent_update(
        &second.id,
        IntentUpdateOptions {
            content: Some(first_inputs.body.replace(first_uid, &second.uid)),
            status: Some("needs-review".into()),
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    let second_inputs = bridge::read_intent(&repo, &second.id).unwrap();
    let signed = atomic_canonical::lift_and_attest(
        &second_inputs.frontmatter,
        &second_inputs.body,
        &identity,
        &pair,
    )
    .unwrap();
    let att_path = bridge::attestation_vault_path(&repo, &second.id).unwrap();
    repo.vault_store(
        &att_path,
        VaultEntryType::Attestation,
        serde_json::to_vec(&signed).unwrap(),
        json!({"sourceContentHash": bridge::source_content_hash(&second_inputs)}).to_string(),
    )
    .unwrap();
    repo.vault_materialize(&att_path).unwrap();

    std::fs::write(dir.path().join("lib.rs"), "pub fn answer() -> u8 { 43 }\n").unwrap();
    record_path(&repo, "lib.rs");
    record_path(&repo, ".vault");

    // Prepare, judge, approve, and record review for intent 2.
    let mut report = first_subject.report.clone();
    let target_members: Vec<_> = repo
        .effective_history(Some(&target))
        .unwrap()
        .iter()
        .map(|entry| entry.hash.to_base32())
        .collect();
    let source_members: Vec<_> = repo
        .effective_history(None)
        .unwrap()
        .iter()
        .map(|entry| entry.hash.to_base32())
        .collect();
    let latest_hash = source_members.last().cloned().unwrap();
    report["graph"]["scope"]["selected_roots"] = json!([latest_hash]);
    report["graph"]["scope"]["dependency_closure"] = json!(source_members);
    report["graph"]["scope"]["source_membership_hash"] = json!(digest(&source_members).unwrap());
    report["graph"]["scope"]["view_state"] =
        json!(repo.get_view_info("candidate").unwrap().state.to_base32());
    report["view_comparison"] = json!({
        "to": {
            "view": target,
            "state": repo.get_view_info(&target).unwrap().state.to_base32(),
            "membership_hash": digest(&target_members).unwrap(),
        }
    });
    report["graph"]["criteria"][0]["id"] = json!(format!("urn:atomic:ac:{}-ac-1", second.uid));
    report["graph"]["criteria"][0]["intent"] = json!(signed.id);
    report["graph"]["scope"]["intent_sources"] = json!({
        signed.id.as_str(): bridge::source_content_hash(&second_inputs)
    });
    let second_subject = repo
        .prepare_source_review_subject(&second.id, report)
        .unwrap();
    let second_review = repo.open_review_intent(&second_subject).unwrap();
    finish_agent_checks(&repo, &second_review);
    let second_approval = repo
        .approve_review_intent(&second_review.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();
    record_path(&repo, ".vault");

    // Inserting round 2 into target must succeed; already-inserted round 1 intent
    // must NOT be falsely rejected as unsigned or uncovered due to round 2's edit to lib.rs.
    let inserted = repo
        .insert_from_view(crate::CrossViewInsertOptions::new("candidate", &target))
        .unwrap();
    assert_eq!(
        inserted.review_approval.unwrap().approval,
        second_approval.approval
    );
}

fn publish_governance(repo: &Repository, session: &str, turn: u32, hash: Hash, plan: &str) {
    let previous = repo
        .get_session_ledger(session)
        .unwrap()
        .and_then(|(_, turns)| turns.last().map(|t| t.provenance_hash));
    let mut builder =
        atomic_core::change::provenance_graph::ProvenanceGraph::builder(session, "test")
            .timestamp((turn + 1) as i64)
            .plan_id(plan)
            .add_change_explained(hash);
    if let Some(prev) = previous {
        builder = builder.previous(prev);
    }
    let graph = builder.build();
    let provenance_hash = Hash::of(&graph.serialize().unwrap());
    repo.publish_provenance_checkpoint(
        &graph,
        atomic_core::change::session::SessionTurn {
            session_id: session.into(),
            turn_number: turn,
            goal: None,
            provenance_hash,
            change_hashes: vec![hash],
            previous_provenance: previous,
            timestamp: (turn + 1) as i64,
            plan_id: Some(plan.into()),
            todos: vec![],
            boundary_start: None,
            boundary_end: None,
            outcome: None,
        },
    )
    .unwrap();
}

#[test]
fn signed_view_snapshot_review_matches_governed_change_and_supports_fresh_review_after_drift() {
    let (repo, dir, identity, pair, base_subject) = setup_fixture(1, false, true);
    let source_key = base_subject.work[0].key.clone();
    let source_intent = base_subject.work[0].intent.clone();
    let target = repo
        .get_view_info(repo.current_view())
        .unwrap()
        .parent_name
        .unwrap();
    let governed_hash = repo.effective_history(None).unwrap().last().unwrap().hash;
    let governed_b32 = governed_hash.to_base32();
    publish_governance(&repo, "wordle-repro", 0, governed_hash, &source_key);

    // Single unambiguous governed change is detected on the source's view.
    assert_eq!(
        repo.unambiguous_governed_change_for_source(&source_key, repo.current_view())
            .unwrap()
            .as_deref(),
        Some(governed_b32.as_str())
    );

    // Historical scenario: a signed view-snapshot review (like WORD::continuouslee::5)
    // already exists for this source.
    let mut view_report = base_subject.report.clone();
    view_report["selection"] = json!({"kind": "view", "value": repo.current_view()});
    let view_subject = repo
        .prepare_source_review_subject(&source_key, view_report)
        .unwrap();
    let view_review = repo.open_review_intent(&view_subject).unwrap();
    assert!(!view_review.reused);
    assert_eq!(view_review.status, "in_progress");
    finish_agent_checks(&repo, &view_review);
    let first_approval = repo
        .approve_review_intent(&view_review.intent, &identity, &pair, &BTreeMap::new())
        .unwrap();

    // Capture exact historical signed bytes so we can assert byte-for-byte immutability.
    let old_review_entry = repo.vault_intent_show(&view_review.intent).unwrap();
    let old_subject_path = format!("{PREFIX}{}/subject.md", view_subject.hash().unwrap());
    let old_subject_bytes = repo
        .vault_retrieve(&old_subject_path)
        .unwrap()
        .unwrap()
        .content_bytes;
    let old_approval_path = format!("{PREFIX}approvals/{}/approval.md", first_approval.approval);
    let old_approval_bytes = repo
        .vault_retrieve(&old_approval_path)
        .unwrap()
        .unwrap()
        .content_bytes;

    // Lookup for (source, governed_change) finds the signed view-snapshot review.
    let found = repo
        .find_source_reviews(&source_key, Some(&governed_b32))
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].intent, view_review.intent);
    assert_eq!(found[0].status, "done");
    assert_eq!(found[0].match_kind, "signed_view_snapshot");
    assert!(found[0].signature_verified);
    assert!(found[0].currently_applicable);

    // Opening the retained signed subject returns the retained signed review verbatim
    // rather than failing with "already done".
    let reopened = repo.open_review_intent(&view_subject).unwrap();
    assert_eq!(reopened.intent, view_review.intent);
    assert_eq!(reopened.status, "done");
    assert!(reopened.reused);

    // While existing coverage still applies, opening a fresh review is refused.
    assert!(repo
        .prepare_fresh_source_review_subject(&source_key, view_subject.report.clone())
        .unwrap_err()
        .to_string()
        .contains("already has applicable signed review coverage"));

    // --reopen strictly refuses verified signed approvals.
    assert!(repo
        .reopen_unsigned_done_intent(&source_key)
        .unwrap_err()
        .to_string()
        .contains("verified signed review approval"));
    assert!(repo
        .reopen_unsigned_done_intent(&view_review.intent)
        .unwrap_err()
        .to_string()
        .contains("verified signed review approval"));

    // Content drift invalidates old coverage; insertion stays fail-closed.
    std::fs::write(dir.path().join("lib.rs"), "pub fn answer() -> u8 { 43 }\n").unwrap();
    record_path(&repo, "lib.rs");
    assert!(repo
        .review_coverage(repo.current_view(), std::slice::from_ref(&source_intent))
        .unwrap()[&source_intent]
        .is_empty());
    assert!(repo
        .insert_from_view(crate::CrossViewInsertOptions::new("candidate", &target))
        .is_err());

    // Historical signed view-snapshot review remains inspectable even after drift,
    // with currently_applicable = false.
    let drifted_found = repo
        .find_source_reviews(&source_key, Some(&governed_b32))
        .unwrap();
    assert_eq!(drifted_found.len(), 1);
    assert_eq!(drifted_found[0].intent, view_review.intent);
    assert!(drifted_found[0].signature_verified);
    assert!(!drifted_found[0].currently_applicable);

    // Fresh review path after content drift opens a new change-pinned in_progress review.
    let members: Vec<_> = repo
        .effective_history(None)
        .unwrap()
        .iter()
        .map(|entry| entry.hash.to_base32())
        .collect();
    let mut fresh_report = base_subject.report.clone();
    fresh_report["selection"] = json!({"kind": "change", "value": governed_b32});
    fresh_report["selected_roots"] = json!([governed_b32]);
    fresh_report["graph"]["scope"]["selected_roots"] = json!([governed_b32]);
    fresh_report["graph"]["scope"]["dependency_closure"] = json!(members);
    fresh_report["graph"]["scope"]["source_membership_hash"] = json!(digest(&members).unwrap());
    fresh_report["graph"]["scope"]["view_state"] = json!(repo
        .get_view_info(repo.current_view())
        .unwrap()
        .state
        .to_base32());
    let fresh_subject = repo
        .prepare_fresh_source_review_subject(&source_key, fresh_report)
        .unwrap();
    let fresh_review = repo.open_review_intent(&fresh_subject).unwrap();
    assert_ne!(fresh_review.intent, view_review.intent);
    assert_eq!(fresh_review.status, "in_progress");
    assert!(!fresh_review.reused);

    // Reusing the identical open review succeeds; a second concurrent different open review is refused.
    let resumed = repo.open_review_intent(&fresh_subject).unwrap();
    assert_eq!(resumed.intent, fresh_review.intent);
    assert!(resumed.reused);
    let mut other_report = fresh_subject.report.clone();
    other_report["graph"]["diagnostics"] = json!(["different concurrent report"]);
    let other_subject = repo
        .prepare_fresh_source_review_subject(&source_key, other_report)
        .unwrap();
    assert!(repo
        .open_review_intent(&other_subject)
        .unwrap_err()
        .to_string()
        .contains("already has open review"));

    // Before approving the fresh review, coverage and insertion stay fail-closed.
    assert!(repo
        .review_coverage(repo.current_view(), std::slice::from_ref(&source_intent))
        .unwrap()[&source_intent]
        .is_empty());
    assert!(repo
        .insert_from_view(crate::CrossViewInsertOptions::new("candidate", &target))
        .is_err());

    // Approve the fresh review with a DIFFERENT human reviewer to also prove signer
    // key resolution and preservation of original authorship.
    finish_agent_checks(&repo, &fresh_review);
    let second_pair = KeyPair::generate();
    let second_reviewer = Identity::new("second-reviewer", &second_pair);
    let second_approval = repo
        .approve_review_intent(
            &fresh_review.intent,
            &second_reviewer,
            &second_pair,
            &BTreeMap::new(),
        )
        .unwrap();
    assert_ne!(second_approval.approval, first_approval.approval);

    // Old signed review, subject, and approval remain byte-for-byte immutable and verifiable.
    assert_eq!(
        repo.vault_intent_show(&view_review.intent)
            .unwrap()
            .content_bytes,
        old_review_entry.content_bytes
    );
    assert_eq!(
        repo.vault_retrieve(&old_subject_path)
            .unwrap()
            .unwrap()
            .content_bytes,
        old_subject_bytes
    );
    assert_eq!(
        repo.vault_retrieve(&old_approval_path)
            .unwrap()
            .unwrap()
            .content_bytes,
        old_approval_bytes
    );
    verified_approval(&old_approval_bytes).unwrap();
    assert_eq!(repo.review_workflow_approvals().unwrap().len(), 2);

    // Lookup now prioritizes the applicable exact-change review while keeping the historical one.
    let final_found = repo
        .find_source_reviews(&source_key, Some(&governed_b32))
        .unwrap();
    assert_eq!(final_found.len(), 2);
    assert_eq!(final_found[0].intent, fresh_review.intent);
    assert_eq!(final_found[0].match_kind, "exact_change");
    assert!(final_found[0].currently_applicable);
    assert_eq!(final_found[1].intent, view_review.intent);
    assert_eq!(final_found[1].match_kind, "signed_view_snapshot");
    assert!(!final_found[1].currently_applicable);

    // Coverage and insertion now succeed via the fresh approval.
    assert_eq!(
        repo.review_coverage(repo.current_view(), std::slice::from_ref(&source_intent))
            .unwrap()[&source_intent],
        vec![second_approval.approval.clone()]
    );
    let inserted = repo
        .insert_from_view(crate::CrossViewInsertOptions::new("candidate", &target))
        .unwrap();
    assert_eq!(
        inserted.review_approval.unwrap().approval,
        second_approval.approval
    );
}

#[test]
fn governance_resolution_falls_back_when_zero_or_multiple_changes_exist_and_rejects_foreign_change()
{
    let (repo, dir, _identity, _pair, base_subject) = setup_fixture(1, false, true);
    let source_key = base_subject.work[0].key.clone();
    let first = repo.effective_history(None).unwrap().last().unwrap().hash;

    // 0 governing changes -> falls back to view snapshot (None), explicit change refused.
    assert!(repo
        .unambiguous_governed_change_for_source(&source_key, repo.current_view())
        .unwrap()
        .is_none());
    assert!(repo
        .verify_change_governs_source(&source_key, &first.to_base32())
        .is_err());

    // 1 governing change -> unambiguous.
    publish_governance(&repo, "gov-multi", 0, first, &source_key);
    assert_eq!(
        repo.unambiguous_governed_change_for_source(&source_key, repo.current_view())
            .unwrap()
            .as_deref(),
        Some(first.to_base32().as_str())
    );

    // 2 governing changes -> auto-selection returns None (view fallback), while explicit
    // --change still validates either governed change.
    std::fs::write(dir.path().join("lib.rs"), "pub fn answer() -> u8 { 44 }\n").unwrap();
    record_path(&repo, "lib.rs");
    let second = repo.effective_history(None).unwrap().last().unwrap().hash;
    publish_governance(&repo, "gov-multi", 1, second, &source_key);
    assert!(repo
        .unambiguous_governed_change_for_source(&source_key, repo.current_view())
        .unwrap()
        .is_none());
    assert_eq!(
        repo.verify_change_governs_source(&source_key, &second.to_base32())
            .unwrap(),
        second.to_base32()
    );
}
