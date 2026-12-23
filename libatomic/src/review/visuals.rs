//! Deterministic, bounded visual view-models derived from `ReviewGraph`.
//! Pure presentation projection: never alters findings, scores or verdicts,
//! never turns unavailable measurements into zero, and reports every omission.

use std::collections::{BTreeMap, BTreeSet};

use atomic_audit::risk::{component, test_support};
use atomic_canonical::review_finding::{CriterionOutcome, Severity};
use atomic_canonical::review_graph::{GraphNode, ReviewGraph, ReviewPass};
use serde::Serialize;

use super::incremental::IncrementalReport;
use super::presentation::{self, Region};

const MAX_VERIFY_ITEMS: usize = 8;
const MAX_METRIC_ROWS: usize = 12;
const MAX_TREEMAP_FILES: usize = 24;
const MAX_CALL_NODES: usize = 18;
const MAX_TRACE_CRITERIA: usize = 16;
const MAX_TRACE_TASKS: usize = 16;
const MAX_TRACE_FILES: usize = 16;
const MAX_TRACE_FINDINGS: usize = 16;
const MAX_UNSUPPORTED_EXTENSIONS: usize = 8;
const MAX_UNSUPPORTED_SAMPLE_PATHS: usize = 6;

#[derive(Clone, Debug, Serialize)]
pub(super) struct ReviewVisuals {
    pub hero: HeroSummary,
    pub verify_items: Vec<VerifyItem>,
    pub risk_gauges: Vec<RiskGauge>,
    pub metric_deltas: Vec<MetricDeltaSeries>,
    pub treemap: ComponentTreemap,
    pub call_flow: CallFlowDiagram,
    pub conformance_trace: ConformanceTrace,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collision_radar: Option<super::collision::CollisionRadar>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct Bucket {
    pub key: String,
    pub label: String,
    pub count: usize,
    pub tone: String,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct UnsupportedLanguageSummary {
    pub files_count: usize,
    pub extensions: Vec<String>,
    pub sample_paths: Vec<String>,
    pub omitted_paths: usize,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct HeroSummary {
    pub mode: String,
    pub files_count: usize,
    pub findings_total: usize,
    pub verify_overflow: usize,
    pub severity_buckets: Vec<Bucket>,
    pub lifecycle_buckets: Vec<Bucket>,
    pub check_buckets: Vec<Bucket>,
    pub criterion_buckets: Vec<Bucket>,
    pub risk_rating: Option<String>,
    pub risk_coverage: Option<String>,
    pub unresolved_references: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsupported_languages: Option<UnsupportedLanguageSummary>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct VerifyItem {
    pub kind: String,
    pub tone: String,
    pub badge: String,
    pub title: String,
    pub detail: String,
    pub chip_label: String,
    pub target_pass: String,
    pub region_id: Option<String>,
    pub criterion_id: Option<String>,
    pub finding_number: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct RiskGauge {
    pub id: String,
    pub label: String,
    pub unit: String,
    pub value: Option<usize>,
    pub moderate: Option<usize>,
    pub high: Option<usize>,
    pub status: String,
    pub note: String,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct MetricDeltaRow {
    pub subject: String,
    pub path: String,
    pub region_id: Option<String>,
    pub before: Option<i64>,
    pub after: Option<i64>,
    pub delta: Option<i64>,
    pub status: String,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct MetricDeltaSeries {
    pub metric_id: String,
    pub title: String,
    pub unit: String,
    pub total_rows: usize,
    pub changed_rows: usize,
    pub unavailable_rows: usize,
    pub omitted_rows: usize,
    pub rows: Vec<MetricDeltaRow>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct TreemapTile {
    pub path: String,
    pub label: String,
    pub component: String,
    pub status: String,
    pub weight: u64,
    pub findings_count: usize,
    pub max_severity: String,
    pub changed_functions: usize,
    pub region_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct ComponentTreemap {
    pub component_count: usize,
    pub total_files: usize,
    pub omitted_files: usize,
    pub tiles: Vec<TreemapTile>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct CallFlowNode {
    pub id: String,
    pub label: String,
    pub path: String,
    pub component: String,
    pub test_support: bool,
    pub change: String,
    pub signature_changed: bool,
    pub has_issue: bool,
    pub sides: Vec<String>,
    pub region_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct CallFlowEdge {
    pub from: String,
    pub to: String,
    pub side: String,
    pub status: String,
    pub label: String,
    pub configuration_dependent: bool,
    pub region_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct CallFlowDiagram {
    pub callers: Vec<CallFlowNode>,
    pub changed: Vec<CallFlowNode>,
    pub callees: Vec<CallFlowNode>,
    pub edges: Vec<CallFlowEdge>,
    pub checked_contracts: usize,
    pub compatible_contracts: usize,
    pub issue_count: usize,
    pub unresolved_references: Option<usize>,
    pub omitted_callers: usize,
    pub omitted_changed: usize,
    pub omitted_callees: usize,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct TraceIntent {
    pub id: String,
    pub human_key: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    pub scoped: bool,
    pub approved_reviews: usize,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct TraceCriterion {
    pub id: String,
    pub intent_id: String,
    pub text: String,
    pub declared_status: String,
    pub review_assessment: String,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct TraceTask {
    pub id: String,
    pub label: String,
    pub text: String,
    pub status: String,
    pub intent_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub criterion_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct TraceFile {
    pub id: String,
    pub path: String,
    pub region_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct TraceFinding {
    pub id: String,
    pub number: u32,
    pub summary: String,
    pub severity: String,
    pub target_pass: String,
    pub region_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct TraceEdge {
    pub from: String,
    pub to: String,
    pub kind: String,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct ConformanceTrace {
    pub intents: Vec<TraceIntent>,
    pub criteria: Vec<TraceCriterion>,
    pub tasks: Vec<TraceTask>,
    pub files: Vec<TraceFile>,
    pub findings: Vec<TraceFinding>,
    pub edges: Vec<TraceEdge>,
    pub omitted_criteria: usize,
    pub omitted_tasks: usize,
    pub omitted_files: usize,
    pub omitted_findings: usize,
}

pub(super) fn build(
    report: &IncrementalReport,
    graph: &ReviewGraph,
    regions: &[Region],
    collision_radar: Option<super::collision::CollisionRadar>,
) -> ReviewVisuals {
    let finding_regions = index_finding_regions(regions);
    let path_regions = index_path_regions(regions);
    let metric_regions = index_metric_regions(regions);

    let (verify_items, verify_overflow) = build_verify_items(graph, &finding_regions);
    let treemap = build_treemap(report, graph, regions, &path_regions);
    let hero = build_hero(report, graph, treemap.total_files, verify_overflow);
    let risk_gauges = build_risk_gauges(graph);
    let metric_deltas = build_metric_deltas(report, graph, &metric_regions);
    let call_flow = build_call_flow(graph, regions, &path_regions);
    let conformance_trace = build_conformance_trace(report, graph, &finding_regions, &path_regions);

    ReviewVisuals {
        hero,
        verify_items,
        risk_gauges,
        metric_deltas,
        treemap,
        call_flow,
        conformance_trace,
        collision_radar,
    }
}

fn index_finding_regions(regions: &[Region]) -> BTreeMap<u32, String> {
    let mut map = BTreeMap::new();
    for region in regions {
        for &number in &region.findings {
            map.entry(number).or_insert_with(|| region.id.clone());
        }
    }
    map
}

fn index_path_regions(regions: &[Region]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    // Prefer regions that carry findings or impact evidence for a path.
    for region in regions
        .iter()
        .filter(|r| !r.findings.is_empty() || !r.impact.is_empty())
    {
        map.entry(region.path.clone())
            .or_insert_with(|| region.id.clone());
    }
    for region in regions {
        map.entry(region.path.clone())
            .or_insert_with(|| region.id.clone());
    }
    map
}

fn index_metric_regions(regions: &[Region]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for region in regions {
        for id in &region.metrics {
            map.entry(id.clone()).or_insert_with(|| region.id.clone());
        }
    }
    map
}

fn severity_rank(severity: &Severity) -> u8 {
    match severity {
        Severity::Critical => 4,
        Severity::High => 3,
        Severity::Medium => 2,
        Severity::Low => 1,
        Severity::Info => 0,
    }
}

fn severity_name(severity: &Severity) -> &'static str {
    match severity {
        Severity::Critical => "critical",
        Severity::High => "high",
        Severity::Medium => "medium",
        Severity::Low => "low",
        Severity::Info => "info",
    }
}

fn build_hero(
    report: &IncrementalReport,
    graph: &ReviewGraph,
    files_count: usize,
    verify_overflow: usize,
) -> HeroSummary {
    let mode = if report.view_comparison.is_some() {
        "comparison"
    } else if report.view_snapshot.is_some() {
        "snapshot"
    } else {
        "change"
    }
    .to_string();

    let mut sev_counts = [0usize; 5];
    for item in &graph.findings {
        match item.finding.severity {
            Severity::Critical => sev_counts[0] += 1,
            Severity::High => sev_counts[1] += 1,
            Severity::Medium => sev_counts[2] += 1,
            Severity::Low => sev_counts[3] += 1,
            Severity::Info => sev_counts[4] += 1,
        }
    }
    let severity_buckets = [
        ("critical", "Critical", sev_counts[0], "danger"),
        ("high", "High", sev_counts[1], "danger"),
        ("medium", "Medium", sev_counts[2], "amber"),
        ("low", "Low", sev_counts[3], "violet"),
        ("info", "Info", sev_counts[4], "muted"),
    ]
    .into_iter()
    .map(|(key, label, count, tone)| Bucket {
        key: key.into(),
        label: label.into(),
        count,
        tone: tone.into(),
    })
    .collect();

    let lifecycle_buckets = if report.view_comparison.is_some() {
        let mut counts = BTreeMap::<&str, usize>::new();
        for item in &graph.findings {
            let status = item
                .comparison
                .as_ref()
                .map(|c| c.status.as_str())
                .unwrap_or("unknown");
            *counts.entry(status).or_default() += 1;
        }
        [
            ("new", "New", "danger"),
            ("existing", "Existing", "violet"),
            ("resolved", "Resolved", "green"),
            ("changed", "Changed", "amber"),
            ("unknown", "Unknown", "muted"),
        ]
        .into_iter()
        .map(|(key, label, tone)| Bucket {
            key: key.into(),
            label: label.into(),
            count: counts.get(key).copied().unwrap_or(0),
            tone: tone.into(),
        })
        .collect()
    } else {
        Vec::new()
    };

    let (mut completed, mut skipped, mut errors) = (0usize, 0usize, 0usize);
    for node in graph.nodes.iter().filter(|n| n.kind == "check") {
        match node.properties["status"].as_str() {
            Some("completed") => completed += 1,
            Some("skipped") => skipped += 1,
            Some("error") => errors += 1,
            _ => {}
        }
    }
    let check_buckets = vec![
        Bucket {
            key: "completed".into(),
            label: "Completed".into(),
            count: completed,
            tone: "green".into(),
        },
        Bucket {
            key: "skipped".into(),
            label: "Skipped".into(),
            count: skipped,
            tone: "amber".into(),
        },
        Bucket {
            key: "error".into(),
            label: "Errors".into(),
            count: errors,
            tone: "danger".into(),
        },
    ];

    let (mut crit_met, mut crit_unmet, mut crit_unknown) = (0usize, 0usize, 0usize);
    for criterion in &graph.criteria {
        match criterion.review_assessment {
            CriterionOutcome::Unmet => crit_unmet += 1,
            CriterionOutcome::Unknown => {
                if criterion.declared_status == "met" {
                    crit_met += 1;
                } else {
                    crit_unknown += 1;
                }
            }
        }
    }
    let criterion_buckets = vec![
        Bucket {
            key: "unmet".into(),
            label: "Review unmet".into(),
            count: crit_unmet,
            tone: "danger".into(),
        },
        Bucket {
            key: "unknown".into(),
            label: "Unverified / pending".into(),
            count: crit_unknown,
            tone: "amber".into(),
        },
        Bucket {
            key: "declared_met".into(),
            label: "Author-declared met (unverified)".into(),
            count: crit_met,
            tone: "violet".into(),
        },
    ];

    let (risk_rating, risk_coverage, unresolved_references) = match &graph.risk {
        Some(risk) => (
            Some(
                serde_json::to_value(risk.assessment.rating)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "unknown".into()),
            ),
            Some(
                serde_json::to_value(risk.assessment.coverage)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "unavailable".into()),
            ),
            risk.model
                .as_ref()
                .and_then(|m| m.facts.unresolved_references),
        ),
        None => (None, None, None),
    };

    let unsupported_languages = collect_unsupported_languages(report, graph);

    HeroSummary {
        mode,
        files_count,
        findings_total: graph.findings.len(),
        verify_overflow,
        severity_buckets,
        lifecycle_buckets,
        check_buckets,
        criterion_buckets,
        risk_rating,
        risk_coverage,
        unresolved_references,
        unsupported_languages,
    }
}

/// Returns the normalized extension (e.g. `".rb"`) when `path` is a recognized
/// source-code file that has no registered grammar in `atomic-semantic`.
/// Docs, configs, data, and binary assets return `None` so routine edits to
/// `README.md` or `package.json` do not trigger false unsupported-language warnings.
fn unregistered_code_extension(path: &str) -> Option<String> {
    if atomic_semantic::is_supported(path) {
        return None;
    }
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|value| value.to_str())?
        .to_ascii_lowercase();
    let is_code = matches!(
        ext.as_str(),
        "rb" | "rake"
            | "gemspec"
            | "rbw"
            | "kt"
            | "kts"
            | "cs"
            | "csx"
            | "fs"
            | "fsi"
            | "fsx"
            | "vb"
            | "php"
            | "phtml"
            | "scala"
            | "sc"
            | "sbt"
            | "ex"
            | "exs"
            | "erl"
            | "hrl"
            | "gleam"
            | "sh"
            | "bash"
            | "zsh"
            | "fish"
            | "ksh"
            | "ps1"
            | "psm1"
            | "bat"
            | "cmd"
            | "awk"
            | "sed"
            | "vue"
            | "svelte"
            | "astro"
            | "zig"
            | "nim"
            | "odin"
            | "d"
            | "v"
            | "cr"
            | "m"
            | "mm"
            | "cu"
            | "cuh"
            | "asm"
            | "s"
            | "hs"
            | "lhs"
            | "ml"
            | "mli"
            | "re"
            | "rei"
            | "res"
            | "resi"
            | "elm"
            | "purs"
            | "clj"
            | "cljs"
            | "cljc"
            | "lisp"
            | "scm"
            | "rkt"
            | "dart"
            | "lua"
            | "pl"
            | "pm"
            | "r"
            | "jl"
            | "groovy"
            | "gradle"
            | "tcl"
            | "coffee"
            | "sol"
            | "vy"
            | "wgsl"
            | "glsl"
            | "hlsl"
            | "metal"
            | "vert"
            | "frag"
            | "sql"
            | "proto"
            | "graphql"
            | "gql"
            | "tf"
            | "hcl"
            | "nix"
            | "bzl"
            | "star"
            | "cmake"
            | "f90"
            | "f95"
            | "f03"
            | "for"
            | "f"
            | "pas"
            | "cob"
            | "cbl"
            | "ada"
            | "adb"
            | "ads"
            | "vhdl"
            | "vhd"
            | "sv"
            | "mojo"
    );
    is_code.then(|| format!(".{ext}"))
}

fn collect_unsupported_languages(
    report: &IncrementalReport,
    graph: &ReviewGraph,
) -> Option<UnsupportedLanguageSummary> {
    let mut touched = BTreeSet::<String>::new();
    if let Some(comparison) = &report.view_comparison {
        for file in &comparison.files {
            if !atomic_repository::is_vault_path(&file.path) {
                touched.insert(file.path.clone());
            }
        }
    } else if let Some(snapshot) = &report.view_snapshot {
        for path in &snapshot.paths {
            if !atomic_repository::is_vault_path(path) {
                touched.insert(path.clone());
            }
        }
    } else {
        for change in report.changes.iter().filter(|c| c.selected_root) {
            for path in &change.paths {
                if !atomic_repository::is_vault_path(path) {
                    touched.insert(path.clone());
                }
            }
        }
    }

    // Also inspect graph nodes reporting unsupported-language skips/unavailability
    // so synthetic or check-only review graphs stay consistent with the hero badge.
    for node in &graph.nodes {
        let Some(path) = node.properties["path"].as_str() else {
            continue;
        };
        if atomic_repository::is_vault_path(path) {
            continue;
        }
        let unsupported_node = match node.kind.as_str() {
            "check" => {
                node.properties["status"].as_str() == Some("skipped")
                    && node.properties["detail"]
                        .as_str()
                        .is_some_and(|detail| detail.contains("Unsupported language"))
            }
            "metric" => ["before", "after"].iter().any(|side| {
                node.properties["observation"][side]["status"].as_str() == Some("unavailable")
                    && node.properties["observation"][side]["reason"]
                        .as_str()
                        .is_some_and(|reason| reason.contains("Unsupported language"))
            }),
            _ => false,
        };
        if unsupported_node {
            touched.insert(path.to_string());
        }
    }

    let mut unsupported_paths = Vec::new();
    let mut extensions = BTreeSet::new();
    for path in touched {
        if let Some(ext) = unregistered_code_extension(&path) {
            extensions.insert(ext);
            unsupported_paths.push(path);
        }
    }
    if unsupported_paths.is_empty() {
        return None;
    }

    let files_count = unsupported_paths.len();
    let omitted_paths = files_count.saturating_sub(MAX_UNSUPPORTED_SAMPLE_PATHS);
    let sample_paths = unsupported_paths
        .into_iter()
        .take(MAX_UNSUPPORTED_SAMPLE_PATHS)
        .collect();
    let extensions = extensions
        .into_iter()
        .take(MAX_UNSUPPORTED_EXTENSIONS)
        .collect();

    Some(UnsupportedLanguageSummary {
        files_count,
        extensions,
        sample_paths,
        omitted_paths,
    })
}

fn build_verify_items(
    graph: &ReviewGraph,
    finding_regions: &BTreeMap<u32, String>,
) -> (Vec<VerifyItem>, usize) {
    let mut candidates: Vec<(u8, u32, VerifyItem)> = Vec::new();

    for item in &graph.findings {
        // Resolved findings in comparison mode are improvements, not active verification blockers.
        if item
            .comparison
            .as_ref()
            .is_some_and(|c| c.status == "resolved")
        {
            continue;
        }
        let sev = severity_rank(&item.finding.severity);
        if sev < 2 {
            continue;
        }
        let is_new = item
            .comparison
            .as_ref()
            .is_none_or(|c| c.status == "new" || c.status == "changed");
        let priority = match (sev, is_new) {
            (4, _) => 0,
            (3, true) => 1,
            (3, false) => 2,
            (2, true) => 4,
            _ => 5,
        };
        let target_pass = if item.passes.contains(&ReviewPass::BlastRadiusRisk) {
            "risk"
        } else {
            "slop"
        };
        let loc = item
            .finding
            .locations
            .first()
            .map(|l| format!("{}:{}", short_path(&l.path), l.start_line))
            .unwrap_or_else(|| item.finding.requirement_or_rule.id.clone());
        let tone = if sev >= 3 { "danger" } else { "amber" };
        let badge = match &item.comparison {
            Some(c) => format!(
                "{} · {}",
                title_case(severity_name(&item.finding.severity)),
                c.status
            ),
            None => title_case(severity_name(&item.finding.severity)),
        };
        candidates.push((
            priority,
            item.number,
            VerifyItem {
                kind: "finding".into(),
                tone: tone.into(),
                badge,
                title: item.finding.summary.clone(),
                detail: item.finding.proposed_correction.clone(),
                chip_label: format!("F{} · {loc}", item.number),
                target_pass: target_pass.into(),
                region_id: finding_regions.get(&item.number).cloned(),
                criterion_id: None,
                finding_number: Some(item.number),
            },
        ));
    }

    for (idx, criterion) in graph
        .criteria
        .iter()
        .filter(|c| c.review_assessment == CriterionOutcome::Unmet)
        .enumerate()
    {
        candidates.push((
            3,
            idx as u32,
            VerifyItem {
                kind: "criterion".into(),
                tone: "danger".into(),
                badge: "Unmet criterion".into(),
                title: criterion.text.clone(),
                detail: format!(
                    "Author declared '{}' · {} linked finding(s).",
                    criterion.declared_status,
                    criterion.findings.len()
                ),
                chip_label: "Inspect criterion".into(),
                target_pass: "conformance".into(),
                region_id: None,
                criterion_id: Some(criterion.id.clone()),
                finding_number: criterion.findings.first().copied(),
            },
        ));
    }

    candidates.sort_by_key(|(priority, ordinal, _)| (*priority, *ordinal));
    let total = candidates.len();
    let overflow = total.saturating_sub(MAX_VERIFY_ITEMS);
    let items = candidates
        .into_iter()
        .take(MAX_VERIFY_ITEMS)
        .map(|(_, _, item)| item)
        .collect();
    (items, overflow)
}

fn build_risk_gauges(graph: &ReviewGraph) -> Vec<RiskGauge> {
    let Some(model) = graph.risk.as_ref().and_then(|r| r.model.as_ref()) else {
        return Vec::new();
    };
    let facts = &model.facts;
    let profile = &model.profile;
    let gauge = |id: &str,
                 label: &str,
                 unit: &str,
                 value: Option<usize>,
                 moderate: Option<usize>,
                 high: Option<usize>,
                 note: String| {
        let status = match value {
            None => "unavailable",
            Some(v) if high.is_some_and(|h| v >= h) => "high",
            Some(v) if moderate.is_some_and(|m| v >= m) => "medium",
            Some(_) => "low",
        }
        .to_string();
        RiskGauge {
            id: id.into(),
            label: label.into(),
            unit: unit.into(),
            value,
            moderate,
            high,
            status,
            note,
        }
    };

    let public_churn = if facts.surface_measurements_complete
        || facts.public_growth.is_some()
        || facts.added_file_public_units.is_some()
        || facts.public_removed.is_some()
    {
        Some(
            facts
                .public_growth
                .unwrap_or(0)
                .saturating_add(facts.added_file_public_units.unwrap_or(0))
                .saturating_add(facts.public_removed.unwrap_or(0)) as usize,
        )
    } else {
        None
    };

    vec![
        gauge(
            "production-functions",
            "Changed production functions",
            "functions",
            Some(facts.production_functions),
            Some(profile.moderate_functions),
            Some(profile.broad_functions),
            format!(
                "{} modified existing · {} test/support excluded",
                facts.existing_production_functions, facts.test_support_functions
            ),
        ),
        gauge(
            "production-files",
            "Touched production files",
            "files",
            Some(facts.production_paths.len()),
            Some(profile.moderate_files),
            Some(profile.broad_files),
            format!("{} component(s) touched", facts.components.len()),
        ),
        gauge(
            "components",
            "Touched components",
            "components",
            Some(facts.components.len()),
            Some(2),
            Some(profile.broad_components.max(profile.api_components)),
            if facts.components.is_empty() {
                "No production components observed".into()
            } else {
                facts.components.join(", ")
            },
        ),
        gauge(
            "existing-callers",
            "Production consumers of modified declarations",
            "callers",
            Some(facts.existing_production_callers),
            Some(profile.moderate_callers),
            Some(profile.propagation_callers),
            format!(
                "{} caller file(s) · {} outside changed files",
                facts.existing_caller_files, facts.outside_change_callers
            ),
        ),
        gauge(
            "public-churn",
            "Declared public surface churn",
            "units",
            public_churn,
            Some(1),
            Some(profile.api_growth as usize),
            if public_churn.is_some() {
                format!(
                    "{} modified production signature(s)",
                    facts.signature_changes
                )
            } else {
                "Surface measurements unavailable for part of scope".into()
            },
        ),
        gauge(
            "dependency-growth",
            "Declared dependency fan-out growth",
            "units",
            facts.dependency_growth.map(|v| v as usize),
            Some(1),
            None,
            if facts.dependency_growth.is_some() {
                "Sum of positive module fan-out deltas".into()
            } else {
                "Dependency measurements unavailable".into()
            },
        ),
    ]
}

fn build_metric_deltas(
    report: &IncrementalReport,
    graph: &ReviewGraph,
    metric_regions: &BTreeMap<String, String>,
) -> Vec<MetricDeltaSeries> {
    let snapshot = report.view_snapshot.is_some();
    let mut by_metric: BTreeMap<String, Vec<&GraphNode>> = BTreeMap::new();
    for node in graph.nodes.iter().filter(|n| n.kind == "metric") {
        let id = presentation::metric_id(node);
        by_metric.entry(id).or_default().push(node);
    }

    let mut series = Vec::new();
    for card in atomic_audit::METRIC_CARDS {
        let id = card.metric.id().to_string();
        let Some(nodes) = by_metric.get(&id) else {
            continue;
        };
        let mut rows = Vec::new();
        let mut changed_rows = 0usize;
        let mut unavailable_rows = 0usize;

        for node in nodes {
            let obs = &node.properties["observation"];
            let before = obs["before"]["value"]
                .as_i64()
                .filter(|_| obs["before"]["status"] == "measured");
            let after = obs["after"]["value"]
                .as_i64()
                .filter(|_| obs["after"]["status"] == "measured");
            let delta = node.properties["delta"].as_i64();
            let before_absent = obs["before"]["status"] == "not_applicable";
            let after_absent = obs["after"]["status"] == "not_applicable";

            let status = if snapshot {
                if after.is_some() {
                    "snapshot"
                } else {
                    unavailable_rows += 1;
                    "unavailable"
                }
            } else if let Some(d) = delta {
                if d != 0 {
                    changed_rows += 1;
                }
                "delta"
            } else if before_absent && after.is_some() {
                changed_rows += 1;
                "new"
            } else if after_absent && before.is_some() {
                changed_rows += 1;
                "removed"
            } else {
                unavailable_rows += 1;
                "unavailable"
            };

            let subject = obs["subject"]
                .as_str()
                .map(presentation::subject_label)
                .unwrap_or("unknown")
                .to_string();
            let path = node.properties["path"].as_str().unwrap_or("").to_string();
            rows.push(MetricDeltaRow {
                subject,
                path,
                region_id: metric_regions.get(&node.id).cloned(),
                before,
                after,
                delta,
                status: status.into(),
            });
        }

        // Prioritize non-zero deltas, then new/removed subjects, then largest measured values.
        rows.sort_by(|a, b| {
            let score = |r: &MetricDeltaRow| -> (u8, i64, i64) {
                match r.status.as_str() {
                    "delta" if r.delta.is_some_and(|d| d != 0) => {
                        (0, -r.delta.unwrap().abs(), -r.after.unwrap_or(0))
                    }
                    "new" => (1, -r.after.unwrap_or(0), 0),
                    "removed" => (2, -r.before.unwrap_or(0), 0),
                    "snapshot" => (3, -r.after.unwrap_or(0), 0),
                    "delta" => (4, -r.after.unwrap_or(0), 0),
                    _ => (5, 0, 0),
                }
            };
            score(a)
                .cmp(&score(b))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.subject.cmp(&b.subject))
        });

        let total_rows = rows.len();
        let omitted_rows = total_rows.saturating_sub(MAX_METRIC_ROWS);
        rows.truncate(MAX_METRIC_ROWS);

        let unit = match card.unit {
            atomic_audit::catalog::MetricUnit::CodeLines => "lines",
            atomic_audit::catalog::MetricUnit::Count => "count",
            atomic_audit::catalog::MetricUnit::Tokens => "tokens",
        };
        series.push(MetricDeltaSeries {
            metric_id: id,
            title: card.title.into(),
            unit: unit.into(),
            total_rows,
            changed_rows,
            unavailable_rows,
            omitted_rows,
            rows,
        });
    }

    series.sort_by(|a, b| {
        b.changed_rows
            .cmp(&a.changed_rows)
            .then_with(|| b.total_rows.cmp(&a.total_rows))
            .then_with(|| a.metric_id.cmp(&b.metric_id))
    });
    series
}

fn build_treemap(
    report: &IncrementalReport,
    graph: &ReviewGraph,
    regions: &[Region],
    path_regions: &BTreeMap<String, String>,
) -> ComponentTreemap {
    #[derive(Default)]
    struct FileAcc {
        status: String,
        code_lines: u64,
        region_count: u64,
        findings_count: usize,
        max_sev: u8,
        max_sev_name: String,
        changed_functions: usize,
    }

    let mut files = BTreeMap::<String, FileAcc>::new();

    if let Some(comparison) = &report.view_comparison {
        for file in &comparison.files {
            if atomic_repository::is_vault_path(&file.path) {
                continue;
            }
            files.entry(file.path.clone()).or_default().status = file.status.clone();
        }
    } else if let Some(snapshot) = &report.view_snapshot {
        for path in &snapshot.paths {
            if atomic_repository::is_vault_path(path) {
                continue;
            }
            files.entry(path.clone()).or_default().status = "snapshot".into();
        }
    } else {
        for change in report.changes.iter().filter(|c| c.selected_root) {
            for path in &change.paths {
                if atomic_repository::is_vault_path(path) {
                    continue;
                }
                files.entry(path.clone()).or_default().status = "modified".into();
            }
        }
    }

    for region in regions {
        if atomic_repository::is_vault_path(&region.path) {
            continue;
        }
        let acc = files.entry(region.path.clone()).or_default();
        if acc.status.is_empty() {
            acc.status = "context".into();
        }
        acc.region_count += 1;
    }

    for node in graph.nodes.iter().filter(|n| n.kind == "metric") {
        let Some(path) = node.properties["path"].as_str() else {
            continue;
        };
        if atomic_repository::is_vault_path(path) {
            continue;
        }
        let metric = node.properties["observation"]["metric"].as_str();
        if matches!(metric, Some("method_length" | "class_length")) {
            let value = node.properties["observation"]["after"]["value"]
                .as_u64()
                .filter(|_| node.properties["observation"]["after"]["status"] == "measured")
                .or_else(|| {
                    node.properties["observation"]["before"]["value"]
                        .as_u64()
                        .filter(|_| {
                            node.properties["observation"]["before"]["status"] == "measured"
                        })
                })
                .unwrap_or(0);
            files.entry(path.to_string()).or_default().code_lines += value;
        }
    }

    for finding in &graph.findings {
        let sev = severity_rank(&finding.finding.severity) + 1;
        let name = severity_name(&finding.finding.severity);
        let paths: BTreeSet<&str> = finding
            .finding
            .locations
            .iter()
            .map(|l| l.path.as_str())
            .collect();
        for path in paths {
            if atomic_repository::is_vault_path(path) {
                continue;
            }
            let acc = files.entry(path.to_string()).or_default();
            acc.findings_count += 1;
            if sev > acc.max_sev {
                acc.max_sev = sev;
                acc.max_sev_name = name.into();
            }
        }
    }

    if let Some(risk) = &graph.risk {
        for impact in &risk.impact {
            for func in &impact.changed_functions {
                if let Some(loc) = func.after.as_ref().or(func.before.as_ref()) {
                    if !atomic_repository::is_vault_path(&loc.path) {
                        files.entry(loc.path.clone()).or_default().changed_functions += 1;
                    }
                }
            }
        }
    }

    let mut components = BTreeSet::new();
    let mut tiles: Vec<TreemapTile> = files
        .into_iter()
        .map(|(path, acc)| {
            let comp = component(&path);
            components.insert(comp.clone());
            let weight = if acc.code_lines > 0 {
                acc.code_lines
            } else {
                acc.region_count.max(1) * 10 + acc.findings_count as u64 * 15
            };
            TreemapTile {
                label: short_path(&path),
                component: comp,
                status: if acc.status.is_empty() {
                    "modified".into()
                } else {
                    acc.status
                },
                weight,
                findings_count: acc.findings_count,
                max_severity: if acc.max_sev_name.is_empty() {
                    "none".into()
                } else {
                    acc.max_sev_name
                },
                changed_functions: acc.changed_functions,
                region_id: path_regions.get(&path).cloned(),
                path,
            }
        })
        .collect();

    tiles.sort_by(|a, b| {
        b.findings_count
            .cmp(&a.findings_count)
            .then_with(|| b.changed_functions.cmp(&a.changed_functions))
            .then_with(|| b.weight.cmp(&a.weight))
            .then_with(|| a.path.cmp(&b.path))
    });

    let total_files = tiles.len();
    let omitted_files = total_files.saturating_sub(MAX_TREEMAP_FILES);
    tiles.truncate(MAX_TREEMAP_FILES);

    ComponentTreemap {
        component_count: components.len(),
        total_files,
        omitted_files,
        tiles,
    }
}

fn build_call_flow(
    graph: &ReviewGraph,
    regions: &[Region],
    path_regions: &BTreeMap<String, String>,
) -> CallFlowDiagram {
    let Some(risk) = &graph.risk else {
        return CallFlowDiagram {
            callers: vec![],
            changed: vec![],
            callees: vec![],
            edges: vec![],
            checked_contracts: 0,
            compatible_contracts: 0,
            issue_count: 0,
            unresolved_references: None,
            omitted_callers: 0,
            omitted_changed: 0,
            omitted_callees: 0,
        };
    };

    // Pick the exact or tightest risk-eligible region for a (path, side, line) target
    // instead of the first enclosing region (which is usually the file-level 1..=N metric region).
    let span_of = |r: &Region| -> u32 {
        match (r.start_line, r.end_line) {
            (Some(s), Some(e)) => e.saturating_sub(s),
            _ => u32::MAX,
        }
    };
    let region_for_symbol = |path: &str,
                             side_hint: Option<&str>,
                             line: u32,
                             symbol_id: Option<&str>|
     -> Option<String> {
        // 1. Exact changed_function match by symbol id and preferred side
        if let Some(sym) = symbol_id {
            if let Some(found) = regions
                .iter()
                .filter(|r| {
                    r.path == path
                        && side_hint.is_none_or(|s| r.side == s)
                        && r.impact.iter().any(|item| {
                            item["kind"] == "changed_function" && item["function"]["id"] == sym
                        })
                })
                .min_by_key(|r| span_of(r))
            {
                return Some(found.id.clone());
            }
        }
        // 2. Tightest risk-eligible region on the preferred side covering `line`
        if let Some(found) = regions
            .iter()
            .filter(|r| {
                r.path == path
                    && !r.impact.is_empty()
                    && side_hint.is_none_or(|s| r.side == s)
                    && r.start_line.is_some_and(|s| s <= line)
                    && r.end_line.is_some_and(|e| e >= line)
            })
            .min_by_key(|r| (u8::from(r.start_line != Some(line)), span_of(r)))
        {
            return Some(found.id.clone());
        }
        // 3. Any risk-eligible region on `path` covering `line` (either side)
        if let Some(found) = regions
            .iter()
            .filter(|r| {
                r.path == path
                    && !r.impact.is_empty()
                    && r.start_line.is_some_and(|s| s <= line)
                    && r.end_line.is_some_and(|e| e >= line)
            })
            .min_by_key(|r| (u8::from(r.start_line != Some(line)), span_of(r)))
        {
            return Some(found.id.clone());
        }
        // 4. Tightest enclosing region on `path` covering `line`
        regions
            .iter()
            .filter(|r| {
                r.path == path
                    && r.start_line.is_some_and(|s| s <= line)
                    && r.end_line.is_some_and(|e| e >= line)
            })
            .min_by_key(|r| (u8::from(r.start_line != Some(line)), span_of(r)))
            .map(|r| r.id.clone())
            .or_else(|| path_regions.get(path).cloned())
    };

    let mut issue_symbols = BTreeSet::<String>::new();
    let mut issue_pairs = BTreeSet::<(String, String)>::new();
    let mut checked_contracts = 0usize;
    let mut compatible_contracts = 0usize;
    let mut issue_count = 0usize;

    for report in &risk.impact {
        checked_contracts += report.checked_call_contracts;
        compatible_contracts += report.compatible_call_contracts;
        issue_count += report.issues.len();
        for issue in &report.issues {
            issue_symbols.insert(issue.function.clone());
            issue_symbols.insert(issue.call.caller.clone());
            issue_pairs.insert((issue.call.caller.clone(), issue.call.callee.clone()));
        }
    }

    let mut changed_map = BTreeMap::<String, CallFlowNode>::new();
    for report in &risk.impact {
        for func in &report.changed_functions {
            let (side_hint, loc) = if let Some(after) = func.after.as_ref() {
                (Some("after"), Some(after))
            } else {
                (Some("before"), func.before.as_ref())
            };
            let path = loc.map(|l| l.path.clone()).unwrap_or_default();
            let mut sides = Vec::new();
            if func.before.is_some() {
                sides.push("before".into());
            }
            if func.after.is_some() {
                sides.push("after".into());
            }
            let reg = loc.and_then(|l| {
                region_for_symbol(&l.path, side_hint, l.start_line, Some(func.id.as_str()))
            });
            changed_map
                .entry(func.id.clone())
                .or_insert_with(|| CallFlowNode {
                    id: func.id.clone(),
                    label: presentation::subject_label(&func.id).into(),
                    component: component(&path),
                    test_support: test_support(&path, &func.id),
                    change: func.change.clone(),
                    signature_changed: func.signature_changed,
                    has_issue: issue_symbols.contains(&func.id),
                    sides,
                    region_id: reg,
                    start_line: loc.map(|l| l.start_line),
                    end_line: loc.map(|l| l.end_line),
                    path,
                });
        }
    }

    let mut caller_map = BTreeMap::<String, CallFlowNode>::new();
    let mut callee_map = BTreeMap::<String, CallFlowNode>::new();

    // Track (from, to) across before/after so we can classify edges cleanly.
    #[derive(Default)]
    struct EdgeAcc {
        before: bool,
        after: bool,
        target_present: bool,
        visibility_compatible: bool,
        config_dep: bool,
        region_id: Option<String>,
    }
    let mut edge_acc = BTreeMap::<(String, String), EdgeAcc>::new();

    for report in &risk.impact {
        for (side, calls) in [
            ("before", &report.callers_before),
            ("after", &report.callers_after),
        ] {
            for call in calls {
                if !changed_map.contains_key(&call.caller) {
                    let entry =
                        caller_map
                            .entry(call.caller.clone())
                            .or_insert_with(|| CallFlowNode {
                                id: call.caller.clone(),
                                label: presentation::subject_label(&call.caller).into(),
                                path: call.location.path.clone(),
                                component: component(&call.location.path),
                                test_support: test_support(&call.location.path, &call.caller),
                                change: "caller".into(),
                                signature_changed: false,
                                has_issue: issue_symbols.contains(&call.caller)
                                    || !call.target_present
                                    || !call.visibility_compatible,
                                sides: Vec::new(),
                                region_id: region_for_symbol(
                                    &call.location.path,
                                    Some(side),
                                    call.location.start_line,
                                    None,
                                ),
                                start_line: Some(call.location.start_line),
                                end_line: Some(call.location.end_line),
                            });
                    if !entry.sides.iter().any(|s| s == side) {
                        entry.sides.push(side.into());
                    }
                    entry.has_issue |= !call.target_present || !call.visibility_compatible;
                }
                let acc = edge_acc
                    .entry((call.caller.clone(), call.callee.clone()))
                    .or_default();
                if side == "before" {
                    acc.before = true;
                } else {
                    acc.after = true;
                    acc.target_present = call.target_present;
                    acc.visibility_compatible = call.visibility_compatible;
                }
                acc.config_dep |= call.configuration_dependent;
                if acc.region_id.is_none() {
                    acc.region_id = region_for_symbol(
                        &call.location.path,
                        Some(side),
                        call.location.start_line,
                        None,
                    );
                }
            }
        }
        for call in &report.callees_after {
            if !changed_map.contains_key(&call.callee) && !caller_map.contains_key(&call.callee) {
                callee_map.entry(call.callee.clone()).or_insert_with(|| {
                    let decl_region = region_for_symbol(
                        &call.declaration.path,
                        Some("after"),
                        call.declaration.start_line,
                        Some(call.callee.as_str()),
                    );
                    let (region_id, start_line, end_line) = if decl_region.is_some() {
                        (
                            decl_region,
                            Some(call.declaration.start_line),
                            Some(call.declaration.end_line),
                        )
                    } else {
                        (
                            region_for_symbol(
                                &call.location.path,
                                Some("after"),
                                call.location.start_line,
                                None,
                            ),
                            Some(call.location.start_line),
                            Some(call.location.end_line),
                        )
                    };
                    CallFlowNode {
                        id: call.callee.clone(),
                        label: presentation::subject_label(&call.callee).into(),
                        path: call.declaration.path.clone(),
                        component: component(&call.declaration.path),
                        test_support: test_support(&call.declaration.path, &call.callee),
                        change: "callee".into(),
                        signature_changed: false,
                        has_issue: !call.target_present || !call.visibility_compatible,
                        sides: vec!["after".into()],
                        region_id,
                        start_line,
                        end_line,
                    }
                });
            }
            let acc = edge_acc
                .entry((call.caller.clone(), call.callee.clone()))
                .or_default();
            acc.after = true;
            acc.target_present = call.target_present;
            acc.visibility_compatible = call.visibility_compatible;
            acc.config_dep |= call.configuration_dependent;
            if acc.region_id.is_none() {
                acc.region_id = region_for_symbol(
                    &call.location.path,
                    Some("after"),
                    call.location.start_line,
                    None,
                );
            }
        }
    }

    let sort_nodes = |mut list: Vec<CallFlowNode>, max: usize| -> (Vec<CallFlowNode>, usize) {
        list.sort_by(|a, b| {
            b.has_issue
                .cmp(&a.has_issue)
                .then_with(|| b.signature_changed.cmp(&a.signature_changed))
                .then_with(|| a.test_support.cmp(&b.test_support))
                .then_with(|| a.component.cmp(&b.component))
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a.id.cmp(&b.id))
        });
        let omitted = list.len().saturating_sub(max);
        list.truncate(max);
        (list, omitted)
    };

    let (callers, omitted_callers) = sort_nodes(caller_map.into_values().collect(), MAX_CALL_NODES);
    let (changed, omitted_changed) =
        sort_nodes(changed_map.into_values().collect(), MAX_CALL_NODES);
    let (callees, omitted_callees) = sort_nodes(callee_map.into_values().collect(), MAX_CALL_NODES);

    let visible: BTreeSet<&str> = callers
        .iter()
        .chain(&changed)
        .chain(&callees)
        .map(|n| n.id.as_str())
        .collect();

    let mut edges = Vec::new();
    for ((from, to), acc) in edge_acc {
        if !visible.contains(from.as_str()) || !visible.contains(to.as_str()) {
            continue;
        }
        let side = match (acc.before, acc.after) {
            (true, true) => "both",
            (true, false) => "before",
            _ => "after",
        };
        let (status, label) = if acc.after && !acc.target_present {
            ("removed_target", "removed target")
        } else if acc.after && !acc.visibility_compatible {
            ("inaccessible", "inaccessible")
        } else if issue_pairs.contains(&(from.clone(), to.clone())) {
            ("contract_issue", "contract break")
        } else if acc.before && !acc.after {
            ("removed_edge", "before only")
        } else if !acc.before && acc.after {
            ("added_edge", "new call")
        } else {
            ("compatible", "")
        };
        edges.push(CallFlowEdge {
            from,
            to,
            side: side.into(),
            status: status.into(),
            label: label.into(),
            configuration_dependent: acc.config_dep,
            region_id: acc.region_id,
        });
    }

    CallFlowDiagram {
        callers,
        changed,
        callees,
        edges,
        checked_contracts,
        compatible_contracts,
        issue_count,
        unresolved_references: risk
            .model
            .as_ref()
            .and_then(|m| m.facts.unresolved_references),
        omitted_callers,
        omitted_changed,
        omitted_callees,
    }
}

fn build_conformance_trace(
    report: &IncrementalReport,
    graph: &ReviewGraph,
    finding_regions: &BTreeMap<u32, String>,
    path_regions: &BTreeMap<String, String>,
) -> ConformanceTrace {
    let mut intents_map = BTreeMap::<String, TraceIntent>::new();
    let mut intent_aliases = BTreeMap::<String, BTreeSet<String>>::new();
    if let Some(conformance) = report.conformance() {
        for intent in &conformance.intents {
            let approved = conformance
                .approved_reviews
                .get(&intent.id)
                .or_else(|| conformance.approved_reviews.get(&intent.human_key))
                .map(Vec::len)
                .unwrap_or(0);
            intents_map.insert(
                intent.id.clone(),
                TraceIntent {
                    id: intent.id.clone(),
                    human_key: intent.human_key.clone(),
                    title: intent.title.clone(),
                    description: intent.description.clone(),
                    status: intent.status.clone(),
                    priority: intent.priority.clone(),
                    scoped: true,
                    approved_reviews: approved,
                },
            );
            let aliases = intent_aliases.entry(intent.id.clone()).or_default();
            aliases.insert(intent.id.clone());
            aliases.insert(intent.human_key.clone());
            if let Some(tail) = intent.id.rsplit(':').next() {
                aliases.insert(tail.to_string());
            }
        }
    }
    // Also read change-review intents (`report.intents`) when not in view-conformance mode,
    // deserializing the canonical JSON-LD `CanonicalNode` (`@id`, `humanKey`, `hasTask`, `touchesFile`).
    let mut change_intents: Vec<(&serde_json::Value, atomic_canonical::CanonicalNode)> = Vec::new();
    for document in &report.intents {
        let Ok(node) = serde_json::from_value::<atomic_canonical::CanonicalNode>(
            document["current_document_criteria_and_tasks"].clone(),
        ) else {
            continue;
        };
        let human_key = if !node.human_key.is_empty() {
            node.human_key.clone()
        } else {
            document["id"].as_str().unwrap_or(&node.id).to_string()
        };
        let description = node
            .why
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                document["frontmatter"]["description"]
                    .as_str()
                    .map(str::to_owned)
                    .filter(|s| !s.trim().is_empty())
            });
        let priority = node
            .priority
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                document["frontmatter"]["priority"]
                    .as_str()
                    .map(str::to_owned)
                    .filter(|s| !s.trim().is_empty())
            });
        intents_map
            .entry(node.id.clone())
            .or_insert_with(|| TraceIntent {
                id: node.id.clone(),
                human_key: human_key.clone(),
                title: node.title.clone(),
                description,
                status: node.status.clone(),
                priority,
                scoped: false,
                approved_reviews: 0,
            });
        let aliases = intent_aliases.entry(node.id.clone()).or_default();
        aliases.insert(node.id.clone());
        aliases.insert(human_key);
        if let Some(doc_id) = document["id"].as_str() {
            aliases.insert(doc_id.to_string());
        }
        if let Some(tail) = node.id.rsplit(':').next() {
            aliases.insert(tail.to_string());
        }
        change_intents.push((document, node));
    }
    for criterion in &graph.criteria {
        intents_map
            .entry(criterion.intent.clone())
            .or_insert_with(|| TraceIntent {
                id: criterion.intent.clone(),
                human_key: criterion.intent.clone(),
                title: "Governing intent".into(),
                description: None,
                status: String::new(),
                priority: None,
                scoped: false,
                approved_reviews: 0,
            });
    }

    let mut criteria: Vec<TraceCriterion> = graph
        .criteria
        .iter()
        .map(|c| TraceCriterion {
            id: c.id.clone(),
            intent_id: c.intent.clone(),
            text: c.text.clone(),
            declared_status: c.declared_status.clone(),
            review_assessment: match c.review_assessment {
                CriterionOutcome::Unmet => "unmet".into(),
                CriterionOutcome::Unknown => "unknown".into(),
            },
        })
        .collect();
    criteria.sort_by(|a, b| {
        let rank = |s: &str| if s == "unmet" { 0u8 } else { 1u8 };
        rank(&a.review_assessment)
            .cmp(&rank(&b.review_assessment))
            .then_with(|| a.id.cmp(&b.id))
    });
    let omitted_criteria = criteria.len().saturating_sub(MAX_TRACE_CRITERIA);
    criteria.truncate(MAX_TRACE_CRITERIA);
    let visible_criteria: BTreeSet<&str> = criteria.iter().map(|c| c.id.as_str()).collect();
    let mut criteria_by_intent = BTreeMap::<&str, Vec<&str>>::new();
    for c in &criteria {
        criteria_by_intent
            .entry(c.intent_id.as_str())
            .or_default()
            .push(c.id.as_str());
    }

    let mut edges = Vec::<TraceEdge>::new();
    for c in &criteria {
        edges.push(TraceEdge {
            from: c.intent_id.clone(),
            to: c.id.clone(),
            kind: "declares".into(),
        });
    }

    let mut tasks_map = BTreeMap::<String, TraceTask>::new();
    let mut crit_task_edges = BTreeSet::<(String, String)>::new();
    let mut intent_task_edges = BTreeSet::<(String, String)>::new();
    let mut task_file_edges = BTreeSet::<(String, String)>::new();
    let mut file_paths = BTreeSet::<String>::new();

    let task_label = |id: &str, ordinal: usize| -> String {
        let short = id.rsplit(':').next().unwrap_or(id);
        if short.is_empty() {
            format!("Task {ordinal}")
        } else {
            format!("Task {ordinal} · {short}")
        }
    };

    if let Some(conformance) = report.conformance() {
        let mut ordinal = 0usize;
        for compared in &conformance.criteria {
            if !visible_criteria.contains(compared.id.as_str()) {
                continue;
            }
            for decl in compared
                .after
                .iter()
                .chain(&compared.before)
                .chain(&compared.current_context)
            {
                for task in &decl.tasks {
                    let entry = tasks_map.entry(task.id.clone()).or_insert_with(|| {
                        ordinal += 1;
                        TraceTask {
                            id: task.id.clone(),
                            label: task_label(&task.id, ordinal),
                            text: task.text.clone(),
                            status: task.status.clone(),
                            intent_id: compared.intent.clone(),
                            criterion_id: Some(compared.id.clone()),
                        }
                    });
                    if entry.criterion_id.is_none() {
                        entry.criterion_id = Some(compared.id.clone());
                    }
                    crit_task_edges.insert((compared.id.clone(), task.id.clone()));
                    for file in &task.files {
                        if let Some(path) = file["path"]
                            .as_str()
                            .filter(|p| !atomic_repository::is_vault_path(p))
                        {
                            file_paths.insert(path.to_string());
                            task_file_edges.insert((task.id.clone(), path.to_string()));
                        }
                    }
                }
            }
        }
    }

    // Clean up unused helper maps and resolve task.satisfies against the intent's
    // visible criteria (exact URN match first, with safe same-intent suffix fallback).
    let resolve_satisfies = |intent_id: &str, sat: &str| -> Option<String> {
        if visible_criteria.contains(sat) {
            return Some(sat.to_string());
        }
        let short = sat.rsplit(':').next().unwrap_or(sat);
        let suffix = format!("-{short}");
        criteria
            .iter()
            .find(|c| {
                c.intent_id == intent_id
                    && (c.id == sat
                        || c.id.rsplit(':').next() == Some(short)
                        || c.id.ends_with(&suffix))
            })
            .map(|c| c.id.clone())
    };

    // Change Review mode: pull tasks (`hasTask`), their `satisfies` links to criteria,
    // and each task's own declared `touchesFile` paths (never blasting all files onto every criterion).
    for (_, node) in &change_intents {
        for (idx, task) in node.has_task.iter().enumerate() {
            let matching_cids: Vec<String> = task
                .satisfies
                .as_slice()
                .iter()
                .filter_map(|sat| resolve_satisfies(&node.id, sat))
                .collect();
            let entry = tasks_map
                .entry(task.id.clone())
                .or_insert_with(|| TraceTask {
                    id: task.id.clone(),
                    label: task_label(&task.id, idx + 1),
                    text: task.text.clone(),
                    status: task.task_status.clone(),
                    intent_id: node.id.clone(),
                    criterion_id: matching_cids.first().cloned(),
                });
            if entry.criterion_id.is_none() {
                entry.criterion_id = matching_cids.first().cloned();
            }
            if matching_cids.is_empty() {
                intent_task_edges.insert((node.id.clone(), task.id.clone()));
            } else {
                for cid in matching_cids {
                    crit_task_edges.insert((cid, task.id.clone()));
                }
            }
            for path in &task.touches_file {
                if atomic_repository::is_vault_path(path) {
                    continue;
                }
                file_paths.insert(path.clone());
                task_file_edges.insert((task.id.clone(), path.clone()));
            }
        }
    }

    let mut tasks: Vec<TraceTask> = tasks_map.into_values().collect();
    let omitted_tasks = tasks.len().saturating_sub(MAX_TRACE_TASKS);
    tasks.truncate(MAX_TRACE_TASKS);
    let visible_tasks: BTreeSet<&str> = tasks.iter().map(|t| t.id.as_str()).collect();

    for (cid, tid) in &crit_task_edges {
        if visible_tasks.contains(tid.as_str()) {
            edges.push(TraceEdge {
                from: cid.clone(),
                to: tid.clone(),
                kind: "satisfied_by".into(),
            });
        }
    }
    for (iid, tid) in &intent_task_edges {
        if visible_tasks.contains(tid.as_str()) {
            edges.push(TraceEdge {
                from: iid.clone(),
                to: tid.clone(),
                kind: "declares_task".into(),
            });
        }
    }

    let mut linked_findings = BTreeMap::<u32, TraceFinding>::new();
    let mut explicit_links = BTreeSet::<(String, String, String)>::new();
    let mut related_links = BTreeSet::<(String, String)>::new();

    for finding in &graph.findings {
        let target_pass = if finding.passes.contains(&ReviewPass::BlastRadiusRisk) {
            "risk"
        } else {
            "slop"
        };
        let fid = format!("finding:F{}", finding.number);
        let mut connected = false;
        for link in &finding.finding.acceptance_criteria {
            if visible_criteria.contains(link.criterion.as_str()) {
                connected = true;
                let kind = if link.assessment == CriterionOutcome::Unmet {
                    "assesses_unmet"
                } else {
                    "assessment_unknown"
                };
                explicit_links.insert((link.criterion.clone(), fid.clone(), kind.into()));
            }
        }
        for cid in &finding.related_criteria {
            if visible_criteria.contains(cid.as_str()) {
                connected = true;
                related_links.insert((cid.clone(), fid.clone()));
            }
        }
        if !connected
            && finding
                .finding
                .locations
                .iter()
                .any(|loc| file_paths.contains(&loc.path))
        {
            connected = true;
        }
        if connected {
            for loc in &finding.finding.locations {
                if !atomic_repository::is_vault_path(&loc.path) {
                    file_paths.insert(loc.path.clone());
                }
            }
            linked_findings.insert(
                finding.number,
                TraceFinding {
                    id: fid,
                    number: finding.number,
                    summary: finding.finding.summary.clone(),
                    severity: severity_name(&finding.finding.severity).into(),
                    target_pass: target_pass.into(),
                    region_id: finding_regions.get(&finding.number).cloned(),
                },
            );
        }
    }

    let mut files: Vec<TraceFile> = file_paths
        .into_iter()
        .map(|path| TraceFile {
            id: format!("trace-file:{path}"),
            region_id: path_regions.get(&path).cloned(),
            path,
        })
        .collect();
    let omitted_files = files.len().saturating_sub(MAX_TRACE_FILES);
    files.truncate(MAX_TRACE_FILES);
    let visible_files: BTreeSet<&str> = files.iter().map(|f| f.path.as_str()).collect();

    for (tid, path) in &task_file_edges {
        if visible_tasks.contains(tid.as_str()) && visible_files.contains(path.as_str()) {
            edges.push(TraceEdge {
                from: tid.clone(),
                to: format!("trace-file:{path}"),
                kind: "task_file".into(),
            });
        }
    }

    let mut findings: Vec<TraceFinding> = linked_findings.into_values().collect();
    let omitted_findings = findings.len().saturating_sub(MAX_TRACE_FINDINGS);
    findings.truncate(MAX_TRACE_FINDINGS);
    let visible_findings: BTreeSet<&str> = findings.iter().map(|f| f.id.as_str()).collect();

    // Link files to findings when both are visible.
    for finding in &graph.findings {
        let fid = format!("finding:F{}", finding.number);
        if !visible_findings.contains(fid.as_str()) {
            continue;
        }
        let mut linked_via_file = false;
        for loc in &finding.finding.locations {
            if visible_files.contains(loc.path.as_str()) {
                edges.push(TraceEdge {
                    from: format!("trace-file:{}", loc.path),
                    to: fid.clone(),
                    kind: "in_file".into(),
                });
                linked_via_file = true;
            }
        }
        let _ = linked_via_file;
    }

    for (cid, fid, kind) in explicit_links {
        if visible_findings.contains(fid.as_str()) {
            edges.push(TraceEdge {
                from: cid,
                to: fid,
                kind,
            });
        }
    }
    for (cid, fid) in related_links {
        if visible_findings.contains(fid.as_str()) {
            edges.push(TraceEdge {
                from: cid,
                to: fid,
                kind: "related_not_verdict".into(),
            });
        }
    }

    ConformanceTrace {
        intents: intents_map.into_values().collect(),
        criteria,
        tasks,
        files,
        findings,
        edges,
        omitted_criteria,
        omitted_tasks,
        omitted_files,
        omitted_findings,
    }
}

fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() <= 2 {
        path.to_string()
    } else {
        format!("…/{}/{}", parts[parts.len() - 2], parts[parts.len() - 1])
    }
}

fn title_case(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomic_audit::impact::{
        ChangedFunction, ContractAssessment, DirectCall, ImpactReport, SourceLocation,
    };
    use atomic_audit::risk::{RiskEvaluation, RiskFacts, RiskLevel, RiskProfile};
    use atomic_canonical::review_finding::{
        Confidence, CriterionAssessment, Introduction, IntroductionStatus, Location, ReviewFinding,
        RuleReference, SourceSide,
    };
    use atomic_canonical::review_graph::{
        CriterionReview, NumberedFinding, ReviewScope, RiskAssessment, RiskCoverage, RiskRating,
        RiskSummary,
    };
    use serde_json::json;

    fn empty_report() -> IncrementalReport {
        IncrementalReport {
            schema_version: 5,
            purpose: "test".into(),
            independent_approval: false,
            selection: super::super::incremental::Selection {
                kind: "change".into(),
                value: Some("ABC".into()),
                reason: "test".into(),
            },
            source: json!({"view": "dev", "view_state": "STATE"}),
            selected_roots: vec!["ABC".into()],
            dependency_closure: vec!["ABC".into()],
            dependency_only: vec![],
            dependency_references: vec![],
            changes: vec![],
            view_snapshot: None,
            view_comparison: None,
            turns: vec![],
            pending_work_outside_selection: vec![],
            intents: vec![],
            warnings: vec![],
            graph: None,
        }
    }

    fn empty_graph() -> ReviewGraph {
        ReviewGraph {
            schema: "atomic.review-graph.v1".into(),
            scope: ReviewScope {
                project: "proj".into(),
                view: "dev".into(),
                view_state: "STATE".into(),
                selected_roots: vec!["ABC".into()],
                dependency_closure: vec!["ABC".into()],
                source_membership_hash: "MEM".into(),
                intent_sources: BTreeMap::new(),
            },
            passes: vec![],
            findings: vec![],
            criteria: vec![],
            nodes: vec![],
            edges: vec![],
            diagnostics: vec![],
            risk: None,
        }
    }

    #[test]
    fn unavailable_metrics_stay_unavailable_and_never_become_zero_deltas() {
        let report = empty_report();
        let mut graph = empty_graph();
        graph.nodes.push(GraphNode {
            id: "m1".into(),
            kind: "metric".into(),
            label: "m1".into(),
            properties: json!({
                "change": "ABC",
                "path": "src/lib.rs",
                "observation": {
                    "metric": "cyclomatic_complexity",
                    "subject": "src/lib.rs#function:work:1",
                    "before": {"status": "unavailable", "reason": "parse error"},
                    "after": {"status": "measured", "value": 9}
                },
                "delta": null
            }),
        });
        graph.nodes.push(GraphNode {
            id: "m2".into(),
            kind: "metric".into(),
            label: "m2".into(),
            properties: json!({
                "change": "ABC",
                "path": "src/lib.rs",
                "observation": {
                    "metric": "cyclomatic_complexity",
                    "subject": "src/lib.rs#function:fast:1",
                    "before": {"status": "measured", "value": 4},
                    "after": {"status": "measured", "value": 7}
                },
                "delta": 3
            }),
        });
        let regions = presentation::regions(&graph);
        let visuals = build(&report, &graph, &regions, None);
        let cc = visuals
            .metric_deltas
            .iter()
            .find(|s| s.metric_id == "metric.cyclomatic-complexity")
            .expect("cyclomatic series");
        assert_eq!(cc.changed_rows, 1);
        assert_eq!(cc.unavailable_rows, 1);
        assert_eq!(cc.rows[0].subject, "fast");
        assert_eq!(cc.rows[0].delta, Some(3));
        assert_eq!(cc.rows[1].subject, "work");
        assert_eq!(cc.rows[1].status, "unavailable");
        assert_eq!(cc.rows[1].delta, None);
    }

    #[test]
    fn call_flow_bounds_nodes_classifies_edges_and_preserves_unresolved_count() {
        let report = empty_report();
        let mut graph = empty_graph();
        let loc = |path: &str, line: u32| SourceLocation {
            path: path.into(),
            start_line: line,
            end_line: line + 5,
        };
        let mut impact = ImpactReport {
            change: "ABC".into(),
            code_changed: true,
            checked_call_contracts: 3,
            compatible_call_contracts: 2,
            contract_assessment: ContractAssessment::IncompatibleResolvedCalls,
            unresolved_references: Some(7),
            ..Default::default()
        };
        impact.changed_functions.push(ChangedFunction {
            id: "crates/core/src/api.rs#function:run:1".into(),
            before: Some(loc("crates/core/src/api.rs", 10)),
            after: Some(loc("crates/core/src/api.rs", 10)),
            change: "modified".into(),
            signature_changed: true,
        });
        impact.callers_after.push(DirectCall {
            caller: "crates/cli/src/main.rs#function:entry:1".into(),
            callee: "crates/core/src/api.rs#function:run:1".into(),
            location: loc("crates/cli/src/main.rs", 20),
            declaration: loc("crates/core/src/api.rs", 10),
            binding: "direct".into(),
            arguments: Some(1),
            target_present: true,
            visibility_compatible: false,
            configuration_dependent: false,
        });
        impact.callees_after.push(DirectCall {
            caller: "crates/core/src/api.rs#function:run:1".into(),
            callee: "crates/core/src/db.rs#function:save:1".into(),
            location: loc("crates/core/src/api.rs", 12),
            declaration: loc("crates/core/src/db.rs", 5),
            binding: "direct".into(),
            arguments: Some(2),
            target_present: true,
            visibility_compatible: true,
            configuration_dependent: false,
        });
        let mut facts = RiskFacts::default();
        facts.unresolved_references = Some(7);
        facts.production_functions = 1;
        graph.risk = Some(RiskSummary {
            assessment: RiskAssessment {
                rating: RiskRating::High,
                confidence: Confidence::High,
                coverage: RiskCoverage::Partial,
                rationale: "test".into(),
                evidence: vec![],
                limitations: vec![],
            },
            basis: "rule_model".into(),
            findings: vec![],
            unverified_call_candidates: 0,
            unverified_import_candidates: 0,
            relationship_coverage: "test".into(),
            signals: vec![],
            impact: vec![impact],
            model: Some(RiskEvaluation {
                model: "atomic.change-risk.v1".into(),
                profile: RiskProfile::default(),
                rating: RiskLevel::High,
                evidence_complete: false,
                rules: vec![],
                facts,
            }),
        });

        let regions = presentation::regions(&graph);
        let visuals = build(&report, &graph, &regions, None);
        assert_eq!(visuals.call_flow.unresolved_references, Some(7));
        assert_eq!(visuals.call_flow.callers.len(), 1);
        assert_eq!(visuals.call_flow.changed.len(), 1);
        assert_eq!(visuals.call_flow.callees.len(), 1);
        assert!(visuals
            .call_flow
            .edges
            .iter()
            .any(|e| e.status == "inaccessible" && e.label == "inaccessible"));
        assert!(!visuals.risk_gauges.is_empty());
    }

    #[test]
    fn conformance_trace_separates_explicit_unmet_verdicts_from_related_navigation_hints() {
        let report = empty_report();
        let mut graph = empty_graph();
        graph.criteria.push(CriterionReview {
            id: "ac-1".into(),
            intent: "intent-1".into(),
            text: "Must validate inputs".into(),
            declared_status: "met".into(),
            review_assessment: CriterionOutcome::Unmet,
            findings: vec![1],
            source_hash: "H".into(),
        });
        graph.criteria.push(CriterionReview {
            id: "ac-2".into(),
            intent: "intent-1".into(),
            text: "Must log errors".into(),
            declared_status: "met".into(),
            review_assessment: CriterionOutcome::Unknown,
            findings: vec![],
            source_hash: "H".into(),
        });
        graph.findings.push(NumberedFinding {
            number: 1,
            id: "finding:1".into(),
            passes: vec![ReviewPass::AntiSlop, ReviewPass::IntentConformance],
            related_criteria: vec!["ac-2".into()],
            comparison: None,
            finding: ReviewFinding {
                analyzer: "test".into(),
                change: "ABC".into(),
                summary: "Missing validation".into(),
                locations: vec![Location {
                    path: "src/api.rs".into(),
                    side: SourceSide::After,
                    start_line: 10,
                    end_line: 12,
                }],
                requirement_or_rule: RuleReference {
                    id: "anti-slop.unsafe-shortcuts".into(),
                    explanation: "test".into(),
                },
                evidence: vec![],
                introduced_by_change: Introduction {
                    status: IntroductionStatus::Yes,
                    rationale: "test".into(),
                },
                severity: Severity::High,
                confidence: Confidence::High,
                proposed_correction: "Validate".into(),
                acceptance_criteria: vec![CriterionAssessment {
                    criterion: "ac-1".into(),
                    assessment: CriterionOutcome::Unmet,
                    rationale: "failed".into(),
                }],
            },
        });
        let regions = presentation::regions(&graph);
        let visuals = build(&report, &graph, &regions, None);
        assert!(visuals
            .conformance_trace
            .edges
            .iter()
            .any(|e| e.from == "ac-1" && e.to == "finding:F1" && e.kind == "assesses_unmet"));
        assert!(visuals
            .conformance_trace
            .edges
            .iter()
            .any(|e| e.from == "ac-2" && e.to == "finding:F1" && e.kind == "related_not_verdict"));
    }

    #[test]
    fn hero_surfaces_unsupported_language_badge_only_for_unregistered_code_files() {
        let mut report = empty_report();
        let mut graph = empty_graph();
        // Supported code files (including newly enabled .mjs/.cjs/.js/.jsx) + docs/config
        // must NOT trigger the unsupported-language badge.
        for path in [
            "src/app.rs",
            "src/tracks.mjs",
            "src/legacy.cjs",
            "src/util.js",
            "src/Card.jsx",
            "README.md",
            "Cargo.toml",
            "package.json",
            "docs/guide.yaml",
        ] {
            graph.nodes.push(GraphNode {
                id: format!("check:{path}"),
                kind: "check".into(),
                label: path.into(),
                properties: serde_json::json!({
                    "path": path,
                    "status": "skipped",
                    "detail": "Unsupported language; no structural or anti-slop rules executed"
                }),
            });
        }
        let regions = presentation::regions(&graph);
        let visuals = build(&report, &graph, &regions, None);
        assert!(
            visuals.hero.unsupported_languages.is_none(),
            "registered languages and non-code files must not trigger unsupported-language badge: {:?}",
            visuals.hero.unsupported_languages
        );

        // Touched unregistered code files must trigger the badge with sorted extensions and bounded samples.
        for path in [
            "src/worker.rb",
            "src/service.kt",
            "scripts/deploy.sh",
            "src/ui/Page.vue",
            "src/ui/Widget.svelte",
            "src/engine.zig",
            "src/extra.rb",
        ] {
            graph.nodes.push(GraphNode {
                id: format!("check:{path}"),
                kind: "check".into(),
                label: path.into(),
                properties: serde_json::json!({
                    "path": path,
                    "status": "skipped",
                    "detail": "Unsupported language; no structural or anti-slop rules executed"
                }),
            });
        }
        report.selected_roots.push("ABC".into());
        let visuals = build(&report, &graph, &regions, None);
        let summary = visuals
            .hero
            .unsupported_languages
            .as_ref()
            .expect("unregistered code files should surface unsupported_languages");
        assert_eq!(summary.files_count, 7);
        assert_eq!(
            summary.extensions,
            vec![".kt", ".rb", ".sh", ".svelte", ".vue", ".zig"]
        );
        assert_eq!(summary.sample_paths.len(), MAX_UNSUPPORTED_SAMPLE_PATHS);
        assert_eq!(summary.omitted_paths, 1);
    }

    #[test]
    fn call_flow_nodes_in_same_file_resolve_to_distinct_function_regions_not_file_metric_region() {
        let report = empty_report();
        let mut graph = empty_graph();
        // File-level metric region spanning 1..=100 (the exact region that previously
        // swallowed every node in the file because it sorts first in BTreeMap).
        graph.nodes.push(GraphNode {
            id: "metric:file-deps".into(),
            kind: "metric".into(),
            label: "deps".into(),
            properties: serde_json::json!({
                "change": "ABC",
                "path": "src/tracks.mjs",
                "scope": "file",
                "after_location": { "start_line": 1, "end_line": 100 },
                "observation": {
                    "metric": "dependency_fan_out",
                    "subject": "src/tracks.mjs",
                    "before": { "status": "not_applicable", "reason": "File is absent in this revision" },
                    "after": { "status": "measured", "value": 1 }
                }
            }),
        });
        let mut impact = ImpactReport {
            change: "ABC".into(),
            code_changed: true,
            ..Default::default()
        };
        impact.changed_functions.push(ChangedFunction {
            id: "src/tracks.mjs#alpha".into(),
            before: None,
            after: Some(SourceLocation {
                path: "src/tracks.mjs".into(),
                start_line: 10,
                end_line: 20,
            }),
            change: "added".into(),
            signature_changed: false,
        });
        impact.changed_functions.push(ChangedFunction {
            id: "src/tracks.mjs#beta".into(),
            before: None,
            after: Some(SourceLocation {
                path: "src/tracks.mjs".into(),
                start_line: 40,
                end_line: 55,
            }),
            change: "added".into(),
            signature_changed: false,
        });
        graph.risk = Some(RiskSummary {
            assessment: RiskAssessment {
                rating: RiskRating::Low,
                confidence: Confidence::High,
                coverage: RiskCoverage::Complete,
                rationale: "test".into(),
                evidence: vec![],
                limitations: vec![],
            },
            basis: "rule_model".into(),
            findings: vec![],
            unverified_call_candidates: 0,
            unverified_import_candidates: 0,
            relationship_coverage: "test".into(),
            signals: vec![],
            impact: vec![impact],
            model: None,
        });
        let regions = presentation::regions(&graph);
        let visuals = build(&report, &graph, &regions, None);
        let alpha = visuals
            .call_flow
            .changed
            .iter()
            .find(|n| n.id == "src/tracks.mjs#alpha")
            .unwrap();
        let beta = visuals
            .call_flow
            .changed
            .iter()
            .find(|n| n.id == "src/tracks.mjs#beta")
            .unwrap();
        assert_ne!(
            alpha.region_id, beta.region_id,
            "each changed function in a file must resolve to its own region"
        );
        assert_eq!(alpha.start_line, Some(10));
        assert_eq!(alpha.end_line, Some(20));
        assert_eq!(beta.start_line, Some(40));
        assert_eq!(beta.end_line, Some(55));
        let alpha_region = regions
            .iter()
            .find(|r| Some(&r.id) == alpha.region_id.as_ref())
            .unwrap();
        let beta_region = regions
            .iter()
            .find(|r| Some(&r.id) == beta.region_id.as_ref())
            .unwrap();
        assert_eq!(alpha_region.start_line, Some(10));
        assert_eq!(beta_region.start_line, Some(40));
    }

    #[test]
    fn conformance_trace_populates_task_and_governed_source_files_in_change_review() {
        let mut report = empty_report();
        let canonical = atomic_canonical::CanonicalNode {
            context: "https://atomic.dev/context/v1".into(),
            type_: "Intent".into(),
            id: "urn:atomic:intent:01M9XRG0000000000000000000".into(),
            human_key: "INT-42".into(),
            title: "Enable JS parsing".into(),
            status: "in_progress".into(),
            kind: "feature".into(),
            view: None,
            motivated_by: None,
            informed_by: vec![],
            has_acceptance_criterion: vec![atomic_canonical::node::AcceptanceCriterion {
                type_: "AcceptanceCriterion".into(),
                id: "ac-1".into(),
                text: "Parses .mjs files".into(),
                ac_status: "met".into(),
                verified_by: None,
                evidence: None,
                verifications: vec![],
                required_kinds: vec![],
            }],
            has_task: vec![atomic_canonical::node::Task {
                type_: "Task".into(),
                id: "task-1".into(),
                text: "Register JS extensions".into(),
                task_status: "done".into(),
                touches_file: vec!["src/tracks.mjs".into()],
                satisfies: vec!["ac-1".into()].into(),
                review_card: None,
            }],
            has_scope_in: vec![],
            has_scope_out: vec![],
            has_constraint: vec![],
            depends_on: vec![],
            why: Some("Players need to place and rotate track pieces on the 5x5 board.".into()),
            priority: Some("medium".into()),
            content_hash: None,
            attributed_to: None,
            created_at: "2026-12-17T00:00:00Z".into(),
            proof: None,
        };
        report.intents.push(serde_json::json!({
            "id": "INT-42",
            "current_document_criteria_and_tasks": serde_json::to_value(&canonical).unwrap(),
        }));
        report.changes.push(super::super::incremental::ChangeInspection {
            hash: "ABC123".into(),
            selected_root: true,
            on_current_view: true,
            metadata: serde_json::json!({}),
            dependencies: vec![],
            paths: vec!["src/dispatch.mjs".into(), ".vault/intents/INT-42.md".into()],
            diff: None,
            diff_status: "available".into(),
            recorded_patch: serde_json::json!({}),
            intent_context: serde_json::json!({
                "status": "recorded",
                "plans": [{ "plan_id": "INT-42", "intent": { "id": "INT-42", "uid": "01M9XRG0000000000000000000" } }]
            }),
            analysis: atomic_canonical::review_finding::AnalysisReport {
                schema: "atomic.review-analysis.v1".into(),
                analyzer: "test".into(),
                analyzer_version: "1".into(),
                checks: vec![],
                findings: vec![],
                metrics: vec![],
                metric_diagnostics: vec![],
                metric_comparison_scope: vec![],
                excluded_metadata_paths: vec![],
            },
        });
        let mut graph = empty_graph();
        graph.criteria.push(CriterionReview {
            id: "ac-1".into(),
            intent: "urn:atomic:intent:01M9XRG0000000000000000000".into(),
            text: "Parses .mjs files".into(),
            declared_status: "met".into(),
            review_assessment: CriterionOutcome::Unknown,
            findings: vec![],
            source_hash: "H".into(),
        });
        let regions = presentation::regions(&graph);
        let visuals = build(&report, &graph, &regions, None);
        let trace = &visuals.conformance_trace;
        assert_eq!(trace.intents[0].human_key, "INT-42");
        assert_eq!(trace.intents[0].title, "Enable JS parsing");
        assert_eq!(
            trace.intents[0].description.as_deref(),
            Some("Players need to place and rotate track pieces on the 5x5 board.")
        );
        assert_eq!(trace.intents[0].priority.as_deref(), Some("medium"));
        assert_eq!(trace.tasks.len(), 1);
        assert_eq!(trace.tasks[0].id, "task-1");
        let paths: Vec<&str> = trace.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["src/tracks.mjs"]);
        assert!(trace
            .edges
            .iter()
            .any(|e| { e.from == "ac-1" && e.to == "task-1" && e.kind == "satisfied_by" }));
        assert!(trace.edges.iter().any(|e| {
            e.from == "task-1" && e.to == "trace-file:src/tracks.mjs" && e.kind == "task_file"
        }));
    }
}
