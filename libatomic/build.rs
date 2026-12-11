use prost::Message;
use std::path::PathBuf;

fn collect_protos(dir: &PathBuf, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .expect("proto dir readable")
        .map(|e| e.expect("proto entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_protos(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("proto") {
            out.push(path);
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(feature = "node")]
    napi_build::setup();
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    let proto_root = manifest.join("proto");
    let mut files = Vec::new();
    collect_protos(&proto_root, &mut files);
    assert!(
        !files.is_empty(),
        "no protos found under {}",
        proto_root.display()
    );

    // protox is a pure-Rust protoc replacement: no system protoc dependency.
    // The include root carries `atomic/...`, matching the imports
    // (`atomic/common/common.proto`).
    let fds = protox::compile(&files, [proto_root.clone()])?;
    // Foreign-language bindings generate their types from this exact contract,
    // without carrying a second copy of the protobuf sources.
    let out = PathBuf::from(std::env::var("OUT_DIR")?);
    std::fs::write(out.join("atomic_descriptor.bin"), fds.encode_to_vec())?;
    // The stock descriptor types drop extensions, and the contract's method
    // declarations (scope, callers, capabilities, effects) are extensions.
    // This second encoding keeps them, for `contract::declared_methods`.
    let mut declarations = protox::Compiler::new([proto_root.clone()])?;
    declarations.include_imports(true).open_files(&files)?;
    std::fs::write(
        out.join("atomic_declarations.bin"),
        declarations.encode_file_descriptor_set(),
    )?;
    println!("cargo:rerun-if-changed={}", proto_root.display());

    // InsightsService's report messages mirror, field for field, the reports
    // `atomic-insights` computes. They are filled from those reports through
    // serde (and checked lossless by tests), so they derive it.
    let mut config = tonic_build::configure()
        .build_client(true)
        .build_server(true);
    for message in INSIGHTS_REPORTS {
        config = config.type_attribute(
            format!(".atomic.{message}"),
            "#[derive(serde::Serialize, serde::Deserialize)] #[serde(default)]",
        );
    }
    // An instant is a Timestamp in the contract and an RFC 3339 string in
    // the reports' serde form.
    for field in INSIGHTS_INSTANTS {
        config = config.field_attribute(
            format!(".atomic.{field}"),
            "#[serde(with = \"crate::insights_serde::instant\")]",
        );
    }
    config.compile_fds(fds)?;
    Ok(())
}

/// The instants of the report messages (`Message.field`).
const INSIGHTS_INSTANTS: &[&str] = &[
    "InsightsIntentReview.status_since",
    "InsightsIntentSummary.first_recorded_at",
    "InsightsIntentSummary.last_recorded_at",
    "InsightsIntentSummary.status_since",
    "InsightsIntentChange.recorded_at",
    "InsightsStatusChange.at",
    "InsightsIntentSession.first_turn_at",
    "InsightsIntentSession.last_turn_at",
    "InsightsProvenanceNode.at",
    "InsightsCondition.met_at",
    "InsightsOutcome.started_at",
    "InsightsOverviewOutcome.started_at",
];

/// The messages of `insights_messages.proto` that carry a report.
const INSIGHTS_REPORTS: &[&str] = &[
    "InsightsTokens",
    "InsightsSpend",
    "InsightsCoverage",
    "InsightsDayUsage",
    "InsightsDaySpend",
    "InsightsModelUsage",
    "InsightsToolUsage",
    "InsightsIntentUsage",
    "InsightsUsageReport",
    "InsightsProgress",
    "InsightsContributor",
    "InsightsIntentReview",
    "InsightsIntentSummary",
    "InsightsViewState",
    "InsightsUnreadableIntent",
    "InsightsCriterion",
    "InsightsTask",
    "InsightsIntentChange",
    "InsightsStatusChange",
    "InsightsIntentSession",
    "InsightsIntentDetail",
    "InsightsProvenanceNode",
    "InsightsCondition",
    "InsightsOutcome",
    "InsightsUnlinked",
    "InsightsOutcomeReport",
    "InsightsDayCount",
    "InsightsDelivery",
    "InsightsRepositoryOverview",
    "InsightsOutcomeRepository",
    "InsightsOverviewOutcome",
    "InsightsUnlinkedWork",
    "InsightsOverview",
];
