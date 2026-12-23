use super::super::content::SharedSpanContext;
use super::super::filter::graph_visibility_closure;
use super::super::status::UntrackedScanPolicy;
use super::view_entries_span_context_tests::ObservedStore;
use super::*;
use atomic_core::pristine::span_patch_storage::SpanPatchReadTxn;
use atomic_core::pristine::{
    CapabilityMutTxnT, CapabilityTxnT, MutTxnT, TreeTxnT, SPAN_LEGACY_CONTEXT_CAPABILITY,
    SPAN_RANGE_CAPABILITY,
};
use std::sync::atomic::Ordering;

fn record_all(repo: &TestRepository, message: &str) {
    repo.record(
        ChangeHeader::new(message),
        RecordOptions::new()
            .with_all(true)
            .save_to_store(true)
            .apply_after_record(true)
            .sync_vault(false)
            .enrich_kg(false),
    )
    .unwrap();
}

/// Files recorded before the span capability, with `f0.txt` edited once it is
/// required: that edit is stored as a legacy span edit, which makes the
/// repository require `span-legacy-context`. Every file stays without a span
/// root.
fn record_legacy_fixture(temp: &tempfile::TempDir, repo: &TestRepository) -> Vec<String> {
    let paths: Vec<String> = (0..12).map(|index| format!("f{index}.txt")).collect();
    for (index, path) in paths.iter().enumerate() {
        std::fs::write(temp.path().join(path), format!("content {index}\n")).unwrap();
        repo.add(path, TrackingOptions::default()).unwrap();
    }
    record_all(repo, "graph origin");
    let mut txn = repo.pristine().write_txn().unwrap();
    txn.put_required_capability(SPAN_RANGE_CAPABILITY).unwrap();
    txn.commit().unwrap();
    std::fs::write(temp.path().join("f0.txt"), "edited\n").unwrap();
    record_all(repo, "legacy edit");
    paths
}

/// Once the legacy span context capability is required, a file without a
/// span root can only be classified by a span context, so every graph-origin
/// file asks for one. A scan must build a single context for all of them:
/// each build decodes and verifies the whole visible closure.
#[test]
fn status_builds_one_span_context_for_a_scan_of_graph_origin_files() {
    let (temp, repo) = create_temp_repo();
    let paths = record_legacy_fixture(&temp, &repo);
    {
        let txn = repo.pristine().read_txn().unwrap();
        assert_eq!(
            txn.required_capability_version(SPAN_LEGACY_CONTEXT_CAPABILITY.id())
                .unwrap(),
            Some(1),
            "fixture must require the legacy span context capability"
        );
        for path in &paths {
            let inode = txn.get_inode(path).unwrap().unwrap();
            assert!(
                txn.span_root(inode).unwrap().is_none(),
                "fixture must keep {path} without a span root"
            );
        }
    }
    // No lease may spare a file the render of its recorded bytes.
    let tracked: Vec<&str> = paths.iter().map(String::as_str).collect();
    repo.del_file_index_batch(&tracked).unwrap();
    repo.delete_file_index_v2_paths(&tracked).unwrap();

    let store = ObservedStore::new(repo.change_store());
    let status = repo
        .status_with_store(
            repo.working_copy(),
            StatusOptions::default(),
            UntrackedScanPolicy::Always,
            true,
            None,
            &store,
        )
        .unwrap();
    assert!(status.is_clean());
    assert_eq!(
        status.change_source_metrics().unwrap().content_hashes,
        paths.len(),
        "every file must be rendered against its recorded bytes"
    );
    let status_loads = store.verified_loads.load(Ordering::SeqCst);

    // The verified loads of one build on the same closure.
    let txn = repo.pristine().read_txn().unwrap();
    let view = txn.get_view(repo.current_view()).unwrap().unwrap();
    let visibility = graph_visibility_closure(&txn, &view).unwrap();
    let graph_origin = txn.get_inode(&paths[1]).unwrap().unwrap();
    let spans = SharedSpanContext::new(&txn, &store, &visibility);
    assert_eq!(spans.render_if_present(graph_origin).unwrap(), None);
    let one_build = store.verified_loads.load(Ordering::SeqCst) - status_loads;
    assert!(one_build > 0, "a graph-origin file needs the context built");

    let builds = status_loads / one_build;
    assert!(
        status_loads <= one_build,
        "status built {builds} span contexts for a scan of {} graph-origin files",
        paths.len()
    );
}
