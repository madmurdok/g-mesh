//! Which plugin claims a path: the routing answers the daemon reads from
//! plugin discovery's result.
//!
//! [`LanguageRouter`] holds only what discovery produced and the project root
//! it routes against. It takes no lock, reads no index and owns nothing
//! mutable: discovery runs once per daemon start, so the router is built once
//! and never changes. The routing exclusions that do change while the daemon
//! runs (failed languages, deferred un-ignored files) stay in
//! [`PluginRegistry`](super::PluginRegistry) and are passed in where a
//! question depends on them. See
//! [ADR 0051](../../../../docs/adr/0051-immutable-language-router.md).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::mcp::PathCoverage;
use crate::plugin_manifest::{self, DiscoveredPlugins, PluginManifest};
use crate::project_walk::under_excluded_dir;

/// Discovery's result and the project root it routes paths against.
pub(crate) struct LanguageRouter {
    /// Canonicalized; the same value the registry holds.
    project_root: PathBuf,
    /// Never re-read while the daemon runs: a plugin install takes effect on
    /// the next start.
    discovered: DiscoveredPlugins,
}

impl LanguageRouter {
    pub(crate) fn new(project_root: &Path, discovered: DiscoveredPlugins) -> Self {
        Self { project_root: project_root.to_path_buf(), discovered }
    }

    /// Which language claims `file_path`, by its extension; `None` if no
    /// discovered plugin does.
    ///
    /// The extension is lowercased before the lookup (`App.TSX` is a
    /// TypeScript file on a case-insensitive filesystem, and nothing upstream
    /// normalizes what the watcher reports), while the routing table's keys
    /// are already lowercase-with-leading-dot by the manifest convention
    /// `plugin_manifest` documents.
    pub(crate) fn language_for(&self, file_path: &str) -> Option<&str> {
        self.discovered.language_for(file_path)
    }

    /// The language that indexes `file_path`
    /// ([`DiscoveredPlugins::indexing_language`]), with the path resolved
    /// against the project root's real path first, so a path through a link
    /// is judged by where it lands. Reads the file system for that.
    pub(crate) fn indexing_language(&self, file_path: &str) -> Option<&str> {
        let real = real_relative(&self.project_root, file_path);
        self.discovered.indexing_language(file_path, real.as_deref())
    }

    /// [`DiscoveredPlugins::indexing_language`] for a walker that already
    /// knows `real`, the path's spelling relative to the real root.
    pub(crate) fn indexing_language_of(&self, relative: &str, real: Option<&str>) -> Option<&str> {
        self.discovered.indexing_language(relative, real)
    }

    /// The directories every discovered language excludes, which a walk can
    /// prune.
    pub(crate) fn excluded_by_every_language(&self) -> Vec<String> {
        self.discovered.excluded_by_every_language()
    }

    /// Every language whose manifest routes `file_path` as a **workspace**
    /// file (`watch_files` -> `workspaceChanged` -> per-language reindex).
    ///
    /// A language is in the result when **both** hold:
    ///  - its `[plugin.workspace] watch_files` (already-compiled globs)
    ///    matches `file_path`'s **file name alone**, in any directory; an
    ///    exact name and a glob like `*.csproj` compile the same way;
    ///  - `file_path` is not [`under_excluded_dir`] of *that same manifest's*
    ///    `exclude_dirs`: each language's exclusions are its own.
    ///
    /// Sorted, and every match rather than the first: two languages may
    /// declare the same `watch_files` pattern, and routing to only one would
    /// drop the other's reindex with no diagnostic. A manifest with empty
    /// `watch_files` never appears here, so a plugin that does not know
    /// `workspaceChanged` is never sent it, woken or spawned by it.
    pub(crate) fn workspace_language_matches(&self, file_path: &str) -> Vec<String> {
        let name = file_name_of(file_path);
        let mut languages: Vec<String> = self
            .discovered
            .manifests
            .values()
            .filter(|manifest| !manifest.workspace.watch_files.is_empty())
            .filter(|manifest| {
                manifest.workspace.watch_files.iter().any(|glob| glob.compile_matcher().is_match(name))
            })
            .filter(|manifest| !under_excluded_dir(file_path, &manifest.workspace.exclude_dirs))
            .map(|manifest| manifest.language.clone())
            .collect();
        languages.sort();
        languages
    }

    /// The languages a save of `file_path` reloads the resolution model of:
    /// [`workspace_language_matches`](Self::workspace_language_matches) plus
    /// the `stored` languages whose watch paths hold the path. A stored
    /// language counts only for a discovered manifest, when the path is not
    /// under that manifest's `exclude_dirs`, is not a file of one of its own
    /// extensions, and `is_failed` does not hold for it. Sorted and
    /// deduplicated.
    pub(crate) fn watch_languages(
        &self,
        file_path: &str,
        stored: Vec<String>,
        is_failed: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        let mut languages = self.workspace_language_matches(file_path);
        for language in stored {
            let Some(manifest) = self.discovered.manifests.get(&language) else { continue };
            if under_excluded_dir(file_path, &manifest.workspace.exclude_dirs)
                || self.discovered.language_for(file_path) == Some(language.as_str())
                || is_failed(&language)
            {
                continue;
            }
            languages.push(language);
        }
        languages.sort();
        languages.dedup();
        languages
    }

    /// Why the index can hold nothing of `file_path`, from discovery alone
    /// and `is_failed`: see `docs/architecture/gm-503-absent-language-field.md`,
    /// sections 3 and 5. `None` when the file's language is indexed, or when
    /// nothing explains an empty answer (unsupported or extensionless path,
    /// or a path under the language's own `exclude_dirs`, which no plugin
    /// would index).
    ///
    /// Precedence: a discovered manifest that claims the extension makes the
    /// path failed or covered, never absent; only with no claiming manifest
    /// is the catalogue asked, so a language recorded `Failed` whose plugin
    /// has since gone reads as absent - installing is the fix.
    pub(crate) fn coverage(&self, file_path: &str, is_failed: impl Fn(&str) -> bool) -> Option<PathCoverage> {
        if self.discovered.language_for(file_path).is_some() {
            let language = self.indexing_language(file_path)?;
            return is_failed(language).then(|| PathCoverage::Failed(language.to_string()));
        }
        crate::languages::absent_for_path(&self.discovered, file_path).map(PathCoverage::Absent)
    }

    /// `language`'s discovered manifest.
    pub(crate) fn manifest(&self, language: &str) -> Option<&PluginManifest> {
        self.discovered.manifests.get(language)
    }

    /// Whether a plugin was discovered for `language` at all, so a caller can
    /// tell "nothing to do" from "the plugin was there and the request to it
    /// failed" before asking. A project with no plugin for a language owes
    /// it no whole-project semantic pass and gets no log line about it.
    pub(crate) fn has_manifest(&self, language: &str) -> bool {
        self.discovered.manifests.contains_key(language)
    }

    /// The union of every discovered plugin's `[plugin.workspace]
    /// entry_points`, sorted and deduplicated: what `mcp::get_dependencies`
    /// ranks a miss-path directory lookup by, each language's own convention
    /// first.
    ///
    /// Every discovered manifest, not only the languages the index has files
    /// of: a convention no file matches costs one more no-op `LIKE` test per
    /// scanned row (see `entry_point_rank_expr`), not a wrong answer.
    /// Deduplicated because only the set of strings matters, and a duplicate
    /// would double one candidate's `LIKE` cost; sorted first so the output
    /// does not depend on `HashMap` iteration order.
    pub(crate) fn entry_points(&self) -> Vec<String> {
        let mut points: Vec<String> = self
            .discovered
            .manifests
            .values()
            .flat_map(|m| m.workspace.entry_points.iter().cloned())
            .collect();
        points.sort();
        points.dedup();
        points
    }

    /// Every discovered manifest's `[plugin.capabilities]`, keyed by
    /// language: what `mcp::instructions` reads to decide, per language
    /// present in the index, whether its receiver-call gap is still open.
    /// Every discovered manifest; the caller filters by what the index
    /// reports present.
    pub(crate) fn receiver_call_capabilities(&self) -> HashMap<String, plugin_manifest::Capabilities> {
        self.discovered.manifests.iter().map(|(language, m)| (language.clone(), m.capabilities)).collect()
    }

    /// Every catalogued language with no discovered plugin
    /// (`languages::missing`), in catalogue order. Needs no I/O, so the cold
    /// start's MCP instructions can name them.
    pub(crate) fn missing_languages(&self) -> Vec<&'static str> {
        crate::languages::missing(&self.discovered).into_iter().map(|entry| entry.language).collect()
    }

    /// Every discovered plugin's manifest, for the MCP server's query shapes.
    pub(crate) fn manifests(&self) -> impl Iterator<Item = &PluginManifest> {
        self.discovered.manifests.values()
    }

    /// Whether `language`'s manifest declares both `semantic_pass` and
    /// `semantic_prepare` - the plugins `daemon::semantic` tells about an
    /// owed pass before asking for it. Answered from the manifest, so it
    /// spawns nothing.
    pub(crate) fn wants_semantic_prepare(&self, language: &str) -> bool {
        self.discovered
            .manifests
            .get(language)
            .is_some_and(|m| m.capabilities.semantic_pass && m.capabilities.semantic_prepare)
    }

    /// Every discovered language whose manifest declares
    /// `capabilities.semantic_pass = true`, sorted: the languages
    /// `daemon::semantic` asks for a whole-project semantic pass.
    /// `plugin_manifest::semantic_pass_capable_languages` owns the filter
    /// and the order, shared with callers that hold a bare
    /// `&DiscoveredPlugins`.
    pub(crate) fn semantic_pass_languages(&self) -> Vec<String> {
        plugin_manifest::semantic_pass_capable_languages(&self.discovered.manifests)
    }

    /// Every discovered language, sorted and comma-joined, `"none"` for an
    /// empty discovery - for error messages only, where a stable order is
    /// worth the sort.
    pub(crate) fn discovered_languages(&self) -> String {
        let mut languages: Vec<&str> = self.discovered.manifests.keys().map(String::as_str).collect();
        languages.sort_unstable();
        if languages.is_empty() {
            return "none".to_string();
        }
        languages.join(", ")
    }
}

/// `file_path`'s spelling relative to `root`'s real path, when a link on the
/// way makes it differ from `file_path`; `None` otherwise, and when the file
/// does not resolve (deleted) or resolves outside the root. `root` must be
/// canonicalized.
fn real_relative(root: &Path, file_path: &str) -> Option<String> {
    let real = std::fs::canonicalize(root.join(file_path)).ok()?;
    let relative = real.strip_prefix(root).ok()?;
    let parts: Option<Vec<&str>> = relative.components().map(|part| part.as_os_str().to_str()).collect();
    let real = parts?.join("/");
    (real != file_path).then_some(real)
}

/// `some/dir/go.mod` -> `"go.mod"`: the final segment of a project-relative,
/// forward-slash-joined path. A path with no `/` returns itself.
fn file_name_of(file_path: &str) -> &str {
    file_path.rsplit('/').next().unwrap_or(file_path)
}

#[cfg(test)]
mod tests;
