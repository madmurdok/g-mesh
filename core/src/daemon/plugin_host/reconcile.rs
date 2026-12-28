//! Bringing the index back in line with the disk, as a second
//! `impl PluginRegistry` block beside the one in `registry.rs`:
//!
//! - the `.gitignore` gate ([`PluginRegistry::gitignore_changed`]): a
//!   `.gitignore` or link change that alters which files are indexed
//!   reindexes the languages it changed, or defers the files it un-ignores
//!   past [`GITIGNORE_REINDEX_GUARD`];
//! - the reconcile ([`PluginRegistry::reconcile_since_index`]): at daemon
//!   start, after dropped watcher events and on a starvation sweep, every
//!   file that changed without an event is routed as if it had one;
//! - a seeded start's watch-file comparison and its owed per-file semantic
//!   passes.
//!
//! The registry fields this reads (`project_root`, `router`,
//! `deferred_unignores`) are `pub(super)`: only `plugin_host` modules touch
//! them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;

use super::registry::PluginRegistry;
use crate::model::Diff;
use crate::storage::file_rows::FileScope;
use crate::storage::index_store::{IndexStore, Unit};
use crate::storage::schema;

/// Above this many files one language would gain from a `.gitignore` change,
/// [`PluginRegistry::gitignore_changed`] does not reindex it and records the
/// files as deferred; no [`ReconcileMode::Plain`] reconcile (daemon start,
/// dropped-event rescan, starvation sweep) indexes a deferred file.
pub(crate) const GITIGNORE_REINDEX_GUARD: usize = 10_000;

/// When the `.gitignore` at `path` last took its current content and place:
/// the later of its mtime and its change time (POSIX ctime, NTFS
/// ChangeTime), since a move, `cp -p`, `rsync -a` or archive extraction keeps
/// an older mtime but sets the change time. `None` when neither can be read.
pub(super) fn gitignore_edit_time(path: &Path) -> Option<std::time::SystemTime> {
    let metadata = fs::metadata(path).ok()?;
    let modified = metadata.modified().ok();
    #[cfg(unix)]
    let changed = {
        use std::os::unix::fs::MetadataExt;
        u64::try_from(metadata.ctime()).ok().map(|secs| {
            std::time::UNIX_EPOCH
                + std::time::Duration::new(secs, metadata.ctime_nsec().clamp(0, 999_999_999) as u32)
        })
    };
    #[cfg(windows)]
    let changed = windows_change_time(path);
    #[cfg(not(any(unix, windows)))]
    let changed = None;
    modified.max(changed)
}

/// The NTFS ChangeTime of `path`, the analogue of POSIX ctime that stable std
/// does not expose. `None` when the file cannot be opened or queried, or the
/// file system keeps no change time (FAT/exFAT report 0).
#[cfg(windows)]
pub(super) fn windows_change_time(path: &Path) -> Option<std::time::SystemTime> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO, FILE_READ_ATTRIBUTES,
    };
    // Attribute access only: no read permission on the content is needed.
    let file = fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).open(path).ok()?;
    let mut info = std::mem::MaybeUninit::<FILE_BASIC_INFO>::zeroed();
    // SAFETY: `file` stays open for the call, so the handle is valid, and the
    // buffer is a `FILE_BASIC_INFO` whose exact size is passed, which is what
    // the `FileBasicInfo` class writes.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: a non-zero return means the call filled the buffer.
    let ticks = unsafe { info.assume_init() }.ChangeTime;
    filetime_to_system_time(ticks)
}

/// A Windows FILETIME value (100 ns ticks since 1601-01-01 UTC) as a
/// `SystemTime`; `None` for a non-positive value or one `SystemTime` cannot
/// hold.
#[cfg(any(windows, test))]
pub(super) fn filetime_to_system_time(ticks: i64) -> Option<std::time::SystemTime> {
    const TICKS_PER_SEC: u64 = 10_000_000;
    const UNIX_EPOCH_SECS_AFTER_1601: u64 = 11_644_473_600;
    let ticks = u64::try_from(ticks).ok().filter(|&t| t > 0)?;
    let since_1601 = std::time::Duration::new(ticks / TICKS_PER_SEC, ((ticks % TICKS_PER_SEC) * 100) as u32);
    let epoch_1601 =
        std::time::UNIX_EPOCH.checked_sub(std::time::Duration::from_secs(UNIX_EPOCH_SECS_AFTER_1601))?;
    epoch_1601.checked_add(since_1601)
}

/// The directories holding `gitignores` and `links` (project-relative, `""`
/// for the root), deduplicated; just the root when one of them is in the
/// root. A link's directory covers the files listed through it and, for a
/// file link, the link itself.
fn gitignore_subtrees(gitignores: &[String], links: &[String]) -> Vec<String> {
    let mut dirs: Vec<String> = gitignores
        .iter()
        .chain(links)
        .map(|path| path.rsplit_once('/').map_or(String::new(), |(dir, _)| dir.to_string()))
        .collect();
    if dirs.iter().any(String::is_empty) {
        return vec![String::new()];
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

/// Each language's `File` nodes under `subtrees` (as [`gitignore_subtrees`]
/// spells them): the live side of [`PluginRegistry::gitignore_changed`].
fn indexed_files_under(
    conn: &rusqlite::Connection,
    subtrees: &[String],
) -> Result<BTreeMap<String, HashSet<String>>> {
    let mut files: BTreeMap<String, HashSet<String>> = BTreeMap::new();
    crate::graph::files::for_each_file_node(conn, |language, file_path| {
        let under = subtrees.iter().any(|dir| {
            dir.is_empty() || file_path.strip_prefix(dir.as_str()).is_some_and(|rest| rest.starts_with('/'))
        });
        if under {
            files.entry(language).or_default().insert(file_path);
        }
    })?;
    Ok(files)
}

/// How [`PluginRegistry::reconcile_since_index`] treats the index it
/// reconciles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReconcileMode {
    /// An index this project walked itself: deleted = live and absent on
    /// disk; a reparse runs its per-file semantic pass inline.
    Plain,
    /// An index copied from the main working tree (`daemon::seed`) and not
    /// reconciled yet: deleted = live and not walked, a reparse is structural
    /// only, and the reparsed files are returned for one scoped semantic pass
    /// per language.
    Seeded,
}

/// Which files [`PluginRegistry::reconcile_since_index`] compares with the
/// disk, and so what its log line names as the trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReconcileScope<'a> {
    /// The whole project, at daemon start.
    Start,
    /// The subtrees whose events the OS dropped: project-relative
    /// directories, forward-slash separated, `""` being the root.
    Rescan(&'a [String]),
    /// The whole project, after the watcher's event stream went silent
    /// while the project may have changed ([`PluginRegistry::starvation_sweep`]).
    /// Logged only when it changed something.
    Starved,
}

impl PluginRegistry {
    /// Forgets `language`'s deferred un-ignored files: its whole-language
    /// reindex just walked it under the current `.gitignore` rules.
    pub(crate) fn clear_deferred_unignores(&self, language: &str) {
        self.deferred_unignores.lock().unwrap().remove(language);
    }

    /// Whether `file_path` is a deferred un-ignored file of any language.
    fn is_deferred_unignore(deferred: &BTreeMap<String, HashSet<String>>, file_path: &str) -> bool {
        deferred.values().any(|files| files.contains(file_path))
    }

    /// Drops `file_path` from `language`'s deferred un-ignored files: its own
    /// change is being routed, so it is indexed like any other file.
    pub(super) fn forget_deferred(&self, language: &str, file_path: &str) {
        if let Some(deferred) = self.deferred_unignores.lock().unwrap().get_mut(language) {
            deferred.remove(file_path);
        }
    }

    /// The `.gitignore` gate: `gitignores` (project-relative paths of settled
    /// `.gitignore` files, created, edited or deleted) and `links` (spellings
    /// of links created, removed or judged differently) may have changed
    /// which files are indexed. Walks the directories holding them (with
    /// their ancestors' rules, `project_walk::project_files_under`), splits
    /// the files by [`DiscoveredPlugins::indexing_language`](crate::plugin_manifest::DiscoveredPlugins::indexing_language) and compares each
    /// language with its `File` nodes under the same directories. Every
    /// language with a difference is reindexed whole
    /// ([`reindex_workspace`](Self::reindex_workspace), never asking for a
    /// resolution delta, since a `.gitignore` changes which files are indexed;
    /// the first of `gitignores`, else of `links`, as the trigger), unless more
    /// than [`GITIGNORE_REINDEX_GUARD`] of the files it would gain predate the
    /// edit ([`Self::predates_unignore`]): then those files become the
    /// language's deferred un-ignores under these directories, and one log
    /// line naming their count asks for `g-mesh reindex`, unless every one of
    /// them was already deferred. The newer files it would gain are left to
    /// their own events and to the next plain reconcile. A compared language
    /// that does not trip the guard has its deferred files under these
    /// directories forgotten. No difference, no reindex.
    pub(crate) fn gitignore_changed(&self, conn: &IndexStore, gitignores: &[String], links: &[String]) {
        let Some(trigger) = gitignores.first().or(links.first()) else { return };
        let subtrees = gitignore_subtrees(gitignores, links);
        let live = match conn.with(|conn| indexed_files_under(conn, &subtrees)) {
            Ok(live) => live,
            Err(err) => {
                crate::log_role!(
                    "could not read the indexed files to compare after {trigger} changed: {err:#}"
                );
                return;
            }
        };
        let mut walked: BTreeMap<String, HashSet<String>> = BTreeMap::new();
        let pruned = self.router.excluded_by_every_language();
        for file in crate::project_walk::project_files_under(&self.project_root, &pruned, &subtrees) {
            if let Some(language) =
                self.router.indexing_language_of(&file.relative, file.real_relative.as_deref())
            {
                walked.entry(language.to_string()).or_default().insert(file.relative);
            }
        }
        let languages: std::collections::BTreeSet<String> =
            walked.keys().chain(live.keys()).cloned().collect();
        let none = HashSet::new();
        let deferred_languages: Vec<String> =
            self.deferred_unignores.lock().unwrap().keys().cloned().collect();
        let languages: std::collections::BTreeSet<String> =
            languages.into_iter().chain(deferred_languages).collect();
        let edits: Vec<(String, Option<std::time::SystemTime>)> = gitignores
            .iter()
            .map(|gitignore| {
                let dir = gitignore.rsplit_once('/').map_or(String::new(), |(dir, _)| dir.to_string());
                let edited = gitignore_edit_time(&self.project_root.join(gitignore));
                (dir, edited)
            })
            .collect();
        for language in languages {
            if !self.router.has_manifest(&language) || self.is_failed_language(&language) {
                continue;
            }
            let now = walked.get(&language).unwrap_or(&none);
            let indexed = live.get(&language).unwrap_or(&none);
            let added_files: Vec<&String> = now.difference(indexed).collect();
            let added = added_files.len();
            let removed = indexed.difference(now).count();
            // At most `added` files predate the edit: no stat below the guard.
            let unignored: HashSet<String> = if added > GITIGNORE_REINDEX_GUARD {
                added_files
                    .into_iter()
                    .filter(|file_path| self.predates_unignore(file_path, &edits))
                    .cloned()
                    .collect()
            } else {
                HashSet::new()
            };
            let deferred = unignored.len();
            if self.defer_unignores(&language, &subtrees, unignored) {
                crate::log_role!(
                    "{trigger} changed would add {deferred} {language} files to the index - more than \
                     {GITIGNORE_REINDEX_GUARD}, so nothing was reindexed; run `g-mesh reindex` to index them"
                );
            }
            if deferred > GITIGNORE_REINDEX_GUARD || (added == 0 && removed == 0) {
                continue;
            }
            crate::log_role!(
                "{trigger} changed which {language} files are indexed (+{added}, \
                 -{removed}) - reindexing {language}"
            );
            // Whole-language: a resolution delta cannot say which files a
            // `.gitignore` change added or removed.
            self.reindex_workspace(conn, &language, trigger, false);
        }
    }

    /// Whether `file_path` (project-relative) counts as un-ignored by the
    /// `.gitignore` edits `edits` (each `.gitignore`'s directory and
    /// [`gitignore_edit_time`]) rather than created after them: its mtime is
    /// not later than the latest edit time of the edited `.gitignore` files in
    /// its own or an ancestor directory. Counted as un-ignored when no edited
    /// `.gitignore` governs it (a link-only gate), when one of them has no
    /// readable edit time (deleted), or when its own mtime cannot be read.
    pub(super) fn predates_unignore(
        &self,
        file_path: &str,
        edits: &[(String, Option<std::time::SystemTime>)],
    ) -> bool {
        let mut latest = None;
        for (dir, edited) in edits {
            if !crate::project_walk::under_any(file_path, std::slice::from_ref(dir)) {
                continue;
            }
            let Some(edited) = edited else { return true };
            latest = latest.max(Some(*edited));
        }
        let Some(latest) = latest else { return true };
        fs::metadata(self.project_root.join(file_path))
            .and_then(|metadata| metadata.modified())
            .ok()
            .is_none_or(|modified| modified <= latest)
    }

    /// Replaces `language`'s deferred un-ignores under `subtrees` with
    /// `added` when there are more than [`GITIGNORE_REINDEX_GUARD`] of them,
    /// else with none. Returns whether `added` holds a file that was not
    /// deferred before, i.e. whether the guard has something new to report.
    pub(super) fn defer_unignores(
        &self,
        language: &str,
        subtrees: &[String],
        added: HashSet<String>,
    ) -> bool {
        let mut deferred = self.deferred_unignores.lock().unwrap();
        let over = added.len() > GITIGNORE_REINDEX_GUARD;
        let Some(files) = deferred.get_mut(language) else {
            if over {
                deferred.insert(language.to_string(), added);
            }
            return over;
        };
        let new = over && !added.iter().all(|file_path| files.contains(file_path));
        files.retain(|file_path| !crate::project_walk::under_any(file_path, subtrees));
        if over {
            files.extend(added);
        }
        if files.is_empty() {
            deferred.remove(language);
        }
        new
    }

    /// At daemon start on an indexed project, the `.gitignore` files edited
    /// since the last full walk ([`schema::gitignore_baseline_unix`], not
    /// `bulkIndexedAt`, which a per-language swap moves) go through
    /// [`gitignore_changed`](Self::gitignore_changed), which also rebuilds
    /// the deferred un-ignores before the start's reconcile. A `.gitignore`
    /// deleted while the daemon was down leaves no mtime and is not seen here.
    pub(crate) fn recheck_gitignores_since_index(&self, conn: &IndexStore) {
        // A seeded index's reconcile compared every walked file under the
        // `.gitignore` files of that moment, as a walk does: it counts as one.
        let indexed_at = conn.with(|conn| {
            let walked = schema::gitignore_baseline_unix(conn)?;
            let seeded = schema::seed_reconciled_at_unix(conn)?;
            Ok::<_, anyhow::Error>(walked.map(|walked| seeded.map_or(walked, |seeded| walked.max(seeded))))
        });
        let indexed_at = match indexed_at {
            Ok(Some(indexed_at)) => indexed_at,
            Ok(None) => return,
            Err(err) => {
                crate::log_role!("could not read when the project was last walked: {err:#}");
                return;
            }
        };
        let newer = self.gitignores_newer_than(indexed_at);
        if !newer.is_empty() {
            self.gitignore_changed(conn, &newer, &[]);
        }
    }

    /// The project-relative `.gitignore` files (the bulk walk's, with the
    /// directories every language excludes pruned) whose
    /// [`gitignore_edit_time`], in whole seconds since the epoch, is strictly
    /// greater than `secs`.
    pub(crate) fn gitignores_newer_than(&self, secs: i64) -> Vec<String> {
        let pruned = self.router.excluded_by_every_language();
        crate::project_walk::gitignore_files(&self.project_root, &pruned)
            .filter(|file| {
                gitignore_edit_time(&file.path)
                    .and_then(|edited| edited.duration_since(std::time::UNIX_EPOCH).ok())
                    // Whole seconds, like `bulkIndexedAt`. Strictly newer:
                    // a file written in the walk's own last second is taken
                    // as walked (an edit landing there is missed until the
                    // next `.gitignore` event).
                    .is_some_and(|since_epoch| since_epoch.as_secs() as i64 > secs)
            })
            .map(|file| file.relative)
            .collect()
    }

    /// Reconciles `subtrees` (project-relative, `""` the root) after
    /// the OS dropped events under them. Runs on the watcher's consumer
    /// thread, from `daemon::watch_and_route_once` when its
    /// [`RescanScheduler`](crate::watcher::rescan::RescanScheduler) says a
    /// run is due:
    ///
    /// 1. reloads the watcher's ignore layers and link table, since a dropped
    ///    `.gitignore` or link event would otherwise leave them stale;
    /// 2. passes the links the reload changed, and the `.gitignore` files
    ///    edited after `gitignores_since` ([`gitignores_newer_than`](Self::gitignores_newer_than); unix seconds; the
    ///    previous run's start), to [`gitignore_changed`](Self::gitignore_changed);
    /// 3. runs the [`ReconcileMode::Plain`] reconcile over `subtrees`.
    pub(crate) fn rescan_subtrees(
        &self,
        conn: &IndexStore,
        subtrees: &[String],
        watcher: &crate::watcher::ProjectWatcher,
        gitignores_since: i64,
    ) {
        self.reload_and_reconcile(conn, ReconcileScope::Rescan(subtrees), watcher, gitignores_since);
    }

    /// [`rescan_subtrees`](Self::rescan_subtrees) of the whole project with
    /// [`ReconcileScope::Starved`]: run on the watcher's consumer thread when
    /// its starvation watchdog finds the event stream silent while the
    /// project may change. Deferred un-ignored files ([`GITIGNORE_REINDEX_GUARD`])
    /// are left out, as in every plain reconcile. Returns how many things
    /// it changed: files deleted or reindexed (a created file only once it is
    /// indexed), plus the `.gitignore` files and links
    /// it passed on.
    pub(crate) fn starvation_sweep(
        &self,
        conn: &IndexStore,
        watcher: &crate::watcher::ProjectWatcher,
        gitignores_since: i64,
    ) -> usize {
        self.reload_and_reconcile(conn, ReconcileScope::Starved, watcher, gitignores_since)
    }

    fn reload_and_reconcile(
        &self,
        conn: &IndexStore,
        scope: ReconcileScope<'_>,
        watcher: &crate::watcher::ProjectWatcher,
        gitignores_since: i64,
    ) -> usize {
        let links = watcher.reload_ignores();
        let gitignores = self.gitignores_newer_than(gitignores_since);
        if !gitignores.is_empty() || !links.is_empty() {
            self.gitignore_changed(conn, &gitignores, &links);
        }
        let (_, changed) = self.reconcile_counted(conn, ReconcileMode::Plain, scope);
        changed + gitignores.len() + links.len()
    }

    /// At daemon start on an indexed project, brings every file
    /// changed while no daemon watched back in line with the disk, so the
    /// symbol-anchored tools stop answering from the old graph. Runs on the
    /// watcher's consumer thread before its first batch, so it inherits that
    /// thread's ordering: after the walk, an owed semantic-pass retry and a
    /// failed language's retry (`daemon::run`, `daemon::activation`).
    ///
    /// The walk is the bulk walk's ([`project_files`] with the directories
    /// every language excludes pruned, `.gitignore` honoured), and a file
    /// counts only where [`indexing_language`] gives it a language, so a
    /// language's own `exclude_dirs` is never statted beyond the walk and
    /// never hashed. The live side is every `indexed_files` baseline and
    /// `File` node. Routed in the watcher's batch order (ADR 0023):
    /// - live, absent on disk (or failing its stat): a deletion, through
    ///   [`route_settled_path`](Self::route_settled_path).
    /// - walked, not live: a creation, announced with the others
    ///   ([`announce_created`](Self::announce_created)), then reindexed.
    /// - walked and live: statted against the baselines read once up front;
    ///   a file whose mtime matches its baseline is fresh and skipped, as
    ///   [`ensure_fresh`](Self::ensure_fresh)'s stat fast path would skip it.
    ///   Any other (no baseline, another mtime; a failed stat when seeded)
    ///   goes to `ensure_fresh`, whose hash refreshes only the mtime of a touched
    ///   file, and which records the new baseline after a reindex, so the
    ///   next start finds it fresh. No store lock is held across a stat.
    ///
    /// Creations go through `ensure_fresh` too, for that baseline; in `Plain`
    /// mode a file deferred by the [`GITIGNORE_REINDEX_GUARD`] is not one. A file
    /// still on disk but no longer walked (a `.gitignore` edit) is left to
    /// [`recheck_gitignores_since_index`](Self::recheck_gitignores_since_index).
    /// Errors are logged per file; nothing here propagates.
    ///
    /// [`ReconcileMode::Seeded`] differs in three ways: every live file not
    /// walked is a deletion, retired from the index directly rather than
    /// routed (a file still on disk, ignored here but indexed in the main
    /// checkout, would be reparsed); a reparse leaves out its semantic pass;
    /// and the
    /// reparsed files of each language whose plugin runs semantic passes are
    /// recorded as semantic-pending and returned; the start's
    /// [`owed_semantic_file_passes`](Self::owed_semantic_file_passes) reads
    /// them back from the index. `Plain` returns an empty map. Watch files
    /// are not compared here: a seeded start does that next, in
    /// [`reconcile_watch_files_with_seed`](Self::reconcile_watch_files_with_seed).
    ///
    /// [`project_files`]: crate::project_walk::project_files
    /// [`indexing_language`]: crate::plugin_manifest::DiscoveredPlugins::indexing_language
    pub(crate) fn reconcile_since_index(
        &self,
        conn: &IndexStore,
        mode: ReconcileMode,
        scope: ReconcileScope<'_>,
    ) -> BTreeMap<String, Vec<String>> {
        self.reconcile_counted(conn, mode, scope).0
    }

    /// [`reconcile_since_index`](Self::reconcile_since_index), plus how many
    /// files it deleted, created or reindexed.
    fn reconcile_counted(
        &self,
        conn: &IndexStore,
        mode: ReconcileMode,
        scope: ReconcileScope<'_>,
    ) -> (BTreeMap<String, Vec<String>>, usize) {
        let mut reparsed: BTreeMap<String, Vec<String>> = BTreeMap::new();
        match conn.with(schema::bulk_indexed_at_unix) {
            Ok(Some(_)) => {}
            Ok(None) => return (reparsed, 0),
            Err(err) => {
                crate::log_role!("could not read when the project was last walked: {err:#}");
                return (reparsed, 0);
            }
        }
        let started = std::time::Instant::now();
        let mut live = match conn.with(crate::graph::files::known_file_paths) {
            Ok(live) => live,
            Err(err) => {
                crate::log_role!(
                    "could not read the indexed files - changes made while no daemon \
                     ran are not reconciled: {err:#}"
                );
                return (reparsed, 0);
            }
        };
        // Without the baselines every walked file goes to `ensure_fresh`, as
        // if none matched.
        let recorded = conn.with(crate::storage::file_rows::recorded_mtimes).unwrap_or_else(|err| {
            crate::log_role!("could not read the indexed files' mtimes - every file is checked: {err:#}");
            HashMap::new()
        });
        let pruned = self.router.excluded_by_every_language();
        let files: Box<dyn Iterator<Item = crate::project_walk::WalkedFile> + '_> = match scope {
            ReconcileScope::Start | ReconcileScope::Starved => {
                Box::new(crate::project_walk::project_files(&self.project_root, &pruned))
            }
            ReconcileScope::Rescan(subtrees) => {
                // Only the live files under the rescanned subtrees can have
                // been deleted or changed there.
                live.retain(|file_path| crate::project_walk::under_any(file_path, subtrees));
                Box::new(crate::project_walk::project_files_under(&self.project_root, &pruned, subtrees))
            }
        };
        let walked: Vec<String> = files
            .filter(|file| {
                self.router.indexing_language_of(&file.relative, file.real_relative.as_deref()).is_some()
            })
            .map(|file| file.relative)
            .collect();
        let seeded = mode == ReconcileMode::Seeded;
        let walked_set: HashSet<&String> = walked.iter().collect();
        let unwalked_live: Vec<String> =
            live.iter().filter(|file_path| !walked_set.contains(file_path)).cloned().collect();
        drop(walked_set);
        let (known, mut created): (Vec<String>, Vec<String>) =
            walked.into_iter().partition(|file_path| live.contains(file_path));
        if !seeded {
            // A plain walk sees the files an over-guard `.gitignore` change
            // un-ignored as created; the guard keeps them out of the index.
            let deferred = self.deferred_unignores.lock().unwrap();
            if !deferred.is_empty() {
                created.retain(|file_path| !Self::is_deferred_unignore(&deferred, file_path));
            }
        }
        // The stat pass, outside any lock: which walked live files may have
        // changed, and which are gone since the walk.
        let mut stale_known = Vec::new();
        let mut vanished = Vec::new();
        for file_path in known {
            match fs::metadata(self.project_root.join(&file_path)) {
                Ok(metadata) => {
                    let fresh = crate::fsutil::mtime_millis(&metadata)
                        .ok()
                        .is_some_and(|mtime| recorded.get(&file_path) == Some(&mtime));
                    if !fresh {
                        stale_known.push(file_path);
                    }
                }
                // Any failed stat (EACCES too) is a deletion.
                Err(_) if !seeded => vanished.push(file_path),
                // `ensure_fresh` stats it again and logs why it fails.
                Err(_) => stale_known.push(file_path),
            }
        }
        let fresh_known =
            (live.len() - unwalked_live.len()).saturating_sub(stale_known.len() + vanished.len());
        // Seeded: the live side is the main checkout's, so a file it indexed
        // and this worktree does not walk is gone here even when it is on
        // disk. Every such file is retired without its plugin: routing would
        // reparse one still on disk, and would start a language server for
        // the semantic pass after one that is not.
        let (deleted, unwalked): (Vec<String>, Vec<String>) = if seeded {
            (Vec::new(), unwalked_live)
        } else {
            let deleted = vanished
                .into_iter()
                .chain(
                    unwalked_live.into_iter().filter(|file_path| !self.project_root.join(file_path).exists()),
                )
                .collect();
            (deleted, Vec::new())
        };

        for file_path in &deleted {
            self.route_settled_path(conn, file_path.clone());
        }
        for file_path in &unwalked {
            if let Err(err) = self.retire_file(conn, file_path) {
                crate::log_role!(
                    "could not drop {file_path}, which this worktree does not walk, from the \
                     seeded index: {err:#}"
                );
            }
        }
        self.announce_created(conn, &created);
        let semantic_languages: HashSet<String> =
            if seeded { self.router.semantic_pass_languages().into_iter().collect() } else { HashSet::new() };
        let mut reindexed = 0usize;
        for file_path in created.iter().chain(&stale_known) {
            match self.ensure_fresh_with(conn, file_path, seeded) {
                Ok(Some(outcome)) if outcome.reindexed() => {
                    reindexed += 1;
                    if let Some(language) = self.router.language_for(file_path) {
                        if semantic_languages.contains(language) && !self.is_semantic_suspended(language) {
                            reparsed.entry(language.to_string()).or_default().push(file_path.clone());
                        }
                    }
                }
                Ok(_) => {}
                Err(err) => crate::log_role!(
                    "could not reconcile {file_path} with the disk: {err:#} - the next \
                     query of it retries"
                ),
            }
        }
        for (language, file_paths) in &reparsed {
            if let Err(err) =
                conn.with(|conn| schema::record_semantic_pending_files(conn, language, file_paths))
            {
                crate::log_role!("could not record {language}'s reparsed files as semantic-pending: {err:#}");
            }
        }
        // `reindexed` already counts the created files that became live; a
        // created file that did not (a failed language) changed nothing.
        let changed = deleted.len() + unwalked.len() + reindexed;
        if scope == ReconcileScope::Starved && changed == 0 {
            return (reparsed, 0);
        }
        let trigger = match scope {
            ReconcileScope::Start if seeded => " of the seeded index".to_string(),
            ReconcileScope::Start => String::new(),
            ReconcileScope::Starved => " after the watcher's event stream went silent".to_string(),
            ReconcileScope::Rescan(subtrees) => format!(
                " after a dropped-event rescan of {}",
                subtrees
                    .iter()
                    .map(|subtree| if subtree.is_empty() { "the project root" } else { subtree.as_str() })
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        crate::log_role!(
            "reconciled {} files{} with the disk in {} ms: {} deleted, {} created, {} reindexed",
            fresh_known + stale_known.len() + created.len() + deleted.len() + unwalked.len(),
            trigger,
            started.elapsed().as_millis(),
            deleted.len() + unwalked.len(),
            created.len(),
            reindexed
        );
        (reparsed, changed)
    }

    /// Removes `file_path`'s rows from the index without asking its plugin,
    /// as a deletion from disk would: its nodes, their outgoing edges, its
    /// baseline and its semantic bookkeeping. Edges into its nodes from other
    /// files stay, as for every node delete (`storage::write::apply_diff`);
    /// the files whose imports are linked to it are recorded as owed a
    /// re-extract in the same commit. The seeded start re-extracts them in
    /// its second `config_reindex::resume_owed_reextracts`, which
    /// `daemon::activation` runs after the gate this reconcile opens.
    fn retire_file(&self, conn: &IndexStore, file_path: &str) -> Result<()> {
        conn.unit(Unit::WatcherApply, |store| {
            store
                .apply_file_diff_linked(&mut Diff::default(), file_path, FileScope::Gone, "seeded deletion")
                .map(|_| ())
        })
    }

    /// A seeded start's watch-file reconcile, after
    /// [`reconcile_since_index`](Self::reconcile_since_index): every
    /// watch file of this worktree is compared,
    /// byte for byte, with the file at the same relative path in the working
    /// tree the seed was copied from (`seed_origin.sourceRoot`; the index
    /// records no watch-file content of its own). A file on one side only
    /// differs too. Each language with a differing watch file gets what the
    /// watcher gives a settled edit of it,
    /// [`workspace_file_changed`](Self::workspace_file_changed) with the
    /// first differing file as the trigger (a `resolution_delta` plugin is
    /// asked against the seed's stored facts first). Both sides are walked as
    /// the bulk walk walks (`.gitignore` honoured, the directories every
    /// language excludes pruned) and filtered by
    /// [`watch_languages`](Self::watch_languages), whose stored watch paths
    /// are the seed's (copied with its index), so a chain file differing
    /// from the source's triggers like a static watch file does. The
    /// source's watch files are read as they are now, not as its index read
    /// them: an edit there that its own daemon has not indexed is missed, as
    /// the source's own next start would miss it. A failed language is
    /// skipped; nothing here propagates.
    pub(crate) fn reconcile_watch_files_with_seed(&self, conn: &IndexStore) {
        let source_root = match conn.with(schema::seed_source_root) {
            Ok(Some(source_root)) => PathBuf::from(source_root),
            Ok(None) => return,
            Err(err) => {
                crate::log_role!(
                    "could not read where the seeded index came from - its watch files are \
                     not compared: {err:#}"
                );
                return;
            }
        };
        let pruned = self.router.excluded_by_every_language();
        let watch_files_under = |root: &Path| -> HashSet<String> {
            crate::project_walk::project_files(root, &pruned)
                .map(|file| file.relative)
                .filter(|relative| !self.watch_languages(conn, relative).is_empty())
                .collect()
        };
        let mine = watch_files_under(&self.project_root);
        let theirs = if source_root.is_dir() {
            watch_files_under(&source_root)
        } else {
            crate::log_role!(
                "{} (the seed's source) is gone - every watch file of this worktree counts as \
                 changed",
                source_root.display()
            );
            HashSet::new()
        };
        let mut differing: Vec<&String> = mine
            .symmetric_difference(&theirs)
            .chain(mine.intersection(&theirs).filter(|relative| {
                let here = fs::read(self.project_root.join(relative.as_str()));
                let there = fs::read(source_root.join(relative.as_str()));
                !matches!((here, there), (Ok(here), Ok(there)) if here == there)
            }))
            .collect();
        differing.sort();
        let mut triggers: BTreeMap<String, String> = BTreeMap::new();
        for relative in differing {
            for language in self.watch_languages(conn, relative) {
                triggers.entry(language).or_insert_with(|| relative.clone());
            }
        }
        for (language, trigger) in triggers {
            if self.is_failed_language(&language) {
                continue;
            }
            crate::log_role!(
                "{trigger} differs from the seed's source - reindexing {language} as an edit of it would"
            );
            self.workspace_file_changed(conn, &language, &trigger);
        }
    }

    /// At every start, before the watcher's first batch: per language, one
    /// scoped `semanticPass` over the `semantic_pending_files` rows a per-file
    /// pass still owes ([`schema::owed_semantic_pending_files`]: the seeded
    /// reconcile's reparsed files, including those of an earlier start that
    /// died before their pass), plus the language's owed files. The rows
    /// clear only when that pass completes ([`ingest::apply`]'s per-file
    /// settling); an unfinished or failed pass leaves them for the next
    /// start. Best-effort: a failure is logged and the files keep their
    /// structural edges.
    ///
    /// [`ingest::apply`]: crate::ingest::apply
    pub(crate) fn owed_semantic_file_passes(&self, conn: &IndexStore) {
        let owed = match conn.with(schema::owed_semantic_pending_files) {
            Ok(owed) => owed,
            Err(err) => {
                crate::log_role!(
                    "could not read the semantic-pending files a pass still owes - none is \
                     retried this start: {err:#}"
                );
                return;
            }
        };
        for (language, file_paths) in owed {
            if file_paths.is_empty() || self.is_failed_language(&language) {
                continue;
            }
            let supervisor = match self.get_or_spawn(&language) {
                Ok(supervisor) => supervisor,
                Err(err) => {
                    crate::log_role!(
                        "could not start the {language} plugin for the semantic pass over \
                         {} semantic-pending file(s): {err:#}",
                        file_paths.len()
                    );
                    continue;
                }
            };
            if !supervisor.manifest().capabilities.semantic_pass || supervisor.is_semantic_suspended() {
                continue;
            }
            let count = file_paths.len();
            let embedding = self.embedding();
            let started = std::time::Instant::now();
            let passed = supervisor.with_awake_exclusive_access(|process| {
                process.scoped_semantic_pass(conn, file_paths, embedding)
            });
            match passed.and_then(|passed| passed) {
                Ok(()) => crate::log_role!(
                    "semantic pass over {count} semantic-pending {language} file(s) in {} ms",
                    started.elapsed().as_millis()
                ),
                Err(err) => crate::log_role!(
                    "the semantic pass over {count} semantic-pending {language} file(s) failed \
                     ({err:#}) - their edges keep whatever the structural pass resolved, and the next start \
                     asks them again"
                ),
            }
        }
    }
}
