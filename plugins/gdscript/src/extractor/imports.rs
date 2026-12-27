//! Imports and inheritance: design note sections 3.2 and 3.5.
//!
//! GDScript has no import statement. A script depends on another file
//! through these forms, each an `IMPORTS` edge from its `File` node onto a
//! `resolved_module` placeholder addressed at the target file (core links it
//! once that file is indexed):
//!
//! ```text
//! extends "res://sim/base.gd"     # IMPORTS + SUPERTYPE_OF, specifier = the path
//! extends Enemy                   # IMPORTS + SUPERTYPE_OF, specifier = Enemy
//! preload("res://x.gd"), load(..) # IMPORTS, specifier = the path (a script or
//!                                 #   a scene)
//! Grid.cell_at(1), x: Grid, ...   # IMPORTS, specifier = Grid (any mention of a
//!                                 #   project class_name or autoload)
//! ```
//!
//! A path leaving the index or its Godot project is an `external_module`; a
//! path to another resource (`.png`), an `extends` naming a scene, or an
//! engine class (`extends Node2D`) draws nothing. `SUPERTYPE_OF` goes from the subclass to
//! its parent, the script class or an inner class: onto the declaration
//! itself for a class of this file, onto a `pending_symbol` addressed at the
//! parent's file and name otherwise. An inner class name shadows a global
//! one inside the script that declares it.

use g_mesh_plugin_sdk::wire::{EdgeKind, PlaceholderTarget, Range, TargetKey, TargetScope};
use g_mesh_plugin_sdk::{CharColumns, GraphEmitter, PlaceholderKind, RelPath};
use tree_sitter::Node;

use super::decls::ClassDecl;
use crate::project::ProjectContext;
use crate::syntax::{extends_target, is_mention, resource_call, text, Extends, ResourcePath};

/// Emits every import and supertype edge of the file `path`.
pub(crate) fn emit_imports(
    emitter: &mut GraphEmitter,
    columns: &CharColumns,
    project: &ProjectContext,
    path: &RelPath,
    root: Node,
    source: &str,
    classes: &[ClassDecl],
) {
    let res_root = project.res_root(path.as_str());
    let mut imports = Imports { emitter, columns, project, path: path.as_str(), res_root, source, classes };
    for (index, class) in classes.iter().enumerate() {
        if let Some(statement) = class.extends {
            imports.extends(index, statement);
        }
    }
    let mut stack = vec![(root, None)];
    while let Some((node, parent)) = stack.pop() {
        if let Some((spec, at)) = resource_call(node, source) {
            imports.path_import(spec, at);
        } else if is_mention(node, parent) {
            imports.mention(node);
        }
        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        stack.extend(children.into_iter().rev().map(|child| (child, Some(node))));
    }
}

struct Imports<'a, 'c, 'p, 'd, 't> {
    emitter: &'a mut GraphEmitter,
    columns: &'a CharColumns<'c>,
    project: &'p ProjectContext,
    path: &'a str,
    res_root: &'p str,
    source: &'a str,
    classes: &'d [ClassDecl<'t>],
}

impl Imports<'_, '_, '_, '_, '_> {
    /// The edges of `classes[index]`'s `extends` statement.
    fn extends(&mut self, index: usize, statement: Node) {
        let subtype = self.classes[index].id.clone();
        match extends_target(statement, self.source) {
            Some(Extends::Path(spec, at)) => {
                let range = self.columns.node_range(at);
                match self.project.resolve_resource(spec, self.path) {
                    ResourcePath::Script(target) if target == self.path => {
                        self.emitter.resolved_edge(
                            EdgeKind::SupertypeOf,
                            &subtype,
                            &self.classes[0].id.clone(),
                        );
                    }
                    ResourcePath::Script(target) => {
                        self.file_import(&target, spec, range);
                        let name = self.project.script_type_name(&target);
                        self.supertype_there(&subtype, &target, &name, range);
                    }
                    ResourcePath::Outside => self.external_import(spec, range),
                    ResourcePath::Scene(_) | ResourcePath::NotScript => {}
                }
            }
            Some(Extends::Type(segments, at)) => {
                let (Some(&first), Some(&last)) = (segments.first(), segments.last()) else { return };
                let range = self.columns.node_range(at);
                let scope = self.classes[index].parent;
                if let Some(local) = scope.and_then(|scope| self.local_class(Some(scope), &segments)) {
                    let to = self.classes[local].id.clone();
                    self.emitter.resolved_edge(EdgeKind::SupertypeOf, &subtype, &to);
                    return;
                }
                let Some(target) = self.project.class_script(self.res_root, first) else { return };
                if target == self.path {
                    if let Some(local) = self.local_class(None, &segments).filter(|local| *local != index) {
                        let to = self.classes[local].id.clone();
                        self.emitter.resolved_edge(EdgeKind::SupertypeOf, &subtype, &to);
                    }
                    return;
                }
                let target = target.to_string();
                self.file_import(&target, &segments.join("."), range);
                self.supertype_there(&subtype, &target, last, range);
            }
            None => {}
        }
    }

    /// The class of this file `segments` names from inside the class at
    /// `scope` (`None`: from the script's own `class_name`, which `segments`
    /// starts with): the first segment is looked up among the inner classes
    /// of `scope`, then of each class enclosing it, and each further segment
    /// among the inner classes of the one before.
    fn local_class(&self, scope: Option<usize>, segments: &[&str]) -> Option<usize> {
        let child = |parent: usize, name: &str| {
            self.classes.iter().position(|class| class.parent == Some(parent) && class.name == name)
        };
        let (&first, after_first) = segments.split_first()?;
        let (mut found, rest) = match scope {
            None => (0, after_first),
            Some(start) => {
                let mut scope = Some(start);
                let head = loop {
                    let current = scope?;
                    if let Some(found) = child(current, first) {
                        break found;
                    }
                    scope = self.classes[current].parent;
                };
                (head, after_first)
            }
        };
        for segment in rest {
            found = child(found, segment)?;
        }
        Some(found)
    }

    /// A `preload`/`load` of `spec`, the string node `at`.
    fn path_import(&mut self, spec: &str, at: Node) {
        let range = self.columns.node_range(at);
        match self.project.resolve_resource(spec, self.path) {
            ResourcePath::Script(target) if target != self.path => self.file_import(&target, spec, range),
            ResourcePath::Scene(target) => self.file_import(&target, spec, range),
            ResourcePath::Outside => self.external_import(spec, range),
            ResourcePath::Script(_) | ResourcePath::NotScript => {}
        }
    }

    /// An identifier that may name a project `class_name` or an autoload.
    fn mention(&mut self, node: Node) {
        let name = text(node, self.source);
        if self.classes.iter().skip(1).any(|class| class.name == name) {
            return;
        }
        let target = self
            .project
            .class_script(self.res_root, name)
            .or_else(|| self.project.autoload_script(self.res_root, name));
        if let Some(target) = target.filter(|target| *target != self.path) {
            let target = target.to_string();
            self.file_import(&target, name, self.columns.node_range(node));
        }
    }

    fn file_import(&mut self, target: &str, specifier: &str, range: Range) {
        file_import(self.emitter, target, specifier, range);
    }

    fn external_import(&mut self, specifier: &str, range: Range) {
        let to = self.emitter.external_module(specifier, range);
        let file = self.emitter.file_id().to_string();
        self.emitter.import_edge(&file, &to, specifier);
    }

    fn supertype_there(&mut self, subtype: &str, target: &str, name: &str, range: Range) {
        let to =
            self.emitter.placeholder(PlaceholderKind::PendingSymbol, name, file_target(target, name), range);
        self.emitter.placeholder_edge(EdgeKind::SupertypeOf, subtype, &to);
    }
}

/// An `IMPORTS` edge from the file's `File` node onto the file `target`,
/// written as `specifier` at `range`.
pub(super) fn file_import(emitter: &mut GraphEmitter, target: &str, specifier: &str, range: Range) {
    let name = target.rsplit('/').next().unwrap_or(target);
    let to = emitter.placeholder(PlaceholderKind::ResolvedModule, name, file_target(target, "*"), range);
    let file = emitter.file_id().to_string();
    emitter.import_edge(&file, &to, specifier);
}

/// A placeholder target: `name` in the file `target`.
fn file_target(target: &str, name: &str) -> PlaceholderTarget {
    PlaceholderTarget {
        scope: TargetScope::File(target.to_string()),
        key: TargetKey::Name(name.to_string()),
        from_container: None,
        key_path: None,
        also_scopes: Vec::new(),
        scope_path: None,
    }
}
