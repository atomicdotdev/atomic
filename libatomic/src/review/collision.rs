//! Deterministic, read-only Peer-View Collision Radar across Draft views
//! targeting the same parent view. Never switches views or reads dirty bytes.

use std::collections::{BTreeMap, BTreeSet};

use atomic_core::{
    pristine::ViewScope,
    types::{Base32, Hash},
};
use atomic_repository::Repository;
use atomic_semantic::{relationships::SourceGraph, source::Symbol, EntityKind, ParserRegistry};
use serde::Serialize;

use super::incremental::IncrementalReport;

const MAX_RADAR_VIEWS: usize = 8;
const MAX_RADAR_FILES_PER_VIEW: usize = 64;
const MAX_EVIDENCE_PER_PAIR: usize = 8;

#[derive(Clone, Debug, Serialize)]
pub(super) struct RadarView {
    pub name: String,
    pub state: String,
    pub is_focus: bool,
    pub own_changes: usize,
    pub touched_files: usize,
    pub semantic_peers: usize,
    pub conflict_peers: usize,
    pub shared_peers: usize,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct PairEvidence {
    pub kind: String,
    pub path: String,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct RadarPair {
    pub view_a: String,
    pub view_b: String,
    /// One of: "semantic", "conflict", "shared", "clean".
    pub status: String,
    pub count: usize,
    pub semantic_count: usize,
    pub conflict_count: usize,
    pub shared_count: usize,
    pub evidence: Vec<PairEvidence>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct CollisionRadar {
    pub focus_view: String,
    pub target_view: String,
    pub target_state: String,
    pub views: Vec<RadarView>,
    pub pairs: Vec<RadarPair>,
    pub total_pairs: usize,
    pub semantic_pairs: usize,
    pub conflict_pairs: usize,
    pub shared_pairs: usize,
    pub clean_pairs: usize,
    pub focus_collisions: usize,
    pub recommended_order: Vec<String>,
    pub headline: String,
    pub omitted_peers: usize,
    pub diagnostics: Vec<String>,
}

#[derive(Clone, Debug)]
enum FileEdit {
    Added { hash: String },
    Removed,
    Modified { intervals: Vec<(usize, usize)> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SymbolChangeKind {
    Removed,
    Restricted,
    SignatureChanged,
}

#[derive(Clone, Debug)]
struct ChangedCallable {
    id: String,
    name: String,
    path: String,
    kind: SymbolChangeKind,
    min: usize,
    max: Option<usize>,
    arity_known: bool,
    signature_summary: String,
}

#[derive(Clone, Debug)]
struct PeerCall {
    caller: String,
    target_id: String,
    expression: String,
    arguments: Option<usize>,
    path: String,
    line: u32,
}

struct ViewProfile {
    name: String,
    state: String,
    is_focus: bool,
    own_changes: usize,
    edits: BTreeMap<String, FileEdit>,
    changed_callables: Vec<ChangedCallable>,
    calls: Vec<PeerCall>,
}

pub(super) fn analyze(repo: &Repository, report: &IncrementalReport) -> Option<CollisionRadar> {
    let (focus_view, target_view) = resolve_focus_and_target(repo, report)?;
    if focus_view == target_view {
        return None;
    }
    let target_info = repo.get_view_info(&target_view).ok()?;
    let target_state = target_info.state.to_base32();

    let all_views = repo.list_views().ok()?;
    let mut focus_entry = None;
    let mut peer_entries = Vec::new();
    for name in all_views {
        if name == target_view {
            continue;
        }
        let Ok(info) = repo.get_view_info(&name) else {
            continue;
        };
        if name == focus_view {
            focus_entry = Some((name, info));
        } else if info.scope == ViewScope::Draft
            && info.parent_name.as_deref() == Some(target_view.as_str())
            && info.own_change_count > 0
        {
            peer_entries.push((name, info));
        }
    }
    let (focus_name, focus_info) = focus_entry?;
    peer_entries.sort_by(|a, b| {
        b.1.own_change_count
            .cmp(&a.1.own_change_count)
            .then_with(|| a.0.cmp(&b.0))
    });

    let total_candidates = 1 + peer_entries.len();
    if total_candidates < 2 {
        return None;
    }
    let max_peers = MAX_RADAR_VIEWS.saturating_sub(1);
    let omitted_peers = peer_entries.len().saturating_sub(max_peers);
    peer_entries.truncate(max_peers);

    let target_history: BTreeSet<Hash> = repo
        .effective_history(Some(&target_view))
        .ok()?
        .into_iter()
        .map(|entry| entry.hash)
        .collect();

    let mut base_bytes_cache: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
    let mut diagnostics = Vec::new();
    let mut parser = ParserRegistry::new();
    let target_semantic = repo.semantic_view_on_view(&target_view).ok();

    let selected: Vec<(String, _, bool)> = std::iter::once((focus_name, focus_info, true))
        .chain(peer_entries.into_iter().map(|(n, i)| (n, i, false)))
        .collect();

    let mut profiles = Vec::with_capacity(selected.len());
    for (name, info, is_focus) in selected {
        let profile = build_view_profile(
            repo,
            &name,
            info.state.to_base32(),
            is_focus,
            &target_view,
            &target_history,
            target_semantic.as_ref(),
            &mut base_bytes_cache,
            &mut parser,
            &mut diagnostics,
        );
        profiles.push(profile);
    }

    Some(assemble_radar(
        focus_view,
        target_view,
        target_state,
        profiles,
        omitted_peers,
        diagnostics,
    ))
}

fn resolve_focus_and_target(
    repo: &Repository,
    report: &IncrementalReport,
) -> Option<(String, String)> {
    if let Some(cmp) = &report.view_comparison {
        return Some((cmp.from.view.clone(), cmp.to.view.clone()));
    }
    let focus = report.source["view"].as_str()?.to_string();
    let info = repo.get_view_info(&focus).ok()?;
    if info.scope == ViewScope::Draft {
        let parent = info.parent_name?;
        return Some((focus, parent));
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn build_view_profile(
    repo: &Repository,
    view_name: &str,
    state: String,
    is_focus: bool,
    target_view: &str,
    target_history: &BTreeSet<Hash>,
    target_semantic: Option<&atomic_repository::repository::RecordedSemanticView<'_>>,
    base_bytes_cache: &mut BTreeMap<String, Option<Vec<u8>>>,
    parser: &mut ParserRegistry,
    diagnostics: &mut Vec<String>,
) -> ViewProfile {
    let own_hashes: Vec<Hash> = repo
        .effective_history(Some(view_name))
        .unwrap_or_default()
        .into_iter()
        .map(|entry| entry.hash)
        .filter(|hash| !target_history.contains(hash))
        .collect();

    let mut path_set = BTreeSet::new();
    for hash in &own_hashes {
        if let Ok(paths) = repo.change_modified_paths(hash) {
            for path in paths {
                if !atomic_repository::is_vault_path(&path) {
                    path_set.insert(path);
                }
            }
        }
    }
    let mut touched_paths: Vec<String> = path_set.into_iter().collect();
    if touched_paths.len() > MAX_RADAR_FILES_PER_VIEW {
        let extra = touched_paths.len() - MAX_RADAR_FILES_PER_VIEW;
        diagnostics.push(format!(
            "View '{view_name}' touches {} files; radar bounded to first {MAX_RADAR_FILES_PER_VIEW} ({extra} omitted).",
            touched_paths.len()
        ));
        touched_paths.truncate(MAX_RADAR_FILES_PER_VIEW);
    }

    let mut edits = BTreeMap::new();
    for path in &touched_paths {
        let base = base_bytes_cache
            .entry(path.clone())
            .or_insert_with(|| {
                repo.get_file_content_on_view(path, target_view)
                    .ok()
                    .flatten()
            })
            .clone();
        let head = repo
            .get_file_content_on_view(path, view_name)
            .ok()
            .flatten();
        match (base, head) {
            (None, Some(bytes)) => {
                edits.insert(
                    path.clone(),
                    FileEdit::Added {
                        hash: Hash::of(&bytes).to_base32(),
                    },
                );
            }
            (Some(_), None) => {
                edits.insert(path.clone(), FileEdit::Removed);
            }
            (Some(a), Some(b)) if a != b => {
                let intervals = match (std::str::from_utf8(&a), std::str::from_utf8(&b)) {
                    (Ok(before), Ok(after)) => changed_line_intervals(before, after),
                    _ => vec![(1, usize::MAX / 2)],
                };
                edits.insert(path.clone(), FileEdit::Modified { intervals });
            }
            _ => {}
        }
    }

    let supported: Vec<String> = edits
        .keys()
        .filter(|path| atomic_semantic::is_supported(path))
        .cloned()
        .collect();

    let mut changed_callables = Vec::new();
    let mut calls = Vec::new();

    if !supported.is_empty() {
        if let (Some(base_sem), Ok(head_sem)) =
            (target_semantic, repo.semantic_view_on_view(view_name))
        {
            let base_set = base_sem.changed_sources(&supported, parser);
            let head_set = head_sem.changed_sources(&supported, parser);

            let base_syms: BTreeMap<&str, &Symbol> = base_set
                .files
                .iter()
                .flat_map(|f| &f.symbols)
                .filter(|s| is_callable(s.entity.kind))
                .map(|s| (s.id.as_str(), s))
                .collect();
            let head_syms: BTreeMap<&str, &Symbol> = head_set
                .files
                .iter()
                .flat_map(|f| &f.symbols)
                .filter(|s| is_callable(s.entity.kind))
                .map(|s| (s.id.as_str(), s))
                .collect();

            for (id, base_sym) in &base_syms {
                match head_syms.get(id) {
                    None => {
                        changed_callables.push(ChangedCallable {
                            id: (*id).to_string(),
                            name: base_sym.entity.name.clone(),
                            path: base_sym.location.path.clone(),
                            kind: SymbolChangeKind::Removed,
                            min: base_sym.min,
                            max: base_sym.max,
                            arity_known: base_sym.arity_known,
                            signature_summary: format!("removed {}", base_sym.entity.name),
                        });
                    }
                    Some(head_sym) => {
                        if base_sym.public && !head_sym.public {
                            changed_callables.push(ChangedCallable {
                                id: (*id).to_string(),
                                name: head_sym.entity.name.clone(),
                                path: head_sym.location.path.clone(),
                                kind: SymbolChangeKind::Restricted,
                                min: head_sym.min,
                                max: head_sym.max,
                                arity_known: head_sym.arity_known,
                                signature_summary: format!(
                                    "restricted visibility of {}",
                                    head_sym.entity.name
                                ),
                            });
                        } else if base_sym.signature != head_sym.signature
                            || base_sym.min != head_sym.min
                            || base_sym.max != head_sym.max
                        {
                            changed_callables.push(ChangedCallable {
                                id: (*id).to_string(),
                                name: head_sym.entity.name.clone(),
                                path: head_sym.location.path.clone(),
                                kind: SymbolChangeKind::SignatureChanged,
                                min: head_sym.min,
                                max: head_sym.max,
                                arity_known: head_sym.arity_known,
                                signature_summary: format!(
                                    "changed signature of {} (arity {}..{})",
                                    head_sym.entity.name,
                                    head_sym.min,
                                    head_sym
                                        .max
                                        .map(|m| m.to_string())
                                        .unwrap_or_else(|| "∞".into())
                                ),
                            });
                        }
                    }
                }
            }

            // Include declarations from unchanged imports/modules, but only report calls
            // from files touched by this view. Unresolved names are not collision evidence.
            let context = head_sem.include_declaration_context(head_set, parser);
            diagnostics.extend(
                context
                    .gaps
                    .iter()
                    .map(|gap| format!("View '{view_name}': {gap}")),
            );
            let graph = SourceGraph::new(context.files, context.paths, context.paths_complete);
            for bound in graph.bind_calls(None) {
                let call = bound.call;
                if !bound.accessible || !edits.contains_key(&call.location.path) {
                    continue;
                }
                calls.push(PeerCall {
                    caller: call.caller.clone(),
                    target_id: bound.symbol.id.clone(),
                    expression: call.expression.clone(),
                    arguments: call
                        .arguments
                        .and_then(|count| count.checked_sub(bound.expected_min - bound.symbol.min)),
                    path: call.location.path.clone(),
                    line: call.location.start_line,
                });
            }
        }
    }

    ViewProfile {
        name: view_name.to_string(),
        state,
        is_focus,
        own_changes: own_hashes.len(),
        edits,
        changed_callables,
        calls,
    }
}

fn is_callable(kind: EntityKind) -> bool {
    matches!(kind, EntityKind::Function | EntityKind::Method)
}

/// Deterministic 1-based changed baseline line intervals between `before` and `after`.
fn changed_line_intervals(before: &str, after: &str) -> Vec<(usize, usize)> {
    let a: Vec<&str> = before.lines().collect();
    let b: Vec<&str> = after.lines().collect();
    if a == b {
        return Vec::new();
    }
    if a.is_empty() {
        return vec![(1, b.len().max(1))];
    }
    if b.is_empty() {
        return vec![(1, a.len())];
    }
    // Trim common prefix and suffix first for O(changed) fast path.
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < (a.len() - prefix)
        && suffix < (b.len() - prefix)
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let a_mid = &a[prefix..a.len() - suffix];
    let b_mid = &b[prefix..b.len() - suffix];

    // If the middle slice is small enough for exact LCS, find fine-grained disjoint hunks.
    if a_mid.len().saturating_mul(b_mid.len()) <= 40_000 {
        let m = a_mid.len();
        let n = b_mid.len();
        let mut dp = vec![0u32; (m + 1) * (n + 1)];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * (n + 1) + j] = if a_mid[i] == b_mid[j] {
                    dp[(i + 1) * (n + 1) + (j + 1)] + 1
                } else {
                    dp[(i + 1) * (n + 1) + j].max(dp[i * (n + 1) + (j + 1)])
                };
            }
        }
        let mut changed_lines = Vec::new();
        let (mut i, mut j) = (0, 0);
        while i < m && j < n {
            if a_mid[i] == b_mid[j] {
                i += 1;
                j += 1;
            } else if dp[(i + 1) * (n + 1) + j] >= dp[i * (n + 1) + (j + 1)] {
                changed_lines.push(prefix + i + 1);
                i += 1;
            } else {
                // Insertion at baseline anchor line `prefix + i + 1`.
                changed_lines.push((prefix + i + 1).min(a.len()));
                j += 1;
            }
        }
        while i < m {
            changed_lines.push(prefix + i + 1);
            i += 1;
        }
        if j < n {
            let anchor = if m > 0 {
                (prefix + m).min(a.len())
            } else {
                (prefix + 1).min(a.len())
            };
            changed_lines.push(anchor.max(1));
        }
        return merge_lines(changed_lines);
    }

    // Large middle slice fallback: single conservative changed span on baseline.
    let lo = (prefix + 1).min(a.len());
    let hi = (a.len() - suffix).max(lo);
    vec![(lo, hi)]
}

fn merge_lines(mut lines: Vec<usize>) -> Vec<(usize, usize)> {
    if lines.is_empty() {
        return Vec::new();
    }
    lines.sort_unstable();
    lines.dedup();
    let mut out = Vec::new();
    let mut lo = lines[0];
    let mut hi = lines[0];
    for line in lines.into_iter().skip(1) {
        if line <= hi + 1 {
            hi = line;
        } else {
            out.push((lo, hi));
            lo = line;
            hi = line;
        }
    }
    out.push((lo, hi));
    out
}

fn intervals_overlap(
    a: &[(usize, usize)],
    b: &[(usize, usize)],
) -> Option<((usize, usize), (usize, usize))> {
    for &(a_lo, a_hi) in a {
        for &(b_lo, b_hi) in b {
            // Treat directly adjacent lines (within 1 line) as overlapping hunk conflicts.
            if a_lo <= b_hi.saturating_add(1) && b_lo <= a_hi.saturating_add(1) {
                return Some(((a_lo, a_hi), (b_lo, b_hi)));
            }
        }
    }
    None
}

fn compare_pair(a: &ViewProfile, b: &ViewProfile) -> RadarPair {
    let mut semantic = Vec::<PairEvidence>::new();
    let mut conflicts = Vec::<PairEvidence>::new();
    let mut shared = Vec::<PairEvidence>::new();

    // 1. Directional semantic breaks: A alters callable -> B calls it, and B alters callable -> A calls it.
    let mut seen_sem = BTreeSet::<String>::new();
    for (breaker, caller_view) in [(a, b), (b, a)] {
        for sym in &breaker.changed_callables {
            for call in &caller_view.calls {
                if call.target_id != sym.id {
                    continue;
                }
                let broken = match sym.kind {
                    SymbolChangeKind::Removed => true,
                    SymbolChangeKind::Restricted => call.path != sym.path,
                    SymbolChangeKind::SignatureChanged => {
                        if let (true, Some(args)) = (sym.arity_known, call.arguments) {
                            args < sym.min || sym.max.is_some_and(|m| args > m)
                        } else {
                            true
                        }
                    }
                };
                if broken {
                    let key = format!(
                        "{}:{}:{}:{}",
                        breaker.name, sym.id, caller_view.name, call.path
                    );
                    if seen_sem.insert(key) {
                        semantic.push(PairEvidence {
                            kind: "semantic".into(),
                            path: call.path.clone(),
                            detail: format!(
                                "{} {} ({}) while {} calls {} at {}:{} ({})",
                                breaker.name,
                                sym.signature_summary,
                                sym.path,
                                caller_view.name,
                                call.expression,
                                call.path,
                                call.line,
                                call.caller
                            ),
                        });
                    }
                }
            }
        }
    }

    // 2. Dual signature/removal conflict on the exact same callable ID.
    let b_callables: BTreeMap<&str, &ChangedCallable> = b
        .changed_callables
        .iter()
        .map(|s| (s.id.as_str(), s))
        .collect();
    for sa in &a.changed_callables {
        if let Some(sb) = b_callables.get(sa.id.as_str()) {
            if sa.signature_summary != sb.signature_summary {
                let key = format!("dual:{}", sa.id);
                if seen_sem.insert(key) {
                    semantic.push(PairEvidence {
                        kind: "semantic".into(),
                        path: sa.path.clone(),
                        detail: format!(
                            "Both views change callable {} incompatibly: {} ({}) vs {} ({})",
                            sa.name, a.name, sa.signature_summary, b.name, sb.signature_summary
                        ),
                    });
                }
            }
        }
    }

    // 3. File-level overlap: overlapping line intervals, modify/delete, dual create, or disjoint shared files.
    for (path, edit_a) in &a.edits {
        let Some(edit_b) = b.edits.get(path) else {
            continue;
        };
        match (edit_a, edit_b) {
            (FileEdit::Added { hash: ha }, FileEdit::Added { hash: hb }) => {
                if ha != hb {
                    conflicts.push(PairEvidence {
                        kind: "conflict".into(),
                        path: path.clone(),
                        detail: format!(
                            "Name/create collision: both {} and {} add {} with different content",
                            a.name, b.name, path
                        ),
                    });
                } else {
                    shared.push(PairEvidence {
                        kind: "shared".into(),
                        path: path.clone(),
                        detail: format!("Both {} and {} add identical {}", a.name, b.name, path),
                    });
                }
            }
            (FileEdit::Removed, FileEdit::Modified { .. }) => {
                conflicts.push(PairEvidence {
                    kind: "conflict".into(),
                    path: path.clone(),
                    detail: format!(
                        "Modify/delete conflict: {} removes {} while {} modifies it",
                        a.name, path, b.name
                    ),
                });
            }
            (FileEdit::Modified { .. }, FileEdit::Removed) => {
                conflicts.push(PairEvidence {
                    kind: "conflict".into(),
                    path: path.clone(),
                    detail: format!(
                        "Modify/delete conflict: {} removes {} while {} modifies it",
                        b.name, path, a.name
                    ),
                });
            }
            (FileEdit::Modified { intervals: ia }, FileEdit::Modified { intervals: ib }) => {
                if let Some(((a_lo, a_hi), (b_lo, b_hi))) = intervals_overlap(ia, ib) {
                    conflicts.push(PairEvidence {
                        kind: "conflict".into(),
                        path: path.clone(),
                        detail: format!(
                            "Overlapping edits in {}: {} touches baseline lines {}–{} vs {} lines {}–{}",
                            path, a.name, a_lo, a_hi, b.name, b_lo, b_hi
                        ),
                    });
                } else {
                    shared.push(PairEvidence {
                        kind: "shared".into(),
                        path: path.clone(),
                        detail: format!(
                            "Shared file {} with disjoint baseline line edits (commutative candidate)",
                            path
                        ),
                    });
                }
            }
            (FileEdit::Removed, FileEdit::Removed) => {
                shared.push(PairEvidence {
                    kind: "shared".into(),
                    path: path.clone(),
                    detail: format!("Both {} and {} remove {}", a.name, b.name, path),
                });
            }
            _ => {
                conflicts.push(PairEvidence {
                    kind: "conflict".into(),
                    path: path.clone(),
                    detail: format!(
                        "Conflicting file lifecycle on {} between {} and {}",
                        path, a.name, b.name
                    ),
                });
            }
        }
    }

    let semantic_count = semantic.len();
    let conflict_count = conflicts.len();
    let shared_count = shared.len();
    let (status, count) = if semantic_count > 0 {
        ("semantic", semantic_count)
    } else if conflict_count > 0 {
        ("conflict", conflict_count)
    } else if shared_count > 0 {
        ("shared", shared_count)
    } else {
        ("clean", 0)
    };

    let mut evidence = Vec::new();
    evidence.extend(semantic);
    evidence.extend(conflicts);
    evidence.extend(shared);
    evidence.truncate(MAX_EVIDENCE_PER_PAIR);

    RadarPair {
        view_a: a.name.clone(),
        view_b: b.name.clone(),
        status: status.into(),
        count,
        semantic_count,
        conflict_count,
        shared_count,
        evidence,
    }
}

fn assemble_radar(
    focus_view: String,
    target_view: String,
    target_state: String,
    profiles: Vec<ViewProfile>,
    omitted_peers: usize,
    diagnostics: Vec<String>,
) -> CollisionRadar {
    let mut pairs = Vec::new();
    let mut sem_counts = BTreeMap::<String, usize>::new();
    let mut conf_counts = BTreeMap::<String, usize>::new();
    let mut shared_counts = BTreeMap::<String, usize>::new();

    for i in 0..profiles.len() {
        for j in (i + 1)..profiles.len() {
            let pair = compare_pair(&profiles[i], &profiles[j]);
            match pair.status.as_str() {
                "semantic" => {
                    *sem_counts.entry(pair.view_a.clone()).or_default() += 1;
                    *sem_counts.entry(pair.view_b.clone()).or_default() += 1;
                }
                "conflict" => {
                    *conf_counts.entry(pair.view_a.clone()).or_default() += 1;
                    *conf_counts.entry(pair.view_b.clone()).or_default() += 1;
                }
                "shared" => {
                    *shared_counts.entry(pair.view_a.clone()).or_default() += 1;
                    *shared_counts.entry(pair.view_b.clone()).or_default() += 1;
                }
                _ => {}
            }
            pairs.push(pair);
        }
    }

    let semantic_pairs = pairs.iter().filter(|p| p.status == "semantic").count();
    let conflict_pairs = pairs.iter().filter(|p| p.status == "conflict").count();
    let shared_pairs = pairs.iter().filter(|p| p.status == "shared").count();
    let clean_pairs = pairs.iter().filter(|p| p.status == "clean").count();
    let total_pairs = pairs.len();

    let focus_collisions = pairs
        .iter()
        .filter(|p| {
            (p.view_a == focus_view || p.view_b == focus_view)
                && matches!(p.status.as_str(), "semantic" | "conflict")
        })
        .count();

    let views: Vec<RadarView> = profiles
        .iter()
        .map(|p| RadarView {
            name: p.name.clone(),
            state: p.state.clone(),
            is_focus: p.is_focus,
            own_changes: p.own_changes,
            touched_files: p.edits.len(),
            semantic_peers: sem_counts.get(&p.name).copied().unwrap_or(0),
            conflict_peers: conf_counts.get(&p.name).copied().unwrap_or(0),
            shared_peers: shared_counts.get(&p.name).copied().unwrap_or(0),
        })
        .collect();

    // Heuristic landing order: cleanest & smallest-footprint views first; highest coordination last.
    let mut order = views.clone();
    order.sort_by(|a, b| {
        a.semantic_peers
            .cmp(&b.semantic_peers)
            .then_with(|| a.conflict_peers.cmp(&b.conflict_peers))
            .then_with(|| a.shared_peers.cmp(&b.shared_peers))
            .then_with(|| a.touched_files.cmp(&b.touched_files))
            .then_with(|| a.name.cmp(&b.name))
    });
    let recommended_order: Vec<String> = order.into_iter().map(|v| v.name).collect();

    let peer_count = views.len().saturating_sub(1);
    let headline = if focus_collisions == 0 {
        format!(
            "No direct collisions for '{focus_view}' across {peer_count} peer draft view(s) targeting '{target_view}'"
        )
    } else {
        format!(
            "{focus_collisions} peer collision(s) for '{focus_view}' across {peer_count} peer draft view(s) targeting '{target_view}'"
        )
    };

    CollisionRadar {
        focus_view,
        target_view,
        target_state,
        views,
        pairs,
        total_pairs,
        semantic_pairs,
        conflict_pairs,
        shared_pairs,
        clean_pairs,
        focus_collisions,
        recommended_order,
        headline,
        omitted_peers,
        diagnostics,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomic_core::change::ChangeHeader;
    use atomic_repository::{record::RecordOptions, tracking::TrackingOptions};

    #[test]
    fn changed_line_intervals_separates_disjoint_hunks_and_detects_overlap() {
        let base = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n";
        let top_edit = "l1-mod\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n";
        let bot_edit = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10-mod\n";
        let top_overlap = "l1\nl2-mod\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n";

        let i_top = changed_line_intervals(base, top_edit);
        let i_bot = changed_line_intervals(base, bot_edit);
        let i_ov = changed_line_intervals(base, top_overlap);

        assert_eq!(i_top, vec![(1, 1)]);
        assert_eq!(i_bot, vec![(10, 10)]);
        assert!(intervals_overlap(&i_top, &i_bot).is_none());
        assert!(intervals_overlap(&i_top, &i_ov).is_some());
    }

    #[test]
    fn radar_classifies_semantic_conflict_shared_and_clean_peer_draft_views() {
        let dir = tempfile::tempdir().unwrap();
        let mut repo = Repository::init(dir.path()).unwrap();
        let wc = repo.require_working_copy_id().unwrap();
        let root = repo.current_view().to_owned();

        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub mod api;\npub mod cli;\npub mod shared;\npub mod isolated;\npub mod unrelated;\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/api.rs"),
            "pub fn fetch(id: &str) -> String { id.to_string() }\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/cli.rs"),
            "use crate::api::fetch;\npub fn run() -> String { fetch(\"a\") }\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/shared.rs"),
            "pub fn top() -> i32 { 1 }\n// pad1\n// pad2\n// pad3\n// pad4\npub fn bottom() -> i32 { 2 }\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/isolated.rs"),
            "use crate::unrelated::fetch;\npub fn alone() -> i32 { fetch() }\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/unrelated.rs"),
            "pub fn fetch() -> i32 { 0 }\n",
        )
        .unwrap();
        for p in [
            "src/lib.rs",
            "src/api.rs",
            "src/cli.rs",
            "src/shared.rs",
            "src/isolated.rs",
            "src/unrelated.rs",
        ] {
            repo.add(wc, p, TrackingOptions::default()).unwrap();
        }
        let rec = |repo: &Repository, msg: &str| {
            repo.record(
                wc,
                ChangeHeader::new(msg),
                RecordOptions::new()
                    .with_all(true)
                    .save_to_store(true)
                    .apply_after_record(true)
                    .enrich_kg(false),
            )
            .unwrap()
        };
        rec(&repo, "base");

        // Peer 1 (focus): changes `fetch` arity + edits top of `shared.rs`
        repo.create_draft_view("draft-sig", &root).unwrap();
        repo.switch_view(wc, "draft-sig").unwrap();
        std::fs::write(
            dir.path().join("src/api.rs"),
            "pub fn fetch(id: &str, strict: bool) -> String { format!(\"{id}:{strict}\") }\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/shared.rs"),
            "pub fn top() -> i32 { 10 }\n// pad1\n// pad2\n// pad3\n// pad4\npub fn bottom() -> i32 { 2 }\n",
        )
        .unwrap();
        rec(&repo, "change fetch signature and top");

        // Peer 2: adds a new call to 1-arg `fetch` in `cli.rs` (semantic break with draft-sig!)
        repo.create_draft_view("draft-caller", &root).unwrap();
        repo.switch_view(wc, "draft-caller").unwrap();
        std::fs::write(
            dir.path().join("src/cli.rs"),
            "use crate::api::fetch as load;\npub fn run() -> String { load(\"b\") }\n",
        )
        .unwrap();
        rec(&repo, "call old fetch arity");

        // Peer 3: edits top of `shared.rs` (textual overlap conflict with draft-sig!)
        repo.create_draft_view("draft-conflict", &root).unwrap();
        repo.switch_view(wc, "draft-conflict").unwrap();
        std::fs::write(
            dir.path().join("src/shared.rs"),
            "pub fn top() -> i32 { 99 }\n// pad1\n// pad2\n// pad3\n// pad4\npub fn bottom() -> i32 { 2 }\n",
        )
        .unwrap();
        rec(&repo, "conflict top of shared");

        // Peer 4: edits bottom of `shared.rs` (disjoint shared file with draft-sig!)
        repo.create_draft_view("draft-shared", &root).unwrap();
        repo.switch_view(wc, "draft-shared").unwrap();
        std::fs::write(
            dir.path().join("src/shared.rs"),
            "pub fn top() -> i32 { 1 }\n// pad1\n// pad2\n// pad3\n// pad4\npub fn bottom() -> i32 { 200 }\n",
        )
        .unwrap();
        rec(&repo, "edit bottom of shared");

        // Peer 5 calls a different `fetch`, so it does not conflict with Peer 1.
        repo.create_draft_view("draft-clean", &root).unwrap();
        repo.switch_view(wc, "draft-clean").unwrap();
        std::fs::write(
            dir.path().join("src/isolated.rs"),
            "use crate::unrelated::fetch;\npub fn alone() -> i32 { fetch() + 42 }\n",
        )
        .unwrap();
        rec(&repo, "isolated edit");

        let report = super::super::view_comparison::resolve(
            &repo,
            &super::super::incremental::IncrementalArgs {
                from: Some("draft-sig".into()),
                to: Some(root.clone()),
                ..Default::default()
            },
        )
        .unwrap();

        let radar = analyze(&repo, &report).expect("radar for 5 draft views");
        assert_eq!(radar.focus_view, "draft-sig");
        assert_eq!(radar.target_view, root);
        assert_eq!(radar.views.len(), 5);
        assert_eq!(radar.total_pairs, 10);

        let pair_of = |x: &str, y: &str| {
            radar
                .pairs
                .iter()
                .find(|p| (p.view_a == x && p.view_b == y) || (p.view_a == y && p.view_b == x))
                .expect("pair")
        };
        assert_eq!(pair_of("draft-sig", "draft-caller").status, "semantic");
        assert_eq!(pair_of("draft-sig", "draft-conflict").status, "conflict");
        assert_eq!(pair_of("draft-sig", "draft-shared").status, "shared");
        assert_eq!(pair_of("draft-sig", "draft-clean").status, "clean");
        assert_eq!(radar.recommended_order[0], "draft-clean");
        // Verify we did not switch the current view.
        assert_eq!(repo.current_view(), "draft-clean");
    }
}
