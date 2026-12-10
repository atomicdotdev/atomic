//! Views that say different things about one intent, built with real
//! repositories: which version is shown is read from the views' closures,
//! never from when a change was recorded.

use std::path::Path;

use atomic_core::change::{Author, ChangeHeader};
use atomic_insights::read_model::{build_model, build_model_all_views};
use atomic_repository::{
    CrossViewInsertOptions, IntentCreateOptions, IntentUpdateOptions, RecordOptions, Repository,
    TrackingOptions,
};
use chrono::{TimeZone, Utc};

fn track(repo: &Repository, dir: &Path) {
    let working_copy = repo.require_working_copy_id().unwrap();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            track(repo, &path);
        } else if let Ok(rel) = path.strip_prefix(repo.root()) {
            let rel = rel.to_string_lossy().replace('\\', "/");
            let _ = repo.add(working_copy, &rel, TrackingOptions::default());
        }
    }
}

/// Record the vault as it is on the selected view, dated `day` of November.
fn record(repo: &Repository, message: &str, day: u32) {
    track(repo, &repo.vault_dir());
    let working_copy = repo.require_working_copy_id().unwrap();
    let header = ChangeHeader::builder()
        .message(message)
        .timestamp(Utc.with_ymd_and_hms(2026, 11, day, 9, 0, 0).unwrap())
        .author(Author::new("Dana", Some("dana@example.test")))
        .build();
    repo.record(working_copy, header, RecordOptions::new())
        .unwrap();
}

/// What another view says of the intent: its name, the status it states,
/// and whether it continues the state shown.
type Beside = (String, Option<String>, bool);
/// The intent as read across views: its status, the view that status came
/// from when it is not the requested one, and what other views say instead.
type Seen = (String, Option<String>, Vec<Beside>);

struct Project {
    _dir: tempfile::TempDir,
    repo: Repository,
    base: String,
    intent: String,
}

/// A repository whose default view holds one intent, not started.
fn project() -> Project {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    repo.init_vault().unwrap();
    record(&repo, "Initialize vault", 9);
    let intent = repo
        .vault_intent_create(IntentCreateOptions {
            title: "Ship billing export".into(),
            priority: None,
            assignee: None,
            labels: Vec::new(),
            session_id: None,
            turn_id: None,
            kind: None,
        })
        .unwrap();
    record(&repo, "Plan the export", 10);
    let base = repo.current_view().to_string();
    Project {
        _dir: dir,
        repo,
        base,
        intent: intent.id,
    }
}

impl Project {
    /// Record a new status for the intent on `view`, dated `day`.
    fn set_status(&mut self, view: &str, status: &str, day: u32) {
        let working_copy = self.repo.require_working_copy_id().unwrap();
        self.repo.switch_view(working_copy, view).unwrap();
        self.repo
            .vault_intent_update(
                &self.intent,
                IntentUpdateOptions {
                    status: Some(status.into()),
                    force: true,
                    ..Default::default()
                },
            )
            .unwrap();
        record(&self.repo, &format!("{status} on {view}"), day);
    }

    fn draft(&mut self, name: &str, parent: &str) {
        self.repo.create_draft_view(name, parent).unwrap();
    }

    /// The intent as the default view reads across views: its status, the
    /// view that status came from, and what other views say instead.
    fn across_views(&self) -> Seen {
        let model = build_model_all_views(&self.repo, &self.base).unwrap();
        let intent = model.intent(&self.intent).unwrap().unwrap().intent;
        let beside = intent
            .concurrent_states
            .iter()
            .map(|state| (state.view.clone(), state.status.clone(), state.ahead))
            .collect();
        (intent.status, intent.state_from_view, beside)
    }
}

/// One agent is ahead of the default view: its view has everything the
/// default view has plus its own change, so its state is the newest.
#[test]
fn a_view_that_is_ahead_shows_its_state() {
    let mut project = project();
    let base = project.base.clone();
    project.draft("agent", &base);
    project.set_status("agent", "done", 12);

    assert_eq!(
        project.across_views(),
        ("done".to_string(), Some("agent".to_string()), Vec::new())
    );
    // Asked without the other views, the default view still says its own.
    let own = build_model(&project.repo, &base, false).unwrap();
    let intent = own.intent(&project.intent).unwrap().unwrap().intent;
    assert_ne!(intent.status, "done");
    assert!(intent.concurrent_states.is_empty());
}

/// Two agents fork from the default view and each records a status for the
/// same intent. Neither has the other's change, so neither is newer: the
/// default view's own state stands and both are reported. Which of them was
/// recorded later makes no difference.
#[test]
fn views_that_disagree_are_both_told_whichever_was_recorded_later() {
    let answers: Vec<_> = [(12, 13), (13, 12)]
        .into_iter()
        .map(|(day_a, day_b)| {
            let mut project = project();
            let base = project.base.clone();
            project.draft("agent-a", &base);
            project.draft("agent-b", &base);
            project.set_status("agent-a", "done", day_a);
            project.set_status("agent-b", "needs-review", day_b);
            let own = build_model(&project.repo, &base, false).unwrap();
            let own_status = own.intent(&project.intent).unwrap().unwrap().intent.status;
            (own_status, project.across_views())
        })
        .collect();

    for (own_status, (status, from, beside)) in &answers {
        assert_eq!(status, own_status, "the default view's own state stands");
        assert_eq!(from, &None);
        assert_eq!(
            beside,
            // Each continues what the default view has; neither has the other's.
            &vec![
                ("agent-a".to_string(), Some("done".to_string()), true),
                (
                    "agent-b".to_string(),
                    Some("needs-review".to_string()),
                    true
                ),
            ]
        );
    }
    assert_eq!(answers[0], answers[1]);
}

/// A second view that starts from the first agent's view and changes the
/// intent again has the first one's change: its state is newer, even though
/// it carries the earlier date.
#[test]
fn a_view_built_on_another_supersedes_it_whatever_the_dates_say() {
    let mut project = project();
    let base = project.base.clone();
    project.draft("agent", &base);
    project.set_status("agent", "needs-review", 20);
    project.draft("reviewer", "agent");
    project.set_status("reviewer", "done", 11);

    assert_eq!(
        project.across_views(),
        ("done".to_string(), Some("reviewer".to_string()), Vec::new())
    );
}

/// A draft view sees its parent's later changes: a draft forked earlier is
/// not left behind when the default view moves on. So a draft that changed
/// the intent before the default view did, and an agent that changed it
/// after, are rival continuations of what the default view has. Its own
/// state stands and both are reported as continuing it. The earlier draft
/// now holds two changes that disagree about the file, so it states no
/// status of its own.
#[test]
fn two_drafts_that_changed_an_intent_are_rival_continuations_of_their_parent() {
    let mut project = project();
    let base = project.base.clone();
    project.draft("earlier", &base);
    project.set_status("earlier", "icebox", 25);
    project.set_status(&base, "todo", 11);
    project.draft("agent", &base);
    project.set_status("agent", "done", 12);

    assert_eq!(
        project.across_views(),
        (
            "todo".to_string(),
            None,
            vec![
                ("agent".to_string(), Some("done".to_string()), true),
                ("earlier".to_string(), None, true),
            ]
        )
    );
}

/// An intent that exists only on an unmerged view is listed when asked
/// across views, and says which view it came from.
#[test]
fn an_intent_created_on_an_unmerged_view_is_listed() {
    let mut project = project();
    let base = project.base.clone();
    project.draft("agent", &base);
    let working_copy = project.repo.require_working_copy_id().unwrap();
    project.repo.switch_view(working_copy, "agent").unwrap();
    let created = project
        .repo
        .vault_intent_create(IntentCreateOptions {
            title: "Found while working".into(),
            priority: None,
            assignee: None,
            labels: Vec::new(),
            session_id: None,
            turn_id: None,
            kind: None,
        })
        .unwrap();
    record(&project.repo, "A new intent on the agent's view", 12);

    let own = build_model(&project.repo, &base, false).unwrap();
    assert!(own.intent(&created.id).unwrap().is_none());
    let across = build_model_all_views(&project.repo, &base).unwrap();
    let intent = across.intent(&created.id).unwrap().unwrap().intent;
    assert_eq!(intent.title, "Found while working");
    assert_eq!(intent.state_from_view.as_deref(), Some("agent"));
    assert!(intent.concurrent_states.is_empty());
}

/// Both agents' changes land in the default view. Whatever the merged file
/// reads as, the intent is not silently gone: it is either listed or named
/// among the files that could not be read. The order the two landed in makes
/// no difference to which.
#[test]
fn an_intent_changed_on_two_views_is_still_accounted_for_once_both_land() {
    let outcomes: Vec<_> = [["agent-a", "agent-b"], ["agent-b", "agent-a"]]
        .into_iter()
        .map(|order| {
            let mut project = project();
            let base = project.base.clone();
            project.draft("agent-a", &base);
            project.draft("agent-b", &base);
            project.set_status("agent-a", "done", 12);
            project.set_status("agent-b", "needs-review", 13);
            for from in order {
                let mut options = CrossViewInsertOptions::new(from, base.as_str());
                options.allow_conflicts = true;
                project.repo.insert_from_view(options).unwrap();
            }

            let model = build_model(&project.repo, &base, false).unwrap();
            let listed = model.intent(&project.intent).unwrap();
            let unreadable = model.unreadable_intents().to_vec();
            // Nothing is lost from the count either way.
            assert_eq!(model.intents(None).unwrap().len() + unreadable.len(), 1);
            for file in &unreadable {
                assert_eq!(file.path, format!("intents/{}/intent.md", file.uid));
                assert!(["conflict", "unreadable"].contains(&file.reason.as_str()));
            }
            (
                listed.map(|detail| (detail.intent.status, detail.intent.conflicted)),
                unreadable
                    .into_iter()
                    .map(|file| file.reason)
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    assert_eq!(
        outcomes[0], outcomes[1],
        "the landing order must not matter"
    );
}
