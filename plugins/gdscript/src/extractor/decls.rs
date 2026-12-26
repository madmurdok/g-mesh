//! Declaration nodes: design note section 2.
//!
//! Every script is a class, so each file gets one `Type` node for its script
//! class, spanning the whole file, and every class-level declaration is a
//! member of it:
//!
//! ```text
//! class_name Enemy          # Type   class          Enemy
//! signal hit(n: int)        # Variable signal       Enemy.hit
//! enum State { IDLE }       # Type   enum           Enemy.State
//!                           # Variable enumerator   Enemy.State.IDLE
//! enum { FLAG }             # Variable enumerator   Enemy.FLAG
//! const MAX := 3            # Variable const        Enemy.MAX
//! @export var speed: float  # Variable var          Enemy.speed
//! static var count := 0     # Variable static_var   Enemy.count
//! func _init(): ...         # Function constructor  Enemy._init
//! func attack(n): ...       # Function method       Enemy.attack
//! static func make(): ...   # Function static_method Enemy.make
//! class Loot: ...           # Type   class          Enemy.Loot (members below it)
//! ```
//!
//! A script without `class_name` is named by its file stem and qualified by
//! its `res://` path. Locals, parameters and lambdas are not nodes, so
//! function bodies are not walked. Every declaration is public: GDScript has
//! no visibility, and a leading `_` is a convention only.
//!
//! An annotation written on the line(s) directly above a declaration
//! (`@export_range(0, 10)` then `var a`) belongs to it: it is in the node's
//! range and signature. Script-level annotations that stand alone
//! ([`STANDALONE_ANNOTATIONS`]) never attach. A declaration's doc comment is
//! the block of `##` lines directly above it and its annotations.

use g_mesh_plugin_sdk::wire::{NodeKind, QualifiedPath, Range};
use g_mesh_plugin_sdk::{CharColumns, GraphEmitter, NodeSpec, RelPath};
use std::collections::HashMap;

use tree_sitter::Node;

use crate::syntax::{collapse_whitespace, text};

/// The separator between qualified-name segments.
const SEP: &str = ".";

/// Annotations that apply to the script or to a group of exports, never to
/// the declaration that happens to follow them.
const STANDALONE_ANNOTATIONS: &[&str] = &[
    "tool",
    "icon",
    "static_unload",
    "export_category",
    "export_group",
    "export_subgroup",
    "warning_ignore_start",
    "warning_ignore_restore",
];

/// A class [`declare_file`] emitted: the script class first, then every
/// inner class.
pub(crate) struct ClassDecl<'t> {
    /// Its node's id.
    pub id: String,
    pub name: String,
    /// Its `extends_statement`.
    pub extends: Option<Node<'t>>,
    /// The index of the class it is declared in; `None` for the script.
    pub parent: Option<usize>,
    /// The node holding its members: the file's root, or a `class_body`.
    pub body: Option<Node<'t>>,
    /// Its members' node ids, by name; the first declaration of a name wins.
    pub members: HashMap<String, String>,
}

/// Emits the script class and every declaration under it, and returns the
/// classes. `res_root` is the Godot project root as a prefix of `path` (`""`
/// or `"game/"`), which a script without `class_name` is qualified against.
pub(crate) fn declare_file<'t>(
    emitter: &mut GraphEmitter,
    columns: &CharColumns,
    path: &RelPath,
    res_root: &str,
    root: Node<'t>,
    source: &str,
) -> Vec<ClassDecl<'t>> {
    let mut declarer = Declarer { emitter, columns, source, classes: Vec::new(), owner: None };
    declarer.script(path, res_root, root);
    declarer.classes
}

struct Declarer<'a, 'c, 's, 't> {
    emitter: &'a mut GraphEmitter,
    columns: &'a CharColumns<'c>,
    source: &'s str,
    classes: Vec<ClassDecl<'t>>,
    /// The index in `classes` of the class whose members are being declared.
    owner: Option<usize>,
}

impl<'s, 't> Declarer<'_, '_, 's, 't> {
    fn script(&mut self, path: &RelPath, res_root: &str, root: Node<'t>) {
        let mut cursor = root.walk();
        let top: Vec<Node> = root.named_children(&mut cursor).collect();
        let class_name = top.iter().find(|node| node.kind() == "class_name_statement");
        let extends = top.iter().find(|node| node.kind() == "extends_statement");
        let named = class_name.and_then(|node| self.name_of(*node));
        let (name, qualified, native_kind) = match named {
            Some(name) => (name.to_string(), QualifiedPath::root(name), "class"),
            None => (file_stem(path).to_string(), QualifiedPath::root(res_path(path, res_root)), "script"),
        };
        let range = self.columns.file_range();
        // A path's last segment must be the node's name, which the file stem
        // is not for a `res://` path: that node goes without one. Its
        // members keep theirs, rooted at the `res://` segment.
        let spec = match named {
            Some(_) => NodeSpec::with_path(NodeKind::Type, name.clone(), qualified.clone(), range),
            None => NodeSpec::new(NodeKind::Type, name.clone(), qualified.display(), range),
        };
        let mut spec = spec.native_kind(native_kind).public();
        spec.signature = self.script_signature(class_name.copied(), extends.copied());
        let header = [class_name, extends].into_iter().flatten().min_by_key(|node| node.start_byte());
        spec.doc_comment = header.and_then(|node| self.doc_above(*node));
        let id = self.emitter.declare(spec, true);
        let extends =
            extends.copied().or_else(|| class_name.and_then(|node| node.child_by_field_name("extends")));
        self.classes.push(ClassDecl {
            id,
            name: name.clone(),
            extends,
            parent: None,
            body: Some(root),
            members: HashMap::new(),
        });
        self.owner = Some(0);
        self.members(root, &qualified);
    }

    /// `class_name Enemy extends Node2D`, whether `extends` is on that line
    /// or its own; `extends Node` alone for a script without `class_name`.
    fn script_signature(&self, class_name: Option<Node>, extends: Option<Node>) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(node) = class_name {
            parts.push(collapse_whitespace(text(node, self.source)));
        }
        let inline = class_name.is_some_and(|node| node.child_by_field_name("extends").is_some());
        if let Some(node) = extends.filter(|_| !inline) {
            parts.push(collapse_whitespace(text(node, self.source)));
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }

    /// Every class-level declaration among `container`'s children, as members
    /// of `owner`.
    fn members(&mut self, container: Node<'t>, owner: &QualifiedPath) {
        let mut cursor = container.walk();
        let children: Vec<Node> = container.named_children(&mut cursor).collect();
        for node in children {
            match node.kind() {
                "function_definition" => {
                    let is_static = has_child(node, "static_keyword");
                    let native_kind = if is_static { "static_method" } else { "method" };
                    self.header_decl(node, owner, NodeKind::Function, native_kind, None);
                }
                "constructor_definition" => {
                    self.header_decl(node, owner, NodeKind::Function, "constructor", Some("_init"));
                }
                "class_definition" => {
                    if let Some((path, id)) = self.header_decl(node, owner, NodeKind::Type, "class", None) {
                        let name = self.name_of(node).unwrap_or_default().to_string();
                        let extends = node.child_by_field_name("extends");
                        let parent = self.owner;
                        let body = node.child_by_field_name("body");
                        self.classes.push(ClassDecl {
                            id,
                            name,
                            extends,
                            parent,
                            body,
                            members: HashMap::new(),
                        });
                        self.owner = Some(self.classes.len() - 1);
                        if let Some(body) = node.child_by_field_name("body") {
                            self.members(body, &path);
                        }
                        self.owner = parent;
                    }
                }
                "enum_definition" => self.enum_definition(node, owner),
                "signal_statement" => {
                    let signature = collapse_whitespace(text(node, self.source));
                    self.declare(node, owner, NodeKind::Variable, "signal", None, signature);
                }
                "variable_statement" | "export_variable_statement" | "onready_variable_statement" => {
                    let is_static = node.child_by_field_name("static").is_some();
                    let native_kind = if is_static { "static_var" } else { "var" };
                    let signature = self.variable_signature(node);
                    self.declare(node, owner, NodeKind::Variable, native_kind, None, signature);
                }
                "const_statement" => {
                    let signature = self.variable_signature(node);
                    self.declare(node, owner, NodeKind::Variable, "const", None, signature);
                }
                _ => {}
            }
        }
    }

    /// A named `enum` is a `Type` with its enumerators under it; an unnamed
    /// one adds only its enumerators, as members of `owner`.
    fn enum_definition(&mut self, node: Node, owner: &QualifiedPath) {
        let enum_name = self.name_of(node);
        let parent = if node.child_by_field_name("name").is_some() {
            match self.header_decl(node, owner, NodeKind::Type, "enum", None) {
                Some((path, _)) => path,
                None => return,
            }
        } else {
            owner.clone()
        };
        let Some(list) = node.child_by_field_name("body") else { return };
        let mut cursor = list.walk();
        let enumerators: Vec<Node> =
            list.named_children(&mut cursor).filter(|child| child.kind() == "enumerator").collect();
        for enumerator in enumerators {
            let Some(name) = enumerator.child_by_field_name("left").map(|left| text(left, self.source))
            else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            let range = self.columns.node_range(enumerator);
            let mut spec = NodeSpec::with_path(NodeKind::Variable, name, parent.child(SEP, name), range)
                .native_kind("enumerator")
                .public()
                .signature(collapse_whitespace(text(enumerator, self.source)));
            spec.doc_comment = self.doc_above(enumerator);
            let id = self.emitter.declare(spec, true);
            if let Some(owner) = self.owner {
                let key = match enum_name {
                    Some(enum_name) => format!("{enum_name}.{name}"),
                    None => name.to_string(),
                };
                self.classes[owner].members.entry(key).or_insert(id);
            }
        }
    }

    /// A declaration with a body (function, constructor, class, enum): its
    /// signature is its header, up to its return type,
    /// parameters, `extends` or name, whichever comes last. Returns its path
    /// and id.
    fn header_decl(
        &mut self,
        node: Node,
        owner: &QualifiedPath,
        kind: NodeKind,
        native_kind: &str,
        fixed_name: Option<&str>,
    ) -> Option<(QualifiedPath, String)> {
        // The header ends at its last own part, not at the body's start: a
        // body the parser recovered from an error can start lines later.
        let end = ["return_type", "parameters", "extends", "name"]
            .iter()
            .find_map(|field| node.child_by_field_name(field))
            .map_or(node.end_byte(), |part| part.end_byte());
        let header = self.source.get(node.start_byte()..end.max(node.start_byte())).unwrap_or("");
        let signature = collapse_whitespace(header);
        self.declare(node, owner, kind, native_kind, fixed_name, signature)
    }

    /// Emits one member of `owner` and returns its path and id; `None` when
    /// the parser recovered a declaration without a name.
    fn declare(
        &mut self,
        node: Node,
        owner: &QualifiedPath,
        kind: NodeKind,
        native_kind: &str,
        fixed_name: Option<&str>,
        signature: String,
    ) -> Option<(QualifiedPath, String)> {
        let name = match fixed_name {
            Some(name) => name,
            None => self.name_of(node)?,
        };
        let annotations = self.attached_annotations(node);
        let top = annotations.first().copied().unwrap_or(node);
        let range =
            Range { start: self.columns.node_range(top).start, end: self.columns.node_range(node).end };
        let mut rendered: Vec<String> = annotations
            .iter()
            .map(|annotation| collapse_whitespace(text(*annotation, self.source)))
            .collect();
        rendered.push(signature);
        let path = owner.child(SEP, name);
        let mut spec = NodeSpec::with_path(kind, name, path.clone(), range)
            .native_kind(native_kind)
            .public()
            .signature(rendered.join(" "));
        spec.doc_comment = self.doc_above(top);
        let id = self.emitter.declare(spec, true);
        if let Some(owner) = self.owner {
            self.classes[owner].members.entry(name.to_string()).or_insert_with(|| id.clone());
        }
        Some((path, id))
    }

    /// A `var`/`const` signature: its annotations, keywords, name and
    /// declared type, never its value or an inferred `:=`.
    fn variable_signature(&self, node: Node) -> String {
        let end = match node.child_by_field_name("type") {
            Some(ty) if ty.kind() == "type" => ty.end_byte(),
            _ => node.child_by_field_name("name").map_or(node.end_byte(), |name| name.end_byte()),
        };
        collapse_whitespace(self.source.get(node.start_byte()..end).unwrap_or(""))
    }

    /// The standalone `annotation` siblings on the lines directly above
    /// `node`, top first.
    fn attached_annotations<'n>(&self, node: Node<'n>) -> Vec<Node<'n>> {
        let mut found = Vec::new();
        let mut row = node.start_position().row;
        let mut previous = node.prev_named_sibling();
        while let Some(sibling) = previous {
            let adjacent = sibling.end_position().row + 1 == row || sibling.end_position().row == row;
            if sibling.kind() != "annotation" || !adjacent || self.is_standalone(sibling) {
                break;
            }
            found.push(sibling);
            row = sibling.start_position().row;
            previous = sibling.prev_named_sibling();
        }
        found.reverse();
        found
    }

    fn is_standalone(&self, annotation: Node) -> bool {
        let name = annotation.named_child(0).map(|identifier| text(identifier, self.source)).unwrap_or("");
        STANDALONE_ANNOTATIONS.contains(&name)
    }

    /// The `##` lines directly above `node`, without their markers.
    fn doc_above(&self, node: Node) -> Option<String> {
        let mut lines = Vec::new();
        let mut row = node.start_position().row;
        let mut previous = node.prev_named_sibling();
        while let Some(sibling) = previous {
            if sibling.kind() != "comment" || sibling.end_position().row + 1 != row {
                break;
            }
            let Some(line) = text(sibling, self.source).strip_prefix("##") else { break };
            lines.push(line.strip_prefix(' ').unwrap_or(line).trim_end());
            row = sibling.start_position().row;
            previous = sibling.prev_named_sibling();
        }
        lines.reverse();
        let doc = lines.join("\n");
        let doc = doc.trim_matches('\n');
        (!doc.is_empty()).then(|| doc.to_string())
    }

    fn name_of(&self, node: Node) -> Option<&'s str> {
        let name = text(node.child_by_field_name("name")?, self.source);
        (!name.is_empty()).then_some(name)
    }
}

fn has_child(node: Node, kind: &str) -> bool {
    let mut cursor = node.walk();
    let found = node.children(&mut cursor).any(|child| child.kind() == kind);
    found
}

/// `scripts/player.gd` -> `player`.
fn file_stem(path: &RelPath) -> &str {
    let file = path.as_str().rsplit('/').next().unwrap_or(path.as_str());
    file.strip_suffix(".gd").unwrap_or(file)
}

/// `path` as Godot writes it: `res://` plus the path below the project root.
fn res_path(path: &RelPath, res_root: &str) -> String {
    let below = path.as_str().strip_prefix(res_root).unwrap_or(path.as_str());
    format!("res://{below}")
}
