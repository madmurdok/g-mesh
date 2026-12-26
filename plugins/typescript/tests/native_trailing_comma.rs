//! TypeScript 7's native server counts the trailing comma of a call
//! (`pick(1, 2,)`, how prettier writes a call over several lines) as one more
//! argument, so its `signatureHelp` names the first overload. Through the
//! plugin's own engine over the real server, each such call - an imported
//! function and a receiver call alike - binds the overload it matches.
//!
//! The server is this crate's `tsc` 7 (`scripts/test-deps.sh typescript`);
//! with none installed the test fails naming that command. The test rewrites
//! `PATH`, `HOME` and the working directory of this process, so it holds the
//! harness's one lock.

#![cfg(unix)]

mod no_project_code;

use std::collections::BTreeSet;
use std::path::PathBuf;

use g_mesh_plugin_sdk::wire::{EdgeKind, SourceTier};
use g_mesh_plugin_sdk::{RelPath, SdkIndex, SemanticAnswer};
use no_project_code::{absolute, index, pass, set_environment, write, Arm, Scratch, ENVIRONMENT};

const TSCONFIG: &str =
    "{ \"compilerOptions\": { \"strict\": true, \"module\": \"esnext\" }, \"include\": [\"src\"] }\n";

/// Two overload sets of three signatures each: a function and a method.
const OVERLOAD_TS: &str = "export function pick(a: string, b: string): string;\n\
export function pick(a: number, b: number): string;\n\
export function pick(a: boolean, b: boolean): string;\n\
export function pick(a: any, b: any): string {\n\
\x20 return String(a) + String(b);\n\
}\n\
\n\
export class Joiner {\n\
\x20 join(a: string, b: string): string;\n\
\x20 join(a: number, b: number): string;\n\
\x20 join(a: boolean, b: boolean): string;\n\
\x20 join(a: any, b: any): string {\n\
\x20   return String(a) + String(b);\n\
\x20 }\n\
}\n\
\n\
export function makeJoiner(): Joiner {\n\
\x20 return new Joiner();\n\
}\n";

/// Calls over several lines with a trailing comma, as prettier writes them,
/// and one on a single line without.
const USE_TS: &str = "import { makeJoiner, pick } from \"./overload\";\n\
\n\
export function imported(): string {\n\
\x20 return (\n\
\x20   pick(\n\
\x20     1,\n\
\x20     2,\n\
\x20   ) +\n\
\x20   pick(\n\
\x20     true,\n\
\x20     false,\n\
\x20   ) +\n\
\x20   pick(\"a\", \"b\")\n\
\x20 );\n\
}\n\
\n\
export function receiver(): string {\n\
\x20 return (\n\
\x20   makeJoiner().join(\n\
\x20     true,\n\
\x20     false,\n\
\x20   ) +\n\
\x20   makeJoiner().join(\n\
\x20     1,\n\
\x20     2,\n\
\x20   )\n\
\x20 );\n\
}\n";

fn node_named(index: &SdkIndex, answer: &SemanticAnswer, id: &str) -> String {
    let emitted = answer.diff.upsert_nodes.iter().find(|node| node.id == id).map(|node| node.name.clone());
    emitted
        .or_else(|| {
            ["src/overload.ts", "src/use.ts"].into_iter().find_map(|file| {
                index
                    .graph(&RelPath::new(file))?
                    .nodes
                    .iter()
                    .find(|node| node.id == id)
                    .map(|node| node.name.clone())
            })
        })
        .unwrap_or_else(|| panic!("no node {id}"))
}

/// `(target name, ordinal)` of every semantic `CALLS` edge from the function
/// named `caller` in `src/use.ts`.
fn bound(index: &SdkIndex, answer: &SemanticAnswer, caller: &str) -> BTreeSet<(String, Option<u32>)> {
    let from = index
        .graph(&RelPath::new("src/use.ts"))
        .expect("use.ts is indexed")
        .nodes
        .iter()
        .find(|node| node.name == caller)
        .unwrap_or_else(|| panic!("no {caller}"))
        .id
        .clone();
    answer
        .diff
        .upsert_edges
        .iter()
        .filter(|edge| {
            edge.from_id == from && edge.source == SourceTier::Semantic && edge.kind == EdgeKind::Calls
        })
        .map(|edge| (node_named(index, answer, &edge.to_id), edge.to_declaration))
        .collect()
}

/// **GM-518, trailing commas.** Over a real native server, a call written
/// across lines with a trailing comma binds the overload it matches (`1, 2`
/// is the second signature, `true, false` the third) and not the first, which
/// is what the server reports for a copy that still holds the comma. Imported
/// function calls and method calls through an untyped receiver both.
///
/// Controls: send the server the index text unblanked (`sync_documents`
/// builds `blanked` as an empty map), then both functions bind only
/// ordinal 0 (the one call without a comma, `pick("a", "b")`, is the only
/// one in `imported`); record no trailing comma in the extractor
/// (`Declarer::trailing_comma` returns `None`) and the bridge asks the copy
/// that has none blanked - the same wrong ordinals.
#[test]
fn a_native_server_binds_calls_with_a_trailing_comma_to_the_overload_they_match() {
    let _guard = ENVIRONMENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let node = absolute("node");
    let scratch = Scratch::new("native-trailing-comma");
    let root = scratch.0.join("project");
    write(&root.join("tsconfig.json"), TSCONFIG);
    write(&root.join("src/overload.ts"), OVERLOAD_TS);
    write(&root.join("src/use.ts"), USE_TS);
    let tsc = Arm::Native.path_dir(&scratch.0);
    let node_dir = node.parent().expect("node has a directory").to_path_buf();
    set_environment(&[tsc, node_dir, PathBuf::from("/usr/bin"), PathBuf::from("/bin")], &root, &scratch.0);

    let index = index(&root);
    let (_engine, answer) = pass(&root, &index);

    assert!(answer.complete, "{:?}", answer.reason);
    let expect = |pairs: &[(&str, u32)]| -> BTreeSet<(String, Option<u32>)> {
        pairs.iter().map(|(name, at)| (name.to_string(), Some(*at))).collect()
    };
    assert_eq!(
        bound(&index, &answer, "imported"),
        expect(&[("pick", 0), ("pick", 1), ("pick", 2)]),
        "{:#?}",
        answer.diff
    );
    assert_eq!(bound(&index, &answer, "receiver"), expect(&[("join", 1), ("join", 2)]), "{:#?}", answer.diff);
}
