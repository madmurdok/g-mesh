//! The project model: design note sections 3.1 and 4.
//!
//! - **Godot roots**: every directory holding a `project.godot`. A script's
//!   `res://` root is the nearest one above it, or the index root when there
//!   is none.
//! - **Scripts**: per `.gd` file, its [`ScriptFacts`], read from its own
//!   source with tree-sitter.
//! - **Class table**: `class_name` -> script, per Godot root. A name two
//!   scripts of one root declare (a Godot error) resolves to neither.
//! - **Autoloads**: per Godot root, from its `project.godot` `[autoload]`.
//! - **Scenes**: per `.tscn` file, its [`SceneFacts`] (node scripts,
//!   instanced scenes, base scene, the paths it names), read with the
//!   [`tscn`](crate::tscn) scanner. A scene never selects a script for
//!   re-extraction: no script reads a scene's facts.
//!
//! Scripts under a directory holding a `.gdignore` are invisible to Godot:
//! their `class_name` is not in the class table and their extraction is a
//! bare `File` node. A `.gdignore` is a watch file, so one appearing or
//! vanishing reloads the model ([`facts::resolution_delta`]).
//!
//! A `res://` or relative path names a script or scene by its exact
//! spelling. On a case-insensitive volume, as Godot's editor does there, a
//! path that names no file exactly names the one it matches ignoring case
//! ([`ProjectContext::script_path`]); on a case-sensitive volume, as in
//! Godot's exported builds, it names none.
//!
//! The model reads the disk only in [`ProjectContext::load`]; afterwards it
//! follows saves through [`ProjectContext::source_changed`]. A presence event
//! changes nothing here: a deleted file's facts must survive until
//! `source_changed(None)`, which names the files their removal affects.

pub mod classes;
pub mod facts;
mod godot;
pub mod scenes;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use g_mesh_plugin_sdk::wire::{PathScope, ResolutionDelta};
use g_mesh_plugin_sdk::{walk_project, RelPath};

use crate::syntax::{extends_target, is_mention, is_under, parse, resolve_resource, resource_call, text};
use crate::syntax::{Extends, ResourcePath};
use classes::{extends_text, scan_classes, ClassFacts};
pub use scenes::SceneFacts;

/// The manifest's `exclude_dirs`.
const EXCLUDE_DIRS: [&str; 1] = [".godot"];

/// What one script tells the model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptFacts {
    /// Its `class_name`.
    pub class_name: Option<String>,
    /// Its script-level `extends` target as written (`Enemy`,
    /// `"res://base.gd"`).
    pub extends: Option<String>,
    /// Every identifier that may name a global ([`is_mention`]).
    pub mentions: BTreeSet<String>,
    /// Every script path it names in an `extends`, `preload` or `load`.
    pub paths: BTreeSet<String>,
    /// Its classes: `""` for the script class, then each inner class by
    /// its dotted path below the script.
    pub classes: BTreeMap<String, ClassFacts>,
}

impl ScriptFacts {
    /// The facts of `path`'s `source`, with `res_root` its Godot root.
    pub fn scan(path: &str, source: &str, res_root: &str) -> Self {
        match parse(source) {
            Some(tree) => Self::of_tree(path, tree.root_node(), source, res_root),
            None => Self::default(),
        }
    }

    /// The facts of `path`, already parsed into `root`.
    pub fn of_tree(path: &str, root: tree_sitter::Node, source: &str, res_root: &str) -> Self {
        let mut facts = Self { classes: scan_classes(root, source, path, res_root), ..Self::default() };
        let mut cursor = root.walk();
        for node in root.named_children(&mut cursor) {
            match node.kind() {
                "class_name_statement" => {
                    let name = node.child_by_field_name("name").map(|name| text(name, source));
                    facts.class_name = name.filter(|name| !name.is_empty()).map(str::to_string);
                    if let Some(extends) = node.child_by_field_name("extends") {
                        facts.extends = Some(extends_text(extends, source));
                    }
                }
                "extends_statement" if facts.extends.is_none() => {
                    facts.extends = Some(extends_text(node, source));
                }
                _ => {}
            }
        }
        let mut stack = vec![(root, None)];
        while let Some((node, parent)) = stack.pop() {
            if is_mention(node, parent) {
                facts.mentions.insert(text(node, source).to_string());
            }
            let spec = match node.kind() {
                "extends_statement" => match extends_target(node, source) {
                    Some(Extends::Path(spec, _)) => Some(spec),
                    _ => None,
                },
                _ => resource_call(node, source).map(|(spec, _)| spec),
            };
            if let Some(ResourcePath::Script(target)) =
                spec.map(|spec| resolve_resource(spec, path, res_root))
            {
                facts.paths.insert(target);
            }
            let mut cursor = node.walk();
            stack.extend(node.named_children(&mut cursor).map(|child| (child, Some(node))));
        }
        facts
    }

    /// The facts other files' extraction reads: a change here changes them.
    fn class_facts(&self) -> (Option<&str>, Option<&str>, &BTreeMap<String, ClassFacts>) {
        (self.class_name.as_deref(), self.extends.as_deref(), &self.classes)
    }
}

/// The GDScript plugin's [`Extractor::Project`](g_mesh_plugin_sdk::Extractor::Project).
#[derive(Debug, Default)]
pub struct ProjectContext {
    /// Directories holding a `project.godot`, index-relative (`""` for the
    /// index root).
    godot_roots: BTreeSet<String>,
    /// Per Godot root, each autoload's name and its script, or `None` for an
    /// autoload that is not a project script (a `.tscn`).
    autoloads: BTreeMap<String, BTreeMap<String, Option<String>>>,
    /// Directories holding a `.gdignore`.
    ignored_dirs: BTreeSet<String>,
    /// Every script whose source the model has read.
    scripts: BTreeMap<String, ScriptFacts>,
    /// Every scene whose source the model has read.
    scenes: BTreeMap<String, SceneFacts>,
    /// Godot root -> `class_name` -> the scripts declaring it. Kept equal to
    /// what `scripts` says, outside `ignored_dirs`.
    classes: BTreeMap<String, BTreeMap<String, BTreeSet<String>>>,
    /// Whether the index root's volume ignores case in file names.
    folds_case: bool,
}

impl ProjectContext {
    /// The model of the project at `root`: its Godot roots and autoloads, and
    /// the facts of every script and scene the walk finds.
    pub fn load(root: &Path) -> anyhow::Result<Self> {
        let extensions = [".gd", ".tscn", ".godot", ".gdignore"].map(str::to_string);
        let exclude = EXCLUDE_DIRS.map(str::to_string);
        let walked = walk_project(root, &extensions, &exclude);
        let mut context = Self { folds_case: folds_case(root), ..Self::default() };
        let mut project_files = Vec::new();
        let mut scripts = Vec::new();
        let mut scenes = Vec::new();
        for path in walked {
            let (dir, name) = path.as_str().rsplit_once('/').unwrap_or(("", path.as_str()));
            match name {
                "project.godot" => {
                    context.godot_roots.insert(dir.to_string());
                    project_files.push(path);
                }
                ".gdignore" => {
                    context.ignored_dirs.insert(dir.to_string());
                }
                _ if path.extension().as_deref() == Some(".gd") => scripts.push(path),
                _ if is_scene(path.as_str()) => scenes.push(path),
                _ => {}
            }
        }
        let mut autoload_specs = Vec::new();
        for path in project_files {
            let res_root = path.as_str().rsplit_once('/').map_or("", |(dir, _)| dir).to_string();
            let Ok(text) = std::fs::read_to_string(path.to_absolute(root)) else { continue };
            autoload_specs.push((path, res_root, godot::autoloads(&text)));
        }
        for path in scripts {
            let Ok(source) = std::fs::read_to_string(path.to_absolute(root)) else { continue };
            let facts = ScriptFacts::scan(path.as_str(), &source, context.res_root(path.as_str()));
            context.set_facts(path.as_str(), Some(facts));
        }
        for path in scenes {
            let Ok(source) = std::fs::read_to_string(path.to_absolute(root)) else { continue };
            let facts = context.scene_facts(path.as_str(), &source);
            context.scenes.insert(path.as_str().to_string(), facts);
        }
        for (path, res_root, specs) in autoload_specs {
            let entries = specs
                .into_iter()
                .map(|(name, spec)| {
                    let script = match context.resolve_resource(&spec, path.as_str()) {
                        ResourcePath::Script(script) => Some(script),
                        _ => None,
                    };
                    (name, script)
                })
                .collect();
            context.autoloads.insert(res_root, entries);
        }
        Ok(context)
    }

    /// The Godot root `path` is under: the deepest directory holding a
    /// `project.godot` above it, `""` (the index root) when none does.
    pub fn res_root(&self, path: &str) -> &str {
        self.godot_roots
            .iter()
            .filter(|root| is_under(path, root))
            .max_by_key(|root| root.len())
            .map_or("", String::as_str)
    }

    /// Whether `path` is under a directory holding a `.gdignore`.
    pub fn is_ignored(&self, path: &str) -> bool {
        self.ignored_dirs.iter().any(|dir| is_under(path, dir))
    }

    /// The directories holding a `.gdignore`, for the resolution facts.
    pub(crate) fn ignored_dirs(&self) -> &BTreeSet<String> {
        &self.ignored_dirs
    }

    /// The script or scene a resolved path `target` names: `target` when a
    /// file has that exact path or when the volume is case-sensitive, else
    /// the one script or scene whose path equals it ignoring case (`target`
    /// when none or several do).
    pub fn script_path<'p>(&'p self, target: &'p str) -> &'p str {
        if !self.folds_case || self.scripts.contains_key(target) || self.scenes.contains_key(target) {
            return target;
        }
        let folded = target.to_lowercase();
        let mut matches =
            self.scripts.keys().chain(self.scenes.keys()).filter(|path| path.to_lowercase() == folded);
        match (matches.next(), matches.next()) {
            (Some(only), None) => only,
            _ => target,
        }
    }

    /// `spec`, written in the script or scene `from`, resolved against
    /// `from`'s Godot root, a script or scene path made
    /// [`script_path`](Self::script_path).
    pub fn resolve_resource(&self, spec: &str, from: &str) -> ResourcePath {
        match resolve_resource(spec, from, self.res_root(from)) {
            ResourcePath::Script(target) => ResourcePath::Script(self.script_path(&target).to_string()),
            ResourcePath::Scene(target) => ResourcePath::Scene(self.script_path(&target).to_string()),
            other => other,
        }
    }

    /// The script declaring `class_name name` in the Godot project at
    /// `res_root`, when exactly one does.
    pub fn class_script(&self, res_root: &str, name: &str) -> Option<&str> {
        let scripts = self.classes.get(res_root)?.get(name)?;
        match scripts.len() {
            1 => scripts.iter().next().map(String::as_str),
            _ => None,
        }
    }

    /// The script the autoload `name` of the Godot project at `res_root`
    /// loads, when it is a project script.
    pub fn autoload_script(&self, res_root: &str, name: &str) -> Option<&str> {
        self.autoloads.get(res_root)?.get(name)?.as_deref()
    }

    /// The name of the script class `path` declares: its `class_name`, or
    /// its file stem.
    pub fn script_type_name(&self, path: &str) -> String {
        if let Some(name) = self.scripts.get(path).and_then(|facts| facts.class_name.as_deref()) {
            return name.to_string();
        }
        let file = path.rsplit('/').next().unwrap_or(path);
        file.strip_suffix(".gd").unwrap_or(file).to_string()
    }

    /// The facts of the script `path`, when the model has read it.
    pub fn script(&self, path: &str) -> Option<&ScriptFacts> {
        self.scripts.get(path)
    }

    /// The facts of the scene `path`'s `source`.
    pub fn scene_facts(&self, path: &str, source: &str) -> SceneFacts {
        SceneFacts::of(&crate::tscn::parse(source).0, path, self.res_root(path))
    }

    /// The Godot roots, for the resolution facts.
    pub(crate) fn godot_roots(&self) -> &BTreeSet<String> {
        &self.godot_roots
    }

    /// The autoloads per Godot root, for the resolution facts.
    pub(crate) fn autoloads(&self) -> &BTreeMap<String, BTreeMap<String, Option<String>>> {
        &self.autoloads
    }

    /// The scripts under `res_root` (and not under a nested Godot root) that
    /// mention `name`.
    pub(crate) fn mentioning<'a>(
        &'a self,
        res_root: &'a str,
        name: &'a str,
    ) -> impl Iterator<Item = &'a str> {
        self.scripts
            .iter()
            .filter(move |(path, facts)| facts.mentions.contains(name) && self.res_root(path) == res_root)
            .map(|(path, _)| path.as_str())
    }

    /// Re-reads `path`'s facts from its new `source` (`None`: gone) and
    /// names the other files whose extraction that may change. For a script
    /// whose class facts changed (`class_name`, `extends`, members, member
    /// types), that is every script and scene that may reach its classes
    /// ([`Self::dependents`]); for a scene whose facts changed, every scene
    /// that names it, transitively; otherwise none.
    pub fn source_changed(&mut self, path: &RelPath, source: Option<&str>) -> Option<ResolutionDelta> {
        let path = path.as_str();
        if is_scene(path) {
            return self.scene_changed(path, source);
        }
        let res_root = self.res_root(path).to_string();
        let new = source.map(|source| ScriptFacts::scan(path, source, &res_root));
        let old = self.scripts.get(path).cloned();
        let changed = match (&old, &new) {
            (Some(old), Some(new)) => old.class_facts() != new.class_facts(),
            (None, Some(_)) | (Some(_), None) => true,
            (None, None) => false,
        };
        let names: BTreeSet<String> =
            [&old, &new].into_iter().flatten().filter_map(|facts| facts.class_name.clone()).collect();
        self.set_facts(path, new);
        if !changed {
            return None;
        }
        let mut files = self.dependents(&res_root, path, names);
        files.remove(path);
        affected(files)
    }

    /// [`Self::source_changed`] for the scene `path`.
    fn scene_changed(&mut self, path: &str, source: Option<&str>) -> Option<ResolutionDelta> {
        let new = source.map(|source| self.scene_facts(path, source));
        let old = match &new {
            Some(new) => self.scenes.insert(path.to_string(), new.clone()),
            None => self.scenes.remove(path),
        };
        if old == new {
            return None;
        }
        affected(self.scene_dependents(&BTreeSet::from([path.to_string()])))
    }

    /// `path` and every script that may reach one of its classes, a
    /// superset: the closure of `path` under "a script of `res_root`
    /// extends a selected script, or mentions the class name or autoload
    /// name of one, or any script names a selected script's path". The
    /// closure runs over every selected script, not only `path`, because a
    /// class is also reached through other scripts' member and return types
    /// (`level.grid.f()` reaches `Grid` from a file that names only
    /// `Level`). `names` holds `path`'s old and new class names. Then the
    /// scenes naming a selected script, and the scenes naming those
    /// ([`Self::scene_dependents`]).
    fn dependents(&self, res_root: &str, path: &str, mut names: BTreeSet<String>) -> BTreeSet<String> {
        let mut selected = BTreeSet::from([path.to_string()]);
        loop {
            if let Some(autoloads) = self.autoloads.get(res_root) {
                names.extend(
                    autoloads
                        .iter()
                        .filter(|(_, script)| script.as_ref().is_some_and(|script| selected.contains(script)))
                        .map(|(name, _)| name.clone()),
                );
            }
            let found: Vec<&str> = self
                .scripts
                .iter()
                .filter(|(other, facts)| {
                    if selected.contains(other.as_str()) {
                        return false;
                    }
                    let in_root = self.res_root(other) == res_root;
                    (in_root && !facts.mentions.is_disjoint(&names))
                        || (in_root && self.extends_any(other, facts, &selected, &names))
                        || facts.paths.iter().any(|named| selected.contains(self.script_path(named)))
                })
                .map(|(other, _)| other.as_str())
                .collect();
            if found.is_empty() {
                let scenes = self.scene_dependents(&selected);
                selected.extend(scenes);
                return selected;
            }
            for other in found {
                names.extend(self.scripts.get(other).and_then(|facts| facts.class_name.clone()));
                selected.insert(other.to_string());
            }
        }
    }

    /// Whether a class of the script `path` (with `facts`) extends a script
    /// in `selected`, by path or by a name in `names`.
    fn extends_any(
        &self,
        path: &str,
        facts: &ScriptFacts,
        selected: &BTreeSet<String>,
        names: &BTreeSet<String>,
    ) -> bool {
        facts.classes.values().filter_map(|class| class.extends.as_deref()).any(|extends| {
            match extends.strip_prefix(['"', '\'']) {
                Some(quoted) => {
                    let spec = quoted.trim_end_matches(['"', '\'']);
                    matches!(self.resolve_resource(spec, path),
                        ResourcePath::Script(target) if selected.contains(&target))
                }
                None => names.contains(extends.split('.').next().unwrap_or(extends)),
            }
        })
    }

    /// Replaces (`Some`) or drops (`None`) `path`'s facts, and its rows in
    /// the class table with them.
    fn set_facts(&mut self, path: &str, facts: Option<ScriptFacts>) {
        let res_root = self.res_root(path).to_string();
        if let Some(name) = self.scripts.get(path).and_then(|old| old.class_name.clone()) {
            if let Some(names) = self.classes.get_mut(&res_root) {
                if let Some(scripts) = names.get_mut(&name) {
                    scripts.remove(path);
                    if scripts.is_empty() {
                        names.remove(&name);
                    }
                }
            }
        }
        match facts {
            Some(facts) => {
                let ignored = self.is_ignored(path);
                if let Some(name) = facts.class_name.clone().filter(|_| !ignored) {
                    self.classes
                        .entry(res_root)
                        .or_default()
                        .entry(name)
                        .or_default()
                        .insert(path.to_string());
                }
                self.scripts.insert(path.to_string(), facts);
            }
            None => {
                self.scripts.remove(path);
            }
        }
    }
}

/// Whether `path` is a scene file.
fn is_scene(path: &str) -> bool {
    path.ends_with(".tscn")
}

/// `files` as the delta naming them; `None` when empty.
fn affected(files: BTreeSet<String>) -> Option<ResolutionDelta> {
    if files.is_empty() {
        return None;
    }
    Some(ResolutionDelta::Affected {
        files: files.into_iter().map(|file| PathScope { under: file, not_under: Vec::new() }).collect(),
        imports: Vec::new(),
    })
}

/// Whether the volume holding `root` ignores case in file names: `root`'s
/// own name, its case swapped, names an existing entry beside it. A name
/// with no cased letter, or no name, reads as case-sensitive.
fn folds_case(root: &Path) -> bool {
    let Ok(root) = root.canonicalize() else { return false };
    let (Some(parent), Some(name)) = (root.parent(), root.file_name().and_then(|name| name.to_str())) else {
        return false;
    };
    let swapped: String =
        name.chars()
            .map(|c| {
                if c.is_uppercase() {
                    c.to_lowercase().collect::<String>()
                } else {
                    c.to_uppercase().collect()
                }
            })
            .collect();
    swapped != name && parent.join(swapped).exists()
}

#[cfg(test)]
mod tests;
