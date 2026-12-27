use super::*;
use rusqlite::Connection;

use crate::plugin_manifest::discover;
use crate::plugin_manifest::fingerprint::{
    fingerprint, fixture_indexer_version, plugins_digest, FINGERPRINT_UNAVAILABLE,
};
use crate::storage::schema::{self, CURRENT_INDEXER_VERSION};
use crate::test_plugin;

/// A registry over `languages`, each installed as a fake plugin claiming
/// one extension named after it (`python` -> `.python-src`), deliberately
/// unlike any extension a real plugin would claim.
///
/// Returns the tempdirs it built (the project root and the discovery
/// root) alongside the registry: dropping them would delete the plugin
/// directories the registry is about to spawn from.
fn registry_over(languages: &[&str]) -> (tempfile::TempDir, tempfile::TempDir, Vec<PathBuf>, PluginRegistry) {
    registry_over_inner(languages, false)
}

/// [`registry_over`], over plugins whose spawn does not finish until the
/// test opens their handshake gate - what every test about *while a spawn
/// is in flight* is built on, since that window is otherwise a few
/// unobservable milliseconds wide. See `test_plugin::install_gated`, and
/// note its warning: every one of those tests has to open the gate on
/// every path, or the thread it left spawning never joins.
fn registry_over_gated(
    languages: &[&str],
) -> (tempfile::TempDir, tempfile::TempDir, Vec<PathBuf>, PluginRegistry) {
    registry_over_inner(languages, true)
}

fn registry_over_inner(
    languages: &[&str],
    gated: bool,
) -> (tempfile::TempDir, tempfile::TempDir, Vec<PathBuf>, PluginRegistry) {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let plugins = tempfile::tempdir().expect("failed to create a plugin root");

    let dirs = languages
        .iter()
        .map(|language| {
            let extension = extension_for(language);
            let install = if gated { test_plugin::install_gated } else { test_plugin::install };
            install(plugins.path(), language, &[extension.as_str()])
        })
        .collect();

    let discovered = discover(&[plugins.path().to_path_buf()]).expect("the fixtures must discover cleanly");
    let state_dir = crate::paths::state_dir::project_dir(project.path())
        .expect("failed to resolve the fixture project's state directory");
    std::fs::create_dir_all(&state_dir).expect("failed to create the fixture state directory");
    let registry = PluginRegistry::new(
        project.path(),
        state_dir,
        discovered,
        None,
        None,
        Arc::new(EmbeddingPipeline::disabled()),
    );
    (project, plugins, dirs, registry)
}

fn extension_for(language: &str) -> String {
    format!(".{language}-src")
}

/// Discovery over `languages`, each installed as the same stub plugin
/// [`registry_over`] uses - what [`indexer_version`] takes, without the
/// registry it deliberately does not need. Returns the plugin root's
/// tempdir (dropping it would delete the very files being fingerprinted)
/// and each installed plugin's directory, so a test can edit one.
fn discovery_over(languages: &[&str]) -> (tempfile::TempDir, Vec<PathBuf>, DiscoveredPlugins) {
    let plugins = tempfile::tempdir().expect("failed to create a plugin root");
    let dirs = languages
        .iter()
        .map(|language| {
            let extension = extension_for(language);
            test_plugin::install(plugins.path(), language, &[extension.as_str()])
        })
        .collect();
    let discovered = discover(&[plugins.path().to_path_buf()]).expect("the fixtures must discover cleanly");
    (plugins, dirs, discovered)
}

/// Rewrites a plugin's build artifact with different bytes - a rebuild that
/// changed its extraction logic, which is the whole event
/// [`indexer_version`] exists to make visible.
fn rebuild_with_a_change(plugin_dir: &Path) {
    let path = test_plugin::build_artifact(plugin_dir);
    let mut source = fs::read_to_string(&path).expect("failed to read the stub plugin");
    source.push('\n');
    fs::write(&path, source).expect("failed to rewrite the stub plugin");
}

#[test]
fn the_generation_names_the_core_pipeline_and_a_digest_of_every_plugin() {
    let (_plugins, _dirs, discovered) = discovery_over(&["python", "go"]);

    let version = indexer_version(&discovered);
    let (core, plugins) = version.split_once('+').expect("both halves must be present");

    assert_eq!(core, CURRENT_INDEXER_VERSION);
    assert!(plugins.chars().all(|c| c.is_ascii_hexdigit()), "{plugins} must be hex");
    assert!(!plugins.is_empty(), "the plugin half must be a real digest");
    // Re-asked, it answers the same: nothing about this is derived from
    // the process asking.
    assert_eq!(indexer_version(&discovered), version);
}

/// The property the sort exists for, at the level a real install produces
/// it: the same two plugins, found by scanning their roots in either
/// order, are the same index generation. A daemon that hashed them in scan
/// order would wipe the index of a machine whose roots happened to be
/// listed the other way round.
#[test]
fn scanning_the_same_plugins_roots_in_either_order_is_the_same_generation() {
    let one_root = tempfile::tempdir().expect("failed to create a plugin root");
    let other_root = tempfile::tempdir().expect("failed to create a plugin root");
    test_plugin::install(one_root.path(), "python", &[".python-src"]);
    test_plugin::install(other_root.path(), "go", &[".go-src"]);
    let (one, other) = (one_root.path().to_path_buf(), other_root.path().to_path_buf());

    let forwards = discover(&[one.clone(), other.clone()]).unwrap();
    let backwards = discover(&[other, one]).unwrap();

    assert_eq!(forwards.manifests.len(), 2, "both roots must have contributed");
    assert_eq!(indexer_version(&backwards), indexer_version(&forwards));
}

/// The same property against the other source of order this could have
/// picked up: `HashMap`'s own iteration, which is seeded per map and so
/// genuinely differs between two maps holding the same entries. Enough
/// languages that two maps iterating in the same order by chance is not
/// what makes this pass.
#[test]
fn the_generation_does_not_depend_on_hash_map_iteration_order() {
    let languages = ["python", "go", "rust", "ruby", "elixir", "zig", "nim", "ocaml"];
    let (_plugins, _dirs, discovered) = discovery_over(&languages);

    let mut reversed = DiscoveredPlugins::default();
    for language in languages.iter().rev() {
        let manifest = discovered.manifests[*language].clone();
        for extension in &manifest.extensions {
            reversed.routing.insert(extension.clone(), language.to_string());
        }
        reversed.manifests.insert(language.to_string(), manifest);
    }

    assert_eq!(reversed.manifests, discovered.manifests, "the same set, differently built");
    assert_eq!(indexer_version(&reversed), indexer_version(&discovered));
}

/// Task 116's failure, once per language: whichever plugin was rebuilt,
/// the index it filled is no longer what today's pipeline would produce.
#[test]
fn rebuilding_either_languages_plugin_changes_the_generation() {
    let (_plugins, dirs, discovered) = discovery_over(&["python", "go"]);
    let (python, go) = (&dirs[0], &dirs[1]);

    let before = indexer_version(&discovered);

    rebuild_with_a_change(python);
    let after_python = indexer_version(&discovered);
    assert_ne!(after_python, before, "a rebuilt python plugin must move the generation");

    rebuild_with_a_change(go);
    let after_go = indexer_version(&discovered);
    assert_ne!(after_go, after_python, "and so must a rebuilt go plugin");
    assert_ne!(after_go, before);
}

/// The control that keeps the test above about content rather than about
/// mtime - a plugin's build system re-emitting identical bytes must not
/// cost every project on the machine a full re-walk.
#[test]
fn re_emitting_a_plugin_unchanged_leaves_the_generation_alone() {
    let (_plugins, dirs, discovered) = discovery_over(&["python", "go"]);
    let before = indexer_version(&discovered);

    let path = test_plugin::build_artifact(&dirs[0]);
    let source = fs::read(&path).unwrap();
    std::thread::sleep(Duration::from_millis(10));
    fs::write(&path, source).unwrap();

    assert_eq!(indexer_version(&discovered), before);
}

/// Installing (or removing) a plugin changes the generation, because it
/// changes what the index is a graph *of*: the languages an existing
/// index covers are exactly the ones that were installed when it was
/// filled. The languages that stayed put contribute the same thing
/// either way, which is what makes this a fact about the set and not
/// about one plugin having moved.
#[test]
fn adding_a_second_language_changes_the_generation_without_disturbing_the_first() {
    let (_one_root, _one_dirs, only_python) = discovery_over(&["python"]);
    let (_other_root, _other_dirs, both) = discovery_over(&["python", "go"]);
    let (_third_root, _third_dirs, python_again) = discovery_over(&["python"]);

    assert_ne!(indexer_version(&both), indexer_version(&only_python));
    // Two separate installs of the same one plugin agree - the digest is
    // over what the plugins *contain*, not over where they were found.
    assert_eq!(indexer_version(&python_again), indexer_version(&only_python));
}

/// A machine with no plugins at all still gets a well-formed generation
/// rather than an empty half or a panic - and it is not the generation of
/// a machine that has one.
#[test]
fn a_discovery_that_found_nothing_still_produces_a_well_formed_generation() {
    let empty = indexer_version(&DiscoveredPlugins::default());
    let (_plugins, _dirs, discovered) = discovery_over(&["python"]);

    let (core, plugins) = empty.split_once('+').expect("both halves must be present");
    assert_eq!(core, CURRENT_INDEXER_VERSION);
    assert!(plugins.chars().all(|c| c.is_ascii_hexdigit()), "{plugins} must be hex");
    assert_ne!(empty, indexer_version(&discovered));
}

/// The acceptance criterion this whole value exists to serve, driven
/// through the check that really consumes it: `ensure_current` keeps an
/// index whose generation still matches and throws one away whose
/// plugin-derived half has moved - now for *any* discovered plugin, not
/// just the bundled one.
#[test]
fn ensure_current_reindexes_when_any_one_plugins_build_changes() {
    let (_plugins, dirs, discovered) = discovery_over(&["python", "go"]);
    let conn = Connection::open_in_memory().unwrap();

    assert!(
        schema::ensure_current(&conn, &indexer_version(&discovered)).unwrap(),
        "a fresh index always owes a walk"
    );
    assert!(
        !schema::ensure_current(&conn, &indexer_version(&discovered)).unwrap(),
        "nothing has changed, so the index it just stamped must satisfy its own check"
    );

    // Only the *second* language's plugin is rebuilt - the one a
    // single-bundled-plugin generation string would have said nothing
    // about.
    rebuild_with_a_change(&dirs[1]);

    assert!(
        schema::ensure_current(&conn, &indexer_version(&discovered)).unwrap(),
        "a rebuilt plugin must cost the index it filled a full re-walk"
    );
    assert!(
        !schema::ensure_current(&conn, &indexer_version(&discovered)).unwrap(),
        "and the generation it re-stamped must be the rebuilt one"
    );
}

/// Against the real bundled plugin rather than a stub: the generation a
/// daemon on this machine would actually compute names a readable build,
/// not [`FINGERPRINT_UNAVAILABLE`] - discovery finds the
/// checkout's own plugin directories.
#[test]
fn the_real_bundled_plugin_root_produces_a_readable_generation() {
    let bundled_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins");
    let discovered = discover(&[bundled_root]).expect("the bundled root must discover cleanly");

    assert!(
        discovered.manifests.contains_key(crate::daemon::plugin_host::process::BUNDLED_LANGUAGE),
        "the bundled plugin must be among what was discovered"
    );
    for manifest in discovered.manifests.values() {
        assert_ne!(
            fingerprint(manifest),
            FINGERPRINT_UNAVAILABLE,
            "{} must be fingerprintable - `cargo test` builds it",
            manifest.language
        );
    }
    assert_eq!(
        indexer_version(&discovered),
        format!("{CURRENT_INDEXER_VERSION}+{}", plugins_digest(&discovered))
    );
}

/// Kills `pid` the way an OOM-killer would - the same out-of-band crash
/// `core/tests/it/plugin_crash_recovery.rs` stages, and deliberately not a
/// cooperative shutdown. `force_stop` is `SIGKILL` on Unix and
/// `TerminateProcess` on Windows, which is the same "no chance to clean
/// up" this asks for on both.
fn kill_out_of_band(pid: u32) {
    let _ = crate::process::force_stop(pid);
}

#[test]
fn routing_resolves_an_extension_to_its_language_and_ignores_case() {
    let (_project, _plugins, _dirs, registry) = registry_over(&["python"]);

    assert_eq!(registry.language_for("src/app.python-src"), Some("python"));
    assert_eq!(registry.language_for("src/App.PYTHON-SRC"), Some("python"));
    assert_eq!(registry.language_for("README.md"), None);
    assert_eq!(registry.language_for("Makefile"), None);
}

/// [`PluginRegistry::entry_points`]'s own test: built directly from
/// `PluginManifest` literals rather than [`registry_over`]'s fixture
/// plugins - `test_plugin`'s stub manifests never set
/// `[plugin.workspace] entry_points`, and this method's whole job is to
/// surface exactly that field. Proves the union-of-discovered-manifests
/// plumbing GM-273 wires `mcp::get_dependencies` through (see
/// `graph::queries::entry_point_rank_expr`'s doc comment for the other
/// end of it), at the layer that actually owns discovery's results.
#[test]
fn entry_points_unions_every_discovered_manifests_own_list_deduplicated() {
    use crate::plugin_manifest::{Capabilities, PluginManifest, WorkspaceConfig};

    let manifest = |language: &str, entry_points: &[&str]| PluginManifest {
        language: language.to_string(),
        protocol_version: 1,
        plugin_version: "0.0.0".to_string(),
        command: PathBuf::from("true"),
        args: Vec::new(),
        extensions: Vec::new(),
        fingerprint_ignore: Vec::new(),
        manifest_dir: PathBuf::from("/dev/null"),
        capabilities: Capabilities::default(),
        workspace: WorkspaceConfig {
            entry_points: entry_points.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        },
        non_symbol_queries: Default::default(),
        symbol_query_prefixes: Default::default(),
        reexports: Default::default(),
    };

    let mut discovered = DiscoveredPlugins::default();
    discovered.manifests.insert("typescript".to_string(), manifest("typescript", &["index"]));
    // Declares the same literal as "typescript" above, on purpose - the
    // half of this test that proves dedup, not just union.
    discovered.manifests.insert("also_index".to_string(), manifest("also_index", &["index"]));
    discovered.manifests.insert("rust".to_string(), manifest("rust", &["mod.rs", "main.rs", "lib.rs"]));

    let project = tempfile::tempdir().expect("failed to create a project root");
    let state_dir = crate::paths::state_dir::project_dir(project.path())
        .expect("failed to resolve the fixture project's state directory");
    fs::create_dir_all(&state_dir).expect("failed to create the fixture state directory");
    let registry = PluginRegistry::new(
        project.path(),
        state_dir,
        discovered,
        None,
        None,
        Arc::new(EmbeddingPipeline::disabled()),
    );

    assert_eq!(
        registry.entry_points(),
        vec!["index".to_string(), "lib.rs".to_string(), "main.rs".to_string(), "mod.rs".to_string()],
        "sorted, deduplicated union of every discovered manifest's own entry_points"
    );
}

/// The acceptance criterion for an unclaimed extension: skipped, not an
/// error, and nothing spawned for it.
#[test]
fn a_file_no_plugin_claims_is_skipped_without_spawning_anything() {
    let (_project, _plugins, dirs, registry) = registry_over(&["python"]);
    let conn = test_plugin::empty_index();

    registry.file_changed(&conn, "README.md".to_string());
    registry.file_changed(&conn, "docs/design.md".to_string());
    registry.file_changed(&conn, "Makefile".to_string());

    assert!(
        registry.supervisors.lock().unwrap().is_empty(),
        "a file nothing claims must not bring a plugin up"
    );
    assert!(test_plugin::spawns(&dirs[0]).is_empty(), "no plugin process may have been spawned");
}

/// ...and it is reported once, however many such files arrive. The
/// `Option` returned here is exactly what `file_changed` prints, so
/// counting `Some`s counts logged lines.
#[test]
fn an_unclaimed_extension_is_reported_once_however_many_files_share_it() {
    let (_project, _plugins, _dirs, registry) = registry_over(&["python"]);

    let first = registry.unroutable_notice("README.md");
    assert!(first.is_some(), "the first unclaimed file of its kind must be reported");
    assert!(first.unwrap().contains(".md"), "the message must name the extension");

    for i in 0..50 {
        assert_eq!(
            registry.unroutable_notice(&format!("docs/page-{i}.md")),
            None,
            "every later .md file must be silent"
        );
    }

    // A genuinely new extension is genuinely new information, and gets
    // its own single line.
    assert!(registry.unroutable_notice("notes.txt").is_some());
    assert_eq!(registry.unroutable_notice("other.txt"), None);

    // Extensionless files are one more kind, reported once as a group.
    assert!(registry.unroutable_notice("Makefile").is_some());
    assert_eq!(registry.unroutable_notice("Dockerfile"), None);
}

/// The lazy-spawn acceptance criterion, asserted on processes rather than
/// on return values: two files of one language produce exactly one plugin
/// process, and the same `Arc` both times.
#[test]
fn the_second_file_of_a_language_reuses_the_first_files_plugin() {
    let (_project, _plugins, dirs, registry) = registry_over(&["python"]);
    let conn = test_plugin::empty_index();
    let python = &dirs[0];

    registry.file_changed(&conn, "src/one.python-src".to_string());
    assert_eq!(test_plugin::spawns(python).len(), 1, "the first file must spawn the plugin");
    let pid = registry.get_or_spawn("python").unwrap().pid();

    registry.file_changed(&conn, "src/two.python-src".to_string());

    assert_eq!(
        test_plugin::spawns(python).len(),
        1,
        "a second file of the same language must not spawn a second process"
    );
    assert_eq!(registry.supervisors.lock().unwrap().len(), 1);
    assert_eq!(registry.get_or_spawn("python").unwrap().pid(), pid, "still the same process");

    // And the memoized supervisor is literally the same object, not an
    // equal-looking one.
    assert!(Arc::ptr_eq(
        &registry.get_or_spawn("python").unwrap(),
        &registry.get_or_spawn("python").unwrap()
    ));
}

/// Two languages get two independent supervisors, each running its own
/// manifest's plugin - the routing table decides which, not spawn order.
#[test]
fn each_language_gets_its_own_supervisor_and_its_own_process() {
    let (_project, _plugins, dirs, registry) = registry_over(&["python", "go"]);
    let conn = test_plugin::empty_index();
    let (python, go) = (&dirs[0], &dirs[1]);

    registry.file_changed(&conn, "app.python-src".to_string());
    registry.file_changed(&conn, "main.go-src".to_string());

    assert_eq!(test_plugin::spawns(python).len(), 1);
    assert_eq!(test_plugin::spawns(go).len(), 1);
    assert_eq!(registry.get_or_spawn("python").unwrap().language(), "python");
    assert_eq!(registry.get_or_spawn("go").unwrap().language(), "go");
    assert!(!Arc::ptr_eq(&registry.get_or_spawn("python").unwrap(), &registry.get_or_spawn("go").unwrap()));
}

/// The isolation guarantee this whole shape exists for: one language's
/// plugin dying (and being recovered) leaves every other language's
/// exactly where it was.
#[test]
fn a_crash_in_one_languages_plugin_leaves_another_languages_untouched() {
    let (_project, _plugins, dirs, registry) = registry_over(&["python", "go"]);
    let conn = test_plugin::empty_index();
    let (python_dir, go_dir) = (&dirs[0], &dirs[1]);

    registry.file_changed(&conn, "app.python-src".to_string());
    registry.file_changed(&conn, "main.go-src".to_string());

    let python = registry.get_or_spawn("python").unwrap();
    let go = registry.get_or_spawn("go").unwrap();
    let crashed_pid = python.pid().expect("the python plugin must be awake");
    let go_pid = go.pid().expect("the go plugin must be awake");

    kill_out_of_band(crashed_pid);
    // The next change to a python file is what finds the plugin gone:
    // `PluginProcess` relaunches and replays it, transparently.
    registry.file_changed(&conn, "app.python-src".to_string());

    let recovered_pid = python.pid().expect("the python plugin must have been relaunched");
    assert_ne!(recovered_pid, crashed_pid, "a fresh python process must have been spawned");
    assert_eq!(
        test_plugin::spawns(python_dir).len(),
        2,
        "exactly one relaunch: the original process and its replacement"
    );

    // The whole point: nothing about `go` moved. Same process, never
    // re-spawned, still its own supervisor, still serving.
    assert_eq!(go.pid(), Some(go_pid), "the go plugin must be the very same process");
    assert!(crate::daemon::is_process_alive(go_pid), "the go plugin must still be running");
    assert_eq!(
        test_plugin::spawns(go_dir).len(),
        1,
        "the go plugin must not have been re-spawned by another language's crash"
    );
    registry.file_changed(&conn, "other.go-src".to_string());
    assert_eq!(go.pid(), Some(go_pid), "and it must still be serving off that same process");
    assert_eq!(test_plugin::spawns(go_dir).len(), 1);
}

/// How long the task-164 tests below give a plugin *process* to appear
/// once something has asked for it. Only ever hit by a genuine failure, so
/// it is generous: a `node` start under a fully parallel `cargo test` has
/// been measured taking over a second on this machine, and none of these
/// tests is about how long that takes.
const SPAWN_DEADLINE: Duration = Duration::from_secs(20);

/// How long a test waits for a reader thread it expects straight back.
/// Reaching this means the reader is blocked on the in-progress spawn -
/// which nothing releases until the test itself does, further down - so it
/// is a failure signal, not a timing measurement.
const READER_DEADLINE: Duration = Duration::from_secs(10);

/// What the reader call itself is allowed to cost once it has been shown
/// to come back at all. Deliberately loose next to the map lookup it
/// really measures: [`READER_DEADLINE`] is what catches a reader that
/// waited on the spawn, and this only has to rule out a reader that
/// somehow waited on *most* of one without a loaded machine's scheduling
/// noise failing it by accident.
const READER_BUDGET: Duration = Duration::from_millis(500);

/// Whether `plugin_dir`'s plugin has been started `count` times, waiting
/// up to [`SPAWN_DEADLINE`] for it.
///
/// A `bool` rather than an assertion because the caller usually has a gate
/// to open before it is allowed to fail (see `test_plugin::install_gated`):
/// panicking here would leave a thread spawning forever and hang the test
/// instead of failing it.
///
/// The fixture plugin records its pid before it does anything else, so
/// against a gated plugin this returns *during* the spawn - the process
/// exists, `PluginProcess::spawn` is still blocked reading its handshake -
/// which is exactly the state the tests below need, entered by observation
/// rather than by sleeping a guessed amount.
fn spawned_within(plugin_dir: &Path, count: usize) -> bool {
    let deadline = std::time::Instant::now() + SPAWN_DEADLINE;
    while test_plugin::spawns(plugin_dir).len() < count {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    true
}

/// Task 164's headline acceptance criterion: a reader of the registry is
/// not blocked behind an in-progress spawn - not even the spawn of the
/// very language it is asking about.
///
/// `has_pending` is the call that made this matter (every MCP tool call
/// asks it, via `mcp::GMeshMcpServer::replay_queued_changes`), and
/// `active_supervisors` is what it and every other reader goes through.
/// Both are called from a thread of their own while the spawn is held
/// open, so "was it blocked" is answered by whether that thread comes back
/// at all rather than by how long anything took: before this fix they took
/// the same `Mutex` `get_or_spawn` held for the whole spawn, so the reader
/// could not return until the gate below was opened - which happens after
/// it is waited for.
#[test]
fn a_reader_is_not_held_up_by_an_in_progress_spawn() {
    let (_project, _plugins, dirs, registry) = registry_over_gated(&["python"]);
    let python = &dirs[0];

    let (in_flight, measured): (bool, Option<(usize, bool, Duration)>) = std::thread::scope(|scope| {
        scope.spawn(|| {
            registry.get_or_spawn("python").expect("the fixture plugin must start");
        });
        // The process is up and waiting on its gate: the spawn is in
        // flight, and stays that way until this test says otherwise.
        let in_flight = spawned_within(python, 1);

        let measured = in_flight.then(|| {
            let (reported, reports) = std::sync::mpsc::channel();
            let reader = &registry;
            scope.spawn(move || {
                let started = std::time::Instant::now();
                let active = reader.active_supervisors().len();
                let pending = reader.has_pending();
                let _ = reported.send((active, pending, started.elapsed()));
            });
            reports.recv_timeout(READER_DEADLINE).ok()
        });

        // Before anything is asserted, whatever happened above: a
        // spawning thread that is never let go never joins, and this
        // scope would hang instead of failing.
        test_plugin::open_handshake_gate(python);
        (in_flight, measured.flatten())
    });

    assert!(in_flight, "the plugin process never started, so no spawn was ever in flight");
    let (active, pending, elapsed) =
        measured.expect("a reader never came back while a spawn was in flight - it is blocked behind it");
    // Nothing is reported yet, which is what proves the reader really did
    // run inside the spawn rather than after it.
    assert_eq!(active, 0, "a language whose spawn has not finished is not an active supervisor yet");
    assert!(!pending, "a supervisor that does not exist yet has nothing queued");
    assert!(elapsed < READER_BUDGET, "a reader spent most of a spawn waiting: {elapsed:?}");

    // ...and once the spawn lands, the same readers see it, so skipping
    // the slot was a deferral and not a drop.
    assert_eq!(registry.active_supervisors().len(), 1);
    assert_eq!(test_plugin::spawns(python).len(), 1, "exactly one process, once");
}

/// Task 154's guarantee, kept: callers racing on the same unspawned
/// language produce exactly one process, and the same supervisor for
/// everyone. Asserted against a plugin whose spawn is held open until
/// every racer has had its chance at it, rather than one that comes up so
/// fast the race is over before it starts.
#[test]
fn racing_callers_for_one_language_still_spawn_exactly_one_process() {
    let (_project, _plugins, dirs, registry) = registry_over_gated(&["python"]);
    let python = &dirs[0];

    let supervisors: Vec<Arc<PluginSupervisor>> = std::thread::scope(|scope| {
        let racers: Vec<_> = (0..4).map(|_| scope.spawn(|| registry.get_or_spawn("python"))).collect();

        // One racer has reserved the slot and its process is up; the
        // others get a moment to reach the same call before that spawn is
        // allowed to finish. Any of them that got past the reservation
        // would start a second process, which the spawn log below counts -
        // the grace period makes the race real, it is not what makes the
        // assertion true.
        let in_flight = spawned_within(python, 1);
        std::thread::sleep(Duration::from_millis(20));
        test_plugin::open_handshake_gate(python);
        assert!(in_flight, "the plugin process never started");

        racers
            .into_iter()
            .map(|racer| racer.join().expect("no racer may panic").expect("the fixture plugin must start"))
            .collect()
    });

    assert_eq!(
        test_plugin::spawns(python).len(),
        1,
        "four callers racing on one language must not start four plugin processes"
    );
    assert_eq!(registry.supervisors.lock().unwrap().len(), 1);
    for supervisor in &supervisors {
        assert!(
            Arc::ptr_eq(supervisor, &supervisors[0]),
            "every racer must be handed the one supervisor that was actually spawned"
        );
    }
}

/// The other half of what the old whole-spawn lock cost: two *different*
/// languages could not start at the same time either.
///
/// Asserted on processes rather than on elapsed time, and so without a
/// timing assumption of any kind: both plugins have to be *running* while
/// neither handshake has been let through, which under a lock held across
/// the whole spawn is impossible by construction - whichever language got
/// there first would hold the map until its own gate opened, and the
/// second language's process could not even be launched.
#[test]
fn two_languages_spawn_at_the_same_time_rather_than_one_after_the_other() {
    let (_project, _plugins, dirs, registry) = registry_over_gated(&["python", "go"]);
    let (python, go) = (&dirs[0], &dirs[1]);

    let both_up = std::thread::scope(|scope| {
        scope.spawn(|| {
            registry.get_or_spawn("python").expect("the python fixture must start");
        });
        scope.spawn(|| {
            registry.get_or_spawn("go").expect("the go fixture must start");
        });

        let both_up = spawned_within(python, 1) && spawned_within(go, 1);
        test_plugin::open_handshake_gate(python);
        test_plugin::open_handshake_gate(go);
        both_up
    });

    assert!(
        both_up,
        "one language's process never started while the other's spawn was in flight - \
         the two spawns were serialized"
    );
    assert_eq!(registry.active_supervisors().len(), 2);
}

/// A spawn that fails still memoizes nothing - the criterion the old
/// implementation met by never inserting anything, and this one has to
/// meet by removing the reservation it did insert. The callers that were
/// waiting on it are answered with its failure rather than each repeating
/// it, and the language is spawnable again the moment its plugin works.
#[test]
fn a_failed_spawn_memoizes_nothing_and_answers_everyone_waiting_on_it() {
    let (_project, plugins, dirs, registry) = registry_over(&["python"]);
    // A plugin whose runtime is broken: it stays up long enough for the
    // other callers to pile in behind it, then exits without ever sending
    // a handshake, which is what `PluginProcess::spawn` fails on.
    test_plugin::never_handshake(&dirs[0], 200);

    let failures: Vec<String> = std::thread::scope(|scope| {
        let racers: Vec<_> = (0..3)
            .map(|_| {
                scope.spawn(|| match registry.get_or_spawn("python") {
                    Ok(_) => panic!("a plugin that never handshakes must not start"),
                    Err(err) => format!("{err:#}"),
                })
            })
            .collect();
        racers.into_iter().map(|racer| racer.join().expect("no racer may panic")).collect()
    });

    assert_eq!(failures.len(), 3);
    for failure in &failures {
        assert!(failure.contains("python"), "the failure must name the language: {failure}");
    }
    assert!(
        registry.supervisors.lock().unwrap().is_empty(),
        "a failed spawn - reservation and all - must leave the map exactly as it found it"
    );

    // Nothing is wedged: the next caller after the plugin is fixed gets a
    // real supervisor, which a leftover reservation would have made
    // impossible (it would wait forever on a spawn that already ended).
    test_plugin::install(plugins.path(), "python", &[extension_for("python").as_str()]);
    let supervisor = registry.get_or_spawn("python").expect("the repaired plugin must start");
    assert_eq!(supervisor.language(), "python");
    assert_eq!(registry.active_supervisors().len(), 1);
}

#[test]
fn a_language_nothing_was_discovered_for_is_an_error_naming_what_was() {
    let (_project, _plugins, _dirs, registry) = registry_over(&["python"]);

    let message = match registry.get_or_spawn("rust") {
        Ok(_) => panic!("a language nothing was discovered for must not spawn anything"),
        Err(err) => format!("{err:#}"),
    };
    assert!(message.contains("rust"), "{message}");
    assert!(message.contains("python"), "{message}");
    assert!(registry.supervisors.lock().unwrap().is_empty(), "nothing may be memoized");
}

#[test]
fn each_language_records_its_pid_in_a_file_of_its_own() {
    let (_project, _plugins, _dirs, registry) = registry_over(&["python", "go"]);

    let python = registry.pid_file_for("python");
    let go = registry.pid_file_for("go");
    assert_ne!(python, go);
    assert_eq!(python.file_name().unwrap().to_str().unwrap(), "plugin-python.pid");
    assert_eq!(python.parent(), go.parent(), "both live in the project's state directory");
}

#[test]
fn an_empty_discovery_result_routes_nothing_and_starts_nothing() {
    let (_project, _plugins, _dirs, registry) = registry_over(&[]);
    let conn = test_plugin::empty_index();

    assert_eq!(registry.language_for("app.py"), None);
    registry.file_changed(&conn, "app.py".to_string());
    assert!(registry.supervisors.lock().unwrap().is_empty());
}

// -----------------------------------------------------------------
// GM-272: workspace-file routing (`workspace_language_matches`,
// `under_excluded_dir`, `route_settled_path`). The end-to-end "a
// matched language actually gets reindexed" acceptance test lives in
// `daemon::workspace_reindex`'s own test module, alongside the rest of
// the reindex machinery it exercises - what belongs here is the pure
// routing *decision*: which language(s) a settled path matches, and
// whether `exclude_dirs` rules a match out, both answerable with no
// plugin process involved at all.
// -----------------------------------------------------------------

#[test]
fn file_name_of_returns_the_final_path_segment() {
    assert_eq!(file_name_of("go.mod"), "go.mod");
    assert_eq!(file_name_of("a/b/go.mod"), "go.mod");
    assert_eq!(file_name_of(""), "");
}

#[test]
fn under_excluded_dir_matches_a_whole_segment_at_any_depth_never_a_prefix() {
    let excluded = vec!["vendor".to_string()];

    assert!(under_excluded_dir("vendor/build.alpha", &excluded), "a leading segment must match");
    assert!(
        under_excluded_dir("pkg/vendor/deep/build.alpha", &excluded),
        "a segment at any depth must match, not only a leading one"
    );
    assert!(
        !under_excluded_dir("vendored-tools/build.alpha", &excluded),
        "a segment that merely starts with the excluded name is not a match - \
         no prefix matching"
    );
    assert!(
        !under_excluded_dir("build.alpha", &excluded),
        "the file name itself is never checked as a directory segment"
    );
    assert!(
        !under_excluded_dir("src/vendor.go", &excluded),
        "the excluded name appearing only in the file name, not as a directory, is not a match"
    );
}

#[test]
fn under_excluded_dir_is_false_with_no_exclude_dirs_configured() {
    assert!(!under_excluded_dir("vendor/build.alpha", &[]));
}

/// A registry over one fake language installed with `[plugin.workspace]
/// watch_files`/`exclude_dirs`, via [`test_plugin::install_with_workspace`],
/// the workspace-routing analog of [`registry_over`], which only ever
/// installs bare extension-claiming fixtures.
fn registry_over_workspace(
    language: &str,
    extension: &str,
    watch_files: &[&str],
    exclude_dirs: &[&str],
) -> (tempfile::TempDir, tempfile::TempDir, PathBuf, PluginRegistry) {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let plugins = tempfile::tempdir().expect("failed to create a plugin root");

    let dir = test_plugin::install_with_workspace(
        plugins.path(),
        language,
        &[extension],
        watch_files,
        exclude_dirs,
    );

    let discovered = discover(&[plugins.path().to_path_buf()]).expect("the fixture must discover cleanly");
    let state_dir = crate::paths::state_dir::project_dir(project.path())
        .expect("failed to resolve the fixture project's state directory");
    std::fs::create_dir_all(&state_dir).expect("failed to create the fixture state directory");
    let registry = PluginRegistry::new(
        project.path(),
        state_dir,
        discovered,
        None,
        None,
        Arc::new(EmbeddingPipeline::disabled()),
    );
    (project, plugins, dir, registry)
}

#[test]
fn workspace_language_matches_an_exact_watched_file_name_in_any_directory() {
    let (_project, _plugins, _dir, registry) =
        registry_over_workspace("alpha", ".alpha-src", &["go.mod"], &[]);

    assert_eq!(registry.workspace_language_matches("go.mod"), vec!["alpha".to_string()]);
    assert_eq!(
        registry.workspace_language_matches("nested/dir/go.mod"),
        vec!["alpha".to_string()],
        "watch_files matches by file name alone, any directory"
    );
    assert!(registry.workspace_language_matches("go.sum").is_empty(), "a different file name must not match");
}

/// This task's own glob-matching acceptance criterion (e.g. `*.csproj`
/// from the architecture doc's paper stress test), reproduced with a
/// fixture extension so it exercises the exact same `Glob` compilation
/// path a real `*.csproj` pattern would.
#[test]
fn workspace_language_matches_a_glob_pattern() {
    let (_project, _plugins, _dir, registry) =
        registry_over_workspace("csharp", ".cs-src", &["*.csproj"], &[]);

    assert_eq!(registry.workspace_language_matches("MyProject.csproj"), vec!["csharp".to_string()]);
    assert_eq!(registry.workspace_language_matches("src/nested/Other.csproj"), vec!["csharp".to_string()]);
    assert!(
        registry.workspace_language_matches("MyProject.sln").is_empty(),
        "a name the glob does not match must not match"
    );
}

#[test]
fn workspace_language_matches_excludes_a_path_under_the_manifests_own_exclude_dirs() {
    let (_project, _plugins, _dir, registry) =
        registry_over_workspace("alpha", ".alpha-src", &["go.mod"], &["vendor"]);

    assert_eq!(
        registry.workspace_language_matches("go.mod"),
        vec!["alpha".to_string()],
        "an ordinary path is still routed"
    );
    assert!(
        registry.workspace_language_matches("vendor/go.mod").is_empty(),
        "a go.mod-like file under an excluded directory must not be routed at all"
    );
}

/// A manifest whose `watch_files` is empty (every fixture predating
/// GM-272, and the bundled TS plugin itself) never matches anything -
/// the construction this module's `notify_workspace_changed` doc comment
/// relies on to say a plugin like TS never even reaches the workspace-
/// routing path.
#[test]
fn a_manifest_with_no_watch_files_never_matches_the_workspace_routing() {
    let (_project, _plugins, _dirs, registry) = registry_over(&["python"]);

    assert!(registry.workspace_language_matches("go.mod").is_empty());
    assert!(registry.workspace_language_matches("anything").is_empty());
}

#[test]
fn route_settled_path_falls_back_to_ordinary_extension_routing_with_no_workspace_match() {
    let (_project, _plugins, dirs, registry) = registry_over(&["python"]);
    let conn = test_plugin::empty_index();

    registry.route_settled_path(&conn, "src/app.python-src".to_string());

    assert_eq!(
        test_plugin::spawns(&dirs[0]).len(),
        1,
        "an ordinary source file with no workspace match must still reach the plugin \
         through extension routing"
    );
}

#[test]
fn file_changed_does_not_route_a_path_under_its_own_languages_exclude_dirs() {
    let (_project, _plugins, dir, registry) =
        registry_over_workspace("alpha", ".alpha-src", &[], &["vendor"]);
    let conn = test_plugin::empty_index();

    registry.file_changed(&conn, "vendor/thirdparty.alpha-src".to_string());
    assert!(
        test_plugin::spawns(&dir).is_empty(),
        "a file under the claiming language's own exclude_dirs must not be routed at all"
    );

    registry.file_changed(&conn, "src/app.alpha-src".to_string());
    assert_eq!(
        test_plugin::spawns(&dir).len(),
        1,
        "an ordinary file of the same language, outside exclude_dirs, must still route"
    );
}

// ---------------------------------------------------------------------
// Watch paths a plugin declared with its resolution facts
// ---------------------------------------------------------------------

fn store_watch_paths(conn: &crate::storage::index_store::IndexStore, language: &str, paths: &[&str]) {
    let paths: Vec<String> = paths.iter().map(|path| path.to_string()).collect();
    conn.with(|conn| schema::set_resolution_facts(conn, language, Some("facts"), &paths))
        .expect("failed to store the watch paths");
}

/// A stored chain file routes its save to the declaring language's
/// workspace reindex; a `.json` file nobody declared reaches no plugin.
///
/// Control: `route_settled_path` asks `workspace_language_matches` instead
/// of `watch_languages` - the stored path spawns nothing.
#[test]
fn a_stored_watch_path_routes_its_save_to_the_declaring_language() {
    let (_project, _plugins, dir, registry) =
        registry_over_workspace("alpha", ".alpha-src", &["go.mod"], &[]);
    let conn = test_plugin::empty_index();
    store_watch_paths(&conn, "alpha", &["cfg/base.json"]);

    registry.route_settled_path(&conn, "cfg/other.json".to_string());
    assert!(test_plugin::spawns(&dir).is_empty(), "an undeclared .json file is dropped");

    registry.route_settled_path(&conn, "cfg/base.json".to_string());
    assert_eq!(test_plugin::spawns(&dir).len(), 1, "the declared chain file reaches the plugin");
}

/// `watch_languages` is the static matches plus the stored rows, minus a
/// stored row under the language's `exclude_dirs`, with its own extension,
/// of a failed language, or of a language no manifest was discovered for;
/// sorted, each language once.
#[test]
fn watch_languages_adds_stored_rows_through_the_same_filters_as_static_matches() {
    let (_project, _plugins, _dir, registry) =
        registry_over_workspace("alpha", ".alpha-src", &["go.mod"], &["vendor"]);
    let conn = test_plugin::empty_index();
    store_watch_paths(&conn, "alpha", &["cfg/base.json", "go.mod", "vendor/base.json", "src/own.alpha-src"]);
    store_watch_paths(&conn, "ghost", &["cfg/base.json", "ghost.json"]);

    assert_eq!(registry.watch_languages(&conn, "cfg/base.json"), vec!["alpha".to_string()]);
    assert_eq!(
        registry.watch_languages(&conn, "go.mod"),
        vec!["alpha".to_string()],
        "static and stored: once"
    );
    assert!(registry.watch_languages(&conn, "vendor/base.json").is_empty(), "under exclude_dirs");
    assert!(registry.watch_languages(&conn, "src/own.alpha-src").is_empty(), "the language's own extension");
    assert!(registry.watch_languages(&conn, "ghost.json").is_empty(), "no manifest for the language");
    assert!(registry.watch_languages(&conn, "cfg/unknown.json").is_empty());

    registry.set_failed_languages(["alpha".to_string()]);
    assert!(registry.watch_languages(&conn, "cfg/base.json").is_empty(), "a failed language");
}

/// Two languages declaring one path are both returned, sorted.
#[test]
fn watch_languages_returns_every_language_that_declared_the_path() {
    let project = tempfile::tempdir().unwrap();
    let plugins = tempfile::tempdir().unwrap();
    for language in ["beta", "alpha"] {
        let extension = format!(".{language}-src");
        test_plugin::install_with_workspace(plugins.path(), language, &[extension.as_str()], &[], &[]);
    }
    let discovered = discover(&[plugins.path().to_path_buf()]).unwrap();
    let state_dir = crate::paths::state_dir::project_dir(project.path()).unwrap();
    std::fs::create_dir_all(&state_dir).unwrap();
    let registry = PluginRegistry::new(
        project.path(),
        state_dir,
        discovered,
        None,
        None,
        Arc::new(EmbeddingPipeline::disabled()),
    );
    let conn = test_plugin::empty_index();
    store_watch_paths(&conn, "beta", &["cfg/base.json"]);
    store_watch_paths(&conn, "alpha", &["cfg/base.json"]);

    assert_eq!(
        registry.watch_languages(&conn, "cfg/base.json"),
        vec!["alpha".to_string(), "beta".to_string()]
    );
}

/// A path stored under its key matches the save spelled the same way on
/// either kind of volume, and a save spelled in another case matches only
/// where the volume folds case.
#[test]
fn a_stored_watch_path_matches_a_save_by_the_volumes_case_rules() {
    let (project, _plugins, _dir, registry) =
        registry_over_workspace("alpha", ".alpha-src", &["go.mod"], &[]);
    let conn = test_plugin::empty_index();
    let stored = crate::daemon::path_case::key(project.path(), "Cfg/Base.json");
    store_watch_paths(&conn, "alpha", &[&stored]);

    assert_eq!(registry.watch_languages(&conn, "Cfg/Base.json"), vec!["alpha".to_string()]);
    let folds = crate::daemon::path_case::folds_case(project.path());
    assert_eq!(
        registry.watch_languages(&conn, "cfg/base.json"),
        if folds { vec!["alpha".to_string()] } else { Vec::new() },
        "a different case matches only on a case-insensitive volume (folds: {folds})"
    );
}

/// A seeded start compares a declared chain file with the seed source's
/// copy like a static watch file: identical bytes trigger nothing, a
/// differing one reindexes the declaring language; a file nobody declared
/// is not compared at all.
///
/// Control: the closure of `reconcile_watch_files_with_seed` filters by
/// `workspace_language_matches` instead of `watch_languages` - the
/// differing chain file spawns nothing.
#[test]
fn a_seeded_start_compares_a_declared_chain_file_with_the_sources() {
    let (project, _plugins, dir, registry) = registry_over_workspace("alpha", ".alpha-src", &["go.mod"], &[]);
    let source = tempfile::tempdir().unwrap();
    let conn = test_plugin::empty_index();
    store_watch_paths(&conn, "alpha", &["cfg/base.json"]);
    let source_root = source.path().to_str().unwrap().to_string();
    conn.with(|conn| {
        conn.execute(
            "INSERT INTO meta (id, schema_version, indexer_version, lastUsed, bulkIndexedAt) \
             VALUES (1, 'x', 'x', 'x', CURRENT_TIMESTAMP)",
            [],
        )?;
        schema::record_seed_origin(conn, &source_root)
    })
    .unwrap();
    for root in [project.path(), source.path()] {
        std::fs::create_dir_all(root.join("cfg")).unwrap();
        std::fs::write(root.join("cfg/base.json"), "{\"same\":1}").unwrap();
        std::fs::write(root.join("cfg/other.json"), "{}").unwrap();
    }
    std::fs::write(project.path().join("cfg/other.json"), "{\"differs\":1}").unwrap();

    registry.reconcile_watch_files_with_seed(&conn);
    assert!(
        test_plugin::spawns(&dir).is_empty(),
        "identical chain file, and an undeclared one is not compared"
    );

    std::fs::write(project.path().join("cfg/base.json"), "{\"edited\":1}").unwrap();
    registry.reconcile_watch_files_with_seed(&conn);
    assert_eq!(test_plugin::spawns(&dir).len(), 1, "the differing chain file reindexes its language");
}

// ---------------------------------------------------------------------
// A language the bulk walk failed is not routed (ADR 0021, section 2)
// ---------------------------------------------------------------------

/// A failed language's edited file reaches no plugin, so no single-file
/// update can put part of that language into the index; another language's
/// file still routes.
///
/// Control: drop the `is_failed_language` check in `file_changed` - python's
/// plugin is spawned and asked.
#[test]
fn a_failed_languages_changed_file_is_not_routed() {
    let (_project, _plugins, dirs, registry) = registry_over(&["python", "ruby"]);
    let conn = test_plugin::empty_index();
    registry.set_failed_languages(["python".to_string()]);

    registry.file_changed(&conn, "src/app.python-src".to_string());
    registry.route_settled_path(&conn, "src/other.python-src".to_string());
    assert!(test_plugin::spawns(&dirs[0]).is_empty(), "a failed language's file must not be routed");

    registry.file_changed(&conn, "src/app.ruby-src".to_string());
    assert_eq!(test_plugin::spawns(&dirs[1]).len(), 1, "an indexed language's file still routes");
}

/// A failed language's watched workspace file triggers no per-language
/// reindex.
///
/// Control: drop the `is_failed_language` check in `route_settled_path` -
/// the workspace reindex spawns alpha's plugin.
#[test]
fn a_failed_languages_workspace_file_triggers_no_reindex() {
    let (_project, _plugins, dir, registry) =
        registry_over_workspace("alpha", ".alpha-src", &["go.mod"], &[]);
    let conn = test_plugin::empty_index();
    registry.set_failed_languages(["alpha".to_string()]);

    registry.route_settled_path(&conn, "go.mod".to_string());

    assert!(
        test_plugin::spawns(&dir).is_empty(),
        "a failed language must not be reindexed by a watched file"
    );
}

/// The query-time freshness check skips a failed language: there is
/// nothing of it in the index to keep fresh, and reindexing the file would
/// add part of it.
///
/// Control: drop the `is_failed_language` check in `ensure_fresh` - the
/// file on disk with no baseline is stale, so the plugin is spawned and the
/// answer is `Some(..)`.
#[test]
fn ensure_fresh_skips_a_failed_language() {
    let (project, _plugins, dirs, registry) = registry_over(&["python"]);
    let conn = test_plugin::empty_index();
    std::fs::create_dir_all(project.path().join("src")).unwrap();
    std::fs::write(project.path().join("src/app.python-src"), "x").unwrap();
    registry.set_failed_languages(["python".to_string()]);

    let outcome = registry.ensure_fresh(&conn, "src/app.python-src").expect("not an error");

    assert!(outcome.is_none(), "a failed language has nothing to keep fresh: {outcome:?}");
    assert!(test_plugin::spawns(&dirs[0]).is_empty());
}

/// `set_failed_languages` replaces the set rather than adding to it.
///
/// Control: extend the set instead of replacing it - python stays failed and
/// is not routed.
#[test]
fn setting_the_failed_languages_replaces_the_previous_set() {
    let (_project, _plugins, dirs, registry) = registry_over(&["python"]);
    let conn = test_plugin::empty_index();
    registry.set_failed_languages(["python".to_string()]);
    registry.set_failed_languages(Vec::<String>::new());

    registry.file_changed(&conn, "src/app.python-src".to_string());

    assert_eq!(test_plugin::spawns(&dirs[0]).len(), 1);
}

/// `seed_failed_languages` loads exactly the languages the index records as
/// `Failed`: an `Indexed` or `PluginAbsent` row seeds nothing, so those
/// languages keep routing after a restart.
///
/// Controls: drop the `set_failed_languages` call in `seed_failed_languages`
/// (python is not failed); make its filter keep every row (ruby and go are
/// failed too).
#[test]
fn seeding_from_the_index_marks_only_the_languages_recorded_as_failed() {
    let (_project, _plugins, _dirs, registry) = registry_over(&["python", "ruby", "go"]);
    let conn = test_plugin::empty_index();
    let outcomes = std::collections::BTreeMap::from([
        ("python".to_string(), LanguageOutcome::Failed { error: "the walk failed it".to_string() }),
        ("ruby".to_string(), LanguageOutcome::Indexed { files: 1 }),
        ("go".to_string(), LanguageOutcome::PluginAbsent { files: Some(2) }),
    ]);
    conn.with(|conn| schema::record_language_outcomes(conn, &outcomes))
        .expect("failed to record the outcomes");

    registry.seed_failed_languages(&conn);

    assert!(registry.is_failed_language("python"), "a Failed row seeds its language");
    assert!(!registry.is_failed_language("ruby"), "an Indexed row seeds nothing");
    assert!(!registry.is_failed_language("go"), "a PluginAbsent row seeds nothing");
}

/// An index whose outcome table cannot be read seeds an empty set and does
/// not fail: the daemon keeps serving the rest of the index.
///
/// Control: replace the `Err` arm's log with a panic (or propagate it) - the
/// call panics.
#[test]
fn seeding_from_an_unreadable_outcome_table_leaves_the_set_empty() {
    let (_project, _plugins, _dirs, registry) = registry_over(&["python"]);
    let conn = test_plugin::empty_index();
    conn.with(|conn| conn.execute("DROP TABLE language_outcome", [])).expect("failed to drop the table");

    registry.seed_failed_languages(&conn);

    assert!(!registry.is_failed_language("python"));
}

// ---------------------------------------------------------------------
// path_coverage: why a path-anchored answer can be empty
// ---------------------------------------------------------------------

/// A registry over plugins claiming real catalogue extensions:
/// `(language, extensions, exclude_dirs)` each.
fn registry_claiming(
    plugins: &[(&str, &[&str], &[&str])],
) -> (tempfile::TempDir, tempfile::TempDir, PluginRegistry) {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let root = tempfile::tempdir().expect("failed to create a plugin root");
    for (language, extensions, exclude_dirs) in plugins {
        test_plugin::install_with_workspace(root.path(), language, extensions, &[], exclude_dirs);
    }
    let discovered = discover(&[root.path().to_path_buf()]).expect("the fixtures must discover cleanly");
    let state_dir = crate::paths::state_dir::project_dir(project.path())
        .expect("failed to resolve the fixture project's state directory");
    let registry = PluginRegistry::new(
        project.path(),
        state_dir,
        discovered,
        None,
        None,
        Arc::new(EmbeddingPipeline::disabled()),
    );
    (project, root, registry)
}

fn absent_language(coverage: Option<PathCoverage>) -> Option<&'static str> {
    match coverage {
        Some(PathCoverage::Absent(entry)) => Some(entry.language),
        _ => None,
    }
}

/// With only Rust discovered, a Python file is absent and a Rust
/// file is covered.
///
/// Control: return `None` from `path_coverage`'s catalogue arm - the
/// absent assertion fails.
#[test]
fn a_file_no_discovered_plugin_claims_is_absent_and_an_indexed_one_is_covered() {
    let (_project, _plugins, registry) = registry_claiming(&[("rust", &[".rs"], &[])]);
    assert_eq!(absent_language(registry.path_coverage("tools/gen.py")), Some("python"));
    assert_eq!(registry.path_coverage("src/lib.rs"), None);
}

/// A discovered language in the failed set is `Failed`; the
/// same language not failed is covered.
///
/// Control: make the discovered arm return `None` (drop the
/// `is_failed_language` branch) - the first assertion fails.
#[test]
fn a_discovered_language_in_the_failed_set_is_failed() {
    let (_project, _plugins, registry) =
        registry_claiming(&[("rust", &[".rs"], &[]), ("python", &[".py", ".pyi"], &[])]);
    registry.set_failed_languages(["python".to_string()]);
    assert_eq!(registry.path_coverage("tools/gen.py"), Some(PathCoverage::Failed("python".to_string())));
    assert_eq!(registry.path_coverage("src/lib.rs"), None, "rust is not failed");

    registry.set_failed_languages(Vec::new());
    assert_eq!(registry.path_coverage("tools/gen.py"), None, "a working python plugin covers its file");
}

/// A failed language's path under its own manifest
/// `exclude_dirs` gets nothing - fixing the plugin would not index it.
///
/// Control: use `language_for` instead of `indexing_language` in the
/// discovered arm - `build/gen.py` reads `Failed`.
#[test]
fn a_failed_languages_path_under_its_own_exclude_dirs_has_no_coverage_reason() {
    let (_project, _plugins, registry) = registry_claiming(&[("python", &[".py"], &["build"])]);
    registry.set_failed_languages(["python".to_string()]);
    assert_eq!(registry.path_coverage("build/gen.py"), None);
    assert_eq!(registry.path_coverage("tools/gen.py"), Some(PathCoverage::Failed("python".to_string())));
}

/// A language recorded failed whose plugin is no
/// longer discovered reads as absent - installing is the fix.
///
/// Control: check `is_failed_language(entry.language)` before the
/// catalogue arm (return `Failed`) - the assertion fails.
#[test]
fn a_failed_language_with_no_discovered_manifest_reads_as_absent() {
    let (_project, _plugins, registry) = registry_claiming(&[("rust", &[".rs"], &[])]);
    registry.set_failed_languages(["python".to_string()]);
    assert_eq!(absent_language(registry.path_coverage("tools/gen.py")), Some("python"));
}

/// Unsupported, extensionless and catalogue-excluded
/// paths have no coverage reason; another language's exclusions do not
/// apply (`target/` is Rust's, not Python's).
///
/// Control: drop the `exclude_dirs` check in `languages::absent_for_path` -
/// `venv/x.py` reads absent.
#[test]
fn unsupported_extensionless_and_excluded_paths_have_no_coverage_reason() {
    let (_project, _plugins, registry) = registry_claiming(&[("rust", &[".rs"], &[])]);
    for path in ["Makefile", "README", "src/lib.zig", "venv/x.py", "pkg/.venv/lib/x.py"] {
        assert_eq!(registry.path_coverage(path), None, "{path}");
    }
    assert_eq!(absent_language(registry.path_coverage("target/x.py")), Some("python"));
}

// ---------------------------------------------------------------------
// A .gitignore change reindexes only the languages it changed
// ---------------------------------------------------------------------

fn write_file(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

/// An index holding one `File` node per `(language, filePath)`.
fn index_with_files(files: &[(&str, &str)]) -> IndexStore {
    let conn = test_plugin::empty_index();
    insert_file_nodes(&conn, files);
    conn
}

fn insert_file_nodes(conn: &IndexStore, files: &[(&str, &str)]) {
    conn.with(|conn| {
        for (language, file_path) in files {
            conn.execute(
                "INSERT INTO nodes (id, kind, name, qualifiedName, filePath, startLine, startCol, endLine, endCol, language)
                 VALUES (?1, 'File', ?2, ?2, ?2, 1, 0, 1, 0, ?3)",
                rusqlite::params![format!("{file_path}:{file_path}"), file_path, language],
            )
            .unwrap();
        }
    });
}

/// B6: a `.gitignore` edit whose rules match no file the index holds or
/// would gain runs no reindex.
///
/// Control: drop the `added == 0 && removed == 0` skip in
/// `gitignore_changed` - alpha's plugin is spawned.
#[test]
fn a_gitignore_edit_that_changes_no_indexed_file_runs_no_reindex() {
    let (project, _plugins, dirs, registry) = registry_over(&["alpha"]);
    write_file(project.path(), "src/a.alpha-src", "");
    write_file(project.path(), "debug.log", "");
    write_file(project.path(), ".gitignore", "*.log\n");
    let conn = index_with_files(&[("alpha", "src/a.alpha-src")]);

    registry.gitignore_changed(&conn, &[".gitignore".to_string()], &[]);

    assert!(test_plugin::spawns(&dirs[0]).is_empty(), "nothing indexed changed, so nothing is reindexed");
}

/// B2/B4 at the gate: files a `.gitignore` un-ignored (not yet indexed) or
/// newly ignores (still indexed) both reindex their language.
///
/// Control: make `gitignore_changed` return before comparing - neither
/// direction spawns the plugin.
#[test]
fn files_gained_or_lost_by_a_gitignore_edit_reindex_their_language() {
    // Un-ignored: generated/x is on disk, under no rule, and not indexed.
    let (project, _plugins, dirs, registry) = registry_over(&["alpha"]);
    write_file(project.path(), "generated/x.alpha-src", "");
    write_file(project.path(), "src/a.alpha-src", "");
    write_file(project.path(), ".gitignore", "");
    let conn = index_with_files(&[("alpha", "src/a.alpha-src")]);
    registry.gitignore_changed(&conn, &[".gitignore".to_string()], &[]);
    assert!(!test_plugin::spawns(&dirs[0]).is_empty(), "a file gained by the edit reindexes alpha");

    // Newly ignored: generated/x is indexed but now under a rule.
    let (project, _plugins, dirs, registry) = registry_over(&["alpha"]);
    write_file(project.path(), "generated/x.alpha-src", "");
    write_file(project.path(), "src/a.alpha-src", "");
    write_file(project.path(), ".gitignore", "generated/\n");
    let conn = index_with_files(&[("alpha", "src/a.alpha-src"), ("alpha", "generated/x.alpha-src")]);
    registry.gitignore_changed(&conn, &[".gitignore".to_string()], &[]);
    assert!(!test_plugin::spawns(&dirs[0]).is_empty(), "a file lost by the edit reindexes alpha");
}

/// B7: only the languages whose indexed files changed are reindexed.
///
/// Control: reindex every discovered language once any differs (move the
/// difference check out of the per-language loop) - beta is spawned.
#[test]
fn only_the_languages_a_gitignore_edit_changed_are_reindexed() {
    let (project, _plugins, dirs, registry) = registry_over(&["alpha", "beta"]);
    let (alpha, beta) = (&dirs[0], &dirs[1]);
    write_file(project.path(), "generated/x.alpha-src", "");
    write_file(project.path(), "src/a.alpha-src", "");
    write_file(project.path(), "src/b.beta-src", "");
    write_file(project.path(), ".gitignore", "");
    let conn = index_with_files(&[("alpha", "src/a.alpha-src"), ("beta", "src/b.beta-src")]);

    registry.gitignore_changed(&conn, &[".gitignore".to_string()], &[]);

    assert!(!test_plugin::spawns(alpha).is_empty(), "alpha gained generated/x and is reindexed");
    assert!(test_plugin::spawns(beta).is_empty(), "beta's files did not change, so it is not reindexed");
}

/// B5: a nested `.gitignore` compares only its own subtree, walked with its
/// ancestors' rules: a root rule still hides what lies under the subtree, and
/// a difference outside the subtree is not this edit's.
///
/// Control: walk the subtree without its ancestors' rules (start the walk at
/// the subtree in `project_files_under`) - src/secret/s reads as gained and
/// alpha is spawned.
#[test]
fn a_nested_gitignore_compares_its_subtree_under_its_ancestors_rules() {
    let (project, _plugins, dirs, registry) = registry_over(&["alpha"]);
    write_file(project.path(), ".gitignore", "secret/\n");
    write_file(project.path(), "src/.gitignore", "*.log\n");
    write_file(project.path(), "src/a.alpha-src", "");
    write_file(project.path(), "src/secret/s.alpha-src", "");
    // Outside src: on disk and not indexed, a difference the root's file
    // would see but src/.gitignore's edit did not make.
    write_file(project.path(), "other/o.alpha-src", "");
    let conn = index_with_files(&[("alpha", "src/a.alpha-src")]);

    registry.gitignore_changed(&conn, &["src/.gitignore".to_string()], &[]);

    assert!(test_plugin::spawns(&dirs[0]).is_empty(), "nothing under src changed under the full rules");
}

/// B7: a language whose walk failed is not reindexed by a `.gitignore` edit.
///
/// Control: drop the `is_failed_language` skip in `gitignore_changed`.
#[test]
fn a_failed_language_is_not_reindexed_by_a_gitignore_edit() {
    let (project, _plugins, dirs, registry) = registry_over(&["alpha"]);
    write_file(project.path(), "generated/x.alpha-src", "");
    write_file(project.path(), ".gitignore", "");
    let conn = test_plugin::empty_index();
    registry.set_failed_languages(["alpha".to_string()]);

    registry.gitignore_changed(&conn, &[".gitignore".to_string()], &[]);

    assert!(test_plugin::spawns(&dirs[0]).is_empty());
}

/// B8: a language that would gain more than `GITIGNORE_REINDEX_GUARD` files
/// is not reindexed (the log line pointing at `g-mesh reindex` is pinned by
/// `core/tests/it/gitignore_reevaluation.rs`); another language under the guard
/// still is.
///
/// Control: drop the guard's `continue` - alpha is spawned.
#[test]
fn a_language_gaining_more_than_the_guard_is_not_reindexed_and_others_still_are() {
    let (project, _plugins, dirs, registry) = registry_over(&["alpha", "beta"]);
    let (alpha, beta) = (&dirs[0], &dirs[1]);
    let generated = project.path().join("generated");
    fs::create_dir_all(&generated).unwrap();
    for index in 0..=GITIGNORE_REINDEX_GUARD {
        fs::File::create(generated.join(format!("f{index}.alpha-src"))).unwrap();
    }
    write_file(project.path(), "generated/one.beta-src", "");
    write_file(project.path(), ".gitignore", "");
    let conn = test_plugin::empty_index();

    registry.gitignore_changed(&conn, &[".gitignore".to_string()], &[]);

    assert!(test_plugin::spawns(alpha).is_empty(), "alpha would gain more than the guard: no reindex");
    assert!(!test_plugin::spawns(beta).is_empty(), "beta, under the guard, is still reindexed");
}

/// An index whose `meta.bulkIndexedAt` is `indexed_at` (UTC, SQLite text).
fn index_walked_at(indexed_at: &str) -> IndexStore {
    let conn = Connection::open_in_memory().unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    schema::ensure_current(&conn, &fixture_indexer_version()).unwrap();
    conn.execute("UPDATE meta SET bulkIndexedAt = ?1 WHERE id = 1", [indexed_at]).unwrap();
    IndexStore::new(conn)
}

fn set_mtime(path: &Path, since_epoch_secs: u64) {
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(since_epoch_secs)).unwrap();
}

/// 2026-01-01 00:00:00 UTC.
const WALKED_AT: &str = "2026-01-01 00:00:00";
const WALKED_AT_SECS: u64 = 1_767_225_600;

/// Q3: at start, a `.gitignore` edited after the last walk runs the gate;
/// one older than the walk does not, even though the same difference is on
/// disk.
///
/// Control: drop the mtime filter in `recheck_gitignores_since_index` - the
/// older file also runs the gate and spawns alpha.
#[test]
fn at_start_only_a_gitignore_newer_than_the_last_walk_runs_the_gate() {
    for (offset, newer) in [(-3600_i64, false), (3600, true)] {
        let (project, _plugins, dirs, registry) = registry_over(&["alpha"]);
        write_file(project.path(), "generated/x.alpha-src", "");
        write_file(project.path(), "src/a.alpha-src", "");
        write_file(project.path(), ".gitignore", "");
        // A `.gitignore`'s change time (POSIX ctime, NTFS ChangeTime) cannot
        // be set back, so the walk is moved instead: `offset` is the
        // `.gitignore`'s age relative to the walk.
        let conn = index_walked_at(WALKED_AT);
        let now =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        conn.with(|c| {
            c.execute(
                "UPDATE meta SET bulkIndexedAt = datetime(?1, 'unixepoch') WHERE id = 1",
                [now - offset],
            )
        })
        .unwrap();
        insert_file_nodes(&conn, &[("alpha", "src/a.alpha-src")]);

        registry.recheck_gitignores_since_index(&conn);

        assert_eq!(
            !test_plugin::spawns(&dirs[0]).is_empty(),
            newer,
            "a .gitignore {offset}s from the last walk: gate ran = {newer} expected"
        );
    }
}

// ---------------------------------------------------------------------
// GM-514: the gate and routing see files reached through links
// (docs/architecture/gm-514-core-symlink-table.md, section 5)
// ---------------------------------------------------------------------

/// A registry over one stub `alpha` plugin (`.alpha-src`, `exclude_dirs`
/// as given) at the project's canonical root, as the daemon builds it
/// (`daemon::run` canonicalizes): `real_relative` strips the root from a
/// canonical path. Returns the project tempdir, its canonical root, the
/// plugin root's tempdir, the plugin directory and the registry.
#[cfg(unix)]
fn canonical_alpha_registry(
    exclude_dirs: &[&str],
) -> (tempfile::TempDir, PathBuf, tempfile::TempDir, PathBuf, PluginRegistry) {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let plugins = tempfile::tempdir().expect("failed to create a plugin root");
    let dir =
        test_plugin::install_with_workspace(plugins.path(), "alpha", &[".alpha-src"], &[], exclude_dirs);
    let discovered = discover(&[plugins.path().to_path_buf()]).expect("the fixtures must discover cleanly");
    let root = project.path().canonicalize().unwrap();
    let state_dir = crate::paths::state_dir::project_dir(&root).unwrap();
    fs::create_dir_all(&state_dir).unwrap();
    let registry = PluginRegistry::new(
        &root,
        state_dir,
        discovered,
        None,
        None,
        Arc::new(EmbeddingPipeline::disabled()),
    );
    (project, root, plugins, dir, registry)
}

#[cfg(unix)]
fn link_at(root: &Path, relative: &str, target: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, path).unwrap();
}

/// `gen/` gitignored (plus `*.log`), reached only through `src/api ->
/// ../gen`.
#[cfg(unix)]
fn alias_only_project(root: &Path) {
    write_file(root, ".gitignore", "gen/\n*.log\n");
    write_file(root, "gen/a.alpha-src", "");
    write_file(root, "src/main.alpha-src", "");
    link_at(root, "src/api", "../gen");
}

/// B6: with an alias-only file indexed under its link, a root `.gitignore`
/// edit unrelated to `gen/` reindexes nothing: the gate's walk lists the
/// alias too, so it reads nothing as removed.
///
/// Control: `.follow_links(false)` in `g_mesh_walk`'s walker
/// (walk/src/lib.rs) - `src/api/a` reads as removed and alpha is spawned.
#[cfg(unix)]
#[test]
fn a_gitignore_edit_unrelated_to_an_alias_only_target_reindexes_nothing() {
    let (_project, root, _plugins, dir, registry) = canonical_alpha_registry(&[]);
    alias_only_project(&root);
    let conn = index_with_files(&[("alpha", "src/main.alpha-src"), ("alpha", "src/api/a.alpha-src")]);

    registry.gitignore_changed(&conn, &[".gitignore".to_string()], &[]);

    assert!(test_plugin::spawns(&dir).is_empty());
}

/// B7: a nested `.gitignore` edit whose subtree holds a link to a target
/// outside it that is not ignored (`src/l -> ../lib`): the file is listed
/// under its plain spelling, outside the subtree, so nothing changed.
///
/// Control: let the pruned walk follow links without the fallback (in
/// `plain_files_under`, `.follow_links(true)` and no `return None` on a
/// symlink) - `src/l/x` reads as gained and alpha is spawned.
#[cfg(unix)]
#[test]
fn a_subtree_gate_with_a_link_to_a_plain_target_outside_it_reindexes_nothing() {
    let (_project, root, _plugins, dir, registry) = canonical_alpha_registry(&[]);
    write_file(&root, "src/.gitignore", "*.log\n");
    write_file(&root, "src/a.alpha-src", "");
    write_file(&root, "lib/x.alpha-src", "");
    link_at(&root, "src/l", "../lib");
    let conn = index_with_files(&[("alpha", "src/a.alpha-src"), ("alpha", "lib/x.alpha-src")]);

    registry.gitignore_changed(&conn, &["src/.gitignore".to_string()], &[]);

    assert!(test_plugin::spawns(&dir).is_empty());
}

/// B13 (gate half): a `.gitignore` inside the alias-only target, spelled
/// through the link (`src/api/.gitignore`, as the watcher remaps it): the
/// gate's subtree is the alias directory and lists its files, so an edit
/// changing nothing reindexes nothing, and one that ignores an indexed file
/// reindexes.
///
/// Control: in `plain_files_under`, `continue` instead of `return None` on a
/// symlink (no fallback) - the unchanged case reads `src/api/a` as removed
/// and spawns alpha.
#[cfg(unix)]
#[test]
fn a_gitignore_inside_an_alias_only_target_is_gated_on_the_alias_directory() {
    let (_project, root, _plugins, dir, registry) = canonical_alpha_registry(&[]);
    alias_only_project(&root);
    write_file(&root, "gen/.gitignore", "*.log\n");
    let conn = index_with_files(&[("alpha", "src/main.alpha-src"), ("alpha", "src/api/a.alpha-src")]);
    registry.gitignore_changed(&conn, &["src/api/.gitignore".to_string()], &[]);
    assert!(test_plugin::spawns(&dir).is_empty(), "nothing under the alias changed");

    let (_project, root, _plugins, dir, registry) = canonical_alpha_registry(&[]);
    alias_only_project(&root);
    write_file(&root, "gen/.gitignore", "a.alpha-src\n");
    let conn = index_with_files(&[("alpha", "src/main.alpha-src"), ("alpha", "src/api/a.alpha-src")]);
    registry.gitignore_changed(&conn, &["src/api/.gitignore".to_string()], &[]);
    assert!(!test_plugin::spawns(&dir).is_empty(), "src/api/a is now ignored: alpha is reindexed");
}

/// B8 (gate half): a link created mid-session (its files not indexed yet),
/// or removed (its files still indexed), reindexes its language through the
/// gate, given only the link's spelling; an unchanged one does not.
///
/// Control: leave `links` out of `gitignore_subtrees` - neither change
/// spawns alpha.
#[cfg(unix)]
#[test]
fn a_created_or_removed_link_reindexes_its_language() {
    // Created: on disk, not indexed.
    let (_project, root, _plugins, dir, registry) = canonical_alpha_registry(&[]);
    alias_only_project(&root);
    let conn = index_with_files(&[("alpha", "src/main.alpha-src")]);
    registry.gitignore_changed(&conn, &[], &["src/api".to_string()]);
    assert!(!test_plugin::spawns(&dir).is_empty(), "the created link's file is gained");

    // Removed: indexed, gone from disk.
    let (_project, root, _plugins, dir, registry) = canonical_alpha_registry(&[]);
    alias_only_project(&root);
    fs::remove_file(root.join("src/api")).unwrap();
    let conn = index_with_files(&[("alpha", "src/main.alpha-src"), ("alpha", "src/api/a.alpha-src")]);
    registry.gitignore_changed(&conn, &[], &["src/api".to_string()]);
    assert!(!test_plugin::spawns(&dir).is_empty(), "the removed link's file is lost");

    // Unchanged: the index already holds what the walk lists.
    let (_project, root, _plugins, dir, registry) = canonical_alpha_registry(&[]);
    alias_only_project(&root);
    let conn = index_with_files(&[("alpha", "src/main.alpha-src"), ("alpha", "src/api/a.alpha-src")]);
    registry.gitignore_changed(&conn, &[], &["src/api".to_string()]);
    assert!(test_plugin::spawns(&dir).is_empty(), "nothing changed");
}

/// B10 (routing half): `src/dep -> ../node_modules/foo` (gitignored), with
/// `node_modules` in alpha's `exclude_dirs`: a change spelled under the
/// link is not alpha's (its real spelling is excluded) and is not routed;
/// an ordinary file still is.
///
/// Control: drop the `real_path` arm in
/// `DiscoveredPlugins::indexing_language` - alpha is spawned for
/// `src/dep/x`.
#[cfg(unix)]
#[test]
fn a_change_under_a_link_into_an_excluded_dir_is_not_routed() {
    let (_project, root, _plugins, dir, registry) = canonical_alpha_registry(&["node_modules"]);
    write_file(&root, ".gitignore", "node_modules/\n");
    write_file(&root, "node_modules/foo/x.alpha-src", "");
    write_file(&root, "src/y.alpha-src", "");
    link_at(&root, "src/dep", "../node_modules/foo");
    let conn = test_plugin::empty_index();

    registry.file_changed(&conn, "src/dep/x.alpha-src".to_string());
    assert!(test_plugin::spawns(&dir).is_empty(), "the real spelling is under alpha's exclude_dirs");

    registry.file_changed(&conn, "src/y.alpha-src".to_string());
    assert_eq!(test_plugin::spawns(&dir).len(), 1, "an ordinary file still routes");
}

// --- GM-727: what a starvation sweep reconciles ---
// B-numbers name the behaviours in docs/design/GM-727-starvation-watchdog.md §7.

/// Records `file_path` (on disk under `root`) as indexed at its mtime: fresh.
fn record_fresh(root: &Path, conn: &IndexStore, file_path: &str) {
    let mtime = crate::fsutil::mtime_millis(&fs::metadata(root.join(file_path)).unwrap()).unwrap();
    conn.with(|c| crate::storage::write::upsert_indexed_file(c, file_path, mtime, "indexed")).unwrap();
}

fn has_baseline(conn: &IndexStore, file_path: &str) -> bool {
    conn.with(|c| staleness::has_indexed_baseline(c, file_path)).unwrap()
}

/// A sweep of `project`'s registry with no `.gitignore` newer than the
/// watermark; returns what it reports as changed.
fn sweep(registry: &PluginRegistry, conn: &IndexStore, project: &Path) -> usize {
    let watcher = crate::watcher::ProjectWatcher::injected_only(project);
    registry.starvation_sweep(conn, &watcher, i64::MAX)
}

/// B6: the sweep's mtime pre-filter leaves a file whose mtime matches its
/// baseline alone and still reindexes a live file with no baseline (a
/// `File` node only).
///
/// Control: in `reconcile_counted`'s stat pass, count a file with no
/// recorded mtime as fresh - the file with no baseline is not reindexed.
#[test]
fn a_sweep_skips_files_whose_mtime_matches_and_reindexes_one_with_no_baseline() {
    let (project, _plugins, dirs, registry) = registry_over(&["alpha"]);
    let conn = index_walked_at(WALKED_AT);
    write_file(project.path(), "fresh.alpha-src", "v0");
    record_fresh(project.path(), &conn, "fresh.alpha-src");
    write_file(project.path(), "nobase.alpha-src", "v0");
    insert_file_nodes(&conn, &[("alpha", "nobase.alpha-src")]);

    let changed = sweep(&registry, &conn, project.path());

    assert_eq!(test_plugin::file_changed_requests(&dirs[0]), vec!["nobase.alpha-src".to_string()]);
    assert!(has_baseline(&conn, "nobase.alpha-src"), "the reindex records its baseline");
    assert_eq!(changed, 1);
}

/// The guard holds for a sweep through the gate's deferred files: after a
/// `.gitignore` edit un-ignores more than `GITIGNORE_REINDEX_GUARD` alpha
/// files, a sweep indexes none of them, while a new alpha file and a new
/// beta file created after the edit are indexed and counted.
///
/// Control: drop the deferred-file filter in `reconcile_counted` - the
/// un-ignored files are indexed; or filter every created file of a language
/// with deferred files - `src/new.alpha-src` is not indexed.
#[test]
fn a_sweep_skips_the_deferred_unignored_files_and_indexes_new_files_of_any_language() {
    let (project, _plugins, dirs, registry) = registry_over(&["alpha", "beta"]);
    let (alpha, beta) = (&dirs[0], &dirs[1]);
    unignore_more_than_the_guard(project.path());
    let conn = index_walked_at(WALKED_AT);
    registry.gitignore_changed(&conn, &[".gitignore".to_string()], &[]);
    assert!(test_plugin::spawns(alpha).is_empty(), "the gate reindexed nothing over the guard");
    write_file(project.path(), "src/new.alpha-src", "");
    write_file(project.path(), "src/new.beta-src", "");

    let changed = sweep(&registry, &conn, project.path());

    assert_eq!(test_plugin::file_changed_requests(alpha), vec!["src/new.alpha-src".to_string()]);
    assert_eq!(test_plugin::file_changed_requests(beta), vec!["src/new.beta-src".to_string()]);
    assert!(!has_baseline(&conn, "generated/f0.alpha-src"), "a deferred file is not indexed");
    assert_eq!(changed, 2, "the two new files, and nothing deferred");
}

/// A sweep counts only what it applied: a created file of a failed
/// language, which never becomes live, changes nothing; once the language
/// is healthy the same file counts.
///
/// Control: count every created file in `changed` (`+ created.len()`) - the
/// first sweep reports 1.
#[test]
fn a_sweep_counts_a_created_file_only_once_it_is_indexed() {
    let (project, _plugins, _dirs, registry) = registry_over(&["alpha"]);
    let conn = index_walked_at(WALKED_AT);
    write_file(project.path(), "new.alpha-src", "v0");

    registry.set_failed_languages(["alpha".to_string()]);
    assert_eq!(sweep(&registry, &conn, project.path()), 0, "a failed language's file is not indexed");
    assert!(!has_baseline(&conn, "new.alpha-src"));

    registry.set_failed_languages(Vec::<String>::new());
    assert_eq!(sweep(&registry, &conn, project.path()), 1);
    assert!(has_baseline(&conn, "new.alpha-src"));
}

/// Restores a directory's mode when dropped, so the tempdir can be removed.
#[cfg(unix)]
struct ModeGuard(PathBuf, u32);

#[cfg(unix)]
impl Drop for ModeGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(self.1));
    }
}

/// In a plain (non-seeded) sweep, a walked live file whose stat fails with
/// an error other than NotFound (EACCES: its directory is readable but not
/// searchable, so the walk lists it) is a deletion, routed through
/// `route_settled_path` and counted.
///
/// Control: in `reconcile_counted`'s stat pass, count only a NotFound stat
/// as a deletion - the file goes to `ensure_fresh`, whose stat fails: nothing
/// is routed and nothing counted.
#[cfg(unix)]
#[test]
fn a_sweep_routes_a_live_file_whose_stat_fails_with_eacces_as_a_deletion() {
    use std::os::unix::fs::PermissionsExt;
    let (project, _plugins, dirs, registry) = registry_over(&["alpha"]);
    let conn = index_walked_at(WALKED_AT);
    write_file(project.path(), "locked/a.alpha-src", "v0");
    record_fresh(project.path(), &conn, "locked/a.alpha-src");
    let locked = project.path().join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o444)).unwrap();
    let _restore = ModeGuard(locked.clone(), 0o755);
    let err = fs::metadata(locked.join("a.alpha-src")).expect_err("the stat must fail (not run as root)");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(fs::read_dir(&locked).is_ok(), "the directory still lists its files");

    let changed = sweep(&registry, &conn, project.path());

    assert_eq!(
        test_plugin::file_changed_requests(&dirs[0]),
        vec!["locked/a.alpha-src".to_string()],
        "a failed stat is a deletion, routed to the plugin"
    );
    assert_eq!(changed, 1);
}

// ---------------------------------------------------------------------
// The files an over-guard `.gitignore` change leaves out of the index
// ---------------------------------------------------------------------

/// One of the un-ignored alpha files [`unignore_more_than_the_guard`]
/// writes, alone in its directory, for a test that routes or reconciles it
/// by itself.
const DEFERRED_ONE: &str = "generated/sub/one.alpha-src";

/// Writes `GITIGNORE_REINDEX_GUARD + 1` alpha files under `generated/`
/// ([`DEFERRED_ONE`] among them) and an empty root `.gitignore`: on an index
/// holding none of them, the gate finds more than the guard un-ignored.
fn unignore_more_than_the_guard(root: &Path) {
    let generated = root.join("generated");
    fs::create_dir_all(&generated).unwrap();
    for index in 0..GITIGNORE_REINDEX_GUARD {
        fs::File::create(generated.join(format!("f{index}.alpha-src"))).unwrap();
    }
    write_file(root, DEFERRED_ONE, "");
    write_file(root, ".gitignore", "");
}

/// `language`'s deferred un-ignored files, `None` when it has none.
fn deferred(registry: &PluginRegistry, language: &str) -> Option<HashSet<String>> {
    registry.deferred_unignores.lock().unwrap().get(language).cloned()
}

/// [`registry_over`], each plugin also watching `<language>.mod` (a
/// workspace file whose change reindexes the whole language).
fn registry_with_watch_files(
    languages: &[&str],
) -> (tempfile::TempDir, tempfile::TempDir, Vec<PathBuf>, PluginRegistry) {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let plugins = tempfile::tempdir().expect("failed to create a plugin root");
    let dirs = languages
        .iter()
        .map(|language| {
            let extension = extension_for(language);
            let watch_file = format!("{language}.mod");
            test_plugin::install_with_workspace(
                plugins.path(),
                language,
                &[extension.as_str()],
                &[watch_file.as_str()],
                &[],
            )
        })
        .collect();
    let discovered = discover(&[plugins.path().to_path_buf()]).expect("the fixtures must discover cleanly");
    let state_dir = crate::paths::state_dir::project_dir(project.path())
        .expect("failed to resolve the fixture project's state directory");
    fs::create_dir_all(&state_dir).expect("failed to create the fixture state directory");
    let registry = PluginRegistry::new(
        project.path(),
        state_dir,
        discovered,
        None,
        None,
        Arc::new(EmbeddingPipeline::disabled()),
    );
    (project, plugins, dirs, registry)
}

/// A file-backed index in `project`'s state directory (a language reindex
/// swaps it by its path), fully walked at [`WALKED_AT`]: `bulkIndexedAt` and
/// the `.gitignore` baseline both at that moment.
fn walked_store(project: &Path) -> IndexStore {
    let conn = crate::storage::connection::open(project).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    schema::ensure_current(&conn, &fixture_indexer_version()).unwrap();
    conn.execute("UPDATE meta SET bulkIndexedAt = ?1 WHERE id = 1", [WALKED_AT]).unwrap();
    schema::record_gitignore_baseline(&conn).unwrap();
    IndexStore::new(conn)
}

/// The guard's line is logged only when the gate defers a file that was not
/// deferred yet: a gate repeating a deferral, or deferring a subset of it,
/// has nothing new to report; one adding a file over the guard does.
///
/// Control: make `defer_unignores` return whether the guard tripped - the
/// repeat reports again.
#[test]
fn only_a_deferral_with_a_file_not_deferred_yet_has_something_to_report() {
    let (_project, _plugins, _dirs, registry) = registry_over(&["alpha"]);
    let root = ["".to_string()];
    let files = |range: std::ops::Range<usize>| -> HashSet<String> {
        range.map(|index| format!("generated/f{index}.alpha-src")).collect()
    };
    let over = GITIGNORE_REINDEX_GUARD + 2;

    assert!(registry.defer_unignores("alpha", &root, files(0..over)), "the first deferral reports");
    assert!(!registry.defer_unignores("alpha", &root, files(0..over)), "the same files again");
    assert!(!registry.defer_unignores("alpha", &root, files(1..over)), "a subset still over the guard");
    assert_eq!(deferred(&registry, "alpha").map(|files| files.len()), Some(over - 1));
    assert!(registry.defer_unignores("alpha", &root, files(0..over)), "f0 is not deferred any more");
}

/// A gate that compares a language and does not trip the guard forgets that
/// language's deferred files under the directories it compared, and only
/// there: a nested `.gitignore` elsewhere leaves them, re-ignoring
/// `generated/` drops them all - although alpha then has no file walked or
/// indexed under the root, so only its deferred files bring it into the gate.
///
/// Control: drop the `retain` in `defer_unignores`, or leave the deferred
/// languages out of the gate's `languages` - the re-ignore leaves the
/// deferral in place.
#[test]
fn a_gate_under_the_guard_forgets_the_deferred_files_under_its_directories_only() {
    let (project, _plugins, dirs, registry) = registry_over(&["alpha"]);
    unignore_more_than_the_guard(project.path());
    write_file(project.path(), "other/.gitignore", "");
    let conn = index_walked_at(WALKED_AT);
    let deferred_count = |registry: &PluginRegistry| deferred(registry, "alpha").map(|files| files.len());

    registry.gitignore_changed(&conn, &[".gitignore".to_string()], &[]);
    assert_eq!(deferred_count(&registry), Some(GITIGNORE_REINDEX_GUARD + 1));

    registry.gitignore_changed(&conn, &["other/.gitignore".to_string()], &[]);
    assert_eq!(deferred_count(&registry), Some(GITIGNORE_REINDEX_GUARD + 1), "nothing deferred under other/");

    write_file(project.path(), ".gitignore", "generated/\n");
    registry.gitignore_changed(&conn, &[".gitignore".to_string()], &[]);
    assert_eq!(deferred_count(&registry), None, "re-ignored: nothing is deferred");
    assert!(test_plugin::spawns(&dirs[0]).is_empty(), "and nothing was reindexed");
}

/// A whole-language reindex for a reason other than a `.gitignore` (here a
/// workspace file) walks the language under the current rules and forgets
/// its deferred files: a plain reconcile that skipped a deferred file before
/// it indexes the same file after it.
///
/// Control: drop `clear_deferred_unignores` from `workspace_reindex::run_with`
/// - the second reconcile skips the file too.
#[test]
fn a_whole_language_reindex_forgets_its_deferred_files() {
    let (project, _plugins, dirs, registry) = registry_with_watch_files(&["alpha"]);
    let alpha = &dirs[0];
    write_file(project.path(), "alpha.mod", "");
    unignore_more_than_the_guard(project.path());
    let conn = walked_store(project.path());
    registry.gitignore_changed(&conn, &[".gitignore".to_string()], &[]);
    let sub = ["generated/sub".to_string()];

    registry.reconcile_since_index(&conn, ReconcileMode::Plain, ReconcileScope::Rescan(&sub));
    assert!(test_plugin::file_changed_requests(alpha).is_empty(), "deferred before the reindex");

    registry.workspace_file_changed(&conn, "alpha", "alpha.mod");
    assert!(test_plugin::bulk_walks(alpha) > 0, "alpha was reindexed");
    registry.reconcile_since_index(&conn, ReconcileMode::Plain, ReconcileScope::Rescan(&sub));

    assert_eq!(test_plugin::file_changed_requests(alpha), vec![DEFERRED_ONE.to_string()]);
    assert_eq!(deferred(&registry, "alpha"), None);
}

/// A deferred file whose own change is routed (a user saved it) is indexed
/// and is no longer deferred; the others stay deferred.
///
/// Control: drop the deferred-set removal in `file_changed` - the saved file
/// stays deferred.
#[test]
fn a_routed_change_of_a_deferred_file_indexes_it_and_forgets_only_it() {
    let (project, _plugins, dirs, registry) = registry_over(&["alpha"]);
    unignore_more_than_the_guard(project.path());
    let conn = index_walked_at(WALKED_AT);
    registry.gitignore_changed(&conn, &[".gitignore".to_string()], &[]);

    registry.route_settled_path(&conn, DEFERRED_ONE.to_string());

    assert_eq!(test_plugin::file_changed_requests(&dirs[0]), vec![DEFERRED_ONE.to_string()]);
    let still = deferred(&registry, "alpha").expect("the other files stay deferred");
    assert!(!still.contains(DEFERRED_ONE));
    assert_eq!(still.len(), GITIGNORE_REINDEX_GUARD);
}

/// A daemon start after an over-guard un-ignore and then another language's
/// reindex (whose swap moves `meta.bulkIndexedAt` past the `.gitignore`
/// edit): the start's recheck still compares against the full walk's
/// `.gitignore` baseline, so it runs the gate and defers the un-ignored
/// files again, and the start's reconcile indexes none of them, while a file
/// created after the recheck is indexed. A registry that never ran the gate
/// stands for the restarted daemon.
///
/// Control: compare with `bulk_indexed_at_unix` in
/// `recheck_gitignores_since_index`, record the baseline in the per-language
/// swap, or drop the deferred-file filter in `reconcile_counted` - the
/// un-ignored files are indexed.
#[test]
fn a_restart_after_an_unignore_and_another_languages_reindex_indexes_none_of_the_deferred_files() {
    let (project, _plugins, dirs, registry) = registry_with_watch_files(&["alpha", "beta"]);
    let alpha = &dirs[0];
    write_file(project.path(), "beta.mod", "");
    write_file(project.path(), "src/b.beta-src", "");
    let conn = walked_store(project.path());
    unignore_more_than_the_guard(project.path());
    let edited = WALKED_AT_SECS + 3600;
    set_mtime(&project.path().join(".gitignore"), edited);
    // The un-ignored files predate the edit, as they would on a real disk.
    for index in 0..GITIGNORE_REINDEX_GUARD {
        set_mtime(&project.path().join(format!("generated/f{index}.alpha-src")), edited - 60);
    }
    set_mtime(&project.path().join(DEFERRED_ONE), edited - 60);

    registry.workspace_file_changed(&conn, "beta", "beta.mod");
    let (bulk, baseline) = conn
        .with(|c| {
            Ok::<_, anyhow::Error>((schema::bulk_indexed_at_unix(c)?, schema::gitignore_baseline_unix(c)?))
        })
        .unwrap();
    assert!(bulk.is_some_and(|bulk| bulk > edited as i64), "beta's swap moved bulkIndexedAt: {bulk:?}");
    assert_eq!(baseline, Some(WALKED_AT_SECS as i64), "a per-language swap leaves the .gitignore baseline");

    registry.recheck_gitignores_since_index(&conn);
    write_file(project.path(), "src/late.alpha-src", "");
    registry.reconcile_since_index(&conn, ReconcileMode::Plain, ReconcileScope::Start);

    assert_eq!(test_plugin::file_changed_requests(alpha), vec!["src/late.alpha-src".to_string()]);
    assert!(!has_baseline(&conn, DEFERRED_ONE), "no un-ignored file is indexed");
}

/// A day: how far from now a fixture's mtime is set, so that no assertion
/// rests on the clock order of two writes.
const DAY_SECS: u64 = 86_400;

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

/// Creates the empty file `relative` under `root` with its mtime at
/// `since_epoch_secs`.
fn write_at(root: &Path, relative: &str, since_epoch_secs: u64) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = fs::File::create(path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(since_epoch_secs)).unwrap();
}

/// Writes `old` alpha files under `generated/` with an mtime a day in the
/// past and `new` alpha files under `generated/new/` with an mtime a day
/// ahead, then an empty root `.gitignore`, edited now: the files the edit
/// un-ignored and files created after it. Returns both sets of paths.
fn unignore_old_and_new(root: &Path, old: usize, new: usize) -> (HashSet<String>, Vec<String>) {
    let now = now_secs();
    let old: HashSet<String> = (0..old).map(|index| format!("generated/f{index}.alpha-src")).collect();
    for file_path in &old {
        write_at(root, file_path, now - DAY_SECS);
    }
    let new: Vec<String> = (0..new).map(|index| format!("generated/new/n{index}.alpha-src")).collect();
    for file_path in &new {
        write_at(root, file_path, now + DAY_SECS);
    }
    write_file(root, ".gitignore", "");
    (old, new)
}

/// A daemon start after an over-guard un-ignore whose directory also holds
/// files newer than the `.gitignore` edit: the recheck defers only the files
/// that predate the edit, and the start's reconcile indexes the newer ones
/// and none of the deferred.
///
/// Control: make `predates_unignore` return `true` - the newer files are
/// deferred too, and the reconcile indexes nothing.
#[test]
fn a_restart_defers_only_the_files_older_than_the_gitignore_edit_and_indexes_the_newer_ones() {
    let (project, _plugins, dirs, registry) = registry_over(&["alpha"]);
    let alpha = &dirs[0];
    let conn = index_walked_at(WALKED_AT);
    let (old, new) = unignore_old_and_new(project.path(), GITIGNORE_REINDEX_GUARD + 1, 3);

    registry.recheck_gitignores_since_index(&conn);
    assert_eq!(deferred(&registry, "alpha"), Some(old), "exactly the files older than the edit");
    registry.reconcile_since_index(&conn, ReconcileMode::Plain, ReconcileScope::Start);

    let mut indexed = test_plugin::file_changed_requests(alpha);
    indexed.sort();
    assert_eq!(indexed, new, "the newer files are indexed as created");
    assert_eq!(test_plugin::bulk_walks(alpha), 0, "alpha was not reindexed whole");
    assert!(!has_baseline(&conn, "generated/f0.alpha-src"), "no deferred file is indexed");
}

/// More files than the guard in the difference, but no more than the guard
/// older than the `.gitignore` edit: the guard does not trip, so the
/// language is reindexed whole and nothing is deferred.
///
/// Control: decide the trip on the whole difference (`added`) instead of the
/// older files' count - alpha is not reindexed.
#[test]
fn an_unignore_over_the_guard_only_with_files_newer_than_the_edit_reindexes_the_language() {
    let (project, _plugins, dirs, registry) = registry_over(&["alpha"]);
    unignore_old_and_new(project.path(), 9_000, 1_500);
    let conn = index_walked_at(WALKED_AT);

    registry.gitignore_changed(&conn, &[".gitignore".to_string()], &[]);

    assert!(!test_plugin::spawns(&dirs[0]).is_empty(), "alpha is reindexed whole");
    assert_eq!(deferred(&registry, "alpha"), None);
}

/// A governing `.gitignore` deleted by the edit has no edit time, so every
/// file under it counts as un-ignored, a file newer than the other
/// governing `.gitignore` included.
///
/// Control: skip a governing `.gitignore` with no edit time in
/// `predates_unignore` - the nested one governs alone and the newer files
/// are not deferred.
#[test]
fn a_deleted_governing_gitignore_defers_every_file_under_it_however_new() {
    let (project, _plugins, dirs, registry) = registry_over(&["alpha"]);
    unignore_old_and_new(project.path(), GITIGNORE_REINDEX_GUARD + 1, 3);
    write_file(project.path(), "generated/.gitignore", "");
    fs::remove_file(project.path().join(".gitignore")).unwrap();
    let conn = index_walked_at(WALKED_AT);

    registry.gitignore_changed(&conn, &[".gitignore".to_string(), "generated/.gitignore".to_string()], &[]);

    let deferred = deferred(&registry, "alpha").expect("the gate tripped the guard");
    assert_eq!(deferred.len(), GITIGNORE_REINDEX_GUARD + 4);
    assert!(deferred.contains("generated/new/n0.alpha-src"));
    assert!(test_plugin::spawns(&dirs[0]).is_empty());
}

/// A gate triggered by links alone has no `.gitignore` edit to compare
/// with: every file it would gain through the link counts as un-ignored,
/// however new.
///
/// Control: count a file with no governing `.gitignore` as newer in
/// `predates_unignore` - nothing is deferred and alpha is reindexed.
#[cfg(unix)]
#[test]
fn a_gate_on_links_alone_defers_every_file_it_would_gain_however_new() {
    let (_project, root, _plugins, dir, registry) = canonical_alpha_registry(&[]);
    unignore_old_and_new(&root, GITIGNORE_REINDEX_GUARD + 1, 3);
    write_file(&root, ".gitignore", "generated/\n");
    link_at(&root, "src/api", "../generated");
    let conn = index_walked_at(WALKED_AT);

    registry.gitignore_changed(&conn, &[], &["src/api".to_string()]);

    let deferred = deferred(&registry, "alpha").expect("the gate tripped the guard");
    assert_eq!(deferred.len(), GITIGNORE_REINDEX_GUARD + 4);
    assert!(deferred.contains("src/api/new/n0.alpha-src"));
    assert!(test_plugin::spawns(&dir).is_empty());
}

/// A file counts as un-ignored when its mtime is not later than the latest
/// edit among the edited `.gitignore` files in its own or an ancestor
/// directory, matched by whole path component; an equal mtime and an
/// unreadable one count as un-ignored.
///
/// Control: compare with the earliest governing edit - `gen/a` reads as
/// newer; match the directory as a string prefix - `generated/x` reads as
/// un-ignored; count an unreadable mtime as newer - `missing` reads as
/// newer.
#[test]
fn a_file_predates_the_latest_edit_of_the_gitignore_files_governing_its_directory() {
    let (project, _plugins, _dirs, registry) = registry_over(&["alpha"]);
    let root = project.path();
    let at = |secs: u64| Some(std::time::UNIX_EPOCH + Duration::from_secs(secs));
    let edits = vec![(String::new(), at(WALKED_AT_SECS)), ("gen".to_string(), at(WALKED_AT_SECS + 7200))];
    for file_path in ["gen/a.alpha-src", "generated/x.alpha-src", "top.alpha-src"] {
        write_at(root, file_path, WALKED_AT_SECS + 3600);
    }
    write_at(root, "same.alpha-src", WALKED_AT_SECS);

    assert!(registry.predates_unignore("gen/a.alpha-src", &edits), "under gen/ its later edit governs");
    assert!(!registry.predates_unignore("generated/x.alpha-src", &edits), "gen/ does not govern generated/");
    assert!(!registry.predates_unignore("top.alpha-src", &edits), "newer than the root's edit");
    assert!(registry.predates_unignore("same.alpha-src", &edits), "an equal mtime predates the edit");
    assert!(registry.predates_unignore("missing.alpha-src", &edits), "an unreadable mtime");
}

/// A `.gitignore` moved into place while the daemon was down keeps an mtime
/// older than the last walk but takes a new change time (POSIX ctime, NTFS
/// ChangeTime): the start's recheck still
/// passes it to the gate, and the gate defers the un-ignored files, whose
/// mtimes lie between the `.gitignore`'s mtime and its move.
///
/// Control: date a `.gitignore` by its mtime alone in `gitignore_edit_time`
/// (or only in `gitignores_newer_than`) - nothing is deferred.
#[test]
fn a_gitignore_moved_in_with_an_old_mtime_still_trips_the_guard_at_the_restart_recheck() {
    let (project, _plugins, dirs, registry) = registry_over(&["alpha"]);
    for index in 0..=GITIGNORE_REINDEX_GUARD {
        write_at(project.path(), &format!("generated/f{index}.alpha-src"), WALKED_AT_SECS - 60);
    }
    write_file(project.path(), ".gitignore", "");
    set_mtime(&project.path().join(".gitignore"), WALKED_AT_SECS - 3600);
    let conn = index_walked_at(WALKED_AT);

    registry.recheck_gitignores_since_index(&conn);

    assert_eq!(deferred(&registry, "alpha").map(|files| files.len()), Some(GITIGNORE_REINDEX_GUARD + 1));
    assert!(test_plugin::spawns(&dirs[0]).is_empty());
}

/// A Rescan rechecks a `.gitignore` whose mtime is older than its watermark
/// when its change time (POSIX ctime, NTFS ChangeTime) is newer (moved into
/// place), and none edited after it.
///
/// Control: date a `.gitignore` by its mtime alone in
/// `gitignores_newer_than` - the moved-in file is not listed.
#[test]
fn a_gitignore_with_an_old_mtime_and_a_new_change_time_is_newer_than_the_watermark() {
    let (project, _plugins, _dirs, registry) = registry_over(&["alpha"]);
    write_file(project.path(), ".gitignore", "");
    set_mtime(&project.path().join(".gitignore"), WALKED_AT_SECS - 3600);

    assert_eq!(registry.gitignores_newer_than(WALKED_AT_SECS as i64), vec![".gitignore".to_string()]);
    assert!(registry.gitignores_newer_than((now_secs() + DAY_SECS) as i64).is_empty());
}

/// A `.gitignore` written now and then backdated keeps the change time of
/// the backdating, so its edit time is the change time; one whose mtime lies
/// ahead of the change time is dated by the mtime; a missing file has none.
///
/// Control: return `modified` alone from `gitignore_edit_time` - the
/// backdated file is dated by its old mtime.
#[test]
fn a_gitignore_edit_time_is_the_later_of_its_mtime_and_its_change_time() {
    let project = tempfile::tempdir().unwrap();
    let path = project.path().join(".gitignore");
    // Margin for file systems that store times coarser than the clock.
    let before = std::time::SystemTime::now() - Duration::from_secs(2);
    write_file(project.path(), ".gitignore", "");

    set_mtime(&path, WALKED_AT_SECS - 3600);
    let edited = gitignore_edit_time(&path).expect("a readable .gitignore has an edit time");
    assert!(edited >= before, "an old mtime: dated by the change time, got {edited:?}");

    let ahead = now_secs() + DAY_SECS;
    set_mtime(&path, ahead);
    assert_eq!(gitignore_edit_time(&path), Some(std::time::UNIX_EPOCH + Duration::from_secs(ahead)));

    assert_eq!(gitignore_edit_time(&project.path().join("missing")), None);
}

/// FILETIME counts 100 ns ticks from 1601-01-01 UTC; zero (FAT/exFAT keep no
/// change time) and negative values are no time at all.
///
/// Control: drop the `t > 0` filter in `filetime_to_system_time` - zero
/// reads as 1601-01-01.
#[test]
fn a_filetime_converts_from_the_1601_epoch_and_a_non_positive_one_is_none() {
    const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
    assert_eq!(filetime_to_system_time(UNIX_EPOCH_TICKS), Some(std::time::UNIX_EPOCH));
    assert_eq!(
        filetime_to_system_time(UNIX_EPOCH_TICKS + 1),
        Some(std::time::UNIX_EPOCH + Duration::from_nanos(100))
    );
    assert_eq!(
        filetime_to_system_time(UNIX_EPOCH_TICKS + WALKED_AT_SECS as i64 * 10_000_000 + 12_345_678),
        Some(std::time::UNIX_EPOCH + Duration::new(WALKED_AT_SECS + 1, 234_567_800))
    );
    assert_eq!(filetime_to_system_time(0), None);
    assert_eq!(filetime_to_system_time(-1), None);
    assert_eq!(filetime_to_system_time(i64::MIN), None);
}

/// The NTFS ChangeTime of a file written now is now, and stays now after its
/// mtime is set back; a path that cannot be opened has none.
///
/// Control: return `None` from `windows_change_time` - no change time.
#[cfg(windows)]
#[test]
fn the_windows_change_time_of_a_backdated_file_is_the_backdating() {
    let project = tempfile::tempdir().unwrap();
    let path = project.path().join(".gitignore");
    let before = std::time::SystemTime::now() - Duration::from_secs(2);
    write_file(project.path(), ".gitignore", "");
    set_mtime(&path, WALKED_AT_SECS - 3600);

    let changed = windows_change_time(&path).expect("an NTFS file has a change time");
    assert!(changed >= before, "change time {changed:?} is older than the backdating");
    assert_eq!(windows_change_time(&project.path().join("missing")), None);
}

/// A `.gitignore` whose mtime and creation time both predate the walk,
/// renamed into the project, is newer than the walk: only its ChangeTime
/// says it moved, the creation time does not.
///
/// Control: date the `.gitignore` by `metadata.created()` instead of
/// `windows_change_time` in `gitignore_edit_time` - it is not listed.
#[cfg(windows)]
#[test]
fn a_gitignore_renamed_in_with_an_old_mtime_and_creation_time_is_newer_than_the_watermark() {
    use std::os::windows::fs::FileTimesExt;
    let (project, _plugins, _dirs, registry) = registry_over(&["alpha"]);
    let outside = tempfile::tempdir().unwrap();
    let staged = outside.path().join(".gitignore");
    let old = std::time::UNIX_EPOCH + Duration::from_secs(WALKED_AT_SECS - 3600);
    let file = fs::File::create(&staged).unwrap();
    file.set_times(fs::FileTimes::new().set_modified(old).set_created(old)).unwrap();
    drop(file);

    let moved = project.path().join(".gitignore");
    fs::rename(&staged, &moved).unwrap();

    let metadata = fs::metadata(&moved).unwrap();
    assert_eq!(metadata.modified().unwrap(), old, "the rename keeps the old mtime");
    assert_eq!(metadata.created().unwrap(), old, "the rename keeps the old creation time");
    assert_eq!(registry.gitignores_newer_than(WALKED_AT_SECS as i64), vec![".gitignore".to_string()]);
}
