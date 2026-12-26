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
//!
//! Scripts under a directory holding a `.gdignore` are invisible to Godot,
//! so their `class_name` is not in the class table.
//!
//! The model reads the disk only in [`ProjectContext::load`]; afterwards it
//! follows saves through [`ProjectContext::source_changed`]. A presence event
//! changes nothing here: a deleted script's facts must survive until
//! `source_changed(None)`, which names the files their removal affects.

pub mod classes;
pub mod facts;
mod godot;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use g_mesh_plugin_sdk::wire::{PathScope, ResolutionDelta};
use g_mesh_plugin_sdk::{walk_project, RelPath};

use crate::syntax::{extends_target, is_mention, is_under, parse, resolve_resource, resource_call, text};
use crate::syntax::{Extends, ResourcePath};
use classes::{extends_text, scan_classes, ClassFacts};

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
    /// Godot root -> `class_name` -> the scripts declaring it. Kept equal to
    /// what `scripts` says, outside `ignored_dirs`.
    classes: BTreeMap<String, BTreeMap<String, BTreeSet<String>>>,
}

impl ProjectContext {
    /// The model of the project at `root`: its Godot roots and autoloads, and
    /// the facts of every script the walk finds.
    pub fn load(root: &Path) -> anyhow::Result<Self> {
        let extensions = [".gd", ".godot", ".gdignore"].map(str::to_string);
        let exclude = EXCLUDE_DIRS.map(str::to_string);
        let walked = walk_project(root, &extensions, &exclude);
        let mut context = Self::default();
        let mut project_files = Vec::new();
        let mut scripts = Vec::new();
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
                _ => {}
            }
        }
        for path in project_files {
            let res_root = path.as_str().rsplit_once('/').map_or("", |(dir, _)| dir).to_string();
            let Ok(text) = std::fs::read_to_string(path.to_absolute(root)) else { continue };
            let entries = godot::autoloads(&text)
                .into_iter()
                .map(|(name, spec)| {
                    let script = match resolve_resource(&spec, path.as_str(), &res_root) {
                        ResourcePath::Script(script) => Some(script),
                        _ => None,
                    };
                    (name, script)
                })
                .collect();
            context.autoloads.insert(res_root, entries);
        }
        for path in scripts {
            let Ok(source) = std::fs::read_to_string(path.to_absolute(root)) else { continue };
            let facts = ScriptFacts::scan(path.as_str(), &source, context.res_root(path.as_str()));
            context.set_facts(path.as_str(), Some(facts));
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
    /// names the other files whose extraction that may change. When its
    /// class facts changed (`class_name`, `extends`, members, member types),
    /// that is every script of its Godot root extending it, directly or
    /// through other scripts (their inherited calls resolve through it), and
    /// every script mentioning the class name or autoload name of any of
    /// them, or naming any of their paths.
    pub fn source_changed(&mut self, path: &RelPath, source: Option<&str>) -> Option<ResolutionDelta> {
        let path = path.as_str();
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
        let (subtree, mut names) = self.subclasses(&res_root, path, names);
        if let Some(autoloads) = self.autoloads.get(&res_root) {
            names.extend(
                autoloads
                    .iter()
                    .filter(|(_, script)| script.as_ref().is_some_and(|script| subtree.contains(script)))
                    .map(|(name, _)| name.clone()),
            );
        }
        let mut files: BTreeSet<&str> = BTreeSet::new();
        for name in &names {
            files.extend(self.mentioning(&res_root, name));
        }
        files.extend(
            self.scripts
                .iter()
                .filter(|(_, facts)| facts.paths.iter().any(|named| subtree.contains(named)))
                .map(|(other, _)| other.as_str()),
        );
        files.extend(subtree.iter().map(String::as_str));
        files.remove(path);
        if files.is_empty() {
            return None;
        }
        Some(ResolutionDelta::Affected {
            files: files
                .into_iter()
                .map(|file| PathScope { under: file.to_string(), not_under: Vec::new() })
                .collect(),
            imports: Vec::new(),
        })
    }

    /// `path` and every script of `res_root` whose script class or inner
    /// class extends it, directly or through another one of them, with the
    /// class names of all of them added to `names` (which holds `path`'s).
    fn subclasses(
        &self,
        res_root: &str,
        path: &str,
        mut names: BTreeSet<String>,
    ) -> (BTreeSet<String>, BTreeSet<String>) {
        let mut subtree = BTreeSet::from([path.to_string()]);
        loop {
            let found: Vec<&str> = self
                .scripts
                .iter()
                .filter(|(other, facts)| {
                    !subtree.contains(other.as_str())
                        && self.res_root(other) == res_root
                        && facts.classes.values().filter_map(|class| class.extends.as_deref()).any(
                            |extends| match extends.strip_prefix(['"', '\'']) {
                                Some(quoted) => {
                                    let spec = quoted.trim_end_matches(['"', '\'']);
                                    matches!(resolve_resource(spec, other, res_root),
                                        ResourcePath::Script(target) if subtree.contains(&target))
                                }
                                None => names.contains(extends.split('.').next().unwrap_or(extends)),
                            },
                        )
                })
                .map(|(other, _)| other.as_str())
                .collect();
            if found.is_empty() {
                return (subtree, names);
            }
            for other in found {
                names.extend(self.scripts.get(other).and_then(|facts| facts.class_name.clone()));
                subtree.insert(other.to_string());
            }
        }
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
                let ignored = self.ignored_dirs.iter().any(|dir| is_under(path, dir));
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
