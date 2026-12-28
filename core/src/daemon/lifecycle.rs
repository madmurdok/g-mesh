//! The daemon's two idle timers, and the state each one owns. Decisions:
//! `docs/adr/0004-daemon-lifecycle.md`.
//!
//! - The **plugin** sleeps after `plugin.idleTimeoutMinutes` (default 1h)
//!   without work. While it is asleep, watcher events go into a dirty-file
//!   queue *unprocessed*; the next request that would read a stale graph wakes
//!   the plugin and replays exactly that queue, not a rescan of the project.
//! - The **core** (socket listener, SQLite handle, fs watcher) exits only on
//!   `g-mesh stop`, a reboot, or `daemon.coreIdleTimeoutHours` (default 24h)
//!   with no MCP traffic and no attached client.
//!
//! [`supervise`] wakes every `IdleTimeouts::tick` (30s with the defaults) and
//! runs, in order: [`orphan_check`] (an orphan exits within one tick, client
//! attached or not), each plugin's idle sleep, each plugin's `memoryLimitMb`
//! check (a breaker on a sustained overage, not a ceiling), then the core's
//! idle exit. The daemon installs no signal handler: `SIGTERM` kills it and
//! its plugin tree (`core/tests/it/daemon_sigterm.rs`).

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};

use crate::config::ProjectConfig;
use crate::paths::state_dir::StateDir;

/// `plugin.idleTimeoutMinutes`'s default.
pub const DEFAULT_PLUGIN_IDLE: Duration = Duration::from_secs(60 * 60);

/// `daemon.coreIdleTimeoutHours`'s default.
pub const DEFAULT_CORE_IDLE: Duration = Duration::from_secs(24 * 60 * 60);

/// Overrides the plugin's idle timeout, in milliseconds, for the test suite;
/// real installs never set it. `0` disables the timer (the plugin never sleeps).
pub const PLUGIN_IDLE_ENV: &str = crate::knobs::PLUGIN_IDLE_MS.name;

/// The core's equivalent of [`PLUGIN_IDLE_ENV`]; `0` means never exit on idleness.
pub const CORE_IDLE_ENV: &str = crate::knobs::CORE_IDLE_MS.name;

/// Test-only: the pid of a process this daemon must not outlive. The
/// integration tests set it to their own pid on every `g-mesh` they start
/// (a shim passes it on to the daemon it detaches), so a test process that
/// dies without teardown (SIGKILL, a nextest timeout, ctrl-c) does not leave
/// its daemon running: [`supervise`] shuts down within one tick once that pid
/// is gone. Unset in production, where it changes nothing; a value that does
/// not parse as a pid is ignored.
pub const LIFELINE_PID_ENV: &str = crate::knobs::LIFELINE_PID.name;

/// Lower bound on the tick, so a very short timeout never becomes a spin loop.
const MIN_TICK: Duration = Duration::from_millis(50);
/// Upper bound on the tick, so shutdown conditions are noticed within 30s.
const MAX_TICK: Duration = Duration::from_secs(30);

/// Both idle timeouts, resolved once at daemon startup. `None` means the timer
/// is off, which is also how a configured `0` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleTimeouts {
    pub plugin: Option<Duration>,
    pub core: Option<Duration>,
}

impl Default for IdleTimeouts {
    fn default() -> Self {
        Self { plugin: Some(DEFAULT_PLUGIN_IDLE), core: Some(DEFAULT_CORE_IDLE) }
    }
}

impl IdleTimeouts {
    /// `config`'s timeouts (`ProjectConfig::default()`'s 60 / 24 equal this module's
    /// defaults), unless the test-only env overrides name something else.
    pub fn from_config(config: &ProjectConfig) -> Self {
        Self::from_config_and_overrides(
            config,
            crate::knobs::string_raw(&crate::knobs::PLUGIN_IDLE_MS).as_deref(),
            crate::knobs::string_raw(&crate::knobs::CORE_IDLE_MS).as_deref(),
        )
    }

    /// [`from_config`](Self::from_config) with the raw values of
    /// [`PLUGIN_IDLE_ENV`] and [`CORE_IDLE_ENV`] given rather than read, so a
    /// test can supply them without writing variables every other thread in
    /// the process reads.
    fn from_config_and_overrides(
        config: &ProjectConfig,
        plugin_env: Option<&str>,
        core_env: Option<&str>,
    ) -> Self {
        let plugin_default = Duration::from_secs(config.plugin.idle_timeout_minutes.saturating_mul(60));
        let core_default = Duration::from_secs(config.daemon.core_idle_timeout_hours.saturating_mul(60 * 60));
        Self {
            plugin: crate::knobs::millis_from(
                plugin_env,
                PLUGIN_IDLE_ENV,
                crate::knobs::ZeroIs::Off,
                plugin_default,
            ),
            core: crate::knobs::millis_from(core_env, CORE_IDLE_ENV, crate::knobs::ZeroIs::Off, core_default),
        }
    }

    /// How often [`supervise`] wakes: a quarter of the shorter timeout, clamped
    /// to [`MIN_TICK`]..[`MAX_TICK`], so a timeout overshoots by at most a quarter.
    fn tick(&self) -> Duration {
        match [self.plugin, self.core].into_iter().flatten().min() {
            Some(shortest) => (shortest / 4).clamp(MIN_TICK, MAX_TICK),
            // Nothing to time, but the loop still has to notice a stopped accept loop.
            None => MAX_TICK,
        }
    }
}

/// When the core last had anything to do, and how many clients are attached.
/// A live connection holds the core open and the idle clock starts only once
/// the last one goes away: a core that exits under a connected client takes
/// its tool surface with it, and the client cannot know to reconnect.
pub struct CoreActivity {
    last_request: Mutex<Instant>,
    live_connections: AtomicUsize,
}

impl CoreActivity {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { last_request: Mutex::new(Instant::now()), live_connections: AtomicUsize::new(0) })
    }

    /// Records that the core just did something a user asked for; called per tool
    /// call rather than per connection, like `mcp::GMeshMcpServer::mark_used`.
    pub fn request(&self) {
        *self.last_request.lock().unwrap() = Instant::now();
    }

    /// Registers an accepted connection for as long as the returned guard lives.
    pub fn connection_opened(self: &Arc<Self>) -> ConnectionGuard {
        self.live_connections.fetch_add(1, Ordering::SeqCst);
        self.request();
        ConnectionGuard(Arc::clone(self))
    }

    /// `Some(how long it has been idle)` once every condition for a clean
    /// idle exit holds; `None` while the timer is off, a client is attached,
    /// or the timeout has not elapsed.
    pub fn idle_beyond(&self, timeout: Option<Duration>) -> Option<Duration> {
        let timeout = timeout?;
        if self.live_connections.load(Ordering::SeqCst) > 0 {
            return None;
        }
        let idle = self.last_request.lock().unwrap().elapsed();
        (idle >= timeout).then_some(idle)
    }
}

/// A reason this daemon can never serve anyone again, as opposed to nobody
/// asking right now. Carries the path it judged so the log line names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Orphaned {
    /// The canonicalized project root, under which every path this daemon serves lives, is gone.
    ProjectRoot(PathBuf),
    /// The executable this process was started from is gone, so no shim can
    /// compare its build (`daemon::build_stamp` reads that file's mtime).
    Executable(PathBuf),
    /// The process named by [`LIFELINE_PID_ENV`] (a test run) is gone.
    Lifeline(u32),
}

impl fmt::Display for Orphaned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProjectRoot(path) => {
                write!(f, "the project root {} no longer exists", path.display())
            }
            Self::Executable(path) => {
                write!(f, "the executable this daemon was started from ({}) no longer exists", path.display())
            }
            Self::Lifeline(pid) => {
                write!(f, "the lifeline process {pid} ({LIFELINE_PID_ENV}) is no longer running")
            }
        }
    }
}

/// Whether this daemon has outlived the thing it exists to serve. `exe` is
/// passed in (`std::env::current_exe()` in production) so tests can script
/// it. The root is judged first: a deleted checkout takes its `target/` with
/// it, and the project is the fact worth logging. A failed `current_exe()` is
/// not evidence and never ends the process. `lifeline` (the parsed
/// [`LIFELINE_PID_ENV`], see [`lifeline_pid`]) is judged last; `None` is
/// never evidence.
pub fn orphan_check(
    project_root: &Path,
    exe: io::Result<PathBuf>,
    lifeline: Option<u32>,
) -> Option<Orphaned> {
    if is_definitely_gone(project_root) {
        return Some(Orphaned::ProjectRoot(project_root.to_path_buf()));
    }
    if let Ok(exe) = exe {
        if is_definitely_gone(&exe) {
            return Some(Orphaned::Executable(exe));
        }
    }
    match lifeline {
        Some(pid) if !crate::process::is_alive(pid) => Some(Orphaned::Lifeline(pid)),
        _ => None,
    }
}

/// [`LIFELINE_PID_ENV`] as a pid: `None` when unset (production) or when the
/// value does not parse, so a malformed variable never ends the process.
fn lifeline_pid() -> Option<u32> {
    lifeline_pid_from(crate::knobs::string_raw(&crate::knobs::LIFELINE_PID).as_deref())
}

/// [`lifeline_pid`] over the variable's raw value, given rather than read.
fn lifeline_pid_from(raw: Option<&str>) -> Option<u32> {
    crate::knobs::parsed_from(raw)
}

/// `true` only for a path the filesystem positively reports as absent
/// (`NotFound`). Not `Path::exists()`, which is `false` for every stat failure
/// (permissions, I/O errors, a timed-out mount) and would end the process on a
/// guess. `fs::metadata` follows symlinks: a dangling one counts as gone.
fn is_definitely_gone(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(_) => false,
        Err(err) => err.kind() == io::ErrorKind::NotFound,
    }
}

/// Keeps the core alive for one connection's lifetime, and restarts the idle
/// clock when it ends: a disconnect is recent activity, not the start of silence.
pub struct ConnectionGuard(Arc<CoreActivity>);

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.0.live_connections.fetch_sub(1, Ordering::SeqCst);
        self.0.request();
    }
}

/// The daemon's main thread once startup is over: runs the tick (see the
/// module doc) for every language in the registry until the accept loop
/// stops, the core's idle timeout expires, or the daemon is orphaned.
/// `Ok(exit)` means the process should end; the next shim cold-starts a fresh
/// daemon. Every return ends the rest of the process group first
/// ([`end_process_group`]). Every exit is a `return` after [`sleep_now`] on every plugin, never
/// a `std::process::exit`: the watcher thread holds the supervisor's lock for
/// a file change's whole round trip including its commit, so the sleep cannot
/// return until that transaction is durable.
///
/// `indexing`, when given, is detached from its phase and progress files
/// before the orphan and idle exits release the state files
/// ([`IndexingStatus::detach_state_files`]): the activation thread is not
/// stopped by the teardown and would otherwise write them back into a state
/// directory being purged (GM-605). `daemon::run` passes its status; the front
/// daemon has none.
///
/// [`sleep_now`]: PluginSupervisor::sleep_now
/// [`IndexingStatus::detach_state_files`]: crate::indexing_status::IndexingStatus::detach_state_files
pub fn supervise(
    project_root: &Path,
    state_dir: &Path,
    registry: &crate::daemon::plugin_host::PluginRegistry,
    core: &CoreActivity,
    indexing: Option<&crate::indexing_status::IndexingStatus>,
    timeouts: IdleTimeouts,
    accept_loop: Receiver<Result<()>>,
) -> Result<Exit> {
    let tick = timeouts.tick();
    // Read once: the variable is fixed for the process's lifetime.
    let lifeline = lifeline_pid();
    loop {
        match accept_loop.recv_timeout(tick) {
            // The accept loop only ever ends by failing; its error is the daemon's.
            Ok(result) => {
                end_process_group();
                return result.map(|()| Exit::Idle);
            }
            Err(RecvTimeoutError::Disconnected) => {
                end_process_group();
                bail!("the daemon's MCP accept loop panicked");
            }
            Err(RecvTimeoutError::Timeout) => {}
        }

        // First in the tick: an orphan has nothing left to time and no reason to
        // pay for a `sysinfo` scan on its way out.
        if let Some(orphan) = orphan_check(project_root, std::env::current_exe(), lifeline) {
            crate::log_role!(
                "{orphan} - shutting down; nothing can ask this daemon for \
                 anything again, and a fresh one will be started if the project comes back"
            );
            // The same teardown as the idle exit below.
            registry.sleep_all_now("the core has been orphaned and is shutting down");
            end_process_group();
            if let Some(indexing) = indexing {
                indexing.detach_state_files();
            }
            release_state_files(state_dir);
            return Ok(Exit::Orphaned(orphan));
        }

        registry.sleep_if_idle_all();
        // A `Vec` walk and nothing more while `memoryLimitMb` is unset everywhere.
        registry.check_memory_limits_all();

        if let Some(idle) = core.idle_beyond(timeouts.core) {
            crate::log_role!(
                "no MCP requests for {idle:?} - shutting down; the next request \
                 will start a fresh daemon for this project"
            );
            registry.sleep_all_now("the core is shutting down");
            end_process_group();
            if let Some(indexing) = indexing {
                indexing.detach_state_files();
            }
            release_state_files(state_dir);
            return Ok(Exit::Idle);
        }
    }
}

/// Why [`supervise`] returned `Ok`: the caller purges the state directory
/// only for [`Orphaned::ProjectRoot`], after it has released the
/// singleton lock (see [`purge_state_dir`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Exit {
    /// Idle past the core timeout, or the accept loop ended without an error.
    Idle,
    /// [`orphan_check`] ended it.
    Orphaned(Orphaned),
}

/// How long the rest of the daemon's process group gets between `SIGTERM`
/// and `SIGKILL`. The plugins are already asleep by then; what is left is
/// what they started and did not stop (rust-analyzer's `cargo`/`rustc`),
/// none of which has anything to save.
const GROUP_EXIT_GRACE: Duration = Duration::from_secs(1);

/// Ends every process this daemon's group still holds (GM-524 D2): plugins,
/// their language servers, and those servers' children - rust-analyzer's
/// `cargo`, which otherwise kept building into the project after the daemon
/// was gone. Called on every exit [`supervise`] controls, after the plugins
/// were put to sleep where there was a chance to, and before the pid file
/// goes, so nothing the daemon started outlives what describes it.
/// A no-op unless the daemon leads its own group, which it does when a shim
/// started it (`process::detach`); one run by hand or by a test harness shares
/// its starter's group, and that group is not the daemon's to end.
fn end_process_group() {
    match crate::process::kill_own_group(GROUP_EXIT_GRACE) {
        crate::process::GroupSweep::Swept { terminated, killed } if terminated > 0 => {
            crate::log_role!(
                "ended {terminated} process(es) left in its process group \
                 ({killed} needed SIGKILL)"
            );
        }
        _ => {}
    }
}

/// How long [`purge_state_dir`] waits for a bootstrap lock another process
/// holds, or for its singleton lock to come free of a sweeper's probe: long
/// enough for a sweeper to finish deleting the directory under load, short
/// enough that an orphaned daemon's exit (which only tests and
/// `stop` wait on) is not held up for long.
const PURGE_LOCK_WAIT: Duration = Duration::from_secs(10);

/// On [`Orphaned::ProjectRoot`], deletes this daemon's whole state
/// directory (GM-524 D1): the index and every lock and log file of a project
/// that no longer exists. Called by `daemon::run` and `front::run` after the
/// singleton lock is dropped, so the directory is judged by exactly the rules
/// `clean orphaned --force` uses (`control::purge::purge_orphaned_state_dir`): the
/// root must read as deleted by `root_state` (`NotFound`, parent present on
/// the recorded device), nothing may be running for it, and the
/// root is re-checked under the bootstrap lock in case it came back.
///
/// Open handles - the index the other threads still hold, `daemon.log` as this
/// process's stderr - are no obstacle on Unix, where an unlinked file stays
/// usable until closed and the process ends right after this. Windows cannot
/// delete an open file, so there the directory is left for the shim's startup
/// sweep, which runs when no daemon holds it.
///
/// A shim's startup sweep can hold the bootstrap lock of this very directory
/// (it is orphaned from the moment the singleton is dropped), or probe its
/// singleton lock at the instant the purge does, so the purge waits up to
/// [`PURGE_LOCK_WAIT`] for either rather than giving up. Either way,
/// when this returns the directory is gone, or was kept for the reason logged:
/// the purge never runs on after the process exits.
pub fn purge_state_dir(state_dir: &Path, exit: &Exit) {
    let Exit::Orphaned(Orphaned::ProjectRoot(root)) = exit else {
        return;
    };
    if cfg!(windows) {
        return;
    }
    let wait = crate::control::purge::LockWait::UpTo(PURGE_LOCK_WAIT);
    match crate::control::purge::purge_orphaned_state_dir(state_dir, wait) {
        Ok(crate::control::purge::Purge::Deleted) => crate::log_role!(
            "deleted the state of {} ({}) - its project root no longer exists",
            root.display(),
            state_dir.display()
        ),
        Ok(crate::control::purge::Purge::Kept(reason)) => {
            crate::log_role!("kept the state of {} ({}): {reason}", root.display(), state_dir.display())
        }
        Err(err) => crate::log_role!(
            "could not delete the state of {} ({}): {err:#} - `g-mesh clean orphaned` \
             or the next shim's sweep will",
            root.display(),
            state_dir.display()
        ),
    }
}

/// Clears the files that describe a running daemon, on the way out of being
/// one. Unconditional, since this process owns every one of them. Failures
/// are ignored: a leftover file is cosmetic, and refusing to exit over one
/// would be worse. Plugin pid files are found by listing the state directory,
/// not from the registry's live supervisors.
///
/// The daemon's own pid file goes after every other descriptive file: its
/// absence is what tells an outside reader (the shim, `status`, the tests)
/// that the daemon is gone, so nothing it describes may outlive it (GM-446).
/// The endpoint stays last, as before.
fn release_state_files(state_dir: &Path) {
    let sd = StateDir::at(state_dir);
    for (_, pid_file) in sd.plugin_pid_files() {
        let _ = fs::remove_file(pid_file);
    }
    let _ = fs::remove_file(sd.build_stamp_file());
    // The phase file exists only while a daemon publishes it, so no outside
    // reader mistakes a stale phase for a live one's (D13 in
    // `docs/architecture/lazy-indexing.md`).
    let _ = fs::remove_file(sd.phase_file());
    let _ = fs::remove_file(sd.progress_file());
    let _ = fs::remove_file(sd.rerank_outcome_file());
    let _ = fs::remove_file(sd.pid_file());
    // Derived through `ipc::endpoint_for`, as `daemon::run` binds it, so what a
    // daemon binds and what it releases are the same endpoint by construction.
    // No-op on Windows.
    if let Some(endpoint) = crate::ipc::endpoint_for(&sd) {
        endpoint.clear_stale();
    }
}

#[cfg(test)]
mod tests;
