//! A watcher batch that creates an importer and its target together, routed
//! importer first, still resolves the import, through a toy-language fake
//! plugin (docs/adr/0026-batch-created-files-notification.md).
//!
//! The plugin resolves an import against the set of files its project model
//! holds, loaded once at spawn. A file created afterwards enters the set only
//! through a presence update, so the importer resolves only if the plugin
//! heard of the target before extracting the importer. Core guarantees no
//! order among one batch's creations (the debouncer drains a hash map), so
//! the test fixes the worst one, importer first, and drives the registry as
//! the watcher loop does: announce the batch's created paths, then route
//! each.
//!
//! Control: `PluginRegistry::announce_created` sends no `filesCreated` ->
//! the import stays unresolved.

#![cfg(unix)]

use crate::typescript_registry::Harness;

#[test]
fn an_importer_created_with_its_target_and_routed_first_resolves_the_import() {
    let harness = Harness::with_toy_plugin("fake", ".fk");
    // The plugin must be running before the batch: a process spawned by the
    // batch would load both files from disk and resolve the import anyway.
    harness.write("seed.fk", "fn seed\n");
    harness.route("seed.fk");

    harness.write("b.fk", "fn target\n");
    harness.write("a.fk", "import b.fk\n\nfn value\n");
    let created = ["a.fk".to_string(), "b.fk".to_string()];
    harness.registry.announce_created(&harness.conn, &created);
    for file_path in &created {
        harness.route(file_path);
    }

    assert_eq!(
        harness.imports("a.fk"),
        (vec!["b.fk:b.fk".to_string()], Vec::new()),
        "a.fk's import of b.fk resolves to b.fk's file node, and nothing stays unresolved"
    );
}
