use super::*;

use std::sync::atomic::AtomicBool;

use crate::embedding::EmbeddingPipeline;

/// A project with no config.toml (`ProjectConfig::default()`) must
/// resolve to exactly the pre-config defaults - task #38's behavior,
/// unchanged now that config is wired in.
#[test]
fn a_default_config_resolves_to_the_documented_defaults() {
    let resolved = IdleTimeouts::from_config_and_overrides(&ProjectConfig::default(), None, None);
    assert_eq!(resolved, IdleTimeouts::default());
    assert_eq!(resolved.plugin, Some(DEFAULT_PLUGIN_IDLE));
    assert_eq!(resolved.core, Some(DEFAULT_CORE_IDLE));
}

/// The acceptance criterion at the unit level: a config.toml with a
/// shortened `plugin.idleTimeoutMinutes` actually produces a shortened
/// plugin timer, not the hardcoded default.
#[test]
fn a_configured_plugin_idle_timeout_overrides_the_default() {
    let config = ProjectConfig {
        plugin: crate::config::PluginConfig { idle_timeout_minutes: 5, memory_limit_mb: None },
        ..ProjectConfig::default()
    };
    let resolved = IdleTimeouts::from_config_and_overrides(&config, None, None);
    assert_eq!(resolved.plugin, Some(Duration::from_secs(5 * 60)));
    // The core timeout is untouched by a config that only sets [plugin].
    assert_eq!(resolved.core, Some(DEFAULT_CORE_IDLE));
}

/// Same claim, for `daemon.coreIdleTimeoutHours`.
#[test]
fn a_configured_core_idle_timeout_overrides_the_default() {
    let config = ProjectConfig {
        daemon: crate::config::DaemonConfig { core_idle_timeout_hours: 2 },
        ..ProjectConfig::default()
    };
    let resolved = IdleTimeouts::from_config_and_overrides(&config, None, None);
    assert_eq!(resolved.core, Some(Duration::from_secs(2 * 60 * 60)));
    assert_eq!(resolved.plugin, Some(DEFAULT_PLUGIN_IDLE));
}

/// The test-only env override still wins over a configured value - the
/// same precedence it always had over the hardcoded default, now proven
/// against a config that disagrees with it too.
#[test]
fn the_env_override_still_wins_over_a_configured_value() {
    let config = ProjectConfig {
        plugin: crate::config::PluginConfig { idle_timeout_minutes: 5, memory_limit_mb: None },
        ..ProjectConfig::default()
    };
    let resolved = IdleTimeouts::from_config_and_overrides(&config, Some("250"), None);
    assert_eq!(resolved.plugin, Some(Duration::from_millis(250)));
}

/// Both idle timers read `0` as "never idle out", not as their default.
#[test]
fn a_zero_override_turns_both_idle_timers_off() {
    let resolved = IdleTimeouts::from_config_and_overrides(&ProjectConfig::default(), Some("0"), Some("0"));
    assert_eq!(resolved, IdleTimeouts { plugin: None, core: None });
}

#[test]
fn an_override_is_read_as_milliseconds() {
    let resolved =
        IdleTimeouts::from_config_and_overrides(&ProjectConfig::default(), Some(" 250 "), Some("40"));
    assert_eq!(resolved.plugin, Some(Duration::from_millis(250)));
    assert_eq!(resolved.core, Some(Duration::from_millis(40)));
}

/// A typo must not silently disable a timer, and must not stop the daemon.
#[test]
fn an_unparseable_override_falls_back_to_the_configured_value() {
    let config = ProjectConfig {
        plugin: crate::config::PluginConfig { idle_timeout_minutes: 5, memory_limit_mb: None },
        daemon: crate::config::DaemonConfig { core_idle_timeout_hours: 2 },
        ..ProjectConfig::default()
    };
    let resolved = IdleTimeouts::from_config_and_overrides(&config, Some("10 minutes"), Some("abc"));
    assert_eq!(resolved.plugin, Some(Duration::from_secs(5 * 60)));
    assert_eq!(resolved.core, Some(Duration::from_secs(2 * 60 * 60)));
}

#[test]
fn the_monitor_tick_is_clamped_at_both_ends() {
    let production = IdleTimeouts::default();
    assert_eq!(production.tick(), MAX_TICK, "a quarter of an hour is too coarse to be useful");

    let tiny = IdleTimeouts { plugin: Some(Duration::from_millis(4)), core: Some(DEFAULT_CORE_IDLE) };
    assert_eq!(tiny.tick(), MIN_TICK, "a short test timeout must not become a spin loop");

    let test_sized = IdleTimeouts { plugin: Some(Duration::from_millis(800)), core: Some(DEFAULT_CORE_IDLE) };
    assert_eq!(test_sized.tick(), Duration::from_millis(200));
}

#[test]
fn both_timers_off_still_yields_a_sane_tick() {
    assert_eq!(IdleTimeouts { plugin: None, core: None }.tick(), MAX_TICK);
}

/// The healthy case, which is every tick of every daemon that is not
/// orphaned: both paths resolve, and nothing is reported.
#[test]
fn a_project_root_and_executable_that_both_exist_are_not_an_orphan() {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let exe = tempfile::NamedTempFile::new().expect("failed to create a stand-in executable");

    assert_eq!(orphan_check(project.path(), Ok(exe.path().to_path_buf()), None), None);
}

/// GM-320's first arm, and the one the four hand-cleared daemons were in:
/// the checkout the daemon was serving is gone.
#[test]
fn a_deleted_project_root_is_an_orphan() {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let root = project.path().to_path_buf();
    let exe = tempfile::NamedTempFile::new().expect("failed to create a stand-in executable");
    project.close().expect("failed to delete the project root");

    assert_eq!(
        orphan_check(&root, Ok(exe.path().to_path_buf()), None),
        Some(Orphaned::ProjectRoot(root.clone()))
    );
    // The log line has to name the root, or an operator with several
    // daemons cannot tell which one just went.
    assert!(
        Orphaned::ProjectRoot(root.clone()).to_string().contains(&root.display().to_string()),
        "the reason must name the root it judged"
    );
}

/// The second arm: a `cargo clean`, a deleted worktree, a `/tmp` build
/// swept away. The root is deliberately left intact here, so the only
/// thing that can produce a verdict is the executable.
#[test]
fn a_deleted_executable_is_an_orphan_even_with_the_project_root_intact() {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let exe_dir = tempfile::tempdir().expect("failed to create an executable directory");
    let exe = exe_dir.path().join("g-mesh");
    fs::write(&exe, b"not really a binary").expect("failed to create a stand-in executable");

    assert_eq!(orphan_check(project.path(), Ok(exe.clone()), None), None, "nothing is missing yet");

    fs::remove_file(&exe).expect("failed to delete the stand-in executable");
    assert_eq!(orphan_check(project.path(), Ok(exe.clone()), None), Some(Orphaned::Executable(exe)));
}

/// A `current_exe()` that failed is not evidence that anything is missing,
/// and this decision ends a process - so "cannot tell" must read exactly
/// like "nothing is wrong". The intact project root is what makes this
/// test about the executable branch alone.
#[test]
fn an_unresolvable_executable_is_never_treated_as_a_missing_one() {
    let project = tempfile::tempdir().expect("failed to create a project root");

    let unresolvable = Err(io::Error::new(io::ErrorKind::PermissionDenied, "cannot read /proc/self/exe"));
    assert_eq!(orphan_check(project.path(), unresolvable, None), None);
}

/// A deleted checkout takes its `target/` with it, so both arms are true
/// at once - and the one worth logging is the project, not the binary that
/// was inside it.
#[test]
fn a_root_that_is_gone_is_reported_ahead_of_an_executable_that_is_also_gone() {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let root = project.path().to_path_buf();
    let exe = root.join("target/debug/g-mesh");
    project.close().expect("failed to delete the project root");

    assert_eq!(orphan_check(&root, Ok(exe), None), Some(Orphaned::ProjectRoot(root)));
}

/// The pid of a process that has run, exited and been reaped by this test,
/// so nothing can still be answering to it (short of pid reuse, which the
/// kernel does not do this soon). Stands in for a test process that died.
fn an_exited_and_reaped_pid() -> u32 {
    #[cfg(unix)]
    let mut child = std::process::Command::new("true");
    #[cfg(windows)]
    let mut child = {
        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/C", "exit 0"]);
        cmd
    };
    let mut child = child
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("failed to spawn a short-lived helper");
    let pid = child.id();
    child.wait().expect("failed to reap the short-lived helper");
    assert!(!crate::process::is_alive(pid), "a reaped helper must read as gone");
    pid
}

/// The name is part of the contract with the test suite's `Lifeline` helper
/// and with anyone reading a daemon's environment.
#[test]
fn the_lifeline_variable_has_its_documented_name() {
    assert_eq!(LIFELINE_PID_ENV, "G_MESH_LIFELINE_PID");
}

/// A lifeline that is still running is no reason to stop: this test's own
/// process is alive by construction.
#[test]
fn a_live_lifeline_is_not_an_orphan() {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let exe = tempfile::NamedTempFile::new().expect("failed to create a stand-in executable");

    assert_eq!(orphan_check(project.path(), Ok(exe.path().to_path_buf()), Some(std::process::id())), None);
}

/// The test process that started this daemon is gone, so nothing will
/// ever tear the daemon down - it has to notice by itself. Root and executable
/// are intact, so the lifeline is the only thing that can produce a verdict.
#[test]
fn an_exited_lifeline_is_an_orphan() {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let exe = tempfile::NamedTempFile::new().expect("failed to create a stand-in executable");
    let gone = an_exited_and_reaped_pid();

    assert_eq!(
        orphan_check(project.path(), Ok(exe.path().to_path_buf()), Some(gone)),
        Some(Orphaned::Lifeline(gone))
    );
}

/// The log line has to say which pid it judged and where that pid came from,
/// or a daemon that stopped for this reason looks like it stopped for none.
#[test]
fn a_gone_lifeline_names_its_pid_and_variable() {
    let reason = Orphaned::Lifeline(4242).to_string();
    assert!(reason.contains("4242"), "the reason must name the pid: {reason}");
    assert!(reason.contains(LIFELINE_PID_ENV), "the reason must name the variable: {reason}");
}

/// No lifeline (production) is never evidence, whatever else is true: with
/// root and exe intact, and with an exe that cannot be resolved.
#[test]
fn no_lifeline_is_never_evidence() {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let exe = tempfile::NamedTempFile::new().expect("failed to create a stand-in executable");

    assert_eq!(orphan_check(project.path(), Ok(exe.path().to_path_buf()), None), None);
    let unresolvable = Err(io::Error::new(io::ErrorKind::PermissionDenied, "cannot read /proc/self/exe"));
    assert_eq!(orphan_check(project.path(), unresolvable, None), None);
}

/// A deleted checkout is still the fact worth logging, even when the test
/// process that started the daemon is gone too.
#[test]
fn a_root_that_is_gone_is_reported_ahead_of_a_lifeline_that_is_also_gone() {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let root = project.path().to_path_buf();
    let exe = tempfile::NamedTempFile::new().expect("failed to create a stand-in executable");
    project.close().expect("failed to delete the project root");
    let gone = an_exited_and_reaped_pid();

    assert_eq!(
        orphan_check(&root, Ok(exe.path().to_path_buf()), Some(gone)),
        Some(Orphaned::ProjectRoot(root))
    );
}

/// The executable is judged before the lifeline too: the lifeline is judged last.
#[test]
fn an_executable_that_is_gone_is_reported_ahead_of_a_lifeline_that_is_also_gone() {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let exe_dir = tempfile::tempdir().expect("failed to create an executable directory");
    let exe = exe_dir.path().join("g-mesh");
    let gone = an_exited_and_reaped_pid();

    assert_eq!(orphan_check(project.path(), Ok(exe.clone()), Some(gone)), Some(Orphaned::Executable(exe)));
}

/// A `current_exe()` that failed says nothing about the executable, and it
/// must not hide the lifeline either: the lifeline is still judged.
#[test]
fn an_unresolvable_executable_does_not_hide_a_gone_lifeline() {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let gone = an_exited_and_reaped_pid();

    let unresolvable = Err(io::Error::new(io::ErrorKind::PermissionDenied, "cannot read /proc/self/exe"));
    assert_eq!(orphan_check(project.path(), unresolvable, Some(gone)), Some(Orphaned::Lifeline(gone)));

    let unresolvable = Err(io::Error::new(io::ErrorKind::PermissionDenied, "cannot read /proc/self/exe"));
    assert_eq!(orphan_check(project.path(), unresolvable, Some(std::process::id())), None);
}

/// Unset is production and reads as no lifeline; a value that does not parse
/// as a pid is ignored rather than read as a dead one, so a malformed
/// variable can never end a daemon. A well-formed pid (whitespace trimmed)
/// is read as itself, which is what makes the `None`s above mean "rejected"
/// rather than "never read".
#[test]
fn only_a_well_formed_pid_in_the_environment_is_a_lifeline() {
    assert_eq!(lifeline_pid_from(None), None, "unset");

    for garbage in ["", "   ", "not-a-pid", "-1", "12abc", "1.5", "99999999999999999999"] {
        assert_eq!(lifeline_pid_from(Some(garbage)), None, "{garbage:?} must not read as a lifeline");
    }

    assert_eq!(lifeline_pid_from(Some(" 4242\n")), Some(4242));
}

/// The discriminating half of [`is_definitely_gone`]: a path whose *parent*
/// does not exist is itself absent, while a path that is merely empty, or
/// a directory, is present. Only `NotFound` may ever end a daemon.
#[test]
fn only_a_positively_absent_path_reads_as_gone() {
    let dir = tempfile::tempdir().expect("failed to create a directory");
    assert!(!is_definitely_gone(dir.path()), "a directory that exists is not gone");

    let empty = dir.path().join("empty");
    fs::write(&empty, b"").expect("failed to create an empty file");
    assert!(!is_definitely_gone(&empty), "an empty file is still a file");

    assert!(is_definitely_gone(&dir.path().join("no/such/path")));
}

#[test]
fn a_disabled_core_timeout_never_reports_an_idle_core() {
    let core = CoreActivity::new();
    std::thread::sleep(Duration::from_millis(5));
    assert_eq!(core.idle_beyond(None), None);
}

#[test]
fn an_unattended_core_reports_idle_once_its_timeout_elapses() {
    let core = CoreActivity::new();
    assert_eq!(core.idle_beyond(Some(Duration::from_secs(60))), None, "it has only just started");

    std::thread::sleep(Duration::from_millis(20));
    let idle = core.idle_beyond(Some(Duration::from_millis(10))).expect("nothing is attached");
    assert!(idle >= Duration::from_millis(10), "reported idle time must be the real one: {idle:?}");
}

/// The guarantee that keeps a long-lived editor session's core alive.
#[test]
fn a_live_connection_holds_the_core_open_however_quiet_it_is() {
    let core = CoreActivity::new();
    let guard = core.connection_opened();
    std::thread::sleep(Duration::from_millis(20));

    assert_eq!(
        core.idle_beyond(Some(Duration::from_millis(1))),
        None,
        "a client is attached, so the core is not idle no matter how long it has been silent"
    );

    drop(guard);
    // Dropping restarts the clock rather than exposing the silence that
    // came before it - the disconnect is itself the most recent activity.
    assert_eq!(core.idle_beyond(Some(Duration::from_millis(10))), None);
    std::thread::sleep(Duration::from_millis(20));
    assert!(core.idle_beyond(Some(Duration::from_millis(10))).is_some());
}

#[test]
fn a_request_restarts_the_idle_clock() {
    let core = CoreActivity::new();
    std::thread::sleep(Duration::from_millis(20));
    core.request();
    assert_eq!(core.idle_beyond(Some(Duration::from_millis(15))), None);
}

/// One [`supervise`] exit over a state directory whose phase and progress
/// files an [`IndexingStatus`] keeps rewriting from another thread, as the
/// activation thread does while an orphaned daemon tears down (GM-605).
/// `orphan` picks the exit: a deleted project root, or an idle core.
///
/// Asserts only what `supervise` guarantees once it has returned:
/// `detach_state_files` ran before `release_state_files`, and each writer
/// holds its mutex across its whole write, so no write is in flight or can
/// start and the directory holds nothing - not while the writer is still
/// running, and not after one more phase change on this thread.
fn supervise_exit_leaves_no_state_file_behind(orphan: bool) {
    use crate::daemon::plugin_host::PluginRegistry;
    use crate::indexing_status::{IndexingStatus, Phase};
    use crate::plugin_manifest::DiscoveredPlugins;

    let project = tempfile::tempdir().expect("failed to create a project root");
    let state = tempfile::tempdir().expect("failed to create a state dir");
    let state_dir = state.path();
    let registry = PluginRegistry::new(
        project.path(),
        state_dir.to_path_buf(),
        DiscoveredPlugins::default(),
        None,
        None,
        Arc::new(EmbeddingPipeline::disabled()),
    );
    let core = CoreActivity::new();
    let indexing = IndexingStatus::structural();
    indexing.attach_phase_file(StateDir::at(state_dir).phase_file());
    indexing.attach_progress_file_every(StateDir::at(state_dir).progress_file(), Duration::ZERO);

    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let indexing = indexing.clone();
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                indexing.set_phase(Phase::Embedding);
                indexing.add_embed_done(1);
                indexing.set_phase(Phase::Ready);
            }
        })
    };

    // The shortest tick (MIN_TICK) for both exits; the orphan check runs first in
    // every tick, so a deleted root ends it as orphaned before the idle check.
    let timeouts = if orphan {
        IdleTimeouts { plugin: Some(Duration::from_millis(200)), core: None }
    } else {
        IdleTimeouts { plugin: None, core: Some(Duration::from_millis(1)) }
    };
    let project_root = project.path().to_path_buf();
    if orphan {
        project.close().expect("failed to delete the project root");
    }
    let (_accept_alive, accept_loop) = std::sync::mpsc::channel::<Result<()>>();
    let exit = supervise(&project_root, state_dir, &registry, &core, Some(&indexing), timeouts, accept_loop)
        .expect("supervise must exit cleanly");
    if orphan {
        assert_eq!(exit, Exit::Orphaned(Orphaned::ProjectRoot(project_root)));
    } else {
        assert_eq!(exit, Exit::Idle);
    }

    let listing =
        || -> Vec<_> { fs::read_dir(state_dir).unwrap().map(|entry| entry.unwrap().file_name()).collect() };
    let with_writer_running = listing();
    indexing.set_phase(Phase::Ready);
    let after_a_phase_change = listing();
    stop.store(true, Ordering::Relaxed);
    writer.join().expect("the writer thread panicked");
    assert!(
        with_writer_running.is_empty() && after_a_phase_change.is_empty(),
        "the state dir must stay empty once supervise returns: {with_writer_running:?} then {after_a_phase_change:?}"
    );
}

/// GM-605: the orphan exit detaches the phase and progress files before it
/// releases them. Repeated so a detach that lands after the release (a
/// writer slipping into the gap) has many chances to show.
#[test]
fn the_orphan_exit_detaches_the_state_files_before_releasing_them() {
    for _ in 0..40 {
        supervise_exit_leaves_no_state_file_behind(true);
    }
}

/// GM-605: the idle exit does the same as the orphan exit.
#[test]
fn the_idle_exit_detaches_the_state_files_before_releasing_them() {
    for _ in 0..40 {
        supervise_exit_leaves_no_state_file_behind(false);
    }
}
