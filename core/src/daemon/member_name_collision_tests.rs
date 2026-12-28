//! A type member and a free declaration of the same name in one module,
//! walked by the real TypeScript plugin and read back through
//! `find_references`.
//!
//! Plugins store fields and methods in their module's container, beside the
//! free declarations, so a name-keyed placeholder addressed at the module
//! (`import { y }`) finds both. The linker discards the members, which a
//! module-scoped name never denotes, and lands the edge on the free
//! declaration. Members keep exactly the usages that address them. The Rust,
//! Python and Go cases are entries of those plugins' conformance kits
//! (`plugins/rust/conformance/cases/member_*`,
//! `plugins/python/conformance/cases/member_*`, the `collide/` package of
//! `plugins/go/conformance`).

use crate::mcp::context::QueryCtx;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use crate::daemon::bulk_index;
use crate::mcp::query::test_support::Rendered;
use crate::mcp::{find_callers_callees, find_references, SymbolQueryParams};
use crate::plugin_manifest::{read_manifest, DiscoveredPlugins};
use crate::storage::connection::{open, project_dir};
use crate::storage::index_store::IndexStore;
use crate::storage::schema;

fn plugins(language: &str, ext: &str) -> DiscoveredPlugins {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins");
    let manifest = read_manifest(&dir.join(language)).expect("the checked-in plugin manifest");
    DiscoveredPlugins {
        manifests: HashMap::from([(language.to_string(), manifest)]),
        routing: HashMap::from([(ext.to_string(), language.to_string())]),
    }
}

/// A temp project walked by one real plugin and the linker. Its per-project
/// state directory is removed on drop.
struct Walked {
    dir: tempfile::TempDir,
    store: Arc<IndexStore>,
}

impl Walked {
    fn new(language: &str, ext: &str, files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().expect("failed to create a temp project root");
        for (path, contents) in files {
            let full = dir.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, contents).unwrap();
        }
        let conn = open(dir.path()).expect("failed to open the project index");
        schema::ensure_current(&conn, "member-name-collision-test").expect("failed to prepare the index");
        let store = IndexStore::new(conn);
        let summary =
            bulk_index::run(dir.path(), &store, &plugins(language, ext)).expect("the bulk walk failed");
        assert!(summary.nodes > 0, "the walk produced no nodes");
        Self { dir, store: Arc::new(store) }
    }

    /// The id of the one declaration (not a placeholder) named `qualified_name`.
    fn declaration(&self, qualified_name: &str) -> String {
        let ids: Vec<String> = self
            .store
            .with(|conn| -> rusqlite::Result<_> {
                let mut stmt = conn.prepare(
                    "SELECT id FROM nodes WHERE qualifiedName = ?1 AND (nativeKind IS NULL OR nativeKind NOT IN \
                     ('pending_symbol', 'reexport', 'resolved_module', 'external_module', 'container'))",
                )?;
                let ids = stmt.query_map([qualified_name], |row| row.get(0))?.collect();
                ids
            })
            .unwrap();
        let [id] = ids.as_slice() else {
            panic!("expected one declaration named {qualified_name}, got {ids:?}");
        };
        id.clone()
    }

    fn references(&self, qualified_name: &str) -> serde_json::Value {
        let params = SymbolQueryParams {
            symbol_id: Some(self.declaration(qualified_name)),
            limit: Some(200),
            ..Default::default()
        };
        json_body(&QueryCtx::for_test(&self.store).resolve_lazily(find_references::handle, params).unwrap())
    }

    /// What each `kind` edge from `from` points at, as `(qualifiedName,
    /// nativeKind)` - a placeholder shows up as `pending_symbol`.
    fn targets_of(&self, from: &str, kind: &str) -> BTreeSet<(String, String)> {
        let from = self.declaration(from);
        self.store
            .with(|conn| -> rusqlite::Result<_> {
                let mut stmt = conn.prepare(
                    "SELECT n.qualifiedName, COALESCE(n.nativeKind, '') FROM edges e JOIN nodes n ON n.id = e.toId \
                     WHERE e.fromId = ?1 AND e.kind = ?2",
                )?;
                let rows = stmt.query_map([from.as_str(), kind], |row| Ok((row.get(0)?, row.get(1)?)))?.collect();
                rows
            })
            .unwrap()
    }

    /// `qualified_name`'s usages as `(edge kind, using symbol or file)`,
    /// asserting the page is exact: every row resolved, no `unlinkedUsages`.
    fn exact_usages(&self, qualified_name: &str) -> BTreeSet<(String, String)> {
        let body = self.references(qualified_name);
        assert!(body.get("unlinkedUsages").is_none(), "{qualified_name}: {}", body["unlinkedUsages"]);
        assert_ne!(body["hasMore"], serde_json::json!(true), "{qualified_name}");
        body["results"]
            .as_array()
            .unwrap_or_else(|| panic!("{qualified_name}: no results array in {body}"))
            .iter()
            .map(|row| {
                assert_eq!(row["resolved"], serde_json::json!(true), "{qualified_name}: {row}");
                let from = row["qualifiedName"].as_str().or(row["filePath"].as_str()).unwrap_or_default();
                (row["referenceKind"].as_str().unwrap_or_default().to_string(), from.to_string())
            })
            .collect()
    }

    /// `qualified_name`'s callers through `find_callers`, as qualified names,
    /// asserting every row is resolved and the page is complete.
    fn callers(&self, qualified_name: &str) -> BTreeSet<String> {
        let params = SymbolQueryParams {
            symbol_id: Some(self.declaration(qualified_name)),
            limit: Some(200),
            ..Default::default()
        };
        let body = json_body(
            &QueryCtx::for_test(&self.store)
                .resolve_lazily(find_callers_callees::handle_callers, params)
                .unwrap(),
        );
        assert_ne!(body["hasMore"], serde_json::json!(true), "{qualified_name}");
        body["results"]
            .as_array()
            .unwrap_or_else(|| panic!("{qualified_name}: no results array in {body}"))
            .iter()
            .map(|row| {
                assert_eq!(row["resolved"], serde_json::json!(true), "{qualified_name}: {row}");
                row["qualifiedName"].as_str().unwrap_or_default().to_string()
            })
            .collect()
    }
}

impl Drop for Walked {
    fn drop(&mut self) {
        if let Ok(state) = project_dir(self.dir.path()) {
            let _ = std::fs::remove_dir_all(state);
        }
    }
}

fn json_body(result: &impl Rendered) -> serde_json::Value {
    let result = &result.rendered();
    assert_ne!(result.is_error, Some(true), "expected a success result: {:?}", result.content);
    match &result.content[0] {
        rmcp::model::ContentBlock::Text(text) => serde_json::from_str(&text.text).unwrap(),
        other => panic!("expected text/json content, got {other:?}"),
    }
}

fn usages(rows: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    rows.iter().map(|(kind, from)| (kind.to_string(), from.to_string())).collect()
}

const TS_A: &str = r#"
export class S {
  x = 1;
  getX(): number { return this.x + x(); }
}
export function x(): number { return 0; }

export class T {
  y(): number { return 1; }
  callY(): number { return this.y() + y(); }
}
export function y(): number { return 2; }

export function local(): number { return x() + y(); }
"#;

const TS_B: &str = r#"
import { x, y, T } from "./a";
import * as a from "./a";
export function useFree(): number { return x() + y() + a.x() + a.y(); }
export function useMembers(t: T): number { return t.y(); }
"#;

/// Members of an exported TypeScript class are `public`, so `import { y }`
/// from another file finds both `function y` and method `T#y`; the member
/// is dropped and the free functions keep their usages.
///
/// Control: return all of `candidates` at the top of
/// `Resolver::drop_type_members` (`link::symbol_links`): `y` reports an
/// `unlinkedUsages` row in `src/b.ts`.
#[test]
fn typescript_free_functions_beside_same_named_members_link_as_before() {
    let walked = Walked::new("typescript", ".ts", &[("src/a.ts", TS_A), ("src/b.ts", TS_B)]);

    assert_eq!(
        walked.exact_usages("x"),
        usages(&[("CALLS", "S#getX"), ("CALLS", "local"), ("CALLS", "useFree")])
    );
    assert_eq!(
        walked.exact_usages("y"),
        usages(&[("CALLS", "T#callY"), ("CALLS", "local"), ("CALLS", "useFree")])
    );
    assert_eq!(walked.exact_usages("T#y"), usages(&[("CALLS", "T#callY")]));
}

const T01_X: &str = r#"function make(): () => number {
  return () => 1;
}
export const handler = make();
export class Router {
  handler(): number {
    return 2;
  }
}
"#;

const T01_MAIN: &str = r#"import { handler } from "./x";
export function run(): number {
  return handler();
}
"#;

/// GM-519 fixture t01: `import { handler }` of a const, beside a method
/// `Router#handler` of an exported class. The call reaches neither: the
/// const is no `Function` and the method is a member (GM-568).
///
/// Controls: restore `Resolver::sole_non_member` after the kind rule
/// (b259cd1^), or do not call `Resolver::drop_type_members` in `link`
/// (`link::symbol_links`): `run` calls `Router#handler`.
#[test]
fn typescript_an_imported_const_call_does_not_land_on_a_same_named_method() {
    let walked = Walked::new("typescript", ".ts", &[("src/x.ts", T01_X), ("src/main.ts", T01_MAIN)]);

    assert_eq!(walked.callers("Router#handler"), BTreeSet::new());
    let calls = walked.targets_of("run", "CALLS");
    assert!(calls.iter().all(|(name, _)| name != "Router#handler"), "{calls:?}");
}
