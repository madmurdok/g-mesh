//! Core's half of linking a created TypeScript import target, through the
//! real TypeScript plugin: which stored importers core selects from the
//! created file's `fileChanged` answer, that it re-extracts only those (no
//! whole-language reindex), and the rows it keeps meanwhile. `./m.js` linked
//! to `src/m.js` is found by its linked target; a `#` key and a static
//! wildcard fallback waiting at the created path (or at an extensionless
//! `src/env`) are found by their stored scope and extra scopes and keep their
//! call bindings; the first edit of an aliased hub after a plugin restart
//! selects nobody; a call through a re-export of a deleted file goes back
//! onto its placeholder and links again on re-creation; the
//! `placeholder_also_scopes` rows follow the import through link, delete and
//! the importer's own delete. No `IMPORTS` or `CALLS` edge is left pointing
//! at a deleted node.
//!
//! What the plugin resolves each specifier to before and after a creation,
//! and which importers its answer selects, is tested in the TypeScript
//! plugin's `tests/created_file_imports.rs`; the deletes that need no
//! TypeScript candidate order run on a toy-language fake plugin in
//! `created_file_links_waiting_import`.
//!
//! How a re-extract is seen: after the index is built every `.ts` file is
//! rewritten on disk to declare `mark_v2` instead of `mark_v1`, and none of
//! those edits is routed. A re-extracted (or reindexed) file shows `mark_v2`.
//! Six filler files keep the one importer under core's 30% whole-language
//! fallback, which would link the import too.
//!
//! Controls: the linked half of `indexed_importers`' File arm deleted
//! (`./m.js` stays on `src/m.js`); the also-scope UNION dropped from
//! `file_rows::waiting_importers` or from `indexed_importers` (the fallback
//! import stays unlinked); core's own-path arm in `select_affected` removed
//! (the hub edit reindexes the language) or `round_trip` passing no waiting
//! importers (the `#x` importer links but keeps no binding).

#![cfg(unix)]

use crate::typescript_registry::Harness;

const FILLERS: [&str; 6] = ["src/n1.ts", "src/n2.ts", "src/n3.ts", "src/n4.ts", "src/n5.ts", "src/n6.ts"];

fn source(import: &str, mark: &str) -> String {
    format!("{import}export function {mark}() {{\n  return 1;\n}}\n")
}

/// The files whose indexed `Function` nodes include `mark`, sorted.
fn marked(mark: &str, harness: &Harness) -> Vec<String> {
    harness.conn.with(|c| {
        let mut statement = c
            .prepare("SELECT DISTINCT filePath FROM nodes WHERE name = ?1 AND kind = 'Function' ORDER BY 1")
            .unwrap();
        statement
            .query_map([mark], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    })
}

/// Indexes the fillers, `extra` and `src/a.ts` (written with `import`), one
/// route each, then rewrites every one of them to `mark_v2` unrouted.
fn indexed(import: &str, extra: &[&str]) -> Harness {
    let harness = Harness::new();
    let mut files: Vec<(&str, &str)> = FILLERS.iter().map(|path| (*path, "")).collect();
    files.extend(extra.iter().map(|path| (*path, "")));
    files.push(("src/a.ts", import));
    for (path, import) in &files {
        harness.write(path, &source(import, "mark_v1"));
        harness.route(path);
    }
    assert_eq!(marked("mark_v1", &harness).len(), files.len(), "every file indexed");
    for (path, import) in &files {
        harness.write(path, &source(import, "mark_v2"));
    }
    harness
}

/// Like [`indexed`] over the fillers and `files` (`(path, import)`), with
/// real `configs` (tsconfig.json, package.json text) that are never routed.
/// Configs and files are all written before the first route, so the model
/// the plugin loads then holds the configs and the directories they sit in
/// (a package.json is read only in a directory holding a file).
fn indexed_with_configs(configs: &[(&str, &str)], files: &[(&str, &str)]) -> Harness {
    let harness = Harness::new();
    for (path, contents) in configs {
        harness.write(path, contents);
    }
    let files: Vec<(&str, &str)> =
        FILLERS.iter().map(|path| (*path, "")).chain(files.iter().copied()).collect();
    for (path, import) in &files {
        harness.write(path, &source(import, "mark_v1"));
    }
    for (path, _) in &files {
        harness.route(path);
    }
    assert_eq!(marked("mark_v1", &harness).len(), files.len(), "every file indexed");
    for (path, import) in &files {
        harness.write(path, &source(import, "mark_v2"));
    }
    harness
}

/// Creates `path` and routes it, as the watcher does a created file.
fn create(harness: &Harness, path: &str) {
    harness.write(path, "export const created = 1;\n");
    harness.route(path);
}

fn assert_only_the_importer_re_extracted(harness: &Harness) {
    assert_eq!(
        marked("mark_v2", harness),
        vec!["src/a.ts".to_string()],
        "only src/a.ts was re-extracted: no whole-language reindex"
    );
}

/// `./m.js` names `src/m.ts` before `src/m.js` (TS's ESM rule), so an import
/// linked to `src/m.js` moves to `src/m.ts` once it is created.
#[test]
fn a_js_import_linked_to_the_js_file_moves_to_a_created_ts_file() {
    let harness = indexed("import { mark_v1 } from \"./m.js\";\n", &["src/m.js"]);
    assert_eq!(harness.imports("src/a.ts").0, vec!["src/m.js:m.js".to_string()], "linked to src/m.js");

    create(&harness, "src/m.ts");

    assert_eq!(harness.imports("src/a.ts"), (vec!["src/m.ts:m.ts".to_string()], Vec::new()));
    // src/m.js was rewritten too and is not an importer: left alone.
    assert_only_the_importer_re_extracted(&harness);
}

/// Deletes `path` from disk and routes it, as the watcher does a deleted
/// file.
fn delete(harness: &Harness, path: &str) {
    std::fs::remove_file(harness.root().join(path)).unwrap();
    harness.route(path);
}

/// `IMPORTS` and `CALLS` edges whose target node does not exist.
fn dangling(harness: &Harness) -> i64 {
    harness.conn.with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM edges e LEFT JOIN nodes t ON t.id = e.toId \
             WHERE e.kind IN ('IMPORTS', 'CALLS') AND t.id IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap()
    })
}

/// Files owed a re-extract (`reextract_owed_files`), sorted.
fn owed(harness: &Harness) -> Vec<String> {
    let owed = harness.conn.with(g_mesh::testkit::storage::schema::owed_reextracts).unwrap();
    owed.into_iter().flat_map(|(_, _, files)| files).collect()
}

/// `(target file:name, resolved, linkedFrom is set)` of each `CALLS` edge
/// out of `file`, sorted.
fn calls_of(harness: &Harness, file: &str) -> Vec<(String, bool, bool)> {
    harness.conn.with(|c| {
        let mut statement = c
            .prepare(
                "SELECT t.filePath || ':' || t.name, e.resolved, e.linkedFrom IS NOT NULL FROM edges e \
                 JOIN nodes f ON f.id = e.fromId JOIN nodes t ON t.id = e.toId \
                 WHERE e.kind = 'CALLS' AND f.filePath = ?1 ORDER BY 1",
            )
            .unwrap();
        statement
            .query_map([file], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    })
}

/// `src/a.ts` calls `f` imported from `./b`, which re-exports it from
/// `./m`. Deleting `src/m.ts` re-extracts `src/b.ts` only, and `src/a.ts`'s
/// call, linked onto `src/m.ts`'s `f`, goes back onto its unresolved
/// placeholder in `src/a.ts`; re-creating `src/m.ts` links it again.
#[test]
fn a_call_through_a_re_export_of_a_deleted_file_goes_back_onto_its_placeholder() {
    let harness = Harness::new();
    let mut files: Vec<(&str, &str)> =
        FILLERS.iter().map(|path| (*path, "export const filler = 1;\n")).collect();
    let m = "export function f() {\n  return 1;\n}\n";
    files.extend([
        ("src/m.ts", m),
        ("src/b.ts", "export { f } from \"./m\";\n"),
        ("src/a.ts", "import { f } from \"./b\";\nexport function g() {\n  return f();\n}\n"),
    ]);
    for (path, contents) in &files {
        harness.write(path, contents);
        harness.route(path);
    }
    let linked = vec![("src/m.ts:f".to_string(), true, true)];
    assert_eq!(calls_of(&harness, "src/a.ts"), linked, "linked through the re-export");

    delete(&harness, "src/m.ts");

    let calls = calls_of(&harness, "src/a.ts");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(
        calls[0].0.starts_with("src/a.ts:") && !calls[0].1 && !calls[0].2,
        "on its placeholder: {calls:?}"
    );
    assert_eq!(dangling(&harness), 0);
    assert!(owed(&harness).is_empty(), "{:?}", owed(&harness));

    harness.write("src/m.ts", m);
    harness.route("src/m.ts");

    assert_eq!(calls_of(&harness, "src/a.ts"), linked, "linked again");
    assert_eq!(dangling(&harness), 0);
}

// -------------------------------------------------------------------------
// an alias, package or `#` import that waits at its first base
// -------------------------------------------------------------------------

const IMPORT_CREATED: &str = "import { created } from ";

/// `src/a.ts` waits on `specifier`; its source on disk calls the import, so
/// only a re-extract after the create records the call's binding.
fn waiting_importer(configs: &[(&str, &str)], extra: &[(&str, &str)], specifier: &str) -> Harness {
    let import = format!("{IMPORT_CREATED}\"{specifier}\";\n");
    let mut files: Vec<(&str, &str)> = extra.to_vec();
    files.push(("src/a.ts", &import));
    let harness = indexed_with_configs(configs, &files);
    assert!(harness.imports("src/a.ts").0.is_empty(), "{specifier} waits unlinked");
    harness.write("src/a.ts", &format!("{import}export function mark_v2() {{\n  return created();\n}}\n"));
    harness
}

/// Creates `path` exporting the function `created`, as the watcher does.
fn create_function(harness: &Harness, path: &str) {
    harness.write(path, "export function created() {\n  return 1;\n}\n");
    harness.route(path);
}

/// `src/a.ts` links to `target`, only it was re-extracted, and its call of
/// the imported function is bound to `target`'s `created`.
fn assert_linked_with_bindings(harness: &Harness, target: &str) {
    assert_eq!(harness.imports("src/a.ts"), (vec![format!("{target}:{}", file_name(target))], Vec::new()));
    assert_only_the_importer_re_extracted(harness);
    let calls = calls_of(harness, "src/a.ts");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].0, format!("{target}:created"), "{calls:?}");
    assert!(calls[0].1, "the call is resolved: {calls:?}");
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap()
}

const SRC_ALIAS: (&str, &str) =
    ("tsconfig.json", r#"{"compilerOptions":{"baseUrl":".","paths":{"@/*":["src/*","generated/*"]}}}"#);

/// A `#` key whose target is the created file: the address equals the path,
/// which core links by itself, so the importer is re-extracted for its
/// bindings by the waiting set read before the link.
#[test]
fn creating_the_target_of_a_waiting_hash_import_links_it_with_its_bindings() {
    let harness = waiting_importer(
        &[("package.json", r##"{"name":"root","imports":{"#x":"./src/x.ts"}}"##)],
        &[],
        "#x",
    );

    create_function(&harness, "src/x.ts");

    assert_linked_with_bindings(&harness, "src/x.ts");
}

/// After a plugin restart the first edit of a hub that more than 30% of the
/// files import through an alias re-extracts the hub only: nobody waited at
/// it, so the own-path key selects nothing and the language is not reindexed.
#[test]
fn the_first_edit_of_a_hub_after_a_plugin_restart_reindexes_nothing() {
    let importers: Vec<String> = (0..5).map(|i| format!("src/user{i}.ts")).collect();
    let mut files: Vec<(&str, &str)> = vec![("src/hub.ts", "")];
    files.extend(importers.iter().map(|path| (path.as_str(), "import { mark_v1 } from \"@/hub\";\n")));
    let harness = indexed_with_configs(&[SRC_ALIAS], &files);
    for importer in &importers {
        assert_eq!(harness.imports(importer).0, vec!["src/hub.ts:hub.ts".to_string()], "{importer}");
    }

    harness.registry.sleep_all_now("restart");
    harness.write("src/hub.ts", &source("", "mark_v2"));
    harness.route("src/hub.ts");
    assert_eq!(harness.registry.replay_pending(&harness.conn), 1, "src/hub.ts replayed");

    assert_eq!(marked("mark_v2", &harness), vec!["src/hub.ts".to_string()], "no importer re-extracted");
    for importer in &importers {
        assert_eq!(
            harness.imports(importer).0,
            vec!["src/hub.ts:hub.ts".to_string()],
            "{importer} kept its link"
        );
    }
}

// -------------------------------------------------------------------------
// an import also waits at the static targets of its wildcard entry
// -------------------------------------------------------------------------

const ENV_FALLBACK: (&str, &str) = (
    "tsconfig.json",
    r#"{"compilerOptions":{"baseUrl":".","paths":{"@env/*":["generated/*","src/env.ts"]}}}"#,
);

/// `placeholder_also_scopes` rows as `(importer, scope)`, sorted.
fn also_scopes(harness: &Harness) -> Vec<(String, String)> {
    harness.conn.with(|c| {
        let mut statement = c
            .prepare(
                "SELECT n.filePath, a.scope FROM placeholder_also_scopes a \
                 JOIN nodes n ON n.id = a.nodeId ORDER BY 1, 2",
            )
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    })
}

/// `placeholder_also_scopes` rows whose node is gone.
fn orphan_also_scopes(harness: &Harness) -> i64 {
    harness.conn.with(|c| {
        c.query_row(
            "SELECT COUNT(*) FROM placeholder_also_scopes WHERE nodeId NOT IN (SELECT id FROM nodes)",
            [],
            |row| row.get(0),
        )
        .unwrap()
    })
}

fn pair(importer: &str, scope: &str) -> (String, String) {
    (importer.to_string(), scope.to_string())
}

/// `@env/a` under `["generated/*", "src/env.ts"]`
/// waits at `generated/a` and also at `src/env.ts`; creating `src/env.ts`
/// re-extracts only its importer (no whole-language reindex), which links
/// it there with its binding, and the dropped placeholder leaves no
/// extra-scope row behind.
///
/// Controls: `miss_address` returns no `also`; the also-scope UNION dropped
/// from `file_rows::waiting_importers` (the import stays unlinked).
#[test]
fn creating_the_static_fallback_of_a_wildcard_alias_links_a_waiting_import() {
    let harness = waiting_importer(&[ENV_FALLBACK], &[], "@env/a");
    assert_eq!(also_scopes(&harness), vec![pair("src/a.ts", "src/env.ts")], "stored with its extra scope");

    create_function(&harness, "src/env.ts");

    assert_linked_with_bindings(&harness, "src/env.ts");
    assert!(also_scopes(&harness).is_empty(), "{:?}", also_scopes(&harness));
    assert_eq!(orphan_also_scopes(&harness), 0);
}

/// A static target written without extension, `src/env`, never equals the
/// created path: the key `src/env` goes through `indexed_importers`, which
/// finds the import by its extra scope.
///
/// Control: the also-scope UNION dropped from `indexed_importers`.
#[test]
fn creating_the_file_of_an_extensionless_static_fallback_links_a_waiting_import() {
    let harness = waiting_importer(
        &[(
            "tsconfig.json",
            r#"{"compilerOptions":{"baseUrl":".","paths":{"@env/*":["generated/*","src/env"]}}}"#,
        )],
        &[],
        "@env/a",
    );
    assert_eq!(also_scopes(&harness), vec![pair("src/a.ts", "src/env")]);

    create_function(&harness, "src/env.ts");

    assert_linked_with_bindings(&harness, "src/env.ts");
}

/// Deleting the linked static fallback puts the import back to waiting, with
/// its extra scope stored once more and no orphan row, and re-creating it
/// links it again; deleting the importer then takes its rows with it.
#[test]
fn a_deleted_static_fallback_leaves_the_import_waiting_there_again() {
    let harness = waiting_importer(&[ENV_FALLBACK], &[], "@env/a");
    create_function(&harness, "src/env.ts");
    assert_eq!(harness.imports("src/a.ts").0, vec!["src/env.ts:env.ts".to_string()]);

    delete(&harness, "src/env.ts");

    assert!(harness.imports("src/a.ts").0.is_empty(), "@env/a waits again");
    assert_eq!(also_scopes(&harness), vec![pair("src/a.ts", "src/env.ts")]);
    assert_eq!((orphan_also_scopes(&harness), dangling(&harness)), (0, 0));

    create_function(&harness, "src/env.ts");
    assert_eq!(harness.imports("src/a.ts").0, vec!["src/env.ts:env.ts".to_string()]);
    assert!(also_scopes(&harness).is_empty());

    delete(&harness, "src/env.ts");
    delete(&harness, "src/a.ts");
    assert!(also_scopes(&harness).is_empty(), "{:?}", also_scopes(&harness));
    assert_eq!((orphan_also_scopes(&harness), dangling(&harness)), (0, 0));
}
