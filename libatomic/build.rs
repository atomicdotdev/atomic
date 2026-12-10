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
    println!("cargo:rerun-if-changed={}", proto_root.display());

    // WorkflowService's report messages mirror, field for field, the reports
    // `atomic-workflow` computes. They are filled from those reports through
    // serde (and checked lossless by tests), so they derive it.
    let mut config = tonic_build::configure()
        .build_client(true)
        .build_server(true);
    for message in WORKFLOW_REPORTS {
        config = config.type_attribute(
            format!(".atomic.{message}"),
            "#[derive(serde::Serialize, serde::Deserialize)] #[serde(default)]",
        );
    }
    config.compile_fds(fds)?;
    Ok(())
}

/// The messages of `workflow_messages.proto` that carry a report.
const WORKFLOW_REPORTS: &[&str] = &[
    "WorkflowTokens",
    "WorkflowSpend",
    "WorkflowCoverage",
    "WorkflowDayUsage",
    "WorkflowDaySpend",
    "WorkflowModelUsage",
    "WorkflowToolUsage",
    "WorkflowIntentUsage",
    "WorkflowUsageReport",
    "WorkflowProgress",
    "WorkflowContributor",
    "WorkflowIntentReview",
    "WorkflowIntentSummary",
    "WorkflowCriterion",
    "WorkflowTask",
    "WorkflowIntentChange",
    "WorkflowStatusChange",
    "WorkflowIntentSession",
    "WorkflowIntentDetail",
    "WorkflowCondition",
    "WorkflowOutcome",
    "WorkflowUnlinked",
    "WorkflowOutcomeReport",
    "WorkflowDayCount",
    "WorkflowDelivery",
    "WorkflowProjectOverview",
    "WorkflowOutcomeProject",
    "WorkflowWorkspaceOutcome",
    "WorkflowUnlinkedWork",
    "WorkflowOverview",
];
