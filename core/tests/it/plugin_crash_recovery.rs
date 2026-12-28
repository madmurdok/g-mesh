//! Coverage for task 39: an *unexpected* plugin process exit (a panic, an
//! OOM kill) must not leave indexing silently broken. Distinct from a
//! deliberate idle sleep (task 38's territory, a cooperative shutdown the
//! daemon itself decides on), this exercises the daemon finding its plugin
//! gone the hard way - mid request - and recovering from it on its own.
//!
//! Exercises `daemon::plugin_host::process::PluginProcess` directly (the fake
//! plugin, extracting the toy language) rather than the full daemon binary + filesystem watcher: the acceptance
//! criterion only cares that "a request that needs [the plugin]" recovers
//! transparently, and driving `apply_file_change` calls directly is a
//! deterministic way to control exactly when the crash happens relative to
//! those requests, without racing a real `notify` filesystem watcher.

use crate::common;

use std::fs;

use g_mesh::testkit::plugin_manifest::read_manifest;

use g_mesh::testkit::daemon::is_process_alive;
use g_mesh::testkit::daemon::PluginProcess;
use g_mesh::testkit::embedding::EmbeddingPipeline;
use g_mesh::testkit::storage::index_store::IndexStore;
use g_mesh::testkit::storage::schema;
use rusqlite::Connection;

fn setup_conn() -> IndexStore {
    let conn = Connection::open_in_memory().expect("failed to open an in-memory index");
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    schema::apply(&conn).expect("failed to apply the schema");
    IndexStore::new(conn)
}

fn node_named(conn: &IndexStore, name: &str) -> i64 {
    conn.lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM nodes WHERE name = ?1", [name], |row| row.get(0))
        .unwrap()
}

/// Kills `pid` the way an OOM-killer or a crash would - not through
/// `daemon::stop` or any cooperative shutdown path.
///
/// Deliberately does not wait around for `is_process_alive(pid)` to go
/// false afterwards: a killed process a caller hasn't reaped yet is a
/// zombie, and a zombie still satisfies `kill(pid, 0)` (the check
/// `is_process_alive` makes) - it only disappears from that check once
/// something calls `waitpid` on it, which here is `PluginProcess`'s own
/// `try_wait`-based crash detection inside the very call this test makes
/// next. Waiting on `is_process_alive` here would just hang until this
/// test's own timeout. SIGKILL closes the target's stdin pipe on delivery,
/// well before this function returns, so the next request already exercises
/// the real crash path without any extra synchronization.
fn kill_out_of_band(pid: u32) {
    // `force_stop` is `SIGKILL` on Unix and `TerminateProcess` on Windows -
    // the same "no chance to clean up, no chance to be ignored" this test
    // needs, on either platform.
    let _ = g_mesh::testkit::process::force_stop(pid);
}

#[test]
fn a_killed_plugin_process_is_transparently_relaunched_and_its_pending_queue_replayed() {
    let project = tempfile::tempdir().expect("failed to create a temp project root");
    let root = project.path();

    fs::write(root.join("alpha.fk"), "fn alpha\n").expect("failed to write alpha.fk");
    fs::write(root.join("beta.fk"), "fn beta\n").expect("failed to write beta.fk");

    let plugins = common::FakePlugins::new();
    let plugin_dir = plugins.toy("fake", ".fk");
    let manifest = read_manifest(&plugin_dir).expect("the fake plugin's manifest must load");
    let plugin = PluginProcess::spawn(root, &manifest, root.join("plugin.pid"))
        .expect("failed to spawn the fake plugin");
    let conn = setup_conn();

    // Establish the happy path first, so a failure below can only be about
    // crash recovery, not about the plugin bridge in general.
    plugin
        .apply_file_change(&conn, "alpha.fk", &EmbeddingPipeline::disabled(), false)
        .expect("the first, uneventful file change must apply cleanly");
    assert_eq!(node_named(&conn, "alpha"), 1, "alpha.fk's diff must be committed before anything is killed");

    let original_pid = plugin.pid();
    kill_out_of_band(original_pid);

    // The next request that needs the plugin - here, the next file change -
    // must recover on its own: a fresh process spawned, and the change
    // (which is exactly what was left in the pending queue when the old
    // process died) replayed against it.
    plugin
        .apply_file_change(&conn, "beta.fk", &EmbeddingPipeline::disabled(), false)
        .expect("apply_file_change must transparently recover from a plugin killed out-of-band");

    assert_eq!(
        node_named(&conn, "beta"),
        1,
        "the file change that was pending when the plugin died must still end up committed"
    );

    let relaunched_pid = plugin.pid();
    assert_ne!(relaunched_pid, original_pid, "a fresh plugin process must have been spawned");
    assert!(is_process_alive(relaunched_pid), "the freshly spawned plugin process must be alive");

    // The daemon must keep working normally afterwards, not just survive one
    // more call - a third, ordinary change against the recovered process.
    fs::write(root.join("gamma.fk"), "fn gamma\n").expect("failed to write gamma.fk");
    plugin
        .apply_file_change(&conn, "gamma.fk", &EmbeddingPipeline::disabled(), false)
        .expect("the recovered plugin process must keep serving ordinary requests");
    assert_eq!(node_named(&conn, "gamma"), 1);
}
