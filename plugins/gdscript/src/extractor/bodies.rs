//! Calls, references and signals: design note sections 3.3 and 3.4.
//!
//! Every function body (and every class-level initializer, from the `File`
//! node) is walked with a stack of local scopes. A call or a use is resolved
//! to a declaring class and a member name through [`Resolver`], then drawn:
//!
//! ```text
//! attack(1)              # CALLS: the enclosing class, then its extends chain
//! Grid.cell_at(1, 2)     # CALLS: a class_name, autoload, preload alias or inner class
//! target.attack(1)       # CALLS: a typed local, parameter, member or `for x: T`
//! var e := Enemy.make()  #   `:=` takes the declared return type
//! (e as Boss).f()        # CALLS: the cast type
//! super(n), super.f()    # CALLS: the parent's chain, above the enclosing class
//! Enemy.new()            # CALLS: Enemy's `_init`, when it declares one
//! x.hp, Enemy.MAX        # REFERENCES: a member through the same rules
//! hit.emit(), emit_signal("hit"), hit.connect(_on_hit)
//!                        # REFERENCES to `hit`, and to `_on_hit`; never a call
//! ```
//!
//! A target in this file is a resolved edge onto its node; one in another
//! file is a `pending_symbol` addressed at that file under the member's
//! qualified name (`Enemy.attack`, `Enemy.Loot.roll`,
//! `res://sim/loot_table.gd.roll`), which core links once it is indexed.
//!
//! A method call through an untyped receiver is an `OpenSiteKind::ReceiverCall`
//! site with no edge, which the builder folds into the function's untyped
//! calls; it is never guessed by name. A receiver of a declared non-project
//! type (`Node2D`, an engine call's result, an engine global) draws nothing:
//! those are engine calls, and engine symbols are not indexed.

use std::collections::HashMap;

use g_mesh_plugin_sdk::wire::{EdgeKind, PlaceholderTarget, TargetKey, TargetScope};
use g_mesh_plugin_sdk::{CharColumns, GraphEmitter, OpenSite, OpenSiteKind, PlaceholderKind};
use tree_sitter::Node;

use super::decls::ClassDecl;
use super::types::{ClassRef, Found, Resolver, Ty, Typed};
use crate::project::classes::MemberKind;
use crate::syntax::{is_mention, resource_call, string_value, text};

/// The methods of Godot's `Signal` type and the `Object` methods that name a
/// signal by a string literal first argument.
const SIGNAL_METHODS: &[&str] = &["emit", "connect", "disconnect", "is_connected"];
const SIGNAL_BY_NAME: &[&str] = &["emit_signal", "connect", "disconnect", "is_connected"];

/// How the call sites of a file were settled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallCensus {
    /// Drawn as a `CALLS` edge.
    pub resolved: usize,
    /// Through an untyped receiver: an open site, no edge.
    pub untyped: usize,
    /// Engine or global calls (no project target): nothing drawn.
    pub engine: usize,
}

/// Emits every call and reference edge, and every untyped receiver call
/// site, of the file `path`, and returns how its call sites were settled.
pub(crate) fn emit_bodies(
    emitter: &mut GraphEmitter,
    columns: &CharColumns,
    resolver: &Resolver,
    path: &str,
    source: &str,
    classes: &[ClassDecl],
) -> CallCensus {
    let locals = classes.iter().enumerate().map(|(index, _)| (local_path(classes, index), index)).collect();
    let file_id = emitter.file_id().to_string();
    let mut bodies = Bodies {
        emitter,
        columns,
        resolver,
        path,
        source,
        classes,
        locals,
        file_id,
        class: ClassRef { script: path.to_string(), local: String::new() },
        function: None,
        frames: Vec::new(),
        census: CallCensus::default(),
    };
    for index in 0..classes.len() {
        bodies.class(index);
    }
    bodies.census
}

/// The dotted path of `classes[index]` below its script.
fn local_path(classes: &[ClassDecl], index: usize) -> String {
    let mut names = Vec::new();
    let mut current = Some(index);
    while let Some(at) = current {
        if classes[at].parent.is_some() {
            names.push(classes[at].name.as_str());
        }
        current = classes[at].parent;
    }
    names.reverse();
    names.join(".")
}

struct Bodies<'a, 'c, 'r, 't> {
    emitter: &'a mut GraphEmitter,
    columns: &'a CharColumns<'c>,
    resolver: &'a Resolver<'r>,
    path: &'a str,
    source: &'a str,
    classes: &'a [ClassDecl<'t>],
    /// Each class's dotted path below the script -> its index in `classes`.
    locals: HashMap<String, usize>,
    file_id: String,
    /// The class whose body is being walked.
    class: ClassRef,
    /// The name of the function being walked, for `super()`.
    function: Option<String>,
    /// Local scopes, innermost last: each name and its type.
    frames: Vec<HashMap<String, Typed>>,
    census: CallCensus,
}

impl<'r> Bodies<'_, '_, 'r, '_> {
    /// Walks the member declarations of `classes[index]`; inner classes are
    /// walked as their own index.
    fn class(&mut self, index: usize) {
        let Some(body) = self.classes[index].body else { return };
        self.class = ClassRef { script: self.path.to_string(), local: local_path(self.classes, index) };
        let mut cursor = body.walk();
        let children: Vec<Node> = body.named_children(&mut cursor).collect();
        for node in children {
            match node.kind() {
                "function_definition" | "constructor_definition" => self.function(index, node),
                "class_definition" | "class_name_statement" | "extends_statement" | "comment" => {}
                _ => {
                    let file_id = self.file_id.clone();
                    self.children(node, &file_id);
                }
            }
        }
    }

    fn function(&mut self, index: usize, node: Node) {
        let name = match node.kind() {
            "constructor_definition" => Some("_init"),
            _ => node.child_by_field_name("name").map(|name| text(name, self.source)),
        };
        let from = name
            .and_then(|name| self.classes[index].members.get(name).cloned())
            .unwrap_or_else(|| self.file_id.clone());
        self.function = name.map(str::to_string);
        self.frames.push(HashMap::new());
        if let Some(parameters) = node.child_by_field_name("parameters") {
            self.parameters(parameters, &from);
        }
        if let Some(return_type) = node.child_by_field_name("return_type") {
            self.visit(return_type, Some(node), &from);
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.visit(body, Some(node), &from);
        }
        self.frames.pop();
        self.function = None;
    }

    /// Binds each parameter in the innermost scope, with its written or
    /// `:=`-inferred type, and walks defaults and types.
    fn parameters(&mut self, parameters: Node, from: &str) {
        let mut cursor = parameters.walk();
        let list: Vec<Node> = parameters.named_children(&mut cursor).collect();
        for parameter in list {
            let (name, typed) = match parameter.kind() {
                "identifier" => (parameter, Typed::Unknown),
                "typed_parameter" | "default_parameter" | "typed_default_parameter" => {
                    let Some(name) = parameter.named_child(0) else { continue };
                    let value = parameter.child_by_field_name("value");
                    let typed = match parameter.child_by_field_name("type") {
                        Some(ty) if ty.kind() == "type" => {
                            self.visit(ty, Some(parameter), from);
                            self.written(ty)
                        }
                        Some(_) => value.map_or(Typed::Unknown, |value| self.type_of(value)),
                        None => Typed::Unknown,
                    };
                    if let Some(value) = value {
                        self.visit(value, Some(parameter), from);
                    }
                    (name, typed)
                }
                _ => continue,
            };
            let name = text(name, self.source).to_string();
            self.bind(name, typed);
        }
    }

    fn bind(&mut self, name: String, typed: Typed) {
        if let Some(frame) = self.frames.last_mut() {
            frame.insert(name, typed);
        }
    }

    fn local(&self, name: &str) -> Option<&Typed> {
        self.frames.iter().rev().find_map(|frame| frame.get(name))
    }

    fn written(&self, ty: Node) -> Typed {
        let written = crate::syntax::collapse_whitespace(text(ty, self.source));
        self.resolver.written(&self.class, &written, 0)
    }

    fn children(&mut self, node: Node, from: &str) {
        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        for child in children {
            self.visit(child, Some(node), from);
        }
    }

    fn visit(&mut self, node: Node, parent: Option<Node>, from: &str) {
        match node.kind() {
            "body" => {
                self.frames.push(HashMap::new());
                self.children(node, from);
                self.frames.pop();
            }
            "variable_statement" | "const_statement" => {
                let value = node.child_by_field_name("value");
                let typed = match node.child_by_field_name("type") {
                    Some(ty) if ty.kind() == "type" => {
                        self.visit(ty, Some(node), from);
                        self.written(ty)
                    }
                    Some(_) => value.map_or(Typed::Unknown, |value| self.type_of(value)),
                    None if node.kind() == "const_statement" => {
                        value.map_or(Typed::Unknown, |value| self.type_of(value))
                    }
                    None => Typed::Unknown,
                };
                if let Some(value) = value {
                    self.visit(value, Some(node), from);
                }
                if let Some(name) = node.child_by_field_name("name") {
                    let name = text(name, self.source).to_string();
                    self.bind(name, typed);
                }
            }
            "for_statement" => {
                let iterated = node.child_by_field_name("right");
                if let Some(right) = iterated {
                    self.visit(right, Some(node), from);
                }
                self.frames.push(HashMap::new());
                let typed = match node.child_by_field_name("type") {
                    Some(ty) => {
                        self.visit(ty, Some(node), from);
                        self.written(ty)
                    }
                    None => match iterated.map(|right| self.type_of(right)) {
                        Some(iterated) => iterated.element(),
                        None => Typed::Unknown,
                    },
                };
                if let Some(left) = node.child_by_field_name("left") {
                    let name = text(left, self.source).to_string();
                    self.bind(name, typed);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.visit(body, Some(node), from);
                }
                self.frames.pop();
            }
            "lambda" => {
                self.frames.push(HashMap::new());
                if let Some(parameters) = node.child_by_field_name("parameters") {
                    self.parameters(parameters, from);
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.visit(body, Some(node), from);
                }
                self.frames.pop();
            }
            "call" => self.call(node, from),
            "attribute" => {
                self.chain(node, Some(from));
            }
            "identifier" => {
                if is_mention(node, parent) {
                    self.identifier(node, Some(from));
                }
            }
            "string" | "comment" | "function_definition" | "constructor_definition" | "class_definition" => {}
            _ => self.children(node, from),
        }
    }

    /// A name used as a value or type: a reference to the member or class it
    /// names. Returns its type. `from` is `None` to type it without drawing.
    fn identifier(&mut self, node: Node, from: Option<&str>) -> Typed {
        let name = text(node, self.source);
        match name {
            "self" => return Typed::Project(Ty::Class(self.class.clone())),
            "super" => {
                return self
                    .resolver
                    .parent(&self.class)
                    .map_or(Typed::Other, |parent| Typed::Project(Ty::Class(parent)))
            }
            _ => {}
        }
        if let Some(typed) = self.local(name) {
            return typed.clone();
        }
        match self.resolver.lookup(&self.class, name) {
            Some((Some(found), typed)) => {
                if let Some(from) = from {
                    self.member_edge(EdgeKind::References, from, &found, node);
                }
                typed
            }
            Some((None, typed)) => {
                if let (Some(from), Some(class)) = (from, typed.class()) {
                    let class = class.clone();
                    self.class_reference(from, &class, node);
                }
                typed
            }
            // Not a local, not a project member or class: an engine global,
            // or a member an engine class declares.
            None => Typed::Other,
        }
    }

    /// A call `f(...)` whose callee is not an attribute chain.
    fn call(&mut self, node: Node, from: &str) {
        let callee = node.named_child(0);
        let arguments = node.child_by_field_name("arguments");
        if let Some(callee) = callee.filter(|callee| callee.kind() == "identifier") {
            let name = text(callee, self.source);
            match name {
                "preload" | "load" if resource_call(node, self.source).is_some() => return,
                "super" => match self.super_target() {
                    Some(found) => {
                        self.census.resolved += 1;
                        self.member_edge(EdgeKind::Calls, from, &found, callee);
                    }
                    None => self.census.engine += 1,
                },
                _ => {
                    if SIGNAL_BY_NAME.contains(&name) {
                        let class = Typed::Project(Ty::Class(self.class.clone()));
                        self.signal_by_name(&class, arguments, from);
                    }
                    match self.resolver.find_member(&self.class, name) {
                        Some(found) if found.member.kind.is_function() => {
                            self.census.resolved += 1;
                            self.member_edge(EdgeKind::Calls, from, &found, callee);
                        }
                        _ => self.census.engine += 1,
                    }
                }
            }
        } else if let Some(callee) = callee {
            self.census.engine += 1;
            self.visit(callee, Some(node), from);
        }
        if let Some(arguments) = arguments {
            self.children(arguments, from);
        }
    }

    /// What `super(...)` calls: the enclosing function's namesake in the
    /// parent's chain.
    fn super_target(&self) -> Option<Found<'r>> {
        let function = self.function.as_deref()?;
        let parent = self.resolver.parent(&self.class)?;
        self.resolver.find_member(&parent, function).filter(|found| found.member.kind.is_function())
    }

    /// `emit_signal("hit", ...)`, `connect("hit", cb)`: a reference to the
    /// signal the literal names, on `receiver`.
    fn signal_by_name(&mut self, receiver: &Typed, arguments: Option<Node>, from: &str) {
        let Some(first) = arguments.and_then(|arguments| arguments.named_child(0)) else { return };
        let Some(name) = string_value(first, self.source) else { return };
        if let Some(found) = self.resolver.member_of(receiver, name) {
            if found.member.kind == MemberKind::Signal {
                self.member_edge(EdgeKind::References, from, &found, first);
            }
        }
    }

    /// An attribute chain `a.b.c(...)`: each segment typed from the one
    /// before, each call and use drawn when `from` is given. Returns the
    /// chain's type.
    fn chain(&mut self, node: Node, from: Option<&str>) -> Typed {
        let mut cursor = node.walk();
        let parts: Vec<Node> = node.named_children(&mut cursor).collect();
        let Some((head, segments)) = parts.split_first() else { return Typed::Unknown };
        let lifted = crate::syntax::lifted_operand(*head);
        let mut typed = match head.kind() {
            "identifier" => self.identifier(*head, from),
            _ => {
                if let Some(from) = from {
                    self.visit(*head, Some(node), from);
                }
                match lifted {
                    Some(operand) => self.type_of(operand),
                    None => self.type_of(*head),
                }
            }
        };
        let is_super = head.kind() == "identifier" && text(*head, self.source) == "super";
        for segment in segments {
            typed = match segment.kind() {
                "identifier" => {
                    let name = text(*segment, self.source);
                    match self.resolver.member_of(&typed, name) {
                        Some(found) => {
                            if let Some(from) = from {
                                self.member_edge(EdgeKind::References, from, &found, *segment);
                            }
                            self.resolver.member_type(&found, 0)
                        }
                        None => unknown_or_other(&typed),
                    }
                }
                "attribute_call" => {
                    let next = self.method_call(&typed, *segment, from, is_super);
                    if let (Some(from), Some(arguments)) = (from, segment.child_by_field_name("arguments")) {
                        self.children(arguments, from);
                    }
                    next
                }
                "attribute_subscript" => {
                    let member = segment.named_child(0).filter(|name| name.kind() == "identifier");
                    let value = match member {
                        Some(name) => match self.resolver.member_of(&typed, text(name, self.source)) {
                            Some(found) => {
                                if let Some(from) = from {
                                    self.member_edge(EdgeKind::References, from, &found, name);
                                }
                                self.resolver.member_type(&found, 0)
                            }
                            None => unknown_or_other(&typed),
                        },
                        None => Typed::Unknown,
                    };
                    if let Some(from) = from {
                        self.children(*segment, from);
                    }
                    value.element()
                }
                _ => {
                    if let Some(from) = from {
                        self.children(*segment, from);
                    }
                    Typed::Unknown
                }
            };
        }
        if lifted.is_some() {
            return Typed::Other;
        }
        typed
    }

    /// `.name(...)` on a receiver of type `receiver`: the call it draws and
    /// its result's type.
    fn method_call(&mut self, receiver: &Typed, segment: Node, from: Option<&str>, is_super: bool) -> Typed {
        let Some(name_node) = segment.named_child(0) else { return Typed::Unknown };
        let name = text(name_node, self.source);
        let drawing = from.is_some();
        match receiver {
            Typed::Project(Ty::Signal(..)) => {
                self.census.engine += usize::from(drawing);
                Typed::Other
            }
            Typed::Project(Ty::Class(class)) => {
                if let Some(from) = from {
                    if SIGNAL_BY_NAME.contains(&name) {
                        self.signal_by_name(receiver, segment.child_by_field_name("arguments"), from);
                    }
                }
                let target = if name == "new" && !is_super { "_init" } else { name };
                let found =
                    self.resolver.find_member(class, target).filter(|found| found.member.kind.is_function());
                if let (Some(from), Some(found)) = (from, &found) {
                    self.member_edge(EdgeKind::Calls, from, found, name_node);
                }
                match &found {
                    Some(_) => self.census.resolved += usize::from(drawing),
                    None => self.census.engine += usize::from(drawing),
                }
                match (name, found) {
                    ("new", _) if !is_super => Typed::Project(Ty::Class(class.clone())),
                    (_, Some(found)) => self.resolver.return_type(&found, 0),
                    (_, None) => Typed::Other,
                }
            }
            Typed::Project(_) | Typed::Other => {
                self.census.engine += usize::from(drawing);
                Typed::Other
            }
            Typed::Unknown => {
                if from.is_some() && SIGNAL_METHODS.contains(&name) {
                    self.census.engine += 1;
                }
                if let Some(from) = from.filter(|_| !SIGNAL_METHODS.contains(&name)) {
                    self.census.untyped += 1;
                    let position = self.columns.node_range(name_node).start;
                    self.emitter.open_site(OpenSite {
                        from_id: from.to_string(),
                        position,
                        name: name.to_string(),
                        kind: OpenSiteKind::ReceiverCall,
                        edge_kind: EdgeKind::Calls,
                        from_container: None,
                        // No edge is drawn for an untyped receiver, so there is
                        // nothing for an answer to replace.
                        replaces: None,
                        trailing_comma: None,
                    });
                }
                Typed::Unknown
            }
        }
    }

    /// The type of an expression, drawing nothing.
    fn type_of(&mut self, node: Node) -> Typed {
        match node.kind() {
            "identifier" => self.identifier(node, None),
            "attribute" => self.chain(node, None),
            "parenthesized_expression" => match node.named_child(0) {
                Some(inner) => self.type_of(inner),
                None => Typed::Unknown,
            },
            "binary_operator" => {
                let is_cast = crate::project::classes::binary_operator(node) == Some("as");
                match node.child_by_field_name("right").filter(|_| is_cast) {
                    Some(right) => {
                        let written = crate::syntax::collapse_whitespace(text(right, self.source));
                        self.resolver.written(&self.class, &written, 0)
                    }
                    None => Typed::Unknown,
                }
            }
            "subscript" => match node.named_child(0) {
                Some(value) => self.type_of(value).element(),
                None => Typed::Unknown,
            },
            "call" => {
                let Some(callee) = node.named_child(0).filter(|callee| callee.kind() == "identifier") else {
                    return Typed::Unknown;
                };
                let name = text(callee, self.source);
                if let Some((spec, _)) = resource_call(node, self.source) {
                    let ty = match self.resolver.resolve_resource(spec, self.path) {
                        crate::syntax::ResourcePath::Script(script) => {
                            crate::project::classes::TypeExpr::Script(script)
                        }
                        _ => return Typed::Other,
                    };
                    return self.resolver.resolve(&self.class, &ty, 0);
                }
                let found = match name {
                    "super" => self.super_target(),
                    _ => self
                        .resolver
                        .find_member(&self.class, name)
                        .filter(|found| found.member.kind.is_function()),
                };
                // Not a project function: an engine or global one, whose
                // result is engine-typed.
                found.map_or(Typed::Other, |found| self.resolver.return_type(&found, 0))
            }
            _ => Typed::Unknown,
        }
    }

    /// A `kind` edge from `from` onto the member `found`, written at `at`.
    fn member_edge(&mut self, kind: EdgeKind, from: &str, found: &Found, at: Node) {
        if kind == EdgeKind::Calls && !found.member.kind.is_function() {
            return;
        }
        if found.owner.script == self.path {
            let id = self
                .locals
                .get(&found.owner.local)
                .and_then(|index| self.classes[*index].members.get(&found.name))
                .cloned();
            if let Some(id) = id {
                self.emitter.resolved_edge(kind, from, &id);
            }
            return;
        }
        let (last, target) = remote_member(self.resolver, found);
        let range = self.columns.node_range(at);
        let to = self.emitter.placeholder(PlaceholderKind::PendingSymbol, &last, target, range);
        self.emitter.placeholder_edge(kind, from, &to);
    }

    /// A `REFERENCES` edge from `from` onto the class `class`, written at `at`.
    fn class_reference(&mut self, from: &str, class: &ClassRef, at: Node) {
        if class.script == self.path {
            if let Some(index) = self.locals.get(&class.local) {
                let id = self.classes[*index].id.clone();
                self.emitter.resolved_edge(EdgeKind::References, from, &id);
            }
            return;
        }
        let (name, target) = remote_class(self.resolver, class);
        let range = self.columns.node_range(at);
        let to = self.emitter.placeholder(PlaceholderKind::PendingSymbol, &name, target, range);
        self.emitter.placeholder_edge(EdgeKind::References, from, &to);
    }
}

/// After a segment the receiver type has no member for: still untyped when
/// the receiver was, otherwise an engine member.
fn unknown_or_other(receiver: &Typed) -> Typed {
    match receiver {
        Typed::Unknown => Typed::Unknown,
        _ => Typed::Other,
    }
}

/// The name and target of a placeholder for the member `found`, declared in
/// another file than the one extracted.
pub(super) fn remote_member(resolver: &Resolver, found: &Found) -> (String, PlaceholderTarget) {
    let mut path = resolver.class_path(&found.owner);
    for segment in found.name.split('.') {
        path = path.child(".", segment);
    }
    let last = found.name.rsplit('.').next().unwrap_or(&found.name);
    (last.to_string(), member_target(&found.owner.script, path))
}

/// The name and target of a placeholder for the class `class`, declared in
/// another file than the one extracted.
pub(super) fn remote_class(resolver: &Resolver, class: &ClassRef) -> (String, PlaceholderTarget) {
    let path = resolver.class_path(class);
    let mut target = member_target(&class.script, path.clone());
    // A script class without `class_name` is qualified by its `res://`
    // path, and its node carries no path to match segments against.
    if class.local.is_empty() && !resolver.has_class_name(&class.script) {
        target.key_path = None;
    }
    let name = class.local.rsplit('.').next().filter(|name| !name.is_empty());
    (name.map_or_else(|| path.display(), str::to_string), target)
}

/// A placeholder target: the declaration qualified `path` in the file
/// `script`.
fn member_target(script: &str, path: g_mesh_plugin_sdk::wire::QualifiedPath) -> PlaceholderTarget {
    PlaceholderTarget {
        scope: TargetScope::File(script.to_string()),
        key: TargetKey::QualifiedName(path.display()),
        from_container: None,
        key_path: path.check().is_ok().then_some(path),
        also_scopes: Vec::new(),
        scope_path: None,
    }
}
