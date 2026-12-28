//! What a created (or deleted) file changes for the TypeScript imports that
//! name it: the plugin's model over a project, the `fileChanged` answer of
//! the created file, which importers that answer selects, and what those
//! importers' `IMPORTS` placeholders point at once re-extracted.
//!
//! A relative import whose file does not exist yet (`./missing`, `..`) links
//! once `src/missing.ts`, `src/missing/index.ts` or a root `index.ts`
//! appears; an import linked to a lower candidate (`./m.js` on `src/m.js`,
//! `./m` on `src/m.tsx` or `src/m/index.ts`, `..` on `index.tsx`) moves to a
//! created higher one, while an import naming the lower candidate explicitly
//! stays on it. The same holds across the targets of a tsconfig alias, the
//! entries of a workspace package and an `imports` key, and for an import of
//! one of those that resolves to nothing and waits at its first base (or at
//! a static target of its wildcard entry). A deleted candidate's importer
//! falls back to the remaining candidate or waits again.
//!
//! [`Session`] plays core's half the way core does it, so the selection is
//! the one core would make from the plugin's answer: an importer is selected
//! by an exact key equal to its import's stored target (the linked file, or
//! while unlinked the placeholder's scope or one of its also-scopes), or by a
//! prefix of a stored scope; a key equal to the created path selects only
//! the importers that waited there; a deleted file's linked importers are
//! re-extracted. An import is linked when its placeholder's scope is a file
//! on disk. Core's own side of this (storage, the whole-language fallback,
//! replaying a sleeping plugin's queue) is tested in core.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use g_mesh_plugin_sdk::wire::{
    EdgeKind, ImportMatch, Matcher, ResolutionDelta, TargetKey, TargetScope, TargetScopeKind,
};
use g_mesh_plugin_sdk::{Extractor, FileGraph, RelPath};
use g_mesh_plugin_typescript::extractor::TypeScriptExtractor;
use g_mesh_plugin_typescript::project::TsProject;

static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

/// One stored `IMPORTS` placeholder: the file its scope names and its
/// also-scopes.
#[derive(Clone, Debug)]
struct Import {
    scope: String,
    also: Vec<String>,
}

/// A project on disk, the plugin's model of it, and every file's last
/// extracted graph, as core holds them between round trips.
struct Session {
    root: PathBuf,
    project: TsProject,
    graphs: BTreeMap<String, FileGraph>,
}

impl Session {
    /// Writes `files` (configs and sources) and extracts every source over
    /// the model loaded from them.
    fn new(files: &[(&str, &str)]) -> Self {
        let id = NEXT_FIXTURE.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("g-mesh-ts-created-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        for (path, contents) in files {
            write(&root, path, contents);
        }
        let project = TypeScriptExtractor.load_project(&root).expect("load never fails on a project tree");
        let mut session = Self { root, project, graphs: BTreeMap::new() };
        for (path, _) in files {
            if is_source(path) {
                session.extract(path);
            }
        }
        session
    }

    fn extract(&mut self, path: &str) {
        let source = fs::read_to_string(self.root.join(path)).unwrap();
        let graph = TypeScriptExtractor.extract(&self.project, &RelPath::new(path), &source);
        self.graphs.insert(path.to_string(), graph);
    }

    fn exists(&self, path: &str) -> bool {
        self.root.join(path).is_file()
    }

    fn imports(&self, importer: &str) -> Vec<Import> {
        let graph = &self.graphs[importer];
        graph
            .edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Imports)
            .filter_map(|edge| graph.nodes.iter().find(|node| node.id == edge.to_id))
            .filter_map(|node| node.target.as_ref())
            .filter_map(|target| match &target.scope {
                TargetScope::File(scope) => {
                    Some(Import { scope: scope.clone(), also: target.also_scopes.clone() })
                }
                TargetScope::Container(_) => None,
            })
            .collect()
    }

    /// The files `importer`'s imports are linked to, sorted.
    fn links(&self, importer: &str) -> Vec<String> {
        let mut links: Vec<String> = self
            .imports(importer)
            .into_iter()
            .map(|import| import.scope)
            .filter(|s| self.exists(s))
            .collect();
        links.sort();
        links
    }

    /// The also-scopes of `importer`'s unlinked imports, sorted.
    fn also_scopes(&self, importer: &str) -> Vec<String> {
        let mut also: Vec<String> = self
            .imports(importer)
            .into_iter()
            .filter(|import| !self.exists(&import.scope))
            .flat_map(|import| import.also)
            .collect();
        also.sort();
        also
    }

    /// Whether `importer` calls `name` through a placeholder addressed at
    /// `name` in `file`: the binding core links onto that file's export.
    fn calls_bound_to(&self, importer: &str, file: &str, name: &str) -> bool {
        let graph = &self.graphs[importer];
        graph.edges.iter().filter(|edge| edge.kind == EdgeKind::Calls).any(|edge| {
            graph.nodes.iter().any(|node| {
                node.id == edge.to_id
                    && node.target.as_ref().is_some_and(|target| {
                        target.scope == TargetScope::File(file.to_string())
                            && target.key == TargetKey::Name(name.to_string())
                    })
            })
        })
    }

    /// The importers `delta` selects, against the imports stored before the
    /// change of `changed`, each with whether it was linked then.
    fn select(
        &self,
        delta: Option<ResolutionDelta>,
        changed: &str,
        stored: &BTreeMap<String, Vec<(Import, bool)>>,
    ) -> BTreeSet<String> {
        let Some(ResolutionDelta::Affected { files, imports }) = delta else {
            assert!(!matches!(delta, Some(ResolutionDelta::Unknown { .. })), "{delta:?}");
            return BTreeSet::new();
        };
        assert!(files.is_empty(), "a created file selects by target only: {files:?}");
        let mut selected = BTreeSet::new();
        for selector in imports {
            let ImportMatch::Target { scope_kind: TargetScopeKind::File, matcher } = selector.by else {
                panic!("a created file selects by file target only");
            };
            for (importer, imports) in stored {
                if !selector.importers.contains(importer) || importer == changed {
                    continue;
                }
                let hit = imports.iter().any(|(import, linked)| match &matcher {
                    Matcher::Exact(key) if key == changed => {
                        !linked && (import.scope == *key || import.also.contains(key))
                    }
                    Matcher::Exact(key) => import.scope == *key || (!linked && import.also.contains(key)),
                    Matcher::StartsWith(prefix) => import.scope.starts_with(prefix.as_str()),
                    other => panic!("unexpected matcher {other:?}"),
                });
                if hit {
                    selected.insert(importer.clone());
                }
            }
        }
        selected
    }

    fn stored(&self) -> BTreeMap<String, Vec<(Import, bool)>> {
        self.graphs
            .keys()
            .map(|importer| {
                let imports = self
                    .imports(importer)
                    .into_iter()
                    .map(|import| {
                        let linked = self.exists(&import.scope);
                        (import, linked)
                    })
                    .collect();
                (importer.clone(), imports)
            })
            .collect()
    }

    /// Writes `path` as a created file, announces it to the model as core
    /// does a batch's creation, extracts it and re-extracts the importers
    /// its `fileChanged` answer selects, which it returns.
    fn create(&mut self, path: &str, contents: &str) -> BTreeSet<String> {
        let stored = self.stored();
        write(&self.root, path, contents);
        let rel = RelPath::new(path);
        TypeScriptExtractor.file_presence_changed(&mut self.project, &rel, true);
        let delta = TypeScriptExtractor.source_changed(&mut self.project, &rel, Some(contents));
        self.settle(path, delta, &stored)
    }

    /// Rewrites `path` and sends its `fileChanged`, re-extracting it and the
    /// importers its answer selects, which it returns.
    fn edit(&mut self, path: &str, contents: &str) -> BTreeSet<String> {
        let stored = self.stored();
        write(&self.root, path, contents);
        let delta =
            TypeScriptExtractor.source_changed(&mut self.project, &RelPath::new(path), Some(contents));
        self.settle(path, delta, &stored)
    }

    fn settle(
        &mut self,
        path: &str,
        delta: Option<ResolutionDelta>,
        stored: &BTreeMap<String, Vec<(Import, bool)>>,
    ) -> BTreeSet<String> {
        let selected = self.select(delta, path, stored);
        self.extract(path);
        for importer in &selected {
            self.extract(importer);
        }
        selected
    }

    /// Deletes `path`, announces it, and re-extracts the importers linked to
    /// it before, which it returns.
    fn delete(&mut self, path: &str) -> BTreeSet<String> {
        let linked: BTreeSet<String> = self
            .graphs
            .keys()
            .filter(|importer| {
                importer.as_str() != path && self.links(importer).iter().any(|link| link == path)
            })
            .cloned()
            .collect();
        fs::remove_file(self.root.join(path)).unwrap();
        let rel = RelPath::new(path);
        TypeScriptExtractor.file_presence_changed(&mut self.project, &rel, false);
        assert_eq!(
            TypeScriptExtractor.source_changed(&mut self.project, &rel, None),
            None,
            "a delete offers nothing"
        );
        self.graphs.remove(path);
        for importer in &linked {
            self.extract(importer);
        }
        linked
    }

    /// A plugin restart: the model is loaded again from disk.
    fn restart(&mut self) {
        self.project =
            TypeScriptExtractor.load_project(&self.root).expect("load never fails on a project tree");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn write(root: &std::path::Path, path: &str, contents: &str) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, contents).unwrap();
}

fn is_source(path: &str) -> bool {
    [".ts", ".tsx", ".js", ".jsx", ".mts", ".cts"].iter().any(|extension| path.ends_with(extension))
}

const CREATED: &str = "export const created = 1;\n";
const CREATED_FUNCTION: &str = "export function created() {\n  return 1;\n}\n";
const EMPTY: &str = "export const v = 1;\n";

fn set(paths: &[&str]) -> BTreeSet<String> {
    paths.iter().map(|path| path.to_string()).collect()
}

fn list(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| path.to_string()).collect()
}

/// `src/a.ts` importing `specifier`, beside `files`.
fn importing(specifier: &str, files: &[(&str, &str)]) -> Session {
    let import = format!("import {{ created }} from \"{specifier}\";\n");
    let mut all = files.to_vec();
    all.push(("src/a.ts", &import));
    Session::new(&all)
}

/// Creates `path`, then: only `src/a.ts` was selected, and it links to
/// `path` alone.
fn assert_create_links(session: &mut Session, path: &str) {
    assert_eq!(session.create(path, CREATED), set(&["src/a.ts"]), "only src/a.ts is re-extracted");
    assert_eq!(session.links("src/a.ts"), list(&[path]));
}

// -------------------------------------------------------------------------
// relative imports: extension, index and root candidates
// -------------------------------------------------------------------------

#[test]
fn creating_the_ts_file_of_an_extensionless_import_links_it() {
    let mut session = importing("./missing", &[]);
    assert!(session.links("src/a.ts").is_empty(), "./missing waits unlinked");
    assert_create_links(&mut session, "src/missing.ts");
}

#[test]
fn creating_the_directory_index_of_an_extensionless_import_links_it() {
    let mut session = importing("./missing", &[]);
    assert!(session.links("src/a.ts").is_empty(), "./missing waits unlinked");
    assert_create_links(&mut session, "src/missing/index.ts");
}

/// `./m.js` names `src/m.ts` before `src/m.js` (TS's ESM rule), so an import
/// linked to `src/m.js` moves to `src/m.ts` once it is created; `src/m.js`
/// is not an importer and is left alone.
#[test]
fn a_js_import_linked_to_the_js_file_moves_to_a_created_ts_file() {
    let mut session = importing("./m.js", &[("src/m.js", EMPTY)]);
    assert_eq!(session.links("src/a.ts"), list(&["src/m.js"]), "linked to src/m.js");
    assert_create_links(&mut session, "src/m.ts");
}

/// A specifier split across a template substitution is extracted folded
/// (`./missing`), so it is found by its stored target, also when the file is
/// created while the plugin is down and first seen by the restarted one.
#[test]
fn a_split_literal_import_links_when_its_file_is_created_across_a_restart() {
    let mut session = Session::new(&[("src/a.ts", "export const lazy = import(`./${'mis'}sing`);\n")]);
    assert!(session.links("src/a.ts").is_empty(), "the folded ./missing waits unlinked");
    assert_eq!(session.imports("src/a.ts")[0].scope, "src/missing");

    write(&session.root, "src/missing.ts", CREATED);
    session.restart();
    assert_eq!(session.edit("src/missing.ts", CREATED), set(&["src/a.ts"]), "only src/a.ts is re-extracted");
    assert_eq!(session.links("src/a.ts"), list(&["src/missing.ts"]));
}

/// `./missing` linked to `src/missing/index.ts` moves to a created
/// `src/missing.ts`, which comes first among its candidates.
#[test]
fn an_import_linked_to_the_directory_index_moves_to_a_created_ts_file() {
    let mut session = importing("./missing", &[("src/missing/index.ts", EMPTY)]);
    assert_eq!(session.links("src/a.ts"), list(&["src/missing/index.ts"]), "linked to src/missing/index.ts");
    assert_create_links(&mut session, "src/missing.ts");
}

#[test]
fn an_import_linked_to_the_tsx_file_moves_to_a_created_ts_file() {
    let mut session = importing("./m", &[("src/m.tsx", EMPTY)]);
    assert_eq!(session.links("src/a.ts"), list(&["src/m.tsx"]), "linked to src/m.tsx");
    assert_create_links(&mut session, "src/m.ts");
}

/// An import naming the lower candidate itself (`./m.tsx`, `./m/index`) is
/// selected by that candidate's path like any importer linked there, and its
/// re-extract keeps it where it was: `src/m.ts` is not among its candidates.
#[test]
fn an_import_naming_the_lower_candidate_explicitly_stays_on_it() {
    for (specifier, lower) in [("./m.tsx", "src/m.tsx"), ("./m/index", "src/m/index.ts")] {
        let mut session = importing(specifier, &[(lower, EMPTY)]);
        assert_eq!(session.links("src/a.ts"), list(&[lower]), "{specifier} linked to {lower}");

        assert_eq!(session.create("src/m.ts", CREATED), set(&["src/a.ts"]), "{specifier}");
        assert_eq!(session.links("src/a.ts"), list(&[lower]), "{specifier}");
    }
}

/// `..` in `src/a.ts` names the project root, which only its index file
/// answers: it waits unlinked until a root `index.ts` is created.
#[test]
fn creating_the_root_index_links_an_import_naming_the_root() {
    let mut session = importing("..", &[]);
    assert!(session.links("src/a.ts").is_empty(), ".. waits unlinked");
    assert_create_links(&mut session, "index.ts");
}

/// `..` linked to the root `index.tsx` moves to a created root `index.ts`;
/// once that is deleted, its importer is re-extracted and falls back to
/// `index.tsx`.
#[test]
fn an_import_naming_the_root_moves_to_a_created_root_index_and_back_once_it_is_deleted() {
    let mut session = importing("..", &[("index.tsx", EMPTY)]);
    assert_eq!(session.links("src/a.ts"), list(&["index.tsx"]), "linked to index.tsx");

    assert_create_links(&mut session, "index.ts");

    assert_eq!(session.delete("index.ts"), set(&["src/a.ts"]), "re-extracted by the delete");
    assert_eq!(session.links("src/a.ts"), list(&["index.tsx"]));
}

// -------------------------------------------------------------------------
// deletes
// -------------------------------------------------------------------------

/// `./m` linked to `src/m.ts` falls back to the remaining candidate once
/// `src/m.ts` is deleted, by a re-extract of only its importer.
#[test]
fn deleting_the_linked_candidate_falls_back_to_the_remaining_one() {
    for remaining in ["src/m/index.ts", "src/m.tsx"] {
        let mut session = importing("./m", &[("src/m.ts", EMPTY), (remaining, EMPTY)]);
        assert_eq!(session.links("src/a.ts"), list(&["src/m.ts"]), "linked to src/m.ts");

        assert_eq!(session.delete("src/m.ts"), set(&["src/a.ts"]), "{remaining}");
        assert_eq!(session.links("src/a.ts"), list(&[remaining]), "{remaining}");
    }
}

/// Once its only candidate is deleted, `./m` links again to a re-created
/// `src/m.ts` or a created `src/m/index.ts`, by a re-extract of the importer
/// alone.
#[test]
fn an_import_whose_file_was_deleted_links_to_a_re_created_candidate() {
    for created in ["src/m.ts", "src/m/index.ts"] {
        let mut session = importing("./m", &[("src/m.ts", EMPTY)]);
        session.delete("src/m.ts");
        assert!(session.links("src/a.ts").is_empty(), "./m unresolved");

        assert_create_links(&mut session, created);
    }
}

/// `src/a.ts` calls `f` imported from `./b`, which re-exports it from `./m`.
/// Deleting `src/m.ts` re-extracts `src/b.ts` only, whose re-export no
/// longer names `src/m.ts`; re-creating `src/m.ts` points it there again.
/// `src/a.ts` keeps its import of `src/b.ts` and its call bound there.
#[test]
fn a_re_export_of_a_deleted_file_is_re_extracted_and_links_again_once_it_is_re_created() {
    let m = "export function f() {\n  return 1;\n}\n";
    let mut session = Session::new(&[
        ("src/m.ts", m),
        ("src/b.ts", "export { f } from \"./m\";\n"),
        ("src/a.ts", "import { f } from \"./b\";\nexport function g() {\n  return f();\n}\n"),
    ]);
    let names_m = |session: &Session| {
        session.graphs["src/b.ts"].nodes.iter().any(|node| {
            node.target
                .as_ref()
                .is_some_and(|target| target.scope == TargetScope::File("src/m.ts".to_string()))
        })
    };
    assert!(names_m(&session), "the re-export names src/m.ts");
    assert!(session.calls_bound_to("src/a.ts", "src/b.ts", "f"));

    assert_eq!(session.delete("src/m.ts"), set(&["src/b.ts"]));
    assert!(!names_m(&session), "the re-export no longer names src/m.ts");

    assert_eq!(session.create("src/m.ts", m), set(&["src/b.ts"]));
    assert!(names_m(&session), "linked again");
    assert_eq!(session.links("src/a.ts"), list(&["src/b.ts"]));
    assert!(session.calls_bound_to("src/a.ts", "src/b.ts", "f"));
}

// -------------------------------------------------------------------------
// aliases, workspace packages and `#` keys linked to a later target
// -------------------------------------------------------------------------

const SRC_ALIAS: (&str, &str) =
    ("tsconfig.json", r#"{"compilerOptions":{"baseUrl":".","paths":{"@/*":["src/*","generated/*"]}}}"#);

/// `@/*` tries `src/*` before `generated/*`: `@/x` linked to
/// `generated/x.ts` moves to a created `src/x.ts`.
#[test]
fn an_alias_import_linked_to_a_later_target_moves_to_a_created_earlier_one() {
    let mut session = importing("@/x", &[SRC_ALIAS, ("generated/x.ts", EMPTY)]);
    assert_eq!(session.links("src/a.ts"), list(&["generated/x.ts"]), "linked to generated/x.ts");
    assert_create_links(&mut session, "src/x.ts");
}

/// A package without entry fields tries `src/index` before `index`:
/// `@scope/p` linked to `packages/p/index.ts` moves to a created
/// `packages/p/src/index.ts`.
#[test]
fn a_package_import_linked_to_its_root_index_moves_to_a_created_source_index() {
    let mut session = importing(
        "@scope/p",
        &[
            ("package.json", r#"{"name":"root","workspaces":["packages/*"]}"#),
            ("packages/p/package.json", r#"{"name":"@scope/p"}"#),
            ("packages/p/index.ts", EMPTY),
        ],
    );
    assert_eq!(session.links("src/a.ts"), list(&["packages/p/index.ts"]), "linked to packages/p/index.ts");
    assert_create_links(&mut session, "packages/p/src/index.ts");
}

/// An `imports` key listing `./src/x.ts` before `./gen/x.ts`: `#x` linked to
/// `gen/x.ts` moves to a created `src/x.ts`.
#[test]
fn a_hash_import_linked_to_a_later_target_moves_to_a_created_earlier_one() {
    let mut session = importing(
        "#x",
        &[
            ("package.json", r##"{"name":"root","imports":{"#x":["./src/x.ts","./gen/x.ts"]}}"##),
            ("gen/x.ts", EMPTY),
        ],
    );
    assert_eq!(session.links("src/a.ts"), list(&["gen/x.ts"]), "linked to gen/x.ts");
    assert_create_links(&mut session, "src/x.ts");
}

/// An `imports` target `.` names the project root: `#r` listing `.` before
/// `./gen/r.ts` and linked to `gen/r.ts` moves to a created root `index.ts`.
#[test]
fn a_hash_import_naming_the_root_moves_to_a_created_root_index() {
    let mut session = importing(
        "#r",
        &[("package.json", r##"{"name":"root","imports":{"#r":[".","./gen/r.ts"]}}"##), ("gen/r.ts", EMPTY)],
    );
    assert_eq!(session.links("src/a.ts"), list(&["gen/r.ts"]), "linked to gen/r.ts");
    assert_create_links(&mut session, "index.ts");
}

/// The importer of another alias (`@/y`, linked to `generated/y.ts`) is not
/// selected by the creation of `src/x.ts` and keeps its link, while `@/x`
/// moves.
#[test]
fn an_import_of_another_alias_is_left_alone_by_the_create() {
    let mut session = Session::new(&[
        SRC_ALIAS,
        ("generated/x.ts", EMPTY),
        ("generated/y.ts", EMPTY),
        ("src/b.ts", "import { v } from \"@/y\";\n"),
        ("src/a.ts", "import { v } from \"@/x\";\n"),
    ]);
    assert_eq!(session.links("src/b.ts"), list(&["generated/y.ts"]), "linked to generated/y.ts");

    assert_create_links(&mut session, "src/x.ts");
    assert_eq!(session.links("src/b.ts"), list(&["generated/y.ts"]));
}

// -------------------------------------------------------------------------
// an alias, package or `#` import that waits at its first base
// -------------------------------------------------------------------------

/// `src/a.ts` imports `created` from `specifier` and calls it; the import
/// resolves to nothing yet.
fn waiting_importer(files: &[(&str, &str)], specifier: &str) -> Session {
    let import = format!(
        "import {{ created }} from \"{specifier}\";\nexport function g() {{\n  return created();\n}}\n"
    );
    let mut all = files.to_vec();
    all.push(("src/a.ts", &import));
    let session = Session::new(&all);
    assert!(session.links("src/a.ts").is_empty(), "{specifier} waits unlinked");
    session
}

/// Creates `target` exporting the function `created`: only `src/a.ts` was
/// selected, it links to `target`, and its call is bound to `target`'s
/// `created`.
fn assert_create_links_with_bindings(session: &mut Session, target: &str) {
    assert_eq!(session.create(target, CREATED_FUNCTION), set(&["src/a.ts"]), "only src/a.ts is re-extracted");
    assert_eq!(session.links("src/a.ts"), list(&[target]));
    assert!(session.calls_bound_to("src/a.ts", target, "created"), "the call is bound to {target}");
}

/// `@/x` waits (neither base exists); creating the first base links it.
#[test]
fn creating_the_first_alias_base_links_a_waiting_import() {
    let mut session = waiting_importer(&[SRC_ALIAS], "@/x");
    assert_create_links_with_bindings(&mut session, "src/x.ts");
}

/// Creating the later base, which is not the address the import waits at,
/// links it just the same.
#[test]
fn creating_a_later_alias_base_links_a_waiting_import() {
    let mut session = waiting_importer(&[SRC_ALIAS], "@/x");
    assert_create_links_with_bindings(&mut session, "generated/x.ts");
}

/// A workspace package import waits before its entry exists.
#[test]
fn creating_the_entry_of_a_workspace_package_links_a_waiting_import() {
    let mut session = waiting_importer(
        &[
            ("package.json", r#"{"name":"root","workspaces":["packages/*"]}"#),
            ("packages/p/package.json", r#"{"name":"@scope/p"}"#),
            ("packages/p/other.ts", EMPTY),
        ],
        "@scope/p",
    );
    assert_create_links_with_bindings(&mut session, "packages/p/src/index.ts");
}

/// A `#` key whose target is the created file: the import waits at the
/// created path itself, the key core answers with the importers that waited
/// there.
#[test]
fn creating_the_target_of_a_waiting_hash_import_links_it_with_its_bindings() {
    let mut session =
        waiting_importer(&[("package.json", r##"{"name":"root","imports":{"#x":"./src/x.ts"}}"##)], "#x");
    assert_create_links_with_bindings(&mut session, "src/x.ts");
}

/// A wildcard alias with a static target, `@env/*` -> `src/env.ts`, is the
/// same case through the paths branch.
#[test]
fn creating_the_static_target_of_a_wildcard_alias_links_a_waiting_import_with_its_bindings() {
    let mut session = waiting_importer(
        &[("tsconfig.json", r#"{"compilerOptions":{"baseUrl":".","paths":{"@env/*":["src/env.ts"]}}}"#)],
        "@env/a",
    );
    assert_create_links_with_bindings(&mut session, "src/env.ts");
}

/// `@/x` and `~/x` both map to `src/*`: one create links both importers.
#[test]
fn one_create_links_the_waiting_imports_of_two_aliases_of_one_directory() {
    let mut session = Session::new(&[
        ("tsconfig.json", r#"{"compilerOptions":{"baseUrl":".","paths":{"@/*":["src/*"],"~/*":["src/*"]}}}"#),
        ("src/a.ts", "import { created } from \"@/x\";\n"),
        ("src/b.ts", "import { created } from \"~/x\";\n"),
    ]);
    assert!(session.links("src/a.ts").is_empty() && session.links("src/b.ts").is_empty());

    assert_eq!(session.create("src/x.ts", CREATED), set(&["src/a.ts", "src/b.ts"]));
    for importer in ["src/a.ts", "src/b.ts"] {
        assert_eq!(session.links(importer), list(&["src/x.ts"]), "{importer}");
    }
}

/// A waiting `@/y` is not selected by the create of `src/x.ts`.
#[test]
fn a_waiting_import_of_another_name_is_left_alone_by_the_create() {
    let mut session = Session::new(&[
        SRC_ALIAS,
        ("src/b.ts", "import { created } from \"@/y\";\n"),
        ("src/a.ts", "import { created } from \"@/x\";\n"),
    ]);

    assert_create_links(&mut session, "src/x.ts");
    assert!(session.links("src/b.ts").is_empty(), "@/y still waits");
}

/// Forty importers of `@/shared` are linked; creating the file one more
/// importer waits for selects that importer alone (a prefix or specifier
/// selection would select forty).
#[test]
fn a_create_in_a_widely_aliased_project_re_extracts_only_the_waiting_importer() {
    let importers: Vec<String> = (0..40).map(|i| format!("src/user{i}.ts")).collect();
    let mut files: Vec<(&str, &str)> = vec![SRC_ALIAS, ("src/shared.ts", EMPTY)];
    files.extend(importers.iter().map(|path| (path.as_str(), "import { v } from \"@/shared\";\n")));
    files.push(("src/a.ts", "import { created } from \"@/new\";\n"));
    let mut session = Session::new(&files);
    assert!(session.links("src/a.ts").is_empty(), "@/new waits unlinked");

    assert_create_links(&mut session, "src/new.ts");
}

/// After a plugin restart the first edit of a hub that its importers name
/// through an alias selects nobody: nobody waited at it, so its own-path key
/// selects nothing, and every importer keeps its link.
#[test]
fn the_first_edit_of_a_hub_after_a_plugin_restart_reindexes_nothing() {
    let importers: Vec<String> = (0..5).map(|i| format!("src/user{i}.ts")).collect();
    let mut files: Vec<(&str, &str)> = vec![SRC_ALIAS, ("src/hub.ts", EMPTY)];
    files.extend(importers.iter().map(|path| (path.as_str(), "import { v } from \"@/hub\";\n")));
    let mut session = Session::new(&files);
    for importer in &importers {
        assert_eq!(session.links(importer), list(&["src/hub.ts"]), "{importer}");
    }

    session.restart();
    assert_eq!(session.edit("src/hub.ts", "export const v = 2;\n"), set(&[]), "no importer re-extracted");
    for importer in &importers {
        assert_eq!(session.links(importer), list(&["src/hub.ts"]), "{importer} kept its link");
    }
}

/// `@m/lib/x` linked to `gen/lib/x.ts` moves to a created `lib.ts`, which
/// `./*/..` names for it.
#[test]
fn an_import_linked_through_a_target_moves_to_a_file_a_climbing_target_reaches() {
    let mut session = importing(
        "@m/lib/x",
        &[
            ("tsconfig.json", r#"{"compilerOptions":{"baseUrl":".","paths":{"@m/*":["./*/..","./gen/*"]}}}"#),
            ("gen/lib/x.ts", EMPTY),
        ],
    );
    assert_eq!(session.links("src/a.ts"), list(&["gen/lib/x.ts"]), "linked to gen/lib/x.ts");
    assert_create_links(&mut session, "lib.ts");
}

/// `@m/lib/x` waits at `gen/lib/x` under `["./gen/*", "./*/.."]` and links
/// to a created `lib.ts`, with its bindings.
#[test]
fn creating_a_file_a_climbing_target_reaches_links_a_waiting_import() {
    let mut session = waiting_importer(
        &[("tsconfig.json", r#"{"compilerOptions":{"baseUrl":".","paths":{"@m/*":["./gen/*","./*/.."]}}}"#)],
        "@m/lib/x",
    );
    assert_create_links_with_bindings(&mut session, "lib.ts");
}

// -------------------------------------------------------------------------
// an import also waits at the static targets of its wildcard entry
// -------------------------------------------------------------------------

const ENV_FALLBACK: (&str, &str) = (
    "tsconfig.json",
    r#"{"compilerOptions":{"baseUrl":".","paths":{"@env/*":["generated/*","src/env.ts"]}}}"#,
);

/// `@env/a` under `["generated/*", "src/env.ts"]` waits at `generated/a` and
/// also at `src/env.ts`; creating `src/env.ts` selects only its importer,
/// which links there with its binding and waits nowhere else.
#[test]
fn creating_the_static_fallback_of_a_wildcard_alias_links_a_waiting_import() {
    let mut session = waiting_importer(&[ENV_FALLBACK], "@env/a");
    assert_eq!(session.also_scopes("src/a.ts"), list(&["src/env.ts"]), "emitted with its extra scope");

    assert_create_links_with_bindings(&mut session, "src/env.ts");
    assert!(session.also_scopes("src/a.ts").is_empty());
}

/// A later static target of the same entry (`lib/env.ts`) links the waiting
/// import just the same.
#[test]
fn creating_a_second_static_fallback_links_a_waiting_import() {
    let mut session = waiting_importer(
        &[(
            "tsconfig.json",
            r#"{"compilerOptions":{"baseUrl":".","paths":{"@env/*":["generated/*","src/env.ts","lib/env.ts"]}}}"#,
        )],
        "@env/a",
    );
    assert_eq!(session.also_scopes("src/a.ts"), list(&["lib/env.ts", "src/env.ts"]));

    assert_create_links_with_bindings(&mut session, "lib/env.ts");
}

/// A static target written without extension, `src/env`, never equals the
/// created path: the key `src/env` finds the import by its extra scope.
#[test]
fn creating_the_file_of_an_extensionless_static_fallback_links_a_waiting_import() {
    let mut session = waiting_importer(
        &[(
            "tsconfig.json",
            r#"{"compilerOptions":{"baseUrl":".","paths":{"@env/*":["generated/*","src/env"]}}}"#,
        )],
        "@env/a",
    );
    assert_eq!(session.also_scopes("src/a.ts"), list(&["src/env"]));

    assert_create_links_with_bindings(&mut session, "src/env.ts");
}

/// A package.json `imports` key with a static target in its list:
/// `#env/a.ts` waits there too and links once it is created.
#[test]
fn creating_the_static_fallback_of_a_wildcard_imports_key_links_a_waiting_import() {
    let mut session = waiting_importer(
        &[("package.json", r##"{"name":"root","imports":{"#env/*":["./generated/*","./src/env.ts"]}}"##)],
        "#env/a.ts",
    );
    assert_eq!(session.also_scopes("src/a.ts"), list(&["src/env.ts"]));

    assert_create_links_with_bindings(&mut session, "src/env.ts");
}

/// The extra scope does not widen the wildcard target's create: creating
/// `generated/a.ts` selects only the importer of `@env/a`, not the one of
/// `@env/b`, though both also wait at `src/env.ts`.
#[test]
fn creating_the_wildcard_target_still_selects_only_its_own_importer() {
    let mut session = Session::new(&[
        ENV_FALLBACK,
        ("src/b.ts", "import { created } from \"@env/b\";\n"),
        ("src/a.ts", "import { created } from \"@env/a\";\n"),
    ]);
    assert_eq!(session.also_scopes("src/a.ts"), list(&["src/env.ts"]));
    assert_eq!(session.also_scopes("src/b.ts"), list(&["src/env.ts"]));

    assert_create_links(&mut session, "generated/a.ts");
    assert!(session.links("src/b.ts").is_empty(), "@env/b still waits");
    assert!(session.also_scopes("src/a.ts").is_empty());
    assert_eq!(session.also_scopes("src/b.ts"), list(&["src/env.ts"]));
}

/// Deleting the linked static fallback puts the import back to waiting,
/// with its extra scope, and re-creating it links it again.
#[test]
fn a_deleted_static_fallback_leaves_the_import_waiting_there_again() {
    let mut session = waiting_importer(&[ENV_FALLBACK], "@env/a");
    session.create("src/env.ts", CREATED_FUNCTION);
    assert_eq!(session.links("src/a.ts"), list(&["src/env.ts"]));

    assert_eq!(session.delete("src/env.ts"), set(&["src/a.ts"]));
    assert!(session.links("src/a.ts").is_empty(), "@env/a waits again");
    assert_eq!(session.also_scopes("src/a.ts"), list(&["src/env.ts"]));

    assert_create_links_with_bindings(&mut session, "src/env.ts");
    assert!(session.also_scopes("src/a.ts").is_empty());
}
