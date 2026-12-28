//! A deleted file's importers are re-extracted by core itself, from the
//! imports linked to the file before its rows go, through a toy-language fake
//! plugin (`.fk`, `import FILE` resolving on the plugin's file set): deleting
//! an import's only target leaves it unresolved, exactly as a fresh extract
//! without the target stores it, by a re-extract of only its importer; an
//! importer deleted in the same batch as its target is left to its own
//! delete, which then re-extracts that importer's own importers. No
//! `IMPORTS` or `CALLS` edge is left pointing at a deleted node.
//!
//! How a re-extract is seen: after the index is built every file is
//! rewritten on disk to declare `mark_v2` instead of `mark_v1`, and none of
//! those edits is routed. A re-extracted (or reindexed) file shows `mark_v2`.
//! Six filler files keep the one importer under core's 30% whole-language
//! fallback, which would link the import too.
//!
//! The cases whose subject is a TypeScript specifier (extension and index
//! candidates, aliases, packages, `#` keys) are in
//! `created_file_links_typescript`.

#![cfg(unix)]

use crate::typescript_registry::Harness;

const LANGUAGE: &str = "fake";
const EXTENSION: &str = ".fk";

const FILLERS: [&str; 6] = ["src/n1.fk", "src/n2.fk", "src/n3.fk", "src/n4.fk", "src/n5.fk", "src/n6.fk"];

fn source(import: &str, mark: &str) -> String {
    format!("{import}fn {mark}\n")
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

/// Indexes the fillers, `extra` and `src/a.fk` (written with `import`), one
/// route each, then rewrites every one of them to `mark_v2` unrouted.
fn indexed(import: &str, extra: &[&str]) -> Harness {
    let harness = Harness::with_toy_plugin(LANGUAGE, EXTENSION);
    let mut files: Vec<(&str, &str)> = FILLERS.iter().map(|path| (*path, "")).collect();
    files.extend(extra.iter().map(|path| (*path, "")));
    files.push(("src/a.fk", import));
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

fn assert_only_the_importer_re_extracted(harness: &Harness) {
    assert_eq!(
        marked("mark_v2", harness),
        vec!["src/a.fk".to_string()],
        "only src/a.fk was re-extracted: no whole-language reindex"
    );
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

const IMPORT_M: &str = "import src/m.fk\n";

/// Deleting the only candidate leaves `src/m.fk` unresolved and listed, exactly
/// as a fresh extract with `src/m.fk` absent stores it.
#[test]
fn deleting_the_only_candidate_leaves_the_import_unresolved_as_a_fresh_extract_does() {
    let harness = indexed(IMPORT_M, &["src/m.fk"]);
    assert_eq!(harness.imports("src/a.fk").0, vec!["src/m.fk:m.fk".to_string()], "linked to src/m.fk");

    delete(&harness, "src/m.fk");

    let (resolved, unresolved) = harness.imports("src/a.fk");
    assert!(resolved.is_empty(), "{resolved:?}");
    assert_eq!(unresolved.len(), 1, "src/m.fk listed as unresolved: {unresolved:?}");
    assert_eq!((resolved, unresolved), indexed(IMPORT_M, &[]).imports("src/a.fk"), "as a fresh extract");
    assert_only_the_importer_re_extracted(&harness);
    assert_eq!(dangling(&harness), 0);
    assert!(owed(&harness).is_empty(), "{:?}", owed(&harness));
}

/// `src/m.fk` and its importer `src/a.fk` deleted in one batch, `src/b.fk`
/// importing `src/a.fk`: routing `src/m.fk` does not re-extract the gone
/// `src/a.fk` (its rows stay for its own delete, nothing is left owed);
/// routing `src/a.fk` then re-extracts `src/b.fk`, whose `src/a.fk` is left
/// unresolved.
#[test]
fn a_deleted_importer_is_left_to_its_own_delete() {
    let harness = indexed(IMPORT_M, &["src/m.fk"]);
    let import_a = "import src/a.fk\n";
    harness.write("src/b.fk", &source(import_a, "mark_v1"));
    harness.route("src/b.fk");
    harness.write("src/b.fk", &source(import_a, "mark_v2"));
    assert_eq!(harness.imports("src/b.fk").0, vec!["src/a.fk:a.fk".to_string()], "linked to src/a.fk");
    std::fs::remove_file(harness.root().join("src/m.fk")).unwrap();
    std::fs::remove_file(harness.root().join("src/a.fk")).unwrap();

    harness.route("src/m.fk");

    assert!(marked("mark_v1", &harness).contains(&"src/a.fk".to_string()), "src/a.fk keeps its rows");
    assert!(owed(&harness).is_empty(), "{:?}", owed(&harness));

    harness.route("src/a.fk");

    assert!(!marked("mark_v1", &harness).contains(&"src/a.fk".to_string()), "src/a.fk is retired");
    assert_eq!(marked("mark_v2", &harness), vec!["src/b.fk".to_string()], "only src/b.fk re-extracted");
    let (resolved, unresolved) = harness.imports("src/b.fk");
    assert!(resolved.is_empty() && unresolved.len() == 1, "src/a.fk unresolved: {resolved:?} {unresolved:?}");
    assert_eq!(dangling(&harness), 0);
    assert!(owed(&harness).is_empty(), "{:?}", owed(&harness));
}
