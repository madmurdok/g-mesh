//! Receiver typing over the class table: design note 3.3, rules 1-6.
//!
//! A class is addressed as a [`ClassRef`]: its script and its dotted path
//! below the script (`""` for the script class). A name is looked up from a
//! class in this order:
//!
//! 1. a member of the class or of its `extends` chain;
//! 2. an inner class, constant or enum of each lexically enclosing class
//!    (and their chains);
//! 3. the enclosing script's own `class_name`, then the project's
//!    `class_name`s, then its autoloads.
//!
//! The file being extracted is read from its own fresh facts, every other
//! script from the [`ProjectContext`]. Every recursive step, an `extends`
//! step included, adds one to a depth bounded by [`MAX_DEPTH`], and a class
//! whose parent is being resolved has no parent inside that resolution, so
//! an `extends` cycle (a Godot error, or `extends A.Missing` inside `A`)
//! ends the lookup instead of recursing without bound.

use std::cell::RefCell;

use g_mesh_plugin_sdk::wire::QualifiedPath;

use crate::project::classes::{ClassFacts, Member, MemberKind, TypeExpr};
use crate::project::{ProjectContext, ScriptFacts};
use crate::syntax::ResourcePath;

/// The longest chain of `extends` or type indirections followed.
const MAX_DEPTH: usize = 24;

/// A class of the project.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ClassRef {
    /// Its script, index-relative.
    pub script: String,
    /// Its dotted path below the script; `""` for the script class.
    pub local: String,
}

impl ClassRef {
    pub(crate) fn script_class(script: &str) -> Self {
        Self { script: script.to_string(), local: String::new() }
    }

    fn inner(&self, name: &str) -> Self {
        let local = match self.local.as_str() {
            "" => name.to_string(),
            local => format!("{local}.{name}"),
        };
        Self { script: self.script.clone(), local }
    }

    /// The class lexically enclosing this one; `None` for a script class.
    fn enclosing(&self) -> Option<Self> {
        if self.local.is_empty() {
            return None;
        }
        let local = self.local.rsplit_once('.').map_or("", |(outer, _)| outer);
        Some(Self { script: self.script.clone(), local: local.to_string() })
    }
}

/// A project type a value or name has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ty {
    /// An instance of the class, or the class itself.
    Class(ClassRef),
    /// `Array[T]` of a project class.
    Array(ClassRef),
    /// A named enum of the class.
    Enum(ClassRef, String),
    /// A signal of the class.
    Signal(ClassRef, String),
}

/// What is known of a value's type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Typed {
    Project(Ty),
    /// A declared type that is not a project class (`int`, `Node2D`):
    /// calls through it are engine calls.
    Other,
    /// Untyped, or not inferable.
    Unknown,
}

impl Typed {
    pub fn class(&self) -> Option<&ClassRef> {
        match self {
            Typed::Project(Ty::Class(class)) => Some(class),
            _ => None,
        }
    }

    /// The type of one element of a value of this type: a typed array's
    /// element class, otherwise `Unknown`. An untyped container's element
    /// stays `Unknown` so calls on it remain open sites, not engine calls.
    pub fn element(&self) -> Typed {
        match self {
            Typed::Project(Ty::Array(element)) => Typed::Project(Ty::Class(element.clone())),
            _ => Typed::Unknown,
        }
    }
}

/// The member `name` of `owner`, found by a lookup.
#[derive(Debug, Clone)]
pub(crate) struct Found<'a> {
    pub owner: ClassRef,
    pub name: String,
    pub member: &'a Member,
}

pub(crate) struct Resolver<'a> {
    project: &'a ProjectContext,
    path: &'a str,
    own: &'a ScriptFacts,
    /// The classes whose parent is being resolved, innermost last.
    resolving: RefCell<Vec<ClassRef>>,
}

impl<'a> Resolver<'a> {
    pub fn new(project: &'a ProjectContext, path: &'a str, own: &'a ScriptFacts) -> Self {
        Self { project, path, own, resolving: RefCell::new(Vec::new()) }
    }

    /// `spec`, written in the script `from`, resolved
    /// ([`ProjectContext::resolve_resource`]).
    pub fn resolve_resource(&self, spec: &str, from: &str) -> ResourcePath {
        self.project.resolve_resource(spec, from)
    }

    fn facts(&self, script: &str) -> Option<&'a ScriptFacts> {
        if script == self.path {
            Some(self.own)
        } else {
            self.project.script(script)
        }
    }

    fn class(&self, class: &ClassRef) -> Option<&'a ClassFacts> {
        self.facts(&class.script)?.classes.get(&class.local)
    }

    /// The class `class` extends, when it is a project class.
    pub fn parent(&self, class: &ClassRef) -> Option<ClassRef> {
        self.parent_at(class, 0)
    }

    fn parent_at(&self, class: &ClassRef, depth: usize) -> Option<ClassRef> {
        if depth > MAX_DEPTH || self.resolving.borrow().contains(class) {
            return None;
        }
        let extends = self.class(class)?.extends.as_deref()?;
        if let Some(quoted) = extends.strip_prefix(['"', '\'']) {
            let spec = quoted.trim_end_matches(['"', '\'']);
            return match self.project.resolve_resource(spec, &class.script) {
                ResourcePath::Script(script) => Some(ClassRef::script_class(&script)),
                _ => None,
            };
        }
        let segments: Vec<&str> = extends.split('.').collect();
        self.resolving.borrow_mut().push(class.clone());
        let found = match class.enclosing() {
            Some(outer) => self.value_path(&outer, &segments, depth + 1),
            None => self.global_path(&class.script, &segments, depth + 1),
        };
        self.resolving.borrow_mut().pop();
        match found {
            Typed::Project(Ty::Class(parent)) if parent != *class => Some(parent),
            _ => None,
        }
    }

    /// The member `name` of `class` or of its `extends` chain, nearest first.
    pub fn find_member(&self, class: &ClassRef, name: &str) -> Option<Found<'a>> {
        self.find_member_at(class, name, 0)
    }

    fn find_member_at(&self, class: &ClassRef, name: &str, depth: usize) -> Option<Found<'a>> {
        let mut current = class.clone();
        for step in 0..MAX_DEPTH {
            if let Some(member) = self.class(&current).and_then(|facts| facts.members.get(name)) {
                return Some(Found { owner: current, name: name.to_string(), member });
            }
            current = self.parent_at(&current, depth + step + 1)?;
        }
        None
    }

    /// What `name` means from inside `class`: a member (own or inherited),
    /// a lexically enclosing class's inner class, constant or enum, or a
    /// global class name.
    pub fn lookup(&self, class: &ClassRef, name: &str) -> Option<(Option<Found<'a>>, Typed)> {
        self.lookup_at(class, name, 0)
    }

    fn lookup_at(&self, class: &ClassRef, name: &str, depth: usize) -> Option<(Option<Found<'a>>, Typed)> {
        if depth > MAX_DEPTH {
            return None;
        }
        if let Some(found) = self.find_member_at(class, name, depth + 1) {
            let typed = self.member_type(&found, depth + 1);
            return Some((Some(found), typed));
        }
        let mut outer = class.enclosing();
        while let Some(scope) = outer {
            if let Some(found) = self.find_member_at(&scope, name, depth + 1).filter(|found| {
                matches!(found.member.kind, MemberKind::Class | MemberKind::Const | MemberKind::Enum)
            }) {
                let typed = self.member_type(&found, depth + 1);
                return Some((Some(found), typed));
            }
            outer = scope.enclosing();
        }
        self.global(&class.script, name).map(|global| (None, Typed::Project(Ty::Class(global))))
    }

    /// The script class a global `name` names from `script`: its own
    /// `class_name`, a project `class_name`, or an autoload.
    fn global(&self, script: &str, name: &str) -> Option<ClassRef> {
        if self.facts(script).and_then(|facts| facts.class_name.as_deref()) == Some(name) {
            return Some(ClassRef::script_class(script));
        }
        let res_root = self.project.res_root(script);
        self.project
            .class_script(res_root, name)
            .or_else(|| self.project.autoload_script(res_root, name))
            .map(ClassRef::script_class)
    }

    /// The type of a member's value: a variable's or constant's declared
    /// type, an inner class, an enum, a signal. A function as a value has no
    /// project type.
    pub fn member_type(&self, found: &Found, depth: usize) -> Typed {
        match found.member.kind {
            MemberKind::Class => Typed::Project(Ty::Class(found.owner.inner(&found.name))),
            MemberKind::Enum => Typed::Project(Ty::Enum(found.owner.clone(), found.name.clone())),
            MemberKind::Signal => Typed::Project(Ty::Signal(found.owner.clone(), found.name.clone())),
            MemberKind::Var | MemberKind::Const => match &found.member.ty {
                Some(ty) => self.resolve(&found.owner, ty, depth),
                None => Typed::Unknown,
            },
            _ => Typed::Unknown,
        }
    }

    /// The return type of a function member.
    pub fn return_type(&self, found: &Found, depth: usize) -> Typed {
        match &found.member.ty {
            Some(ty) if found.member.kind.is_function() => self.resolve(&found.owner, ty, depth),
            _ => Typed::Unknown,
        }
    }

    /// `ty`, written inside `class`, resolved.
    pub fn resolve(&self, class: &ClassRef, ty: &TypeExpr, depth: usize) -> Typed {
        if depth > MAX_DEPTH {
            return Typed::Unknown;
        }
        match ty {
            TypeExpr::Written(text) => self.written(class, text, depth + 1),
            TypeExpr::Script(script) => match self.project.script_path(script) {
                script if self.facts(script).is_some() => {
                    Typed::Project(Ty::Class(ClassRef::script_class(script)))
                }
                _ => Typed::Unknown,
            },
            TypeExpr::Return { receiver, method } => {
                let target = match receiver.as_slice() {
                    [] => Typed::Project(Ty::Class(class.clone())),
                    segments => {
                        let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
                        self.value_path(class, &segments, depth + 1)
                    }
                };
                let Some(target) = target.class().cloned() else { return Typed::Unknown };
                match self.find_member_at(&target, method, depth + 1) {
                    Some(found) => self.return_type(&found, depth + 1),
                    None => Typed::Unknown,
                }
            }
        }
    }

    /// A written type: `Array[T]`, a dotted class path, or anything else
    /// (an engine type).
    pub fn written(&self, class: &ClassRef, text: &str, depth: usize) -> Typed {
        if let Some(element) = text.strip_prefix("Array[").and_then(|rest| rest.strip_suffix(']')) {
            return match self.written(class, element.trim(), depth + 1) {
                Typed::Project(Ty::Class(element)) => Typed::Project(Ty::Array(element)),
                _ => Typed::Other,
            };
        }
        let segments: Vec<&str> = text.split('.').map(str::trim).collect();
        match self.value_path(class, &segments, depth) {
            Typed::Unknown => Typed::Other,
            typed => typed,
        }
    }

    /// A dotted name of globals only, for a script's own `extends`.
    fn global_path(&self, script: &str, segments: &[&str], depth: usize) -> Typed {
        let Some((first, rest)) = segments.split_first() else { return Typed::Unknown };
        match self.global(script, first) {
            Some(global) => self.members_path(Typed::Project(Ty::Class(global)), rest, depth),
            None => Typed::Unknown,
        }
    }

    /// A dotted name (`table`, `Enemy.Loot`, `grid.cells`) read from inside
    /// `class`.
    pub fn value_path(&self, class: &ClassRef, segments: &[&str], depth: usize) -> Typed {
        let Some((first, rest)) = segments.split_first() else { return Typed::Unknown };
        match self.lookup_at(class, first, depth) {
            Some((_, typed)) => self.members_path(typed, rest, depth),
            None => Typed::Unknown,
        }
    }

    fn members_path(&self, mut typed: Typed, segments: &[&str], depth: usize) -> Typed {
        for segment in segments {
            typed = match self.member_of_at(&typed, segment, depth + 1) {
                Some(found) => self.member_type(&found, depth + 1),
                None => return Typed::Unknown,
            };
        }
        typed
    }

    /// The member `name` of what `typed` is: a class's member, or a named
    /// enum's enumerator.
    pub fn member_of(&self, typed: &Typed, name: &str) -> Option<Found<'a>> {
        self.member_of_at(typed, name, 0)
    }

    fn member_of_at(&self, typed: &Typed, name: &str, depth: usize) -> Option<Found<'a>> {
        match typed {
            Typed::Project(Ty::Class(class)) => self.find_member_at(class, name, depth),
            Typed::Project(Ty::Enum(owner, enum_name)) => {
                let key = format!("{enum_name}.{name}");
                let member = self.class(owner)?.members.get(&key)?;
                Some(Found { owner: owner.clone(), name: key, member })
            }
            _ => None,
        }
    }

    /// The qualified path of `class`'s node: its script's `class_name` (or
    /// `res://` path), then its inner class names.
    pub fn class_path(&self, class: &ClassRef) -> QualifiedPath {
        let root = match self.facts(&class.script).and_then(|facts| facts.class_name.clone()) {
            Some(name) => name,
            None => {
                let res_root = self.project.res_root(&class.script);
                let below = match res_root {
                    "" => class.script.as_str(),
                    root => class
                        .script
                        .strip_prefix(root)
                        .map_or(class.script.as_str(), |rest| rest.strip_prefix('/').unwrap_or(rest)),
                };
                format!("res://{below}")
            }
        };
        let mut path = QualifiedPath::root(root);
        for name in class.local.split('.').filter(|name| !name.is_empty()) {
            path = path.child(".", name);
        }
        path
    }

    /// Whether the script class of `class.script` has a `class_name` (its
    /// node carries a qualified path).
    pub fn has_class_name(&self, script: &str) -> bool {
        self.facts(script).is_some_and(|facts| facts.class_name.is_some())
    }
}
