pub mod batch;
#[cfg(test)]
pub mod burst;
pub mod debounce;
pub mod ignore_layers;
pub mod rescan;
pub mod starvation;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, Result};
use notify::{Config, ErrorKind as NotifyErrorKind, PollWatcher, RecommendedWatcher, RecursiveMode, Watcher};

use crate::project_walk::Remap;
use ignore_layers::{IgnoreLayers, GITIGNORE_FILE_NAME};

/// How often the polling fallback (see [`ProjectWatcher::new_inner`]) rescans
/// its subtree for changes. Polling a large subtree is inherently more
/// expensive than an OS watch, so this trades some latency for not hammering
/// the filesystem - the fallback only engages for the specific subtree that
/// couldn't get a real watch, not the whole project.
const POLL_FALLBACK_INTERVAL: Duration = Duration::from_secs(2);

/// Watches a project root for filesystem changes, filtering out anything
/// a `.gitignore` at any level ignores (plus `.git` and `.claude`, which
/// `.gitignore` files don't normally list - they're special-cased the same
/// way the JS/TS plugin's bulk-index walk hard-excludes them regardless of
/// `.gitignore` contents).
/// `.claude` holds Claude Code's own session/worktree artifacts (e.g. full
/// project copies under `.claude/worktrees/`), never real project source.
pub struct ProjectWatcher {
    // Held only to keep the OS watch alive - dropping it stops watching.
    _watcher: RecommendedWatcher,
    // Set only when the OS watch (e.g. inotify on Linux) ran out of watch
    // capacity partway through and we fell back to polling for the subtree
    // it couldn't cover. Held for the same reason as `_watcher` - dropping
    // it stops the poll loop.
    _poll_fallback: Option<PollWatcher>,
    events: Receiver<WatchSignal>,
    // A signal [`Self::has_pending_signal`] took off `events`; `next_change`
    // returns it before receiving another, so the order is kept.
    peeked: Cell<Option<WatchSignal>>,
    // A sender into `events`, so a test can inject a Rescan or a path
    // without the OS event service ([`Self::inject_rescan`],
    // [`Self::inject_path`]).
    #[cfg(test)]
    test_events: Sender<WatchSignal>,
    root: PathBuf,
    // The layers and the link table, loaded by one walk. Swapped whole by
    // `reload_ignores` when a `.gitignore` or a link may have changed; read
    // for every event.
    ignores: RwLock<IgnoreLayers>,
    // Set by `next_change` on every signal it receives, ignored paths
    // included, before any filtering; cleared by [`Self::take_signal_seen`].
    signal_seen: AtomicBool,
    // Every signal `next_change` received, in order, for tests that must
    // name what stamped a signal record ([`Self::take_seen_signals`]).
    #[cfg(test)]
    seen_signals: std::sync::Mutex<Vec<WatchSignal>>,
    // The canary directory (canonical) and the flag the OS callback sets when
    // an event under it arrives; `None` when the watcher has no canary.
    // Canary events never reach `events` or `signal_seen`.
    canary: Option<(PathBuf, Arc<AtomicBool>)>,
}

impl ProjectWatcher {
    #[cfg(test)]
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        Self::new_inner(root, None, None)
    }

    /// [`new`](Self::new), plus a canary: `canary_dir` is created and watched
    /// non-recursively by the same OS watcher, so in the same event stream as
    /// the root, before the root is. It must not be under the root. When it
    /// cannot be set up the watcher runs without one, logged
    /// ([`Self::canary`] is then `None`); that is not an error.
    ///
    /// Adding a watched path restarts the OS stream, so this must run before
    /// any walk or reconcile that the stream is meant to cover.
    pub fn with_canary(root: impl AsRef<Path>, canary_dir: impl AsRef<Path>) -> Result<Self> {
        Self::new_inner(root, Some(canary_dir.as_ref()), None)
    }

    /// Test-only seam: lets tests simulate the exact error notify's inotify
    /// backend returns when `fs.inotify.max_user_watches` is exhausted
    /// (`ErrorKind::MaxFilesWatch`, raised on `ENOSPC` from `inotify_add_watch`),
    /// without needing to actually exhaust a real inotify instance - not
    /// reproducible on this dev platform (inotify is Linux-only) or
    /// portably/non-flakily in CI.
    #[cfg(test)]
    fn new_simulating_watch_error(root: impl AsRef<Path>, simulated_error: notify::Error) -> Result<Self> {
        Self::new_inner(root, None, Some(simulated_error))
    }

    fn new_inner(
        root: impl AsRef<Path>,
        canary_dir: Option<&Path>,
        simulated_watch_error: Option<notify::Error>,
    ) -> Result<Self> {
        // notify's OS backends (FSEvents on macOS in particular) report
        // canonicalized paths - e.g. /var/... comes back as /private/var/...
        // since /var is a symlink. Building the gitignore matcher against a
        // non-canonical root would make every relative-path match against
        // reported events silently fail, so canonicalize once up front and
        // use that form everywhere.
        let root = root
            .as_ref()
            .canonicalize()
            .with_context(|| format!("failed to canonicalize project root {}", root.as_ref().display()))?;
        let root = root.as_path();

        let ignores = RwLock::new(IgnoreLayers::load(root));

        let mut canary = canary_dir.and_then(|dir| match prepare_canary_dir(dir, root) {
            Ok(dir) => Some((dir, Arc::new(AtomicBool::new(false)))),
            Err(err) => {
                crate::log_line!(
                    "g-mesh: no watcher canary in {} ({err:#}) - starvation is detected by event silence alone",
                    dir.display()
                );
                None
            }
        });

        let (tx, rx) = channel();
        let mut watcher = {
            let tx = tx.clone();
            let root = root.to_path_buf();
            let canary = canary.clone();
            notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                if let Ok(event) = res {
                    let canary = canary.as_ref().map(|(dir, heard)| (dir.as_path(), heard.as_ref()));
                    forward_or_hear(event, &root, canary, &tx);
                }
            })
        }
        .context("failed to create file watcher")?;

        // Before the root: one stream holds both, and each `watch` restarts it.
        if let Some((dir, _)) = &canary {
            if let Err(err) = watcher.watch(dir, RecursiveMode::NonRecursive) {
                crate::log_line!(
                    "g-mesh: could not watch the watcher canary {} ({err}) - starvation is detected by \
                     event silence alone",
                    dir.display()
                );
                canary = None;
            }
        }

        let watch_result = match simulated_watch_error {
            Some(err) => Err(err),
            None => watcher.watch(root, RecursiveMode::Recursive),
        };

        let poll_fallback = match watch_result {
            Ok(()) => None,
            Err(err) if matches!(err.kind, NotifyErrorKind::MaxFilesWatch) => {
                // notify's inotify backend walks the tree and adds one
                // inotify watch per directory, aborting on the first
                // ENOSPC (translated to `MaxFilesWatch`). `err.paths` names
                // the specific directory it was on when that happened -
                // everything walked before it already has a working
                // inotify watch, so only *this* subtree needs a fallback,
                // not the whole project.
                let affected = err.paths.first().cloned().unwrap_or_else(|| root.to_path_buf());
                crate::log_line!(
                    "g-mesh: inotify watch limit reached at {} - falling back to polling for that subtree",
                    affected.display()
                );

                let tx = tx.clone();
                let poll_root = root.to_path_buf();
                let mut poll_watcher = PollWatcher::new(
                    move |res: notify::Result<notify::Event>| {
                        if let Ok(event) = res {
                            forward_event(event, &poll_root, &tx);
                        }
                    },
                    Config::default().with_poll_interval(POLL_FALLBACK_INTERVAL),
                )
                .context("failed to create polling fallback watcher")?;
                poll_watcher
                    .watch(&affected, RecursiveMode::Recursive)
                    .with_context(|| format!("failed to poll-watch {}", affected.display()))?;
                Some(poll_watcher)
            }
            // Any other watcher error (permissions, path gone, etc.) is a
            // real failure - keep propagating it as before.
            Err(err) => return Err(err).with_context(|| format!("failed to watch {}", root.display())),
        };

        Ok(Self {
            _watcher: watcher,
            _poll_fallback: poll_fallback,
            events: rx,
            peeked: Cell::new(None),
            #[cfg(test)]
            test_events: tx,
            root: root.to_path_buf(),
            ignores,
            signal_seen: AtomicBool::new(false),
            #[cfg(test)]
            seen_signals: std::sync::Mutex::new(Vec::new()),
            canary,
        })
    }

    /// The canary the starvation watchdog probes, when the watcher has one
    /// ([`Self::with_canary`]).
    pub fn canary(&self) -> Option<Box<dyn starvation::Canary + Send>> {
        let (dir, heard) = self.canary.as_ref()?;
        Some(Box::new(starvation::FileCanary::new(dir.clone(), Arc::clone(heard))))
    }

    /// Test-only seam: a watcher whose OS watch is stopped and its queue
    /// drained, so `next_change` sees only the signals a test injects.
    #[cfg(test)]
    pub(crate) fn injected_only(root: &Path) -> ProjectWatcher {
        let mut watcher = ProjectWatcher::new(root).unwrap();
        let root = watcher.root.clone();
        watcher._watcher.unwatch(&root).unwrap();
        while watcher.events.try_recv().is_ok() {}
        watcher
    }

    /// Whether the project's walks would leave `path` out, by the layers as
    /// last (re)loaded: see [`IgnoreLayers::is_ignored`].
    #[cfg(test)]
    pub fn is_ignored(&self, path: &Path) -> bool {
        self.ignores.read().unwrap_or_else(|poisoned| poisoned.into_inner()).is_ignored(path)
    }

    /// Re-reads every `.gitignore` under the root and the link table, so
    /// later events (and [`Self::retain_unignored`]) are remapped and
    /// filtered by what the tree says now. Returns the project-relative
    /// spellings of the links whose row changed (created, removed,
    /// retargeted, judged differently). The read happens outside the lock;
    /// only the swap holds it.
    pub fn reload_ignores(&self) -> Vec<String> {
        let layers = IgnoreLayers::load(&self.root);
        let mut current = self.ignores.write().unwrap_or_else(|poisoned| poisoned.into_inner());
        let changed = current.links().changed_links(layers.links());
        *current = layers;
        changed
    }

    /// Reloads the layers and the link table when a settled batch may have
    /// changed them: a path named `.gitignore` (edited, created or deleted), a
    /// directory (a move can carry a nested `.gitignore` without an event for
    /// the file itself), a symlink, or a link spelling in the current table or
    /// an ancestor of one (a removed link is neither a directory nor a
    /// symlink any more) - except a link the table holds unchanged (same real
    /// target; [`LinkTable::holds`](crate::project_walk::LinkTable::holds)),
    /// which is what an edit to a file link's target is remapped to. The root itself does not count: macOS reports it
    /// for any write inside. Returns `None` without a reload, else the
    /// changed link spellings ([`Self::reload_ignores`]).
    pub fn reload_ignores_if_changed(&self, settled: &[PathBuf]) -> Option<Vec<String>> {
        let changed = {
            let current = self.ignores.read().unwrap_or_else(|poisoned| poisoned.into_inner());
            settled.iter().any(|path| {
                path.file_name() == Some(std::ffi::OsStr::new(GITIGNORE_FILE_NAME))
                    || (path.as_path() != self.root
                        && (path.is_dir()
                            || ((path.is_symlink() || current.links().concerns(path))
                                && !current.links().holds(path))))
            })
        };
        changed.then(|| self.reload_ignores())
    }

    /// Drops from a settled batch the paths the current layers ignore: an
    /// event that passed [`Self::next_change`] under the old layers but sits
    /// under what a `.gitignore` in the same batch now ignores. A file link's
    /// own path, which [`Self::next_change`] keeps as spelled so it reloads
    /// the table, is first placed by the reloaded table
    /// ([`LinkTable::file_link_to_indexed`](crate::project_walk::LinkTable::file_link_to_indexed)):
    /// a refused one dropped, a duplicate or aliasing one moved to the
    /// spelling the walk lists (once, if the batch already holds it).
    pub fn retain_unignored(&self, settled: &mut Vec<PathBuf>) {
        let layers = self.ignores.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut seen = std::collections::HashSet::new();
        let placed: Vec<PathBuf> = std::mem::take(settled)
            .into_iter()
            .filter_map(|path| match layers.links().file_link_to_indexed(&path) {
                Remap::Keep => Some(path),
                Remap::To(indexed) => Some(indexed),
                Remap::Drop => None,
            })
            .collect();
        for path in placed {
            if !layers.is_ignored(&path) && seen.insert(path.clone()) {
                settled.push(path);
            }
        }
    }

    /// Returns the next change, waiting up to `timeout`, spelled as the walk
    /// lists it. `None` means either nothing arrived in time or the watcher
    /// was dropped.
    ///
    /// A [`Change::Path`] is a non-ignored path. The link table's remap runs
    /// before the ignore check: the real spelling of a file reached only
    /// through a link is gitignored by construction, so filtering first would
    /// drop every event for it. A path under a refused link is dropped.
    ///
    /// A [`Change::Rescan`] goes through the remap only, never the ignore
    /// check: it names a directory whose events the OS dropped (GM-616), and
    /// the ignore layers do not judge directories that way. A rescan the
    /// remap would drop, or one outside the root, is widened to the root, so
    /// a dropped event is never lost with it.
    ///
    /// Every signal received, a dropped or ignored one included, is recorded
    /// for [`Self::take_signal_seen`].
    pub fn next_change(&self, timeout: Duration) -> Option<Change> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let signal = match self.peeked.take() {
                Some(signal) => Ok(signal),
                None => {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        return None;
                    }
                    self.events.recv_timeout(remaining)
                }
            };
            if signal.is_ok() {
                self.signal_seen.store(true, Ordering::Relaxed);
            }
            #[cfg(test)]
            if let Ok(signal) = &signal {
                self.seen_signals
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(signal.clone());
            }
            match signal {
                Ok(WatchSignal::Path(path)) => {
                    let layers = self.ignores.read().unwrap_or_else(|poisoned| poisoned.into_inner());
                    let path = match layers.to_indexed(&path) {
                        Remap::Keep => path,
                        Remap::To(indexed) => indexed,
                        Remap::Drop => continue,
                    };
                    if !layers.is_ignored(&path) {
                        return Some(Change::Path(path));
                    }
                }
                Ok(WatchSignal::Rescan(path)) => {
                    let layers = self.ignores.read().unwrap_or_else(|poisoned| poisoned.into_inner());
                    let path = match layers.to_indexed(&path) {
                        Remap::Keep => path,
                        Remap::To(indexed) => indexed,
                        Remap::Drop => self.root.clone(),
                    };
                    let path = if path.starts_with(&self.root) { path } else { self.root.clone() };
                    return Some(Change::Rescan(path));
                }
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    /// Whether a signal is queued that [`Self::next_change`] has not received
    /// yet. Records nothing for [`Self::take_signal_seen`]: the signal counts
    /// when `next_change` returns it.
    pub fn has_pending_signal(&self) -> bool {
        if let Some(signal) = self.peeked.take() {
            self.peeked.set(Some(signal));
            return true;
        }
        match self.events.try_recv() {
            Ok(signal) => {
                self.peeked.set(Some(signal));
                true
            }
            Err(_) => false,
        }
    }

    /// Whether [`Self::next_change`] received any signal since the last call,
    /// including ones it dropped as ignored (a build writing `target/`); clears
    /// the record.
    pub fn take_signal_seen(&self) -> bool {
        self.signal_seen.swap(false, Ordering::Relaxed)
    }

    /// Every signal [`Self::next_change`] received since the last call, in
    /// order; clears the list. What a [`Self::take_signal_seen`] record was
    /// made of, for a test that must tell its causes apart.
    #[cfg(test)]
    pub(crate) fn take_seen_signals(&self) -> Vec<WatchSignal> {
        std::mem::take(&mut *self.seen_signals.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// Test-only seam: queues a Rescan of `path` exactly as the OS callback
    /// would ([`forward_event`]), so a test can reproduce a dropped-event
    /// signal without an FSEvents storm. It then reaches
    /// [`Self::next_change`] like any other signal.
    #[cfg(test)]
    pub(crate) fn inject_rescan(&self, path: impl Into<PathBuf>) {
        let _ = self.test_events.send(WatchSignal::Rescan(path.into()));
    }

    /// Test-only seam: queues `path` exactly as the OS callback queues an
    /// ordinary event's path ([`forward_event`]), so a test can feed
    /// [`Self::next_change`] the spelling the OS reports without a live OS
    /// event stream.
    #[cfg(test)]
    pub(crate) fn inject_path(&self, path: impl Into<PathBuf>) {
        let _ = self.test_events.send(WatchSignal::Path(path.into()));
    }

    /// Test-only seam: a sender into this watcher's channel, for a test that
    /// must queue a signal from inside an iteration of the consumer (from its
    /// injected clock), after `next_change` has returned.
    #[cfg(test)]
    pub(crate) fn test_sender(&self) -> Sender<WatchSignal> {
        self.test_events.clone()
    }
}

/// What the OS callbacks put on the watcher's channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchSignal {
    /// An event for this path.
    Path(PathBuf),
    /// The OS dropped events under this directory (FSEvents'
    /// `MustScanSubDirs`/`UserDropped`/`KernelDropped`, inotify's
    /// `IN_Q_OVERFLOW`): what changed there must be read from the disk.
    Rescan(PathBuf),
}

/// What [`ProjectWatcher::next_change`] returns: a [`WatchSignal`] after the
/// link remap and (for a path) the ignore check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// A change to this non-ignored path, spelled as the walk lists it.
    Path(PathBuf),
    /// Events under this directory (inside the root, the root itself
    /// included) were dropped; it must be reconciled with the disk.
    Rescan(PathBuf),
}

impl Change {
    /// The path either variant names.
    #[cfg(test)]
    pub fn into_path(self) -> PathBuf {
        match self {
            Change::Path(path) | Change::Rescan(path) => path,
        }
    }
}

/// Puts one notify event on the watcher's channel; shared by the OS watch's
/// callback and the poll fallback's.
///
/// An event flagged `need_rescan()` becomes a [`WatchSignal::Rescan`] per
/// path, or of `root` when it names none (notify's inotify backend reports a
/// queue overflow with no path). Any other event becomes a
/// [`WatchSignal::Path`] per path, as before GM-616.
pub fn forward_event(event: notify::Event, root: &Path, tx: &Sender<WatchSignal>) {
    if event.need_rescan() {
        if event.paths.is_empty() {
            let _ = tx.send(WatchSignal::Rescan(root.to_path_buf()));
        }
        for path in event.paths {
            let _ = tx.send(WatchSignal::Rescan(path));
        }
        return;
    }
    for path in event.paths {
        let _ = tx.send(WatchSignal::Path(path));
    }
}

/// Creates `dir` and returns it canonicalized (the OS reports events in that
/// spelling); an error when it is the root or under it, where the root's own
/// watch would report the probes as project changes.
fn prepare_canary_dir(dir: &Path, root: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("failed to create {}", dir.display()))?;
    let dir = dir.canonicalize().with_context(|| format!("failed to canonicalize {}", dir.display()))?;
    if dir.starts_with(root) {
        anyhow::bail!("it is inside the project root {}", root.display());
    }
    Ok(dir)
}

/// The OS callback's routing of one event: paths under the canary directory
/// only set the canary's `heard` flag and are dropped; the rest go to
/// [`forward_event`]. An event made only of canary paths forwards nothing.
pub fn forward_or_hear(
    mut event: notify::Event,
    root: &Path,
    canary: Option<(&Path, &AtomicBool)>,
    tx: &Sender<WatchSignal>,
) {
    if let Some((dir, heard)) = canary {
        let before = event.paths.len();
        event.paths.retain(|path| !path.starts_with(dir));
        if event.paths.len() != before {
            heard.store(true, Ordering::Relaxed);
            if event.paths.is_empty() {
                return;
            }
        }
    }
    forward_event(event, root, tx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const EVENT_TIMEOUT: Duration = Duration::from_secs(5);
    const NO_EVENT_TIMEOUT: Duration = Duration::from_millis(500);
    /// A hang guard, not a timing claim: the sync sentinel waits behind
    /// whatever the OS event service has queued.
    const SYNC_TIMEOUT: Duration = Duration::from_secs(20);
    /// A hang guard only: an injected signal is already queued when
    /// `next_change` starts waiting.
    const INJECTED_TIMEOUT: Duration = Duration::from_millis(200);
    // The polling fallback only rescans every POLL_FALLBACK_INTERVAL (2s), so
    // give it a few cycles' worth of headroom to avoid a flaky race against
    // the poll loop's own timer.
    const POLL_EVENT_TIMEOUT: Duration = Duration::from_secs(7);

    /// macOS FSEvents can replay a creation event for the watched root
    /// itself (and other setup noise) at any time after `watch()` starts.
    /// Writes a sentinel at the root and consumes changes until it surfaces:
    /// the OS delivers events in order, so every setup event is then behind
    /// the test. A late duplicate of the sentinel can still surface, so
    /// assertions filter by the paths they mean.
    fn drain_startup_noise(watcher: &ProjectWatcher) {
        static SENTINELS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = SENTINELS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let sentinel = watcher.root.join(format!(".watcher-sync-{n}"));
        assert!(!watcher.is_ignored(&sentinel), "the sync sentinel must not be ignored");
        fs::write(&sentinel, b"").unwrap();
        changes_until(watcher, &sentinel, SYNC_TIMEOUT).expect("the sync sentinel never surfaced");
    }

    /// The filter and remap tests run on exactly the paths they name,
    /// whatever the OS event service is doing.
    fn injected_only(root: &Path) -> ProjectWatcher {
        ProjectWatcher::injected_only(root)
    }

    /// What `next_change` makes of `path` as the OS reports it: the
    /// surfaced spelling, or `None` when it is dropped or ignored.
    fn delivered(watcher: &ProjectWatcher, path: &Path) -> Option<PathBuf> {
        watcher.inject_path(path);
        watcher.next_change(INJECTED_TIMEOUT).map(Change::into_path)
    }

    /// Live: a write surfaces through the OS event service.
    #[test]
    fn write_to_tracked_file_produces_an_event() {
        let tmp = tempfile::tempdir().unwrap();
        let watcher = ProjectWatcher::new(tmp.path()).unwrap();
        drain_startup_noise(&watcher);

        let tracked = tmp.path().canonicalize().unwrap().join("tracked.txt");
        fs::write(&tracked, b"hello").unwrap();

        assert!(changes_until(&watcher, &tracked, EVENT_TIMEOUT).is_some());
    }

    /// Live: a write under a `.gitignore`d directory never surfaces before a
    /// later tracked write does (the OS delivers in order).
    #[test]
    fn write_to_gitignored_path_produces_no_event() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(".gitignore"), b"node_modules/\n").unwrap();
        fs::create_dir(tmp.path().join("node_modules")).unwrap();

        let watcher = ProjectWatcher::new(tmp.path()).unwrap();
        drain_startup_noise(&watcher);

        let root = tmp.path().canonicalize().unwrap();
        fs::write(root.join("node_modules/ignored.txt"), b"noise").unwrap();
        // A silent watcher isn't proof of filtering: the tracked write must
        // surface.
        let tracked = root.join("tracked.txt");
        fs::write(&tracked, b"hello").unwrap();
        let seen = changes_until(&watcher, &tracked, EVENT_TIMEOUT).expect("the tracked write must surface");
        let ignored = root.join("node_modules");
        assert!(
            seen.iter().all(|path| !path.starts_with(&ignored)),
            "a write under a .gitignore'd directory must not surface as a change: {seen:?}"
        );
    }

    #[test]
    fn write_under_dot_git_produces_no_event() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir(root.join(".git")).unwrap();
        let watcher = injected_only(&root);

        let head = write(&root, ".git/HEAD", "ref: refs/heads/main");
        assert_eq!(
            delivered(&watcher, &head),
            None,
            ".git is always excluded even when not explicitly listed in .gitignore"
        );

        let tracked = write(&root, "tracked.txt", "hello");
        assert_eq!(delivered(&watcher, &tracked), Some(tracked));
    }

    #[test]
    fn write_under_dot_claude_produces_no_event() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join(".claude/worktrees/agent-abc123")).unwrap();
        let watcher = injected_only(&root);

        let stale = write(&root, ".claude/worktrees/agent-abc123/index.ts", "stale copy");
        assert_eq!(
            delivered(&watcher, &stale),
            None,
            ".claude is always excluded even when not explicitly listed in .gitignore"
        );

        let tracked = write(&root, "tracked.txt", "hello");
        assert_eq!(delivered(&watcher, &tracked), Some(tracked));
    }

    /// Simulates the exact error notify's inotify backend raises when
    /// `fs.inotify.max_user_watches` is exhausted partway through the
    /// initial recursive watch (`ErrorKind::MaxFilesWatch`, with the
    /// offending subtree in `paths` - see notify 6.1.1's
    /// `inotify.rs::add_single_watch`, which maps `ENOSPC` from
    /// `inotify_add_watch` to exactly this). `ProjectWatcher::new` must not
    /// fail/crash on it - it should fall back to polling the affected
    /// subtree and keep delivering changes from it.
    #[test]
    fn inotify_watch_limit_error_falls_back_to_polling_the_affected_subtree() {
        let tmp = tempfile::tempdir().unwrap();
        let affected = tmp.path().join("huge-subtree");
        fs::create_dir(&affected).unwrap();
        let affected = affected.canonicalize().unwrap();

        let simulated = notify::Error::new(notify::ErrorKind::MaxFilesWatch).add_path(affected.clone());

        let watcher = ProjectWatcher::new_simulating_watch_error(tmp.path(), simulated)
            .expect("a MaxFilesWatch error must trigger a polling fallback, not a hard failure");

        fs::write(affected.join("file.txt"), b"hello").unwrap();
        let changed = watcher.next_change(POLL_EVENT_TIMEOUT).map(Change::into_path);
        assert_eq!(
            changed,
            Some(affected.join("file.txt")),
            "the polling fallback must still surface changes under the subtree \
             that couldn't get a real inotify watch"
        );
    }

    /// Non-limit watcher errors are real failures and must keep propagating
    /// as before - only the specific `MaxFilesWatch` condition should engage
    /// the polling fallback.
    #[test]
    fn non_watch_limit_error_still_propagates() {
        let tmp = tempfile::tempdir().unwrap();
        let simulated = notify::Error::new(notify::ErrorKind::PathNotFound);

        let result = ProjectWatcher::new_simulating_watch_error(tmp.path(), simulated);
        assert!(result.is_err(), "a non-watch-limit error must not be silently swallowed by the fallback");
    }

    // -----------------------------------------------------------------
    // Layered, reloadable .gitignore matching
    // -----------------------------------------------------------------

    /// Every change [`ProjectWatcher::next_change`] surfaces until `path` does
    /// (inclusive), or `None` if `path` never surfaced within `timeout`.
    fn changes_until(watcher: &ProjectWatcher, path: &Path, timeout: Duration) -> Option<Vec<PathBuf>> {
        let deadline = std::time::Instant::now() + timeout;
        let mut seen = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            if let Some(changed) = watcher.next_change(remaining).map(Change::into_path) {
                let done = changed == path;
                seen.push(changed);
                if done {
                    return Some(seen);
                }
            }
        }
    }

    /// Every change surfaced within `window`.
    fn changes_within(watcher: &ProjectWatcher, window: Duration) -> Vec<PathBuf> {
        let deadline = std::time::Instant::now() + window;
        let mut seen = Vec::new();
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return seen;
            }
            if let Some(changed) = watcher.next_change(remaining).map(Change::into_path) {
                seen.push(changed);
            }
        }
    }

    fn write(root: &Path, relative: &str, contents: &str) -> PathBuf {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    /// B0: a save under a directory that only a *nested* `.gitignore`
    /// ignores surfaces no change; a sibling outside it still does.
    ///
    /// Control: read only the root `.gitignore` in `IgnoreLayers::load` -
    /// `src/gen/a.ts` surfaces.
    #[test]
    fn a_save_under_a_directory_a_nested_gitignore_ignores_produces_no_event() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, "src/.gitignore", "gen/\n");
        fs::create_dir_all(root.join("src/gen")).unwrap();
        let watcher = injected_only(&root);

        let ignored = write(&root, "src/gen/a.ts", "export const a = 1;\n");
        let tracked = write(&root, "src/b.ts", "export const b = 1;\n");
        assert_eq!(
            delivered(&watcher, &ignored),
            None,
            "nothing under src/gen (ignored by src/.gitignore) may surface"
        );
        assert_eq!(
            delivered(&watcher, &tracked),
            Some(tracked),
            "a save outside the nested-ignored directory must still surface"
        );
    }

    /// The deepest layer with an opinion decides: a nested `!` re-includes a
    /// file the root ignores, a nested pattern ignores what the root allows,
    /// and an ignored ancestor directory hides its whole subtree.
    ///
    /// Control: consult the layers root-first in `IgnoreLayers::matched` -
    /// `src/keep.gen.ts` reads as ignored.
    #[test]
    fn the_deepest_gitignore_with_an_opinion_decides() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, ".gitignore", "*.gen.ts\nbuild/\n");
        write(&root, "src/.gitignore", "!keep.gen.ts\nlocal.ts\n");
        let keep = write(&root, "src/keep.gen.ts", "");
        let other = write(&root, "src/other.gen.ts", "");
        let local = write(&root, "src/local.ts", "");
        let plain = write(&root, "src/plain.ts", "");
        let under_build = write(&root, "build/src/deep.ts", "");

        let watcher = ProjectWatcher::new(&root).unwrap();

        assert!(!watcher.is_ignored(&keep), "src/.gitignore's `!keep.gen.ts` re-includes it");
        assert!(watcher.is_ignored(&other), "the root's *.gen.ts still applies under src");
        assert!(watcher.is_ignored(&local), "src/.gitignore ignores what the root allows");
        assert!(!watcher.is_ignored(&plain));
        assert!(watcher.is_ignored(&under_build), "an ignored ancestor hides its subtree");
    }

    /// An edited `.gitignore` (root or nested) governs matching only after
    /// `reload_ignores`, with no restart; until then the old rules hold.
    ///
    /// Control: make `reload_ignores` a no-op - the un-ignored file still
    /// reads as ignored.
    #[test]
    fn reloading_after_a_gitignore_edit_applies_the_new_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, ".gitignore", "generated/\n");
        let generated = write(&root, "generated/x.ts", "");
        let nested = write(&root, "src/gen/y.ts", "");

        let watcher = injected_only(&root);
        assert!(watcher.is_ignored(&generated));
        assert!(!watcher.is_ignored(&nested));

        write(&root, ".gitignore", "");
        write(&root, "src/.gitignore", "gen/\n");
        assert!(watcher.is_ignored(&generated), "without a reload the layers loaded at start stay");
        assert!(!watcher.is_ignored(&nested), "without a reload a new nested .gitignore is not read");

        watcher.reload_ignores();
        assert!(!watcher.is_ignored(&generated), "the root .gitignore no longer ignores generated/");
        assert!(watcher.is_ignored(&nested), "the new src/.gitignore ignores src/gen/");

        // And the events follow: a save in the un-ignored directory surfaces.
        write(&root, "generated/x.ts", "export const x = 1;\n");
        assert_eq!(
            delivered(&watcher, &generated),
            Some(generated.clone()),
            "a save under generated/ must surface once the reloaded layers allow it"
        );
    }

    /// A `.gitignore` that lists itself still surfaces its own edits (or the
    /// layers could never be reloaded from it); one inside an ignored
    /// directory does not.
    ///
    /// Control: drop the `.gitignore` special case in
    /// `IgnoreLayers::is_ignored` - the self-listing file reads as ignored and
    /// its edit never surfaces.
    #[test]
    fn a_gitignore_that_ignores_itself_still_delivers_its_own_event() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let own = write(&root, ".gitignore", ".gitignore\nvendor/\n");
        let in_ignored_dir = write(&root, "vendor/.gitignore", "*.tmp\n");

        let watcher = injected_only(&root);
        assert!(!watcher.is_ignored(&own), "a .gitignore listing itself is not ignored");
        assert!(watcher.is_ignored(&in_ignored_dir), "a .gitignore inside an ignored directory is");

        write(&root, ".gitignore", ".gitignore\nvendor/\n*.log\n");
        assert_eq!(
            delivered(&watcher, &own),
            Some(own.clone()),
            "the self-ignoring .gitignore's edit must surface"
        );
    }

    /// `reload_ignores_if_changed` reloads for a settled path named
    /// `.gitignore` (even one already deleted) or a directory other than the
    /// root - a moved-in directory can carry a `.gitignore` no event names -
    /// and not for plain files or the root alone.
    ///
    /// Control: drop the `is_dir` arm in `reload_ignores_if_changed` - the
    /// moved-in directory's rules are never read.
    #[test]
    fn a_settled_directory_or_gitignore_reloads_the_layers_and_plain_files_do_not() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let plain = write(&root, "src/a.ts", "");
        let watcher = ProjectWatcher::new(&root).unwrap();

        // A directory moved in from outside the project, carrying its own
        // .gitignore.
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "pkg/.gitignore", "out/\n");
        write(outside.path(), "pkg/out/built.ts", "");
        fs::rename(outside.path().join("pkg"), root.join("pkg")).unwrap();
        let built = root.join("pkg/out/built.ts");
        assert!(!watcher.is_ignored(&built), "not read before a reload");

        assert!(
            watcher.reload_ignores_if_changed(std::slice::from_ref(&plain)).is_none(),
            "a plain file reloads nothing"
        );
        assert!(
            watcher.reload_ignores_if_changed(std::slice::from_ref(&root)).is_none(),
            "the root alone reloads nothing"
        );
        assert!(!watcher.is_ignored(&built), "still the old layers");

        assert!(watcher.reload_ignores_if_changed(&[plain.clone(), root.join("pkg")]).is_some());
        assert!(watcher.is_ignored(&built), "the moved-in pkg/.gitignore now applies");

        // A deleted .gitignore is still named .gitignore.
        fs::remove_file(root.join("pkg/.gitignore")).unwrap();
        assert!(watcher.reload_ignores_if_changed(&[root.join("pkg/.gitignore")]).is_some());
        assert!(!watcher.is_ignored(&built), "the deleted file's rules are gone");
    }

    /// A path that passed `next_change` under the old layers is dropped from
    /// the batch once a reload (from the same batch's `.gitignore` edit)
    /// ignores it.
    ///
    /// Control: make `retain_unignored` keep everything.
    #[test]
    fn a_batch_is_refiltered_by_the_reloaded_layers() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let generated = write(&root, "generated/x.ts", "");
        let source = write(&root, "src/a.ts", "");
        let watcher = ProjectWatcher::new(&root).unwrap();

        let gitignore = write(&root, ".gitignore", "generated/\n");
        let mut batch = vec![generated.clone(), source.clone(), gitignore.clone()];
        assert!(watcher.reload_ignores_if_changed(&batch).is_some());
        watcher.retain_unignored(&mut batch);
        assert_eq!(batch, vec![source, gitignore]);
    }

    /// GM-514 (docs/architecture/gm-514-core-symlink-table.md, section 5):
    /// events under followed, duplicate, refused and file links surface
    /// spelled as the walk lists the file. FSEvents reports the real path
    /// (M2; inotify either one): the live alias-only test pins that, and the
    /// others inject the real path into a watcher with no OS watch.
    #[cfg(unix)]
    mod links {
        use super::*;
        use std::os::unix::fs::symlink;

        /// A hang guard, not a timing claim: the machine running these may
        /// be heavily loaded.
        const LINK_EVENT_TIMEOUT: Duration = Duration::from_secs(20);

        fn link(root: &Path, relative: &str, target: impl AsRef<Path>) -> PathBuf {
            let path = root.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            symlink(target, &path).unwrap();
            path
        }

        /// `gen/` gitignored, reached only through `src/api -> ../gen`.
        fn alias_only(root: &Path) {
            write(root, ".gitignore", "gen/\n");
            write(root, "gen/a.ts", "export const a = 1;\n");
            write(root, "src/main.ts", "");
            link(root, "src/api", "../gen");
        }

        fn surfaces(watcher: &ProjectWatcher, path: &Path, what: &str) -> Vec<PathBuf> {
            changes_until(watcher, path, LINK_EVENT_TIMEOUT)
                .unwrap_or_else(|| panic!("{what}: {} never surfaced", path.display()))
        }

        /// B1-B3: an edit, a create and a delete under the gitignored target
        /// of an alias-only directory link surface under the link's
        /// spelling, never under the real one.
        ///
        /// Control: in `next_change`, skip the remap (use `path` as
        /// reported) - on macOS the real path is ignored and nothing
        /// surfaces. (On Linux inotify may report the alias spelling, so the
        /// OS-independent pin is `project_walk`'s
        /// `a_path_under_a_followed_links_target_maps_to_the_link`.)
        #[test]
        fn edits_creates_and_deletes_under_an_alias_only_target_surface_under_the_link() {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            alias_only(&root);
            let watcher = ProjectWatcher::new(&root).unwrap();
            drain_startup_noise(&watcher);

            write(&root, "gen/a.ts", "export const a = 2;\n");
            let mut seen = surfaces(&watcher, &root.join("src/api/a.ts"), "an edit");
            seen.extend(changes_within(&watcher, NO_EVENT_TIMEOUT));

            write(&root, "gen/b.ts", "export const b = 1;\n");
            seen.extend(surfaces(&watcher, &root.join("src/api/b.ts"), "a create"));
            seen.extend(changes_within(&watcher, NO_EVENT_TIMEOUT));

            fs::remove_file(root.join("gen/a.ts")).unwrap();
            seen.extend(surfaces(&watcher, &root.join("src/api/a.ts"), "a delete"));
            seen.extend(changes_within(&watcher, NO_EVENT_TIMEOUT));

            assert!(
                seen.iter().all(|path| !path.starts_with(root.join("gen"))),
                "nothing surfaces under the real spelling: {seen:?}"
            );
        }

        /// B12 (both OSes): with a second link to the same target, an edit
        /// surfaces under the winning link only - inotify may report the
        /// duplicate's spelling, FSEvents the real one; both become the
        /// winner's.
        ///
        /// Control: drop the `Duplicate` rule in `LinkTable::new` - the
        /// duplicate's spelling surfaces as `src/dup/a.ts`.
        #[test]
        fn an_edit_under_a_duplicated_target_surfaces_under_the_winning_link_only() {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            alias_only(&root);
            link(&root, "src/dup", "../gen");
            let watcher = injected_only(&root);

            let winner = root.join("src/api/a.ts");
            write(&root, "gen/a.ts", "export const a = 2;\n");
            assert_eq!(
                delivered(&watcher, &root.join("gen/a.ts")),
                Some(winner.clone()),
                "the real spelling"
            );
            assert_eq!(
                delivered(&watcher, &root.join("src/dup/a.ts")),
                Some(winner),
                "the duplicate's spelling"
            );
        }

        /// B11 / M1, live: on Linux inotify follows `ext -> <outside>` and
        /// reports an edit there as `<root>/ext/b.ts`; it must not surface
        /// (the walk refused the link). macOS reports nothing for an
        /// outside write, so only Linux CI exercises this.
        ///
        /// Control: drop the `Refused(_)` -> `Drop` rule in
        /// `LinkTable::new` - `ext/b.ts` surfaces (Linux only; the
        /// OS-independent pin is `project_walk`'s
        /// `a_path_under_a_refused_link_is_dropped`).
        #[cfg(target_os = "linux")]
        #[test]
        fn an_edit_through_an_outside_root_link_does_not_surface() {
            let tmp = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let outside_dir = outside.path().canonicalize().unwrap();
            fs::write(outside_dir.join("b.ts"), "").unwrap();
            link(&root, "ext", &outside_dir);
            let watcher = ProjectWatcher::new(&root).unwrap();
            drain_startup_noise(&watcher);

            fs::write(outside_dir.join("b.ts"), "export const b = 2;\n").unwrap();
            // A later in-root write proves the watcher delivered what came
            // before it.
            let probe = write(&root, "probe.ts", "");
            let mut seen = surfaces(&watcher, &probe, "the probe");
            seen.extend(changes_within(&watcher, NO_EVENT_TIMEOUT));
            assert!(
                seen.iter().all(|path| !path.starts_with(root.join("ext"))),
                "nothing under the refused link surfaces: {seen:?}"
            );
        }

        /// B13: a `.gitignore` created inside the alias-only target surfaces
        /// under the link's spelling (its real spelling is ignored), reloads
        /// the layers, and its rules then apply along the link.
        ///
        /// Control: in `next_change`, skip the remap - the real spelling is
        /// dropped as ignored and `src/api/.gitignore` never surfaces.
        #[test]
        fn a_nested_gitignore_in_an_alias_only_target_surfaces_under_the_link_and_applies() {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            alias_only(&root);
            let watcher = injected_only(&root);
            let skipped = root.join("src/api/x.skip.ts");
            assert!(!watcher.is_ignored(&skipped));

            let real = write(&root, "gen/.gitignore", "*.skip.ts\n");
            let alias = root.join("src/api/.gitignore");
            assert_eq!(delivered(&watcher, &real), Some(alias.clone()), "the nested .gitignore");

            assert!(watcher.reload_ignores_if_changed(std::slice::from_ref(&alias)).is_some());
            assert!(watcher.is_ignored(&skipped), "the target's rules apply along the link");
            assert!(!watcher.is_ignored(&root.join("src/api/a.ts")));
        }

        /// B8 (watcher half): a link created or removed reloads the table
        /// and names the link; a plain file reloads nothing.
        ///
        /// Control: drop the `concerns` arm in `reload_ignores_if_changed`:
        /// the removed link (neither a directory nor a symlink any more)
        /// reloads nothing.
        #[test]
        fn creating_or_removing_a_link_reloads_and_names_it() {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            write(&root, ".gitignore", "gen/\n");
            write(&root, "gen/a.ts", "");
            let plain = write(&root, "src/main.ts", "");
            let watcher = ProjectWatcher::new(&root).unwrap();

            let api = link(&root, "src/api", "../gen");
            assert_eq!(watcher.reload_ignores_if_changed(std::slice::from_ref(&plain)), None);
            assert_eq!(
                watcher.reload_ignores_if_changed(std::slice::from_ref(&api)),
                Some(vec!["src/api".to_string()])
            );

            fs::remove_file(&api).unwrap();
            assert_eq!(
                watcher.reload_ignores_if_changed(std::slice::from_ref(&api)),
                Some(vec!["src/api".to_string()]),
                "a removed link is still a spelling in the table"
            );
            assert_eq!(
                watcher.reload_ignores_if_changed(std::slice::from_ref(&api)),
                None,
                "nothing left to reload"
            );
        }

        /// B9: un-ignoring `gen/` rebuilds the table with the layers: the
        /// link now aliases a plain directory, and a later edit surfaces
        /// under `gen/`, not the stale alias.
        ///
        /// Control: keep the old link table in `reload_ignores` (swap only
        /// the layers) - the edit surfaces as `src/api/a.ts`.
        #[test]
        fn un_ignoring_the_target_moves_its_events_to_the_plain_spelling() {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            alias_only(&root);
            let watcher = injected_only(&root);

            let gitignore = write(&root, ".gitignore", "");
            assert_eq!(
                watcher.reload_ignores_if_changed(std::slice::from_ref(&gitignore)),
                Some(vec!["src/api".to_string()]),
                "the link is judged differently (Followed -> Aliases)"
            );

            let edited = write(&root, "gen/a.ts", "export const a = 2;\n");
            assert_eq!(
                delivered(&watcher, &edited),
                Some(edited.clone()),
                "an edit surfaces under gen/, not the old alias spelling"
            );
        }

        /// B14: an alias-only FILE link (`src/config.ts -> ../cfg/config.ts`,
        /// `cfg/` gitignored): an edit, a delete and a re-create of its
        /// target surface as the link. An edit leaves the table alone (the
        /// link still holds); the delete reloads it and the link's path
        /// stays in the batch (so routing finds it absent); the re-create
        /// reaches the now dangling link and reloads again.
        ///
        /// Control: drop the `Followed` real-target rule in
        /// `LinkTable::new` - the real spelling is ignored and nothing
        /// surfaces for the edit.
        #[test]
        fn edits_deletes_and_creates_of_a_file_links_target_surface_as_the_link() {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            write(&root, ".gitignore", "cfg/\n");
            write(&root, "cfg/config.ts", "export const c = 1;\n");
            let alias = link(&root, "src/config.ts", "../cfg/config.ts");
            let watcher = injected_only(&root);

            let real = write(&root, "cfg/config.ts", "export const c = 2;\n");
            assert_eq!(delivered(&watcher, &real), Some(alias.clone()), "an edit of the target");
            assert_eq!(
                watcher.reload_ignores_if_changed(std::slice::from_ref(&alias)),
                None,
                "an edit is not a link change"
            );

            fs::remove_file(&real).unwrap();
            assert_eq!(delivered(&watcher, &real), Some(alias.clone()), "a delete of the target");
            assert_eq!(
                watcher.reload_ignores_if_changed(std::slice::from_ref(&alias)),
                Some(vec!["src/config.ts".to_string()]),
                "the link now dangles"
            );
            let mut batch = vec![alias.clone()];
            watcher.retain_unignored(&mut batch);
            assert_eq!(batch, vec![alias.clone()], "the dangling link's path is routed (as absent)");

            write(&root, "cfg/config.ts", "export const c = 3;\n");
            assert_eq!(delivered(&watcher, &real), Some(alias.clone()), "a re-create of the target");
            assert_eq!(
                watcher.reload_ignores_if_changed(std::slice::from_ref(&alias)),
                Some(vec!["src/config.ts".to_string()]),
                "the link is followed again"
            );
        }

        /// B14: a refused file link's own path is dropped from a batch, a
        /// duplicate file link's is placed at the winner; an edit of the
        /// shared target surfaces under the winner only.
        ///
        /// Control: skip the `file_link_to_indexed` placement in
        /// `retain_unignored` - `src/b.ts` and `src/out.ts` stay in the
        /// batch.
        #[test]
        fn refused_and_duplicate_file_links_are_placed_as_the_walk_lists_them() {
            let tmp = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let outside_dir = outside.path().canonicalize().unwrap();
            fs::write(outside_dir.join("out.ts"), "").unwrap();
            write(&root, ".gitignore", "cfg/\n");
            write(&root, "cfg/shared.ts", "");
            let main = write(&root, "src/main.ts", "");
            let winner = link(&root, "src/a.ts", "../cfg/shared.ts");
            let duplicate = link(&root, "src/b.ts", "../cfg/shared.ts");
            let refused = link(&root, "src/out.ts", outside_dir.join("out.ts"));
            let watcher = injected_only(&root);

            let mut batch = vec![duplicate.clone(), refused, winner.clone(), main.clone()];
            watcher.retain_unignored(&mut batch);
            assert_eq!(batch, vec![winner.clone(), main]);

            let shared = write(&root, "cfg/shared.ts", "export const s = 1;\n");
            assert_eq!(
                delivered(&watcher, &shared),
                Some(winner),
                "an edit of the shared target surfaces under the winner only"
            );
        }
    }

    // --- GM-616: the OS's dropped-event signal is forwarded as a Rescan ---
    // Numbers name the behaviours in docs/design/GM-616-fsevents-rescan.md §6.

    fn forwarded(event: notify::Event, root: &Path) -> Vec<WatchSignal> {
        let (tx, rx) = channel();
        forward_event(event, root, &tx);
        drop(tx);
        rx.iter().collect()
    }

    fn rescan_event() -> notify::Event {
        notify::Event::new(notify::EventKind::Other).set_flag(notify::event::Flag::Rescan)
    }

    /// Behaviour 1: a `Flag::Rescan` event naming a directory becomes a
    /// Rescan of that directory, not a path event.
    #[test]
    fn a_rescan_event_with_a_path_is_forwarded_as_a_rescan_of_that_path() {
        let root = Path::new("/project");
        let event = rescan_event().add_path(root.join("src"));
        assert_eq!(forwarded(event, root), vec![WatchSignal::Rescan(root.join("src"))]);

        let root_event = rescan_event().add_path(root.to_path_buf());
        assert_eq!(forwarded(root_event, root), vec![WatchSignal::Rescan(root.to_path_buf())]);
    }

    /// Behaviour 2: a pathless Rescan (inotify's queue overflow) becomes a
    /// Rescan of the root.
    #[test]
    fn a_pathless_rescan_event_is_forwarded_as_a_rescan_of_the_root() {
        let root = Path::new("/project");
        assert_eq!(forwarded(rescan_event(), root), vec![WatchSignal::Rescan(root.to_path_buf())]);
    }

    /// An unflagged event is still one path event per path.
    #[test]
    fn an_ordinary_event_is_forwarded_as_its_paths() {
        let root = Path::new("/project");
        let event =
            notify::Event::new(notify::EventKind::Any).add_path(root.join("a")).add_path(root.join("b"));
        assert_eq!(
            forwarded(event, root),
            vec![WatchSignal::Path(root.join("a")), WatchSignal::Path(root.join("b"))]
        );
    }

    /// The first Rescan `next_change` returns within [`EVENT_TIMEOUT`];
    /// path changes (FSEvents' startup noise) are skipped.
    fn next_rescan(watcher: &ProjectWatcher) -> Option<PathBuf> {
        let deadline = std::time::Instant::now() + EVENT_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            if let Some(Change::Rescan(path)) = watcher.next_change(remaining) {
                return Some(path);
            }
        }
    }

    /// Behaviour 3: `next_change` returns a Rescan as [`Change::Rescan`] -
    /// of the root, of a subdirectory, and of an ignored directory alike (no
    /// ignore check) - and widens one outside the root to the root.
    #[test]
    fn next_change_returns_a_rescan_as_a_rescan_of_its_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("build")).unwrap();
        fs::write(root.join(".gitignore"), "build/\n").unwrap();
        let watcher = ProjectWatcher::new(&root).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();

        for (injected, expected) in [
            (root.clone(), root.clone()),
            (root.join("src"), root.join("src")),
            (root.join("build"), root.join("build")),
            (elsewhere.path().canonicalize().unwrap(), root.clone()),
        ] {
            watcher.inject_rescan(&injected);
            assert_eq!(next_rescan(&watcher), Some(expected), "a rescan of {}", injected.display());
        }
    }

    /// A path `next_change` drops as ignored is still recorded as a signal
    /// received, once: the next `take_signal_seen` clears it, and a
    /// `next_change` that receives nothing records nothing.
    ///
    /// Control: in `next_change`, set `signal_seen` only where it returns a
    /// `Change` (after the ignore check) - the ignored path is not recorded
    /// and the first assertion fails.
    #[test]
    fn an_ignored_path_is_recorded_as_a_signal_seen() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        write(&root, ".gitignore", "target/\n");
        let watcher = injected_only(&root);
        let built = root.join("target/debug/build.o");
        assert!(watcher.is_ignored(&built), "the fixture path must be ignored");

        assert_eq!(delivered(&watcher, &built), None, "an ignored path is not routed");
        assert!(watcher.take_signal_seen(), "an ignored path is still a signal received");
        assert!(!watcher.take_signal_seen(), "taking the record clears it");

        assert_eq!(watcher.next_change(INJECTED_TIMEOUT), None);
        assert!(!watcher.take_signal_seen(), "no signal received, none recorded");
    }

    /// A Rescan and a routed path are signals received too.
    #[test]
    fn a_rescan_and_a_routed_path_are_recorded_as_signals_seen() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let watcher = injected_only(&root);

        watcher.inject_rescan(&root);
        assert_eq!(watcher.next_change(INJECTED_TIMEOUT), Some(Change::Rescan(root.clone())));
        assert!(watcher.take_signal_seen(), "a Rescan is a signal received");

        let source = root.join("src/lib.rs");
        assert_eq!(delivered(&watcher, &source), Some(source.clone()));
        assert!(watcher.take_signal_seen(), "a routed path is a signal received");
    }

    // --- GM-727: the starvation watchdog's canary and pending signals ---
    // B-numbers name the behaviours in docs/design/GM-727-starvation-watchdog.md §7.

    /// What the OS callback does with `event` under a canary at `dir`: the
    /// signals it queues, and whether it marked the canary heard.
    fn routed_with_canary(event: notify::Event, root: &Path, dir: &Path) -> (Vec<WatchSignal>, bool) {
        let heard = AtomicBool::new(false);
        let (tx, rx) = channel();
        forward_or_hear(event, root, Some((dir, &heard)), &tx);
        drop(tx);
        (rx.iter().collect(), heard.load(Ordering::Relaxed))
    }

    /// B7 (unit half): a canary event marks the canary heard and queues
    /// nothing; an event mixing canary and project paths queues only the
    /// project's; an event without canary paths is forwarded untouched and
    /// leaves the canary unheard.
    ///
    /// Control: in `forward_or_hear`, set `heard` but forward the event
    /// unfiltered - the canary path is queued.
    #[test]
    fn a_canary_path_is_heard_and_never_queued() {
        let root = Path::new("/project");
        let dir = Path::new("/state/watch-canary");

        let canary_only = notify::Event::new(notify::EventKind::Any).add_path(dir.join("probe"));
        assert_eq!(routed_with_canary(canary_only, root, dir), (vec![], true));

        let mixed =
            notify::Event::new(notify::EventKind::Any).add_path(dir.join("probe")).add_path(root.join("a"));
        assert_eq!(routed_with_canary(mixed, root, dir), (vec![WatchSignal::Path(root.join("a"))], true));

        let project_only = notify::Event::new(notify::EventKind::Any).add_path(root.join("b"));
        assert_eq!(
            routed_with_canary(project_only, root, dir),
            (vec![WatchSignal::Path(root.join("b"))], false)
        );

        let (tx, rx) = channel();
        forward_or_hear(
            notify::Event::new(notify::EventKind::Any).add_path(dir.join("probe")),
            root,
            None,
            &tx,
        );
        drop(tx);
        assert_eq!(rx.iter().count(), 1, "without a canary every path is forwarded");
    }

    /// `has_pending_signal` sees a queued signal without consuming it or
    /// recording it as seen: `next_change` then returns the queued signals
    /// in their order and only that records them.
    ///
    /// Control: in `has_pending_signal`, drop the received signal instead of
    /// keeping it in `peeked` - the first path is lost.
    #[test]
    fn a_pending_signal_is_seen_without_being_consumed_or_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let watcher = injected_only(&root);
        assert!(!watcher.has_pending_signal(), "nothing is queued");

        let (first, second) = (root.join("src/a.rs"), root.join("src/b.rs"));
        watcher.inject_path(&first);
        watcher.inject_path(&second);
        assert!(watcher.has_pending_signal());
        assert!(watcher.has_pending_signal(), "asking again consumes nothing");
        assert!(!watcher.take_signal_seen(), "a pending signal is not recorded as seen");

        assert_eq!(watcher.next_change(INJECTED_TIMEOUT), Some(Change::Path(first)));
        assert!(watcher.take_signal_seen());
        assert_eq!(watcher.next_change(INJECTED_TIMEOUT), Some(Change::Path(second)));
        assert!(!watcher.has_pending_signal());
        assert_eq!(watcher.next_change(INJECTED_TIMEOUT), None);
    }

    /// B7: a probe written into a real canary directory is heard through the
    /// OS event stream, is never returned by `next_change` and is not
    /// recorded as a signal.
    ///
    /// Control: in `forward_or_hear`, set `heard` but forward the event
    /// unfiltered - `next_change` returns the probe's path.
    #[test]
    fn a_real_canary_probe_is_heard_and_never_delivered_as_a_change() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let state = tempfile::tempdir().unwrap();
        let dir = state.path().join("watch-canary");
        let watcher = ProjectWatcher::with_canary(&root, &dir).unwrap();
        let canary = watcher.canary().expect("a canary outside the root is set up");
        drain_startup_noise(&watcher);
        watcher.take_signal_seen();
        canary.take_heard();

        canary.probe().unwrap();
        let deadline = std::time::Instant::now() + SYNC_TIMEOUT;
        let mut changes = Vec::new();
        let mut heard = false;
        while !heard && std::time::Instant::now() < deadline {
            if let Some(change) = watcher.next_change(Duration::from_millis(100)) {
                changes.push(change);
            }
            heard = canary.take_heard();
        }
        assert!(heard, "the probe must be heard within {SYNC_TIMEOUT:?}");
        // Drain whatever the probe's write still has queued.
        while let Some(change) = watcher.next_change(NO_EVENT_TIMEOUT) {
            changes.push(change);
        }
        let canonical_dir = dir.canonicalize().unwrap();
        assert!(
            changes.iter().all(|change| !change.clone().into_path().starts_with(&canonical_dir)),
            "a canary path reached next_change: {changes:?}"
        );
        // Late setup noise (a duplicate sentinel) is a real signal; with none,
        // nothing may have been recorded.
        if changes.is_empty() {
            assert!(!watcher.take_signal_seen(), "a canary event is not a signal");
        }
    }

    /// A canary directory under the project root would be reported by the
    /// root's own watch as project changes: the watcher runs without one.
    #[test]
    fn a_canary_directory_under_the_root_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let watcher = ProjectWatcher::with_canary(&root, root.join("watch-canary")).unwrap();
        assert!(watcher.canary().is_none());
    }
}
