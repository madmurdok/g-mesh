//! A real vtsls binds each call of an overloaded function to the overload
//! the call matches, through the bridge's containment path: `definition` at
//! the call lands inside one signature's range, and the edge carries that
//! declaration's ordinal.
//!
//! vtsls is a test dependency of this crate (`scripts/test-deps.sh
//! typescript`); with none installed the test fails naming that command.

mod common;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use common::Fixture;
use g_mesh_plugin_sdk::wire::{EdgeKind, SourceTier, TargetKey, TargetScope, WireEdge};
use g_mesh_plugin_sdk::{Extractor, RelPath, SdkIndex, SemanticAnswer, SemanticEngine};
use g_mesh_plugin_sdk_lsp::{LspBridge, SemanticConfig};
use g_mesh_plugin_typescript::extractor::TypeScriptExtractor;

const OVERLOAD_TS: &str = "export function format(value: string): string;\n\
                           export function format(value: number): string;\n\
                           export function format(value: string | number): string {\n\
                           \x20 return String(value);\n\
                           }\n\
                           \n\
                           export function here(): string {\n\
                           \x20 return format(\"a\") + format(1);\n\
                           }\n";

const USE_TS: &str = "import { format } from \"./overload\";\n\
                      \n\
                      export function there(): string {\n\
                      \x20 return format(\"a\") + format(1);\n\
                      }\n";

const TSCONFIG: &str =
    "{ \"compilerOptions\": { \"strict\": true, \"module\": \"esnext\" }, \"include\": [\"src\"] }\n";

const FILES: [&str; 2] = ["src/overload.ts", "src/use.ts"];

fn index(fixture: &Fixture) -> SdkIndex {
    let project = TypeScriptExtractor.load_project(&fixture.root).expect("the project model loads");
    let mut index = SdkIndex::new();
    for path in FILES {
        let source = std::fs::read_to_string(fixture.root.join(path)).unwrap();
        let path = RelPath::new(path);
        let graph = TypeScriptExtractor.extract(&project, &path, &source);
        index.insert(path, source, graph);
    }
    index
}

/// The shipped `[plugin.semantic]`, with the command pointed at a real vtsls.
fn shipped_config() -> SemanticConfig {
    let manifest = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml"));
    let mut config = SemanticConfig::from_manifest_at(manifest)
        .expect("plugin.toml parses")
        .expect("plugin.toml has [plugin.semantic]");
    config.command = vtsls();
    config
}

/// This crate's `node_modules/.bin` vtsls, then `PATH`'s, proved by
/// `--version`.
fn vtsls() -> PathBuf {
    let local = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/node_modules/.bin"));
    let extensions: &[&str] = if cfg!(windows) { &["", ".cmd"] } else { &[""] };
    let mut tried = Vec::new();
    for dir in [Some(local), None] {
        for extension in extensions {
            let server = match dir {
                Some(dir) => dir.join(format!("vtsls{extension}")),
                None => PathBuf::from(format!("vtsls{extension}")),
            };
            tried.push(server.clone());
            let usable = std::process::Command::new(&server)
                .arg("--version")
                .output()
                .is_ok_and(|output| output.status.success());
            if usable {
                return server;
            }
        }
    }
    panic!(
        "this test drives a real vtsls and there is none that works (tried {tried:?}). Install it \
         with `scripts/test-deps.sh typescript` from the repository root."
    )
}

fn node_id(index: &SdkIndex, file: &str, qualified_name: &str) -> String {
    let graph = index.graph(&RelPath::new(file)).expect("the file is indexed");
    graph
        .nodes
        .iter()
        .find(|node| node.qualified_name == qualified_name)
        .unwrap_or_else(|| panic!("no {qualified_name} in {file}"))
        .id
        .clone()
}

/// `(target name, ordinal)` of every semantic `CALLS` edge from `caller`.
fn bound(answer: &SemanticAnswer, caller: &str) -> BTreeSet<(String, Option<u32>)> {
    let name_of = |edge: &WireEdge| {
        answer
            .diff
            .upsert_nodes
            .iter()
            .find(|node| node.id == edge.to_id)
            .map(|node| node.name.clone())
            .unwrap_or_else(|| panic!("edge {edge:?} lands on a placeholder the answer emits"))
    };
    answer
        .diff
        .upsert_edges
        .iter()
        .filter(|edge| {
            edge.from_id == caller && edge.source == SourceTier::Semantic && edge.kind == EdgeKind::Calls
        })
        .map(|edge| (name_of(edge), edge.to_declaration))
        .collect()
}

#[test]
fn vtsls_binds_each_overloaded_call_to_the_signature_it_matches() {
    let fixture = Fixture::new(&[
        ("tsconfig.json", TSCONFIG),
        ("src/overload.ts", OVERLOAD_TS),
        ("src/use.ts", USE_TS),
    ]);
    let index = index(&fixture);
    let root = fixture.root.canonicalize().unwrap();
    let mut bridge = LspBridge::new("typescript", &root, shipped_config());

    let answer = bridge.answer(&[], &index).expect("the bridge answers");
    assert!(answer.complete, "{:?}", answer.reason);

    // `format("a")` matches the first signature, `format(1)` the second.
    let expected: BTreeSet<(String, Option<u32>)> =
        [("format", Some(0)), ("format", Some(1))].map(|(name, at)| (name.to_string(), at)).into();
    let here = node_id(&index, "src/overload.ts", "here");
    let there = node_id(&index, "src/use.ts", "there");
    assert_eq!(bound(&answer, &here), expected, "same file: {:#?}", answer.diff);
    assert_eq!(bound(&answer, &there), expected, "through an import: {:#?}", answer.diff);
}

/// The edges held once `answers` are applied in order over `structural`:
/// each answer's retractions, then its upserts.
fn applied(structural: &[WireEdge], answers: &[&SemanticAnswer]) -> HashMap<String, WireEdge> {
    let mut edges: HashMap<String, WireEdge> =
        structural.iter().map(|edge| (edge.id.clone(), edge.clone())).collect();
    for answer in answers {
        for id in &answer.diff.delete_edge_ids {
            edges.remove(id);
        }
        for edge in &answer.diff.upsert_edges {
            edges.insert(edge.id.clone(), edge.clone());
        }
    }
    edges
}

/// The ordinal of every `CALLS` edge from `caller` onto a node named
/// `callee`, whichever tier wrote it: `None` is a collapsed edge that names
/// no overload.
fn calls_onto(
    edges: &HashMap<String, WireEdge>,
    index: &SdkIndex,
    answers: &[&SemanticAnswer],
    caller: &str,
    callee: &str,
) -> Vec<Option<u32>> {
    let named = |id: &str| {
        index.node(id).map(|(_, node)| node.name == callee).unwrap_or(false)
            || answers
                .iter()
                .any(|answer| answer.diff.upsert_nodes.iter().any(|n| n.id == id && n.name == callee))
    };
    let mut ordinals: Vec<Option<u32>> = edges
        .values()
        .filter(|edge| edge.from_id == caller && edge.kind == EdgeKind::Calls && named(&edge.to_id))
        .map(|edge| edge.to_declaration)
        .collect();
    ordinals.sort_unstable();
    ordinals
}

fn structural_edges(index: &SdkIndex) -> Vec<WireEdge> {
    FILES.iter().flat_map(|path| index.graph(&RelPath::new(path)).unwrap().edges.clone()).collect()
}

/// Once settled, each caller holds exactly one edge per overload it calls,
/// the two call signatures (0 and 1) and never the implementation (2), and
/// no collapsed edge onto `format` naming no overload is left beside them;
/// both bound edges land on the one `format` node. A complete reparse of
/// the importer after an edit re-sends its structural edges, and the per-file
/// pass that follows settles it the same way.
#[test]
fn settled_overload_calls_leave_no_collapsed_edge_through_an_edit() {
    let fixture = Fixture::new(&[
        ("tsconfig.json", TSCONFIG),
        ("src/overload.ts", OVERLOAD_TS),
        ("src/use.ts", USE_TS),
    ]);
    let mut index = index(&fixture);
    let root = fixture.root.canonicalize().unwrap();
    let mut bridge = LspBridge::new("typescript", &root, shipped_config());
    let here = node_id(&index, "src/overload.ts", "here");
    let there = node_id(&index, "src/use.ts", "there");

    let whole = bridge.answer(&[], &index).expect("the bridge answers");
    assert!(whole.complete, "{:?}", whole.reason);
    let edges = applied(&structural_edges(&index), &[&whole]);
    for caller in [&here, &there] {
        assert_eq!(calls_onto(&edges, &index, &[&whole], caller, "format"), [Some(0), Some(1)], "{edges:#?}");
    }
    // Every bound edge names `format` of src/overload.ts: the node itself, or
    // a placeholder addressing it by qualified name in that file; and each
    // caller's two bindings land on one node, told apart by the ordinal alone.
    let format = node_id(&index, "src/overload.ts", "format");
    let names_format = |to_id: &str| {
        to_id == format
            || whole.diff.upsert_nodes.iter().any(|node| {
                node.id == to_id
                    && node.target.as_ref().is_some_and(|target| {
                        target.scope == TargetScope::File("src/overload.ts".to_string())
                            && target.key == TargetKey::QualifiedName("format".to_string())
                    })
            })
    };
    for caller in [&here, &there] {
        let targets: BTreeSet<&str> = whole
            .diff
            .upsert_edges
            .iter()
            .filter(|edge| &edge.from_id == caller && edge.to_declaration.is_some())
            .map(|edge| edge.to_id.as_str())
            .collect();
        assert_eq!(targets.len(), 1, "one node per caller: {:#?}", whole.diff);
        assert!(targets.iter().all(|to_id| names_format(to_id)), "{targets:?}: {:#?}", whole.diff);
    }

    let edited = format!("{USE_TS}// edit 1\n");
    std::fs::write(fixture.root.join("src/use.ts"), &edited).unwrap();
    let project = TypeScriptExtractor.load_project(&fixture.root).expect("the project model loads");
    let path = RelPath::new("src/use.ts");
    let reparsed = TypeScriptExtractor.extract(&project, &path, &edited);
    let mut resent: Vec<WireEdge> = edges.into_values().collect();
    resent.retain(|edge| !reparsed.edges.iter().any(|again| again.id == edge.id));
    resent.extend(reparsed.edges.iter().cloned());
    index.insert(path.clone(), edited, reparsed);

    let per_file = bridge.answer(std::slice::from_ref(&path), &index).expect("the bridge answers");
    assert!(per_file.complete, "{:?}", per_file.reason);
    let settled = applied(&resent, &[&per_file]);
    assert_eq!(
        calls_onto(&settled, &index, &[&whole, &per_file], &there, "format"),
        [Some(0), Some(1)],
        "after the edit: {:#?}",
        per_file.diff
    );
}
