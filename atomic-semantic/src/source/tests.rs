use crate::{relationships::SourceGraph, ParserRegistry, Reference};

#[test]
fn module_arrow_functions_own_calls_and_can_be_called() {
    let mut parser = ParserRegistry::new();
    let files = [
        ("load.mjs", "export const load = value => value;"),
        ("screen.jsx", "import { load } from './load.mjs';\nconst Badge = ({ value }) => <span>{value}</span>;\nexport const Screen = () => <Badge value={load(1)} />;"),
    ];
    let analyzed: Vec<_> = files
        .iter()
        .map(|(path, source)| parser.analyze_source(path, source).unwrap())
        .collect();
    let graph = SourceGraph::new(analyzed, files.map(|(path, _)| path.to_owned()), true);
    let calls = graph.bind_calls(None);
    assert_eq!(calls.len(), 2);
    assert!(calls
        .iter()
        .all(|call| call.call.caller == "screen.jsx#Screen"));
    assert!(calls
        .iter()
        .any(|call| call.symbol.id == "screen.jsx#Badge"));
    let load = calls
        .iter()
        .find(|call| call.symbol.id == "load.mjs#load")
        .unwrap();
    assert!(load.symbol.arity_known);
    assert_eq!((load.expected_min, load.expected_max), (1, Some(1)));
}

#[test]
fn javascript_closure_bindings_only_shadow_in_their_lexical_scope() {
    let source = "function load() { return 1; }\nexport function run() {\n  return () => {\n    if (true) { const load = () => 2; load(); }\n    return load();\n  };\n}\n";
    let mut parser = ParserRegistry::new();
    let analysis = parser.analyze_source("scope.mjs", source).unwrap();
    let graph = SourceGraph::new(vec![analysis], ["scope.mjs".into()], true);
    let calls = graph.bind_calls(None);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].symbol.id, "scope.mjs#load");
    assert_eq!(calls[0].call.location.start_line, 5);
}

#[test]
fn javascript_callback_var_shadows_outside_its_block() {
    let source = "function load() { return 1; }\nexport function run() {\n  return () => {\n    if (true) { var load = () => 2; }\n    return load();\n  };\n}\n";
    let mut parser = ParserRegistry::new();
    let analysis = parser.analyze_source("scope.mjs", source).unwrap();
    let graph = SourceGraph::new(vec![analysis], ["scope.mjs".into()], true);
    assert!(graph.bind_calls(None).is_empty());
}

#[test]
fn typescript_receiver_type_is_used_only_when_its_binding_is_visible() {
    let source = "class Client { send() {} }\nexport function run(client: Client) {\n  return () => {\n    { const client = { send() {} }; client.send(); }\n    client.send();\n  };\n}\n";
    let mut parser = ParserRegistry::new();
    let analysis = parser.analyze_source("client.ts", source).unwrap();
    let graph = SourceGraph::new(vec![analysis], ["client.ts".into()], true);
    let calls = graph.bind_calls(None);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].symbol.id, "client.ts#Client::send");
    assert_eq!(calls[0].call.location.start_line, 5);
}

#[test]
fn rust_module_candidates_use_repository_separators_on_every_host() {
    use crate::relationships::module_candidates;
    assert_eq!(
        module_candidates("src/main.rs", &["foundation".into()]),
        ["src/foundation.rs", "src/foundation/mod.rs",]
    );
    assert_eq!(
        module_candidates("src/service.rs", &["inner".into()]),
        ["src/service/inner.rs", "src/service/inner/mod.rs",]
    );
}

#[test]
fn rust_context_paths_find_module_roots_and_imports_in_repository_inventory() {
    use crate::relationships::context_paths;
    use std::collections::BTreeSet;

    let file = ParserRegistry::new()
        .analyze_source(
            "src/cli.rs",
            "use crate::api::fetch as load;\nfn run() { load(); }",
        )
        .unwrap();
    let inventory = ["src/lib.rs", "src/api.rs", "src/cli.rs", "src/unrelated.rs"]
        .map(str::to_owned)
        .into();
    assert_eq!(
        context_paths(&file, &inventory),
        BTreeSet::from(["src/api.rs".into(), "src/lib.rs".into()]),
    );
}

#[test]
fn rust_imports_keep_terminal_symbols_in_plain_grouped_and_aliased_paths() {
    let source = "use crate::foundation::foundation;\nuse crate::foundation::foundation as aliased;\nuse crate::foundation::{foundation as grouped, helper};\nuse crate::{foundation::foundation as nested, service::service};\n";
    let mut parser = ParserRegistry::new();
    let file = parser.analyze_source("src/service.rs", source).unwrap();
    let imports: Vec<_> = file
        .imports
        .iter()
        .map(|import| (import.local.as_str(), import.target.join("::")))
        .collect();
    assert_eq!(
        imports,
        vec![
            ("foundation", "crate::foundation::foundation".into()),
            ("aliased", "crate::foundation::foundation".into()),
            ("grouped", "crate::foundation::foundation".into()),
            ("helper", "crate::foundation::helper".into()),
            ("nested", "crate::foundation::foundation".into()),
            ("service", "crate::service::service".into()),
        ]
    );
}

#[test]
fn rust_imported_calls_bind_through_the_declared_module_chain() {
    for (import, call) in [
        ("use crate::foundation::foundation;", "foundation"),
        ("use crate::foundation::foundation as base;", "base"),
        ("use crate::foundation::{foundation};", "foundation"),
        ("use crate::{foundation::foundation};", "foundation"),
        ("use crate::foundation::{foundation as base};", "base"),
    ] {
        let sources = [
            ("src/foundation.rs", "pub fn foundation() -> u32 { 1 }".to_owned()),
            ("src/service.rs", format!("{import}\npub fn service() -> u32 {{ {call}() }}")),
            ("src/main.rs", "mod foundation; mod service; fn main() { service::service(); crate::missing::foundation(); }".to_owned()),
        ];
        let mut parser = ParserRegistry::new();
        let files = sources
            .iter()
            .map(|(path, source)| parser.analyze_source(path, source).unwrap())
            .collect();
        let graph = SourceGraph::new(
            files,
            sources.iter().map(|(path, _)| (*path).to_owned()),
            true,
        );
        let calls = graph.bind_calls(None);
        let bindings: std::collections::BTreeSet<_> = calls
            .iter()
            .map(|call| (call.call.caller.as_str(), call.symbol.id.as_str()))
            .collect();
        assert_eq!(
            bindings,
            std::collections::BTreeSet::from([
                ("src/service.rs#service", "src/foundation.rs#foundation"),
                ("src/main.rs#main", "src/service.rs#service"),
            ]),
            "{import}"
        );
        assert!(calls.iter().all(|call| call.present && call.accessible));
    }
}

#[test]
fn shared_entity_and_reference_apis_keep_qualified_targets_and_owners() {
    let source = "struct Reader; impl Reader { fn value(&self, x:i32) {} fn run(&self) { self.value(1); } } fn value(x:i32) {} fn consumer(reader:&Reader) { reader.value(2); value(3); module::value(4); }";
    let mut parser = ParserRegistry::new();
    let analysis = parser.analyze_source("lib.rs", source).unwrap();
    assert_eq!(
        serde_json::to_value(&analysis.entities).unwrap(),
        serde_json::to_value(parser.extract("lib.rs", source)).unwrap()
    );
    let member = analysis
        .calls
        .iter()
        .find(|call| call.expression == "self.value")
        .unwrap();
    assert_eq!(member.receiver.as_deref(), Some("self"));
    assert_eq!(member.caller, "lib.rs#Reader::run");
    assert!(analysis
        .calls
        .iter()
        .any(|call| call.target == ["module", "value"] && call.receiver.is_none()));
    let refs = parser.extract_references("lib.rs", source);
    assert!(refs
        .iter()
        .filter_map(|reference| reference.call.as_ref())
        .any(|context| context.target == "self.value" && context.caller == "lib.rs#Reader::run"));
    assert!(refs
        .iter()
        .filter_map(|reference| reference.call.as_ref())
        .any(|context| context.target == "module::value"));
    let graph = SourceGraph::new(vec![analysis], ["lib.rs".into()], true);
    let calls = graph.bind_calls(None);
    assert_eq!(
        calls.len(),
        3,
        "unresolved module::value must not match an unrelated free function"
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.symbol.id == "lib.rs#Reader::value")
            .count(),
        2
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.symbol.id == "lib.rs#value")
            .count(),
        1
    );
}

#[test]
fn typescript_this_and_declared_receiver_types_do_not_collapse_to_method_names() {
    let source = "class Reader { value(x:number) { return x; } run() { return this.value(1); } } function consumer(reader: Reader) { return reader.value(2); } function value(x:number) { return x; }";
    let mut parser = ParserRegistry::new();
    let file = parser.analyze_source("app.ts", source).unwrap();
    let graph = SourceGraph::new(vec![file], ["app.ts".into()], true);
    let calls = graph.bind_calls(None);
    assert_eq!(calls.len(), 2);
    assert!(calls
        .iter()
        .all(|call| call.symbol.id == "app.ts#Reader::value"));
}

#[test]
fn normal_attributes_and_macros_retain_semantic_source_facts() {
    let mut parser = ParserRegistry::new();
    let source = "#[cfg(test)] mod tests { #[allow(dead_code)] fn work() {} fn consumer() { assert!(true); work(); } }";
    let file = parser.analyze_source("lib.rs", source).unwrap();
    assert_eq!(file.symbols.len(), 2);
    let graph = SourceGraph::new(vec![file], ["lib.rs".into()], true);
    let calls = graph.bind_calls(None);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].symbol.id, "lib.rs#tests::work");
    assert!(calls[0].configuration_dependent);
}

#[test]
fn lexical_block_boundaries_and_shadowed_names_do_not_create_wrong_callers() {
    let source = "fn work(x:i32) {} fn consumer() { if true { fn work(x:i32,y:i32) {} work(1,2); } work(1); } fn shadow(work:fn(i32)) { work(1); }";
    let mut parser = ParserRegistry::new();
    let file = parser.analyze_source("lib.rs", source).unwrap();
    let graph = SourceGraph::new(vec![file], ["lib.rs".into()], true);
    let calls = graph.bind_calls(None);
    assert_eq!(calls.len(), 2);
    assert!(calls
        .iter()
        .any(|call| call.symbol.id == "lib.rs#consumer::work" && call.call.arguments == Some(2)));
    assert!(calls
        .iter()
        .any(|call| call.symbol.id == "lib.rs#work" && call.call.arguments == Some(1)));
}

#[test]
fn legacy_reference_deserialization_and_optional_call_context_remain_compatible() {
    let reference: Reference = serde_json::from_value(
        serde_json::json!({"symbol":"work","file":"lib.rs","line":1,"confidence":"high"}),
    )
    .unwrap();
    assert!(reference.call.is_none());
    assert!(serde_json::to_value(reference)
        .unwrap()
        .get("call")
        .is_none());
}

#[test]
fn top_level_calls_keep_the_module_owner_and_do_not_disappear() {
    let mut parser = ParserRegistry::new();
    let file = parser
        .analyze_source("app.ts", "function work(x:number) {} work(1);")
        .unwrap();
    let graph = SourceGraph::new(vec![file], ["app.ts".into()], true);
    let calls = graph.bind_calls(None);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].call.caller, "app.ts#<module>");
    assert_eq!(calls[0].symbol.id, "app.ts#work");
}

#[test]
fn custom_visibility_remains_explicit_context_not_a_guessed_access_failure() {
    let source = "mod parent { pub(in crate) mod api { pub fn work() {} } } fn consumer() { crate::parent::api::work(); }";
    let mut parser = ParserRegistry::new();
    let file = parser.analyze_source("lib.rs", source).unwrap();
    assert!(file
        .modules
        .iter()
        .any(|module| module.visibility.as_deref() == Some("pub(in crate)")));
    let graph = SourceGraph::new(vec![file], ["lib.rs".into()], true);
    assert!(graph.bind_calls(None).is_empty());
}

#[test]
fn javascript_esm_imports_functions_and_direct_calls_bind_across_mjs_js_cjs_and_jsx() {
    let mut parser = ParserRegistry::new();
    let files = [
        (
            "src/tracks.mjs",
            "export function schedule(line, stop = 0) { return line + stop; }\nexport const tag = name => name;\n",
        ),
        (
            "src/dispatch.mjs",
            "import { schedule as plan } from './tracks.mjs';\nexport function run(line) { return plan(line, 1); }\nclass Controller { emit(x) { return x; } dispatch(v) { return this.emit(v); } }\n",
        ),
        (
            "src/legacy.cjs",
            "function compute(a, b) { return a + b; }\nfunction runCjs() { return compute(1, 2); }\n",
        ),
        (
            "src/view.jsx",
            "import { schedule } from './tracks.mjs';\nexport function Board() { return <div>{schedule(1)}</div>; }\n",
        ),
    ];
    let analyzed: Vec<_> = files
        .iter()
        .map(|(path, source)| parser.analyze_source(path, source).unwrap())
        .collect();
    let graph = SourceGraph::new(
        analyzed,
        files.iter().map(|(path, _)| (*path).to_owned()),
        true,
    );
    let calls = graph.bind_calls(None);
    let bindings: std::collections::BTreeSet<_> = calls
        .iter()
        .map(|call| (call.call.caller.as_str(), call.symbol.id.as_str()))
        .collect();
    assert_eq!(
        bindings,
        std::collections::BTreeSet::from([
            ("src/dispatch.mjs#run", "src/tracks.mjs#schedule"),
            (
                "src/dispatch.mjs#Controller::dispatch",
                "src/dispatch.mjs#Controller::emit"
            ),
            ("src/legacy.cjs#runCjs", "src/legacy.cjs#compute"),
            ("src/view.jsx#Board", "src/tracks.mjs#schedule"),
        ])
    );
    assert!(calls.iter().all(|call| call.present && call.accessible));
    let refs = parser.extract_references(files[1].0, files[1].1);
    assert!(refs.iter().any(|reference| reference
        .call
        .as_ref()
        .is_some_and(|call| call.target == "plan" && call.caller == "src/dispatch.mjs#run")));
}

#[test]
fn typescript_mixed_inline_type_and_value_imports_preserve_value_bindings() {
    let mut parser = ParserRegistry::new();
    let files = [
        (
            "src/puzzle.ts",
            "export type Tile = { kind: string };\nexport function createInitialBoard() { return []; }\nexport function placePiece(x: number) { return x; }\n",
        ),
        (
            "src/App.tsx",
            "import { type Tile, createInitialBoard, placePiece } from './puzzle';\nimport type { Tile as OnlyType } from './puzzle';\nexport function Game() {\n  const init = () => createInitialBoard();\n  return placePiece(init().length);\n}\n",
        ),
    ];
    let analyzed: Vec<_> = files
        .iter()
        .map(|(path, source)| parser.analyze_source(path, source).unwrap())
        .collect();
    let app_imports: Vec<_> = analyzed[1]
        .imports
        .iter()
        .map(|i| i.local.as_str())
        .collect();
    assert_eq!(app_imports, vec!["createInitialBoard", "placePiece"]);
    let graph = SourceGraph::new(
        analyzed,
        files.iter().map(|(path, _)| (*path).to_owned()),
        true,
    );
    let calls = graph.bind_calls(None);
    let bindings: std::collections::BTreeSet<_> = calls
        .iter()
        .map(|call| (call.call.caller.as_str(), call.symbol.id.as_str()))
        .collect();
    assert_eq!(
        bindings,
        std::collections::BTreeSet::from([
            ("src/App.tsx#Game", "src/puzzle.ts#createInitialBoard"),
            ("src/App.tsx#Game", "src/puzzle.ts#placePiece"),
        ])
    );
}

#[test]
fn react_tsx_arrow_callbacks_and_jsx_component_tags_bind_without_shadowed_false_positives() {
    let mut parser = ParserRegistry::new();
    let files = [
        (
            "src/puzzle.ts",
            "export function createInitialBoard() { return []; }\nexport function countPlacedPieces(b: number[]) { return b.length; }\n",
        ),
        (
            "src/App.tsx",
            "import { createInitialBoard, countPlacedPieces } from './puzzle';\nfunction TrackPieces(props: { count: number }) { return <div>{props.count}</div>; }\nexport function Game() {\n  const init = () => createInitialBoard();\n  const shadowed = (createInitialBoard: () => void) => createInitialBoard();\n  const placed = (() => countPlacedPieces(init()))();\n  return <TrackPieces count={placed} />;\n}\n",
        ),
    ];
    let analyzed: Vec<_> = files
        .iter()
        .map(|(path, source)| parser.analyze_source(path, source).unwrap())
        .collect();
    let graph = SourceGraph::new(
        analyzed,
        files.iter().map(|(path, _)| (*path).to_owned()),
        true,
    );
    let calls = graph.bind_calls(None);
    let bindings: Vec<_> = calls
        .iter()
        .map(|call| (call.call.caller.as_str(), call.symbol.id.as_str()))
        .collect();
    assert_eq!(
        bindings
            .iter()
            .filter(|&&(caller, callee)| {
                caller == "src/App.tsx#Game" && callee == "src/puzzle.ts#createInitialBoard"
            })
            .count(),
        1,
        "only the unshadowed arrow callback call should bind, not the shadowed param call: {bindings:?}"
    );
    assert!(bindings.contains(&("src/App.tsx#Game", "src/puzzle.ts#countPlacedPieces")));
    assert!(bindings.contains(&("src/App.tsx#Game", "src/App.tsx#TrackPieces")));
}

#[test]
fn existing_language_parameter_bindings_do_not_turn_callbacks_into_global_calls() {
    let mut parser = ParserRegistry::new();
    for (path, source) in [
        (
            "app.py",
            "def work():\n    pass\ndef consumer(work):\n    work()\n",
        ),
        (
            "app.go",
            "package p\nfunc work() {}\nfunc consumer(a, work func()) { work() }",
        ),
        (
            "app.c",
            "void work(void) {} void consumer(void (*work)(void)) { work(); }",
        ),
    ] {
        let file = parser.analyze_source(path, source).unwrap();
        let graph = SourceGraph::new(vec![file], [path.into()], true);
        assert!(graph.bind_calls(None).is_empty(), "{path}");
    }
}
