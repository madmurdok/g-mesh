//! What the declaration pass learned about one file, and the body pass
//! resolves against: every declaration by the two names it can be looked up
//! under, every name a `use` bound, and every `mod` item.
//!
//! # Why two passes and a model between them
//!
//! A Rust file's items are mutually visible regardless of order - a function
//! at the bottom is callable from the top, and `impl Point` may sit above
//! `struct Point`. A single pass would therefore have to emit an unresolved
//! edge for every forward reference, which within one file is a *false*
//! claim: `resolved: false` means "core has something left to confirm", and
//! for a target in the same file it has nothing. So the declarations are
//! collected first ([`super::decls`]) and the bodies walked second
//! ([`super::bodies`]) against this model.
//!
//! # Two lookup keys, for two different questions
//!
//! - **by name, within a module** answers "what does the bare name `f` mean
//!   here". It refuses an ambiguous answer: two declarations of one name in
//!   one module is either a `cfg` pair this plugin merged already or genuinely
//!   two things, and picking either would be a guess. Only module-level
//!   items are in it: a field or an associated item is never named by a bare
//!   path, so it can neither answer nor make ambiguous a bare `f`.
//! - **by tail, within a module** answers "is `Point::new` declared here" -
//!   the exact, unambiguous key a type-qualified path needs, and the reason
//!   `T::f()` is addressed by `qualifiedName` rather than by name. A module
//!   holding `impl A { fn new() }` and `impl B { fn new() }` - which is most
//!   modules - declares two items *named* `new`, and only the tail tells them
//!   apart.

use std::collections::{HashMap, HashSet};

use g_mesh_plugin_sdk::wire::NodeKind;

use crate::extractor::keys::{ModuleCtx, ModuleNames};
use crate::extractor::typing::WrittenType;

/// A declaration this file makes, as everything that needs to point at it
/// sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeclRef {
    /// The node's id, which an edge in this same file may name directly.
    pub(crate) id: String,
    /// Its storage kind, for the same filter core's linker applies: a
    /// `CALLS` edge only ever lands on a `Function`.
    pub(crate) kind: NodeKind,
}

/// A written type with the module it was written in, which is where its names
/// resolve: a function's return type, or a struct field's type. `Self` is
/// already replaced by the impl's (or the struct's) own type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Returns {
    pub(crate) module: ModuleCtx,
    pub(crate) ty: WrittenType,
}

/// What one `use` item bound a name to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Import {
    /// `use a::b::C [as D]` - `C`, in the container `a::b`.
    Item {
        /// The container key the name really lives in.
        container: String,
        /// The name it has there, which an alias does not change.
        name: String,
    },
    /// `use krate as x;`, `use krate::{self as x};` or `extern crate krate
    /// as x;` - `x` names the module with this container key, so `x::f()`
    /// continues from it. A module is not a value: a bare `x` binds nothing.
    Module {
        /// The container key of the module the alias names.
        key: String,
    },
    /// A `use` rooted at a crate this project does not model. Recorded rather
    /// than forgotten: knowing that `Serialize` comes from `serde` is what
    /// stops a later `Serialize::…` from being addressed at this project's
    /// own modules.
    External,
}

/// One file's declarations and imports, keyed by the module they are in.
#[derive(Debug, Default)]
pub(crate) struct FileModel {
    by_name: HashMap<(String, String), Vec<DeclRef>>,
    by_tail: HashMap<(String, String), DeclRef>,
    imports: HashMap<(String, String), Import>,
    child_modules: HashSet<(String, String)>,
    /// Modules with at least one glob `use` (`use a::*;`, any visibility).
    glob_modules: HashSet<String>,
    /// Keyed by declaration id. `None` marks an id declared twice (a `cfg`
    /// pair) with two different return types: neither is the answer.
    returns: HashMap<String, Option<Returns>>,
    /// Written types of this file's struct fields, by `(container, "T.f")` or
    /// `(container, "T.0")`. `None` when `cfg` alternatives disagree, or when
    /// one of them writes a type no receiver could use.
    field_types: HashMap<(String, String), Option<Returns>>,
    /// Enum variants already declared, by `(container, "E::V")`.
    variants: HashSet<(String, String)>,
}

impl FileModel {
    /// Records a declaration in `container`, under its bare `name` and its
    /// full `tail` (`f`, `T::m`, `<T as Tr>::m`).
    ///
    /// A repeated tail - two `cfg` alternatives, which
    /// [`Emitter`](super::emit::Emitter) has already merged into one node -
    /// keeps the first, so this table says exactly what the graph says.
    pub(crate) fn declare(&mut self, container: &str, name: &str, tail: &str, decl: DeclRef) {
        self.by_tail.entry((container.to_string(), tail.to_string())).or_insert_with(|| decl.clone());
        let named = self.by_name.entry((container.to_string(), name.to_string())).or_default();
        if !named.contains(&decl) {
            named.push(decl);
        }
    }

    /// Records a declaration under its full `tail` only: a struct field
    /// (`T.f`) or an associated item (`T::m`, `<T as Tr>::m`, `Tr::m`).
    /// Neither's bare name is ever a path in Rust - a field is reached only
    /// through a value, an associated item only through a type, a trait or
    /// `self` - so a bare identifier written in the module must not resolve
    /// to it, nor be made ambiguous by it.
    pub(crate) fn declare_member(&mut self, container: &str, tail: &str, decl: DeclRef) {
        self.by_tail.entry((container.to_string(), tail.to_string())).or_insert(decl);
    }

    /// Whether `tail` (`E::V`) is the first variant of that name in
    /// `container`. A later `cfg` alternative of another shape would be a
    /// second node with the same qualifiedName, so only the first is
    /// declared.
    pub(crate) fn first_variant(&mut self, container: &str, tail: &str) -> bool {
        self.variants.insert((container.to_string(), tail.to_string()))
    }

    /// The one declaration of `name` in `container` that fits `want`, or
    /// `None` when there is no such declaration or more than one.
    pub(crate) fn lookup_name(
        &self,
        container: &str,
        name: &str,
        want: Option<NodeKind>,
    ) -> Option<&DeclRef> {
        let candidates = self.by_name.get(&(container.to_string(), name.to_string()))?;
        let mut fitting = candidates.iter().filter(|decl| want.is_none_or(|wanted| decl.kind == wanted));
        match (fitting.next(), fitting.next()) {
            (Some(one), None) => Some(one),
            // Several fit, or none of the right kind: a missing edge beats a
            // wrong one.
            _ => None,
        }
    }

    /// The declaration whose full name within `container` is `tail`.
    pub(crate) fn lookup_tail(&self, container: &str, tail: &str) -> Option<&DeclRef> {
        self.by_tail.get(&(container.to_string(), tail.to_string()))
    }

    /// Records the written return type of the function `id`.
    pub(crate) fn set_returns(&mut self, id: &str, returns: Returns) {
        match self.returns.get(id) {
            None => {
                self.returns.insert(id.to_string(), Some(returns));
            }
            Some(Some(known)) if *known == returns => {}
            Some(_) => {
                self.returns.insert(id.to_string(), None);
            }
        }
    }

    /// The written return type of the function `id`, when it has exactly one.
    pub(crate) fn returns(&self, id: &str) -> Option<&Returns> {
        self.returns.get(id)?.as_ref()
    }

    /// Records the written type of the field `tail` (`T.f`, `T.0`) in
    /// `container`; `None` for a field whose type no receiver could use. Two
    /// `cfg` alternatives of one struct that disagree leave neither.
    pub(crate) fn set_field_type(&mut self, container: &str, tail: &str, ty: Option<Returns>) {
        let key = (container.to_string(), tail.to_string());
        match self.field_types.get(&key) {
            None => {
                self.field_types.insert(key, ty);
            }
            Some(known) if *known == ty => {}
            Some(_) => {
                self.field_types.insert(key, None);
            }
        }
    }

    /// The written type of the field `tail` in `container`, when it has
    /// exactly one.
    pub(crate) fn field_type(&self, container: &str, tail: &str) -> Option<&Returns> {
        self.field_types.get(&(container.to_string(), tail.to_string()))?.as_ref()
    }

    /// Records what a `use` item bound. The first binding of a name in a
    /// module wins, which is also what `rustc` does with the only legal
    /// version of a repeat (two `cfg`-gated `use` items of one name).
    pub(crate) fn import(&mut self, container: &str, local: &str, import: Import) {
        self.imports.entry((container.to_string(), local.to_string())).or_insert(import);
    }

    /// What a `use` item of `container` bound `local` to.
    pub(crate) fn lookup_import(&self, container: &str, local: &str) -> Option<&Import> {
        self.imports.get(&(container.to_string(), local.to_string()))
    }

    /// Records that `container` declares `mod name` - file-backed or inline.
    pub(crate) fn child_module(&mut self, container: &str, name: &str) {
        self.child_modules.insert((container.to_string(), name.to_string()));
    }

    /// Records that `container` has a glob `use`.
    pub(crate) fn glob_module(&mut self, container: &str) {
        self.glob_modules.insert(container.to_string());
    }

    /// Whether `container` has any glob `use`.
    pub(crate) fn has_glob(&self, container: &str) -> bool {
        self.glob_modules.contains(container)
    }

    /// Whether `container` declares any `mod` - file-backed or inline.
    pub(crate) fn has_child_modules(&self, container: &str) -> bool {
        self.child_modules.iter().any(|(parent, _)| parent == container)
    }
}

impl ModuleNames for FileModel {
    fn declares_module(&self, module: &str, name: &str) -> bool {
        self.child_modules.contains(&(module.to_string(), name.to_string()))
    }

    fn imported(&self, module: &str, name: &str) -> Option<(String, String)> {
        match self.lookup_import(module, name)? {
            Import::Item { container, name } => Some((container.clone(), name.clone())),
            Import::Module { .. } | Import::External => None,
        }
    }

    fn imported_module(&self, module: &str, name: &str) -> Option<String> {
        match self.lookup_import(module, name)? {
            Import::Module { key } => Some(key.clone()),
            Import::Item { .. } | Import::External => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decl(id: &str, kind: NodeKind) -> DeclRef {
        DeclRef { id: id.to_string(), kind }
    }

    #[test]
    fn a_name_two_declarations_share_is_refused_unless_the_kind_singles_one_out() {
        let mut model = FileModel::default();
        model.declare("krate", "new", "A::new", decl("a", NodeKind::Function));
        model.declare("krate", "new", "B::new", decl("b", NodeKind::Function));
        assert_eq!(model.lookup_name("krate", "new", Some(NodeKind::Function)), None);
        assert_eq!(model.lookup_name("krate", "new", None), None);
        // ...but each is exact under its own tail, which is why a
        // type-qualified path uses one.
        assert_eq!(model.lookup_tail("krate", "A::new").map(|d| d.id.as_str()), Some("a"));
        assert_eq!(model.lookup_tail("krate", "B::new").map(|d| d.id.as_str()), Some("b"));
    }

    #[test]
    fn the_kind_filter_separates_a_type_from_a_function_of_one_name() {
        let mut model = FileModel::default();
        model.declare("krate", "Point", "Point", decl("t", NodeKind::Type));
        model.declare("krate", "Point", "Point", decl("f", NodeKind::Function));
        assert_eq!(
            model.lookup_name("krate", "Point", Some(NodeKind::Type)).map(|d| d.id.as_str()),
            Some("t")
        );
        assert_eq!(model.lookup_name("krate", "Point", None), None, "no kind to choose by");
    }

    #[test]
    fn a_module_sees_only_its_own_declarations_and_imports() {
        let mut model = FileModel::default();
        model.declare("krate", "helper", "helper", decl("h", NodeKind::Function));
        model.import("krate", "C", Import::Item { container: "krate::a".into(), name: "C".into() });
        assert!(model.lookup_name("krate::inner", "helper", None).is_none());
        assert!(model.lookup_import("krate::inner", "C").is_none());
        assert!(model.lookup_import("krate", "C").is_some());
    }

    /// An external import is recorded, and deliberately does not answer
    /// `ModuleNames::imported` - nothing in this project can be addressed
    /// through it.
    #[test]
    fn an_external_import_is_known_but_names_no_container() {
        let mut model = FileModel::default();
        model.import("krate", "Serialize", Import::External);
        assert_eq!(model.lookup_import("krate", "Serialize"), Some(&Import::External));
        assert_eq!(model.imported("krate", "Serialize"), None);
    }
}
