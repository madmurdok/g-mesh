//! The body pass: every edge, every placeholder that is not a `use`, and
//! every open site.
//!
//! # The one question, asked in four shapes
//!
//! Each use site reduces to "what does this path name, from here":
//!
//! | Written | Addressed as |
//! |---|---|
//! | `f()`, `CONST` | this module's own declaration, this module's `use` items, or nothing |
//! | `a::b::f()` | a `name` key in the container `a::b` resolves to |
//! | `T::f()`, `Self::f()`, `self.f()` | a `qualifiedName` key - `…::T::f` - in the container `T` lives in |
//! | `x.m()`, `x` typed in this file | `T::m`, as `T::f()` is - and an open site that replaces it |
//! | `x.m()`, any other `x` | nothing: an open site for the semantic tier |
//! | `self.f`, `T { f: .. }`, `T { f, .. }` | a `qualifiedName` key - `…::T.f` - in the container `T` lives in |
//! | `x.f`, `x` typed in this file | `T.f`, as `self.f` is - and an open site that replaces it |
//! | `x.f`, any other `x` | nothing: an open site for the semantic tier |
//!
//! The split between the second and third rows is the naming convention
//! ([`looks_like_type`](super::syntax::looks_like_type)), overruled by the
//! module registry: a capitalized qualifier that resolves to a module this
//! file declares or [`ProjectContext::has_container`] knows (`pub mod Keys {
//! … }`, then `Keys::f()`) is a module, since Rust's one type namespace
//! cannot also hold a type `Keys` there (GM-637). A capitalized module seen
//! only through a glob `use`, or declared by a `macro_rules!` body, is still
//! read as a type - a known limit. The reason the two rows are addressed
//! differently is ambiguity. A module holding
//! `impl Reader { fn new() }` and `impl Writer { fn new() }` - which is most
//! modules - offers two declarations *named* `new`, so a `name`-keyed
//! `Reader::new()` would find two candidates and core would rightly refuse
//! both. `qualifiedName` is exact, and `Reader::new`'s qualified name is
//! exactly what this plugin gave it.
//!
//! The reverse trade is why a *module*-qualified call keeps a `name` key:
//! only `name` keys walk re-export chains (`graph::symbol_links`: "a
//! `qualifiedName` names a declaration, never a pass-through"), and
//! `a::b::f()` where `a::b` re-exports `f` from somewhere else is ordinary
//! Rust. A module-qualified name finds two declarations when one module holds
//! a free `fn f` *and* a field or method `f`; core's linker then keeps the
//! free fn, since a module-scoped name never denotes a type member.
//!
//! # Decision 7: what becomes an open site
//!
//! An open site is a question this tier cannot answer and
//! `rust-analyzer` (GM-290) can. It is recorded for:
//!
//!  - **`x.m()`** - a receiver call, the case open sites exist for. When
//!    this file spells out the receiver's type `T` ([`super::typing`]), the
//!    call also gets the edge `T::m(x)` would, and the open site carries that
//!    edge's id in `replaces`: a semantic answer that lands elsewhere
//!    retracts it, and one that lands on the same declaration keeps it and
//!    adds no edge of its own - so the two tiers leave one edge per call, not
//!    two. The bridge's edge onto a placeholder shares the structural edge's
//!    id only when the structural edge is itself onto a placeholder of the
//!    same address (a declaration in another file), so agreement is tested
//!    on the target as well as on the id (`plugins/sdk-lsp/src/bridge.rs`).
//!  - **`x.f`** - a field read through a receiver (anything but `self`
//!    inside an `impl`), recorded as [`OpenSiteKind::ReceiverField`]. When
//!    this file spells out the receiver's type `T`, the read also gets the
//!    edge `self.f` would get inside `impl T`, and the open site carries its
//!    id in `replaces`, exactly as a typed `x.m()` does.
//!  - **A call whose path does not resolve**: a bare name that is neither
//!    declared here nor imported (it came through a glob import, or the
//!    prelude), an associated function on a generic parameter (`T::new()`),
//!    `Self::` outside any impl.
//!  - **A path rooted at a name a glob `use` may have brought in**: in a
//!    module with a glob `use`, `a::f` or `a::T::f` whose `a` is no
//!    workspace crate, declared `mod` or named import of the module
//!    (`use super::*;` then `schema::f()`, the parent having imported
//!    `schema`). Without the glob, `a` is another crate and the path is not
//!    asked; with it, `a` is asked unless it is `std`, `core`, `alloc`,
//!    `proc_macro`, a primitive type or a Cargo dependency of the crate
//!    ([`Bodies::glob_may_bind`]).
//!  - **`impl Trait for T` where `T` is declared in another file.** The
//!    `SUPERTYPE_OF` edge has to start at `T`'s node, and an edge may not
//!    leave its file - but a *semantic* answer may (the conformance kit
//!    exempts `semanticPass` diffs from the per-file rules), so the question
//!    is recorded at the type's position for rust-analyzer's
//!    `textDocument/definition` to answer. `T` naming *no* declaration of
//!    this project - `&'a mut S`, `Box<S>` - is a different case and not an
//!    open site at all; see Decision 8 on [`Bodies::supertype_edge`].
//!
//! It is deliberately **not** recorded for an unresolved *type* reference.
//! `Vec`, `String`, `Option`, `Result` and every other name from another
//! crate would become one, which would swamp a bridge that has a per-pass
//! site budget with questions whose answers are not in the index anyway. A
//! type this project declares is reachable through a `use`, which resolves.

use std::collections::HashMap;

use g_mesh_plugin_sdk::wire::{EdgeKind, NodeKind, PlaceholderTarget, QualifiedPath, TargetKey, Visibility};
use g_mesh_plugin_sdk::{NodeSpec, OpenSite, OpenSiteKind, PlaceholderKind};
use tree_sitter::Node;

use crate::extractor::decls::{
    block_use_imports, field_tail, field_tail_path, impl_block, member_tail, member_tail_path, spell,
    trait_block, BlockCtx, Family,
};
use crate::extractor::emit::{container_target, Emitter};
use crate::extractor::keys::{
    parent_key, qualified_in, qualified_path_in, resolve_module_path, visibility, ModuleCtx, ModuleNames,
    PathTarget,
};
use crate::extractor::model::{FileModel, Import};
use crate::extractor::scope::Scopes;
use crate::extractor::syntax::{
    flatten_path, item_name, looks_like_type, outer_doc_comment, path_last_segment, path_tail, signature,
    text, Seg,
};
use crate::extractor::typing::{binding_name, LocalType, Origin, Wrapper, WrittenType, MAX_HOPS};
use crate::project::ProjectContext;

/// The sysroot crates: a path rooted at one names that crate with no Cargo
/// entry. Both the glob check and the inline-path `IMPORTS` gate read this
/// list ([`Bodies::is_known_crate`]), so the two cannot drift.
const SYSROOT_CRATES: &[&str] = &["std", "core", "alloc", "proc_macro"];

/// The primitive types: a path rooted at one (`u32::MAX`) names neither a
/// project item nor a crate.
const PRIMITIVE_TYPES: &[&str] = &[
    "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128",
    "isize", "f32", "f64",
];

/// What a use site turned out to name.
#[derive(Debug, Clone)]
enum Bound {
    /// A declaration of this same file: a direct, `resolved: true` edge.
    Here(String),
    /// Something another file may declare: a placeholder at this address.
    There { target: PlaceholderTarget, name: String },
    /// Nothing this tier can say - see the module doc, Decision 7.
    Open,
    /// Nothing at all: a local binding, a generic parameter, an external
    /// crate's name. Not a question, so not an open site either.
    Nothing,
}

/// Walks a file's bodies against what [`Declarer`](super::decls::Declarer)
/// found.
pub(crate) struct Bodies<'a, 's> {
    pub(crate) project: &'a ProjectContext,
    pub(crate) source: &'s str,
    pub(crate) model: &'a FileModel,
    pub(crate) emitter: &'a mut Emitter<'s>,
    pub(crate) scopes: Scopes,
    /// The fns whose bodies the walk is inside, outermost first, each as its
    /// path within its own parent (`f`, `T::m`, `<T as Tr>::m`). Empty at
    /// module level.
    pub(crate) enclosing_fns: Vec<QualifiedPath>,
    /// The name [`Self::declare_impl_block`] gave each impl block, keyed by
    /// the block's unsuffixed qualified name and its scope (see
    /// [`impl_block_scope`]), so siblings of one scope resolve to one name.
    pub(crate) impl_block_names: HashMap<(String, Vec<u32>), String>,
}

impl Bodies<'_, '_> {
    /// Walks one node, with everything that decides what its names mean: the
    /// module it is in, the `impl`/`trait` block if any, and the declaration
    /// an edge found here would start at.
    pub(crate) fn visit(&mut self, node: Node, module: &ModuleCtx, block: Option<&BlockCtx>, from: &str) {
        match node.kind() {
            // A module-level `use` is the declaration pass's; one inside a
            // block is only seen here.
            "use_declaration" => {
                if node.parent().is_some_and(|parent| parent.kind() == "block") {
                    block_use_imports(node, module, self.source, self.model, self.project, self.emitter);
                }
            }
            // Handled by the declaration pass, or deliberately not read.
            "extern_crate_declaration" | "line_comment" | "block_comment" => {}
            "attribute_item" | "inner_attribute_item" => {
                // Production: only the module paths written in the
                // attribute, as imports. The census (GM-314) resolves the
                // names written here without emitting anything, to measure
                // the shape `#[derive(Serialize)]` would add if attributes
                // ever became open sites.
                self.attribute_imports(node, module);
                #[cfg(test)]
                self.census_attribute(node, module, block);
            }
            // Decision 5: a `macro_rules!` body is token trees, not code. It
            // is not parsed, and the items it expands to are a documented
            // structural gap.
            "macro_definition" => {}
            "macro_invocation" => self.macro_invocation(node, module, from),
            "mod_item" => self.mod_item(node, module, from),
            "impl_item" => self.impl_item(node, module, from),
            "trait_item" => self.trait_item(node, module, from),
            "function_item" | "function_signature_item" => self.function(node, module, block, from),
            "struct_item" | "enum_item" | "union_item" | "type_item" | "associated_type" => {
                self.type_declaration(node, module, block, from)
            }
            "const_item" | "static_item" => {
                let id = self.declaration_id(node, module, block).unwrap_or_else(|| from.to_string());
                // Skipping `name` for the same reason `function` does: it is
                // an `identifier`, and asking what it means here would ask
                // about the thing being declared - a node referencing itself.
                self.visit_children_except(node, &[node.child_by_field_name("name")], module, block, &id);
            }
            // A variant's payload is referenced from its enum, not from the
            // variant's own node (see `decls`), and its name is an
            // `identifier` that would otherwise read as a use of whatever the
            // module declares under that name.
            "enum_variant" => {
                self.visit_children_except(node, &[node.child_by_field_name("name")], module, block, from);
            }
            // A lifetime and a loop label are `identifier`s in namespaces of
            // their own. Walking them is how `fn f<'a>(…)` in a crate with a
            // `mod a` produces a reference to that module - a wrong edge from
            // a name that is not even in the same namespace.
            "lifetime" | "label" => {}
            "call_expression" => self.call(node, module, block, from),
            "let_declaration" => self.let_declaration(node, module, block, from),
            "closure_expression" => self.closure(node, module, block, from),
            "for_expression" => self.for_expression(node, module, block, from),
            "if_expression" | "while_expression" => self.conditional(node, module, block, from),
            "match_arm" => self.match_arm(node, module, block, from),
            "block" => {
                self.scopes.push();
                self.visit_children(node, module, block, from);
                self.scopes.pop();
            }
            "field_expression" => self.field_access(node, module, block, from),
            "struct_expression" => {
                if let (Some(name), Some(body)) =
                    (node.child_by_field_name("name"), node.child_by_field_name("body"))
                {
                    self.struct_fields(name, body, module, block, from);
                }
                self.visit_children(node, module, block, from);
            }
            // Reached only through a parameter list, which is walked like code;
            // every other pattern is bound, and its fields are found by
            // `pattern_fields` at the binding site.
            "struct_pattern" => {
                if let Some(ty) = node.child_by_field_name("type") {
                    self.struct_fields(ty, node, module, block, from);
                }
                self.visit_children(node, module, block, from);
            }
            "identifier" => self.bare_use(node, module, block, from, None, EdgeKind::References),
            "scoped_identifier" => self.path_use(node, module, block, from, None, EdgeKind::References),
            "type_identifier" => {
                self.bare_use(node, module, block, from, Some(NodeKind::Type), EdgeKind::References)
            }
            "scoped_type_identifier" => {
                self.path_use(node, module, block, from, Some(NodeKind::Type), EdgeKind::References)
            }
            _ => self.visit_children(node, module, block, from),
        }
    }

    /// GM-314, test-only: resolve every name written inside an attribute
    /// without emitting anything, so the census can count what
    /// `#[derive(Serialize)]`-shaped sites would cost. The attribute's own
    /// macro path is [`Ctx::AttrHead`](crate::census::Ctx::AttrHead); names in
    /// its token tree are [`Ctx::AttrArg`](crate::census::Ctx::AttrArg).
    #[cfg(test)]
    fn census_attribute(&mut self, node: Node, module: &ModuleCtx, block: Option<&BlockCtx>) {
        let Some(attribute) = (0..node.named_child_count())
            .filter_map(|index| node.named_child(index))
            .find(|child| child.kind() == "attribute")
        else {
            return;
        };
        let token_tree = attribute.child_by_field_name("arguments");
        // The attribute's own head name, which decides whether its arguments
        // are symbols (`derive`), predicates (`cfg`), or something else.
        let head_name = (0..attribute.named_child_count())
            .filter_map(|index| attribute.named_child(index))
            .find(|child| Some(*child) != token_tree)
            .map(|child| text(child, self.source).rsplit("::").next().unwrap_or_default().to_string())
            .unwrap_or_default();
        let arg_ctx = match head_name.as_str() {
            "derive" => crate::census::Ctx::AttrDeriveArg,
            "cfg" | "cfg_attr" => crate::census::Ctx::AttrCfgArg,
            _ => crate::census::Ctx::AttrOtherArg,
        };
        let mut cursor = attribute.walk();
        for child in attribute.named_children(&mut cursor) {
            let head = Some(child) != token_tree;
            crate::census::push_ctx(if head { crate::census::Ctx::AttrHead } else { arg_ctx });
            self.census_names(child, module, block);
            crate::census::pop_ctx();
        }
    }

    /// Every `identifier`/`type_identifier`/`scoped_identifier` under `node`,
    /// resolved for its census side effect and otherwise discarded.
    #[cfg(test)]
    fn census_names(&mut self, node: Node, module: &ModuleCtx, block: Option<&BlockCtx>) {
        match node.kind() {
            "identifier" | "type_identifier" => {
                let _ = self.resolve_bare(text(node, self.source), module, block, Some(NodeKind::Type));
            }
            "scoped_identifier" | "scoped_type_identifier" => {
                if let Some(segments) = flatten_path(node, self.source) {
                    let _ = self.resolve_path(&segments, module, block, Some(NodeKind::Type));
                }
            }
            _ => {
                let mut cursor = node.walk();
                let children: Vec<Node> = node.named_children(&mut cursor).collect();
                for child in children {
                    self.census_names(child, module, block);
                }
            }
        }
    }

    pub(crate) fn visit_children(
        &mut self,
        node: Node,
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
        from: &str,
    ) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            self.visit(child, module, block, from);
        }
    }

    /// Every named child except the ones a caller has already handled - so
    /// that an `impl`'s trait clause, having produced a `SUPERTYPE_OF` edge,
    /// does not also produce a `REFERENCES` one saying the same thing twice.
    fn visit_children_except(
        &mut self,
        node: Node,
        skip: &[Option<Node>],
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
        from: &str,
    ) {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if skip.contains(&Some(child)) {
                continue;
            }
            self.visit(child, module, block, from);
        }
    }

    /// The id the declaration pass gave this item, so an edge found inside it
    /// starts at the right node.
    fn declaration_id(&self, item: Node, module: &ModuleCtx, block: Option<&BlockCtx>) -> Option<String> {
        let name = item_name(item, self.source)?;
        let tail = member_tail(block, name);
        self.model.lookup_tail(&module.key, &tail).map(|decl| decl.id.clone())
    }

    // --- items ----------------------------------------------------------------

    fn mod_item(&mut self, item: Node, module: &ModuleCtx, from: &str) {
        let Some(name) = item_name(item, self.source) else { return };
        let Some(body) = item.child_by_field_name("body") else { return };
        let child = module.child(name);
        let id = self
            .model
            .lookup_name(&module.key, name, Some(NodeKind::Module))
            .map(|decl| decl.id.clone())
            .unwrap_or_else(|| from.to_string());
        self.visit_children(body, &child, None, &id);
    }

    fn impl_item(&mut self, item: Node, module: &ModuleCtx, from: &str) {
        let block = impl_block(item, self.source);
        let parameters = item.child_by_field_name("type_parameters");
        let trait_clause = item.child_by_field_name("trait");
        let self_type = item.child_by_field_name("type");

        self.scopes.push();
        if let Some(parameters) = parameters {
            self.scopes.bind_type_parameters(parameters, self.source);
        }
        if let Some(self_type) = self_type {
            match trait_clause {
                // `impl Tr for T` is the edge `find_implementations` walks,
                // subtype -> supertype; and each method of the block is a
                // subtype of the trait method it implements.
                Some(clause) => {
                    self.nested_path_imports(clause, module);
                    self.nested_path_imports(self_type, module);
                    let resolved = self.resolve_supertype(clause, module, Some(&block));
                    self.supertype_edge(
                        item,
                        self_type,
                        clause,
                        resolved.clone(),
                        module,
                        Some(&block),
                        from,
                    );
                    if let (Some(body), Some(bound)) = (item.child_by_field_name("body"), resolved) {
                        self.member_supertypes(body, clause, &bound, module, &block);
                    }
                }
                // An inherent `impl T` is a *use* of `T`, worth a reference
                // so that `find_references` on a type shows where it is
                // implemented.
                None => {
                    self.visit(self_type, module, Some(&block), from);
                }
            }
        }
        self.visit_children_except(
            item,
            &[trait_clause, self_type, item.child_by_field_name("body")],
            module,
            Some(&block),
            from,
        );
        if let Some(body) = item.child_by_field_name("body") {
            self.visit_children(body, module, Some(&block), from);
        }
        self.scopes.pop();
    }

    fn trait_item(&mut self, item: Node, module: &ModuleCtx, from: &str) {
        let own = visibility(item, module, self.source);
        let block = trait_block(item, self.source, &own);
        let id = self.declaration_id(item, module, None).unwrap_or_else(|| from.to_string());
        let bounds = item.child_by_field_name("bounds");

        self.scopes.push();
        if let Some(parameters) = item.child_by_field_name("type_parameters") {
            self.scopes.bind_type_parameters(parameters, self.source);
        }
        // `trait Sub: Super` is the same relation as `impl Super for Sub`:
        // every implementor of `Sub` is one of `Super`.
        if let Some(bounds) = bounds {
            let mut cursor = bounds.walk();
            for bound in bounds.named_children(&mut cursor) {
                if bound.kind() == "lifetime" {
                    continue;
                }
                self.supertype_to(&id, bound, module, Some(&block));
            }
        }
        self.visit_children_except(
            item,
            &[bounds, item.child_by_field_name("body"), item.child_by_field_name("name")],
            module,
            Some(&block),
            &id,
        );
        if let Some(body) = item.child_by_field_name("body") {
            self.visit_children(body, module, Some(&block), &id);
        }
        self.scopes.pop();
    }

    fn function(&mut self, item: Node, module: &ModuleCtx, block: Option<&BlockCtx>, from: &str) {
        let id = self.declaration_id(item, module, block).unwrap_or_else(|| from.to_string());
        self.scopes.push();
        if let Some(parameters) = item.child_by_field_name("type_parameters") {
            self.scopes.bind_type_parameters(parameters, self.source);
        }
        if let Some(parameters) = item.child_by_field_name("parameters") {
            self.scopes.bind_parameters(parameters, self.source);
            self.type_parameters(parameters, module, block, Origin::Parameter);
        }
        let name = item.child_by_field_name("name").map(|name| text(name, self.source));
        let member = item
            .parent()
            .filter(|list| list.kind() == "declaration_list")
            .and_then(|list| list.parent())
            .is_some_and(|owner| matches!(owner.kind(), "impl_item" | "trait_item"));
        if let Some(name) = name {
            let block = if member { block } else { None };
            let path = match block.and_then(|block| self.assigned_impl_block_name(item, module, block)) {
                Some(assigned) => QualifiedPath::root(assigned).child("::", name),
                None => member_tail_path(block, name),
            };
            self.enclosing_fns.push(path);
        }
        // The name is an `identifier`, and walking it would ask what `f`
        // means at a point where `f` is the thing being declared.
        self.visit_children_except(item, &[item.child_by_field_name("name")], module, block, &id);
        if name.is_some() {
            self.enclosing_fns.pop();
        }
        self.scopes.pop();
    }

    fn type_declaration(&mut self, item: Node, module: &ModuleCtx, block: Option<&BlockCtx>, from: &str) {
        let id = self.declaration_id(item, module, block).unwrap_or_else(|| from.to_string());
        self.scopes.push();
        if let Some(parameters) = item.child_by_field_name("type_parameters") {
            self.scopes.bind_type_parameters(parameters, self.source);
        }
        self.visit_children_except(item, &[item.child_by_field_name("name")], module, block, &id);
        self.scopes.pop();
    }

    // --- expressions ----------------------------------------------------------

    fn let_declaration(&mut self, node: Node, module: &ModuleCtx, block: Option<&BlockCtx>, from: &str) {
        // Before the pattern is bound: `let x = x;` reads the *outer* `x`,
        // and a `let ... else` block runs where the binding does not exist.
        for field in ["type", "value", "alternative"] {
            if let Some(child) = node.child_by_field_name(field) {
                self.visit(child, module, block, from);
            }
        }
        let typed = match node.child_by_field_name("type") {
            Some(ty) => self.written_local(ty, module, block, Origin::LetAnnotation),
            None => node.child_by_field_name("value").and_then(|value| self.value_type(value, module, block)),
        };
        if let Some(pattern) = node.child_by_field_name("pattern") {
            self.pattern_fields(pattern, module, block, from);
            self.scopes.bind_pattern(pattern, self.source);
            if let (Some(ty), Some(name)) = (typed, binding_name(pattern, self.source)) {
                self.scopes.bind_typed(name, ty);
            }
        }
    }

    fn closure(&mut self, node: Node, module: &ModuleCtx, block: Option<&BlockCtx>, from: &str) {
        self.scopes.push();
        if let Some(parameters) = node.child_by_field_name("parameters") {
            self.pattern_fields(parameters, module, block, from);
            self.scopes.bind_parameters(parameters, self.source);
            self.type_parameters(parameters, module, block, Origin::ClosureParameter);
        }
        self.visit_children_except(node, &[node.child_by_field_name("parameters")], module, block, from);
        self.scopes.pop();
    }

    fn for_expression(&mut self, node: Node, module: &ModuleCtx, block: Option<&BlockCtx>, from: &str) {
        if let Some(value) = node.child_by_field_name("value") {
            self.visit(value, module, block, from);
        }
        self.scopes.push();
        if let Some(pattern) = node.child_by_field_name("pattern") {
            self.pattern_fields(pattern, module, block, from);
            self.scopes.bind_pattern(pattern, self.source);
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.visit(body, module, block, from);
        }
        self.scopes.pop();
    }

    /// `if let`/`while let`: the pattern binds in the body, and the value it
    /// matches is evaluated before it does.
    fn conditional(&mut self, node: Node, module: &ModuleCtx, block: Option<&BlockCtx>, from: &str) {
        self.scopes.push();
        let condition = node.child_by_field_name("condition");
        if let Some(condition) = condition {
            if condition.kind() == "let_condition" || condition.kind() == "let_chain" {
                self.bind_let_condition(condition, module, block, from);
            } else {
                self.visit(condition, module, block, from);
            }
        }
        self.visit_children_except(node, &[condition], module, block, from);
        self.scopes.pop();
    }

    fn bind_let_condition(
        &mut self,
        condition: Node,
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
        from: &str,
    ) {
        if condition.kind() == "let_chain" {
            let mut cursor = condition.walk();
            for child in condition.named_children(&mut cursor) {
                self.bind_let_condition(child, module, block, from);
            }
            return;
        }
        if condition.kind() != "let_condition" {
            self.visit(condition, module, block, from);
            return;
        }
        if let Some(value) = condition.child_by_field_name("value") {
            self.visit(value, module, block, from);
        }
        if let Some(pattern) = condition.child_by_field_name("pattern") {
            self.pattern_fields(pattern, module, block, from);
            self.scopes.bind_pattern(pattern, self.source);
        }
    }

    fn match_arm(&mut self, node: Node, module: &ModuleCtx, block: Option<&BlockCtx>, from: &str) {
        self.scopes.push();
        let pattern = node.child_by_field_name("pattern");
        let mut guard = None;
        if let Some(pattern) = pattern {
            guard = pattern.child_by_field_name("condition");
            let mut cursor = pattern.walk();
            for child in pattern.named_children(&mut cursor) {
                if Some(child) == guard {
                    continue;
                }
                self.pattern_fields(child, module, block, from);
                self.scopes.bind_pattern(child, self.source);
            }
        }
        // The guard is ordinary code, and it sees the arm's bindings.
        if let Some(guard) = guard {
            self.visit(guard, module, block, from);
        }
        if let Some(value) = node.child_by_field_name("value") {
            self.visit(value, module, block, from);
        }
        self.scopes.pop();
    }

    fn call(&mut self, node: Node, module: &ModuleCtx, block: Option<&BlockCtx>, from: &str) {
        let Some(function) = node.child_by_field_name("function") else {
            self.visit_children(node, module, block, from);
            return;
        };
        // `f::<T>()` - the turbofish wraps the path it applies to.
        let target = if function.kind() == "generic_function" {
            function.child_by_field_name("function").unwrap_or(function)
        } else {
            function
        };

        match target.kind() {
            "field_expression" => self.receiver_call(target, module, block, from),
            "identifier" => {
                self.bare_use(target, module, block, from, Some(NodeKind::Function), EdgeKind::Calls)
            }
            "scoped_identifier" | "scoped_type_identifier" | "generic_type" => {
                self.path_use(target, module, block, from, Some(NodeKind::Function), EdgeKind::Calls)
            }
            // Calling something that is not a path at all - `(f)()`,
            // `map[&k]()`. The callee is an expression; walking it is the
            // honest answer.
            _ => self.visit(target, module, block, from),
        }
        if let Some(arguments) = node.child_by_field_name("arguments") {
            self.visit(arguments, module, block, from);
        }
    }

    /// `x.m()`. `self.m()` inside an `impl` is the impl type's own method.
    /// Any other receiver is an open site; when this file also says what
    /// type `T` the receiver has, the call is addressed as `T::m` too, and
    /// the open site names that edge in `replaces`.
    fn receiver_call(&mut self, target: Node, module: &ModuleCtx, block: Option<&BlockCtx>, from: &str) {
        let Some(field) = target.child_by_field_name("field") else { return };
        let Some(value) = target.child_by_field_name("value") else { return };
        let name = text(field, self.source);
        if value.kind() == "self" {
            if let Some(block) = block {
                let bound = self.self_member(block, name, module);
                self.emit(bound, EdgeKind::Calls, from, field, module, OpenSiteKind::Reference);
                return;
            }
        }
        self.visit(value, module, block, from);
        #[cfg(test)]
        crate::census::begin_receiver();
        let typed = self.receiver_type(value, module, block).filter(|ty| ty.wrapper == Wrapper::Plain);
        #[cfg(test)]
        crate::census::end_receiver(typed.is_some());
        let replaces = match typed {
            Some(ty) => {
                let bound = self.member_of(&ty.container, &ty.name, name, module);
                #[cfg(test)]
                crate::census::typed_receiver(crate::census::TypedSite {
                    shape: receiver_shape(value),
                    origin: ty.origin,
                    unwrapped: ty.unwrapped,
                    here: matches!(bound, Bound::Here(_)),
                    from: from.to_string(),
                    target: format!("{}\t{}::{name}", ty.container, ty.name),
                });
                self.edge(bound, EdgeKind::Calls, from, field)
            }
            None => None,
        };
        self.open_site(from, field, name, module, OpenSiteKind::ReceiverCall, EdgeKind::Calls, replaces);
    }

    // --- receiver types -------------------------------------------------------

    /// Types every `name: T` parameter of a function or closure whose `T`
    /// this file can address. Runs after the list is bound, so a parameter
    /// left untyped here is bound all the same.
    fn type_parameters(
        &mut self,
        parameters: Node,
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
        origin: Origin,
    ) {
        let mut cursor = parameters.walk();
        let typed: Vec<(&str, LocalType)> = parameters
            .named_children(&mut cursor)
            .filter(|parameter| parameter.kind() == "parameter")
            .filter_map(|parameter| {
                let name = binding_name(parameter.child_by_field_name("pattern")?, self.source)?;
                let ty = self.written_local(parameter.child_by_field_name("type")?, module, block, origin)?;
                Some((name, ty))
            })
            .collect();
        for (name, ty) in typed {
            self.scopes.bind_typed(name, ty);
        }
    }

    /// The type a written type annotation gives a local.
    fn written_local(
        &self,
        node: Node,
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
        origin: Origin,
    ) -> Option<LocalType> {
        let self_type =
            block.filter(|block| block.family != Family::TraitDecl).map(|block| block.self_type.as_str());
        let written = WrittenType::parse(node, self.source)?.substitute_self(self_type)?;
        let (container, name, wrapper) =
            self.resolve_written(&written, module, &|name| self.scopes.binds(name))?;
        Some(LocalType { container, name, wrapper, hops: 0, origin, unwrapped: false })
    }

    /// `(container, type name, wrapper)` for a written type: `Box` is looked
    /// through, `Option`/`Result` become the wrapper of their first argument.
    fn resolve_written(
        &self,
        written: &WrittenType,
        module: &ModuleCtx,
        generic: &dyn Fn(&str) -> bool,
    ) -> Option<(String, String, Wrapper)> {
        if let Some(head) = written.single() {
            let wrapper = match head {
                "Box" => Some(Wrapper::Plain),
                "Option" => Some(Wrapper::Option),
                "Result" => Some(Wrapper::Result),
                _ => None,
            };
            if let Some(wrapper) = wrapper.filter(|_| !self.is_project_type(&module.key, head)) {
                let inner = written.args.first()?.as_ref()?;
                let (container, name, inner_wrapper) = self.resolve_written(inner, module, generic)?;
                return (inner_wrapper == Wrapper::Plain).then_some((container, name, wrapper));
            }
        }
        let segments = written.segments();
        let tail = path_tail(&segments)?;
        if segments.len() == 1 {
            if generic(tail) {
                return None;
            }
            if self.model.lookup_name(&module.key, tail, Some(NodeKind::Type)).is_some() {
                return Some((module.key.clone(), tail.to_string(), Wrapper::Plain));
            }
            return match self.model.lookup_import(&module.key, tail) {
                Some(Import::Item { container, name }) => {
                    Some((container.clone(), name.clone(), Wrapper::Plain))
                }
                _ => None,
            };
        }
        if self.is_type_qualifier(&segments[..segments.len() - 1], module) {
            return None;
        }
        match resolve_module_path(&segments[..segments.len() - 1], module, self.model, self.project) {
            PathTarget::Container(container) => Some((container, tail.to_string(), Wrapper::Plain)),
            PathTarget::ExternalCrate(_) | PathTarget::Unresolved => None,
        }
    }

    /// Whether `name` in `container` is a type this file declares or a `use`
    /// brings in from this project.
    fn is_project_type(&self, container: &str, name: &str) -> bool {
        self.model.lookup_name(container, name, Some(NodeKind::Type)).is_some()
            || matches!(self.model.lookup_import(container, name), Some(Import::Item { .. }))
    }

    /// The type of a receiver expression, through any number of `&`/`&mut`
    /// and parentheses: a typed local, a field of a typed value or of `self`
    /// (`x.f`, `self.f`, `x.0`), or a call with a written return type
    /// (`a.b()`, `T::new()`, `a.b()?`), the rule a `let` initializer uses.
    fn receiver_type(&self, value: Node, module: &ModuleCtx, block: Option<&BlockCtx>) -> Option<LocalType> {
        match value.kind() {
            "identifier" => self.scopes.type_of(text(value, self.source)).cloned(),
            "reference_expression" => self.receiver_type(value.child_by_field_name("value")?, module, block),
            "parenthesized_expression" => self.receiver_type(value.named_child(0)?, module, block),
            "field_expression" => self.field_type(value, module, block),
            "call_expression" | "try_expression" => self.value_type(value, module, block),
            _ => None,
        }
    }

    /// The type a `let` initializer gives its binding, through at most one
    /// explicit `?`, `.unwrap()` or `.expect(..)`.
    fn value_type(&self, value: Node, module: &ModuleCtx, block: Option<&BlockCtx>) -> Option<LocalType> {
        let (inner, unwrapped) = self.peel_unwrap(value);
        let mut ty = self.expression_type(inner, module, block)?;
        if unwrapped {
            if ty.wrapper == Wrapper::Plain {
                return None;
            }
            ty.wrapper = Wrapper::Plain;
            ty.unwrapped = true;
        }
        Some(ty)
    }

    /// `e?`, `e.unwrap()` and `e.expect(..)` as `(e, true)`; anything else
    /// as itself.
    fn peel_unwrap<'t>(&self, value: Node<'t>) -> (Node<'t>, bool) {
        if value.kind() == "try_expression" {
            if let Some(inner) = value.named_child(0) {
                return (inner, true);
            }
        }
        if value.kind() == "call_expression" {
            let callee =
                value.child_by_field_name("function").filter(|callee| callee.kind() == "field_expression");
            if let Some(callee) = callee {
                let method = callee.child_by_field_name("field").map(|field| text(field, self.source));
                if let (Some("unwrap" | "expect"), Some(inner)) =
                    (method, callee.child_by_field_name("value"))
                {
                    return (inner, true);
                }
            }
        }
        (value, false)
    }

    fn expression_type(
        &self,
        value: Node,
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
    ) -> Option<LocalType> {
        match value.kind() {
            "identifier" | "reference_expression" | "parenthesized_expression" | "field_expression" => {
                self.receiver_type(value, module, block)
            }
            "struct_expression" => {
                let (container, name) =
                    self.struct_address(value.child_by_field_name("name")?, module, block)?;
                Some(LocalType {
                    container,
                    name,
                    wrapper: Wrapper::Plain,
                    hops: 0,
                    origin: Origin::StructLiteral,
                    unwrapped: false,
                })
            }
            "call_expression" => self.call_type(value, module, block),
            _ => None,
        }
    }

    /// The written return type of the same-file declaration a call lands on:
    /// `f()`, `a::f()`, `T::f()`, `Self::f()`, `self.m()` or `x.m()` with `x`
    /// typed.
    fn call_type(&self, call: Node, module: &ModuleCtx, block: Option<&BlockCtx>) -> Option<LocalType> {
        let function = call.child_by_field_name("function")?;
        let function = if function.kind() == "generic_function" {
            function.child_by_field_name("function")?
        } else {
            function
        };
        match function.kind() {
            "identifier" => {
                let name = text(function, self.source);
                if self.scopes.binds(name) {
                    return None;
                }
                let decl = self.model.lookup_name(&module.key, name, Some(NodeKind::Function))?;
                self.returned(&decl.id, Origin::FreeFnReturn, 1)
            }
            "scoped_identifier" => {
                let segments = flatten_path(function, self.source)?;
                let Bound::Here(id) = self.resolve_path(&segments, module, block, Some(NodeKind::Function))
                else {
                    return None;
                };
                // Must agree with `resolve_path`'s own type/module split, or
                // `Keys::make()` for a module `Keys` would type as an
                // associated fn's return (GM-637).
                let origin = if self.is_type_qualifier(&segments[..segments.len().saturating_sub(1)], module)
                {
                    Origin::AssocFnReturn
                } else {
                    Origin::FreeFnReturn
                };
                self.returned(&id, origin, 1)
            }
            "field_expression" => {
                let name = text(function.child_by_field_name("field")?, self.source);
                let value = function.child_by_field_name("value")?;
                if value.kind() == "self" {
                    let Bound::Here(id) = self.self_member(block?, name, module) else { return None };
                    return self.returned(&id, Origin::MethodReturn, 1);
                }
                let receiver =
                    self.receiver_type(value, module, block).filter(|ty| ty.wrapper == Wrapper::Plain)?;
                let hops = receiver.hops + 1;
                if hops > MAX_HOPS {
                    #[cfg(test)]
                    crate::census::hop_refused();
                    return None;
                }
                let Bound::Here(id) = self.member_of(&receiver.container, &receiver.name, name, module)
                else {
                    return None;
                };
                self.returned(&id, Origin::MethodReturn, hops)
            }
            _ => None,
        }
    }

    /// The type a call to the declaration `id` returns, from its written
    /// return type.
    fn returned(&self, id: &str, origin: Origin, hops: u8) -> Option<LocalType> {
        let returns = self.model.returns(id)?;
        let (container, name, wrapper) = self.resolve_written(&returns.ty, &returns.module, &|_| false)?;
        Some(LocalType { container, name, wrapper, hops, origin, unwrapped: false })
    }

    /// The type of the field `node` reads (`self.f`, `x.f`, `x.0`): the
    /// written type of the field in this file's declaration of the owner's
    /// struct. The owner is the impl's own type for `self`, else a typed
    /// receiver; a field is one hop more than its owner.
    fn field_type(&self, node: Node, module: &ModuleCtx, block: Option<&BlockCtx>) -> Option<LocalType> {
        let value = node.child_by_field_name("value")?;
        let field = node.child_by_field_name("field")?;
        let (container, owner, hops) = if value.kind() == "self" {
            // A trait's own `self` has no type, and an impl of anything but a
            // plainly named type has no struct to look in.
            let block = block.filter(|block| block.family != Family::TraitDecl)?;
            let self_type = block.self_type.as_str();
            if self_type.is_empty() || !self_type.chars().all(|c| c.is_alphanumeric() || c == '_') {
                return None;
            }
            let (container, owner) = self.type_address(self_type, module);
            (container, owner, 0)
        } else {
            let ty = self.receiver_type(value, module, block).filter(|ty| ty.wrapper == Wrapper::Plain)?;
            (ty.container, ty.name, ty.hops)
        };
        let hops = hops + 1;
        if hops > MAX_HOPS {
            #[cfg(test)]
            crate::census::hop_refused();
            return None;
        }
        if !matches!(field.kind(), "field_identifier" | "integer_literal") {
            return None;
        }
        let tail = field_tail(&owner, text(field, self.source));
        let written = self.model.field_type(&container, &tail)?;
        // The struct's own generics were refused where it was declared.
        let (container, name, wrapper) = self.resolve_written(&written.ty, &written.module, &|_| false)?;
        Some(LocalType { container, name, wrapper, hops, origin: Origin::Field, unwrapped: false })
    }

    /// `x.f` read as a value. `self.f` inside an `impl T` is the field `T.f`
    /// of the type `self.m()` addresses. Any other receiver becomes a
    /// [`OpenSiteKind::ReceiverField`] open site; when this file types the
    /// receiver as a plain `T` ([`Self::receiver_type`]), the read also gets
    /// the edge onto `T.f` and the site names it in `replaces`, as
    /// [`Self::receiver_call`] does for `x.m()` - with the same hop budget, since
    /// the final `.f` resolves no written type.
    ///
    /// A positional read `x.0` takes the same two paths onto the tuple
    /// struct's field `T.0` but never opens a site: a site named
    /// `0` would ask the semantic tier about a name every tuple struct
    /// shares, so an untyped `x.0` emits nothing but its value's own uses.
    fn field_access(&mut self, node: Node, module: &ModuleCtx, block: Option<&BlockCtx>, from: &str) {
        let Some(value) = node.child_by_field_name("value") else { return };
        let field = node.child_by_field_name("field").filter(|field| match field.kind() {
            "field_identifier" => true,
            // `x.0`, never anything a literal could also spell (`x.0.1`
            // when the grammar lexes `0.1` as one token).
            "integer_literal" => text(*field, self.source).bytes().all(|b| b.is_ascii_digit()),
            _ => false,
        });
        let Some(field) = field else {
            self.visit(value, module, block, from);
            return;
        };
        let positional = field.kind() == "integer_literal";
        let name = text(field, self.source);
        if value.kind() == "self" {
            if let Some(block) = block.filter(|block| block.family != Family::TraitDecl) {
                let (container, type_name) = self.type_address(&block.self_type, module);
                let bound = self.field_of(&container, &type_name, name, module);
                self.emit(bound, EdgeKind::References, from, field, module, OpenSiteKind::Reference);
                return;
            }
        }
        self.visit(value, module, block, from);
        let typed = self.receiver_type(value, module, block).filter(|ty| ty.wrapper == Wrapper::Plain);
        let replaces = typed.and_then(|ty| {
            let bound = self.field_of(&ty.container, &ty.name, name, module);
            self.edge(bound, EdgeKind::References, from, field)
        });
        if positional {
            return;
        }
        self.open_site(
            from,
            field,
            name,
            module,
            OpenSiteKind::ReceiverField,
            EdgeKind::References,
            replaces,
        );
    }

    /// Every field named in a struct literal or struct pattern (`list`), as
    /// a reference to the field `T.f` of the type `name` resolves to. A type that does
    /// not resolve to a struct this tier can address - an enum variant
    /// (`E::V { .. }`), a generic parameter, another crate's type, a name
    /// from a glob import - names no field node, and emits nothing.
    fn struct_fields(
        &mut self,
        name: Node,
        list: Node,
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
        from: &str,
    ) {
        let Some((container, type_name)) = self.struct_address(name, module, block) else { return };
        let mut cursor = list.walk();
        let fields: Vec<Node> = list
            .named_children(&mut cursor)
            .filter_map(|entry| match entry.kind() {
                "field_initializer" => entry.child_by_field_name("field"),
                "field_pattern" => entry.child_by_field_name("name"),
                "shorthand_field_initializer" => {
                    let mut inner = entry.walk();
                    let found = entry.named_children(&mut inner).find(|child| child.kind() == "identifier");
                    found
                }
                _ => None,
            })
            .filter(|field| {
                matches!(field.kind(), "field_identifier" | "shorthand_field_identifier" | "identifier")
            })
            .collect();
        for field in fields {
            let bound = self.field_of(&container, &type_name, text(field, self.source), module);
            self.emit(bound, EdgeKind::References, from, field, module, OpenSiteKind::Reference);
        }
    }

    /// The struct fields destructured anywhere inside a bound pattern. Only
    /// the fields: a pattern's type is not referenced (see `scope`'s module
    /// doc), and this keeps it that way.
    fn pattern_fields(&mut self, pattern: Node, module: &ModuleCtx, block: Option<&BlockCtx>, from: &str) {
        if pattern.kind() == "struct_pattern" {
            if let Some(ty) = pattern.child_by_field_name("type") {
                self.struct_fields(ty, pattern, module, block, from);
            }
        }
        let mut cursor = pattern.walk();
        let children: Vec<Node> = pattern.named_children(&mut cursor).collect();
        for child in children {
            self.pattern_fields(child, module, block, from);
        }
    }

    /// The `(container, type name)` a struct literal's or pattern's type path
    /// addresses, or `None` when it cannot be a struct of this project.
    fn struct_address(
        &self,
        name: Node,
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
    ) -> Option<(String, String)> {
        let name = if name.kind() == "generic_type_with_turbofish" {
            name.child_by_field_name("type")?
        } else {
            name
        };
        let segments = flatten_path(name, self.source)?;
        let tail = path_tail(&segments)?;
        if segments.len() == 1 {
            if tail == "Self" {
                let block = block.filter(|block| block.family != Family::TraitDecl)?;
                return Some(self.type_address(&block.self_type, module));
            }
            if self.scopes.binds(tail) {
                return None;
            }
            if self.model.lookup_name(&module.key, tail, Some(NodeKind::Type)).is_some() {
                return Some((module.key.clone(), tail.to_string()));
            }
            return match self.model.lookup_import(&module.key, tail) {
                Some(Import::Item { container, name }) => Some((container.clone(), name.clone())),
                _ => None,
            };
        }
        if self.is_type_qualifier(&segments[..segments.len() - 1], module) {
            return None;
        }
        match resolve_module_path(&segments[..segments.len() - 1], module, self.model, self.project) {
            PathTarget::Container(container) => Some((container, tail.to_string())),
            PathTarget::ExternalCrate(_) | PathTarget::Unresolved => None,
        }
    }

    /// Where an impl's self type lives: an imported type's own module,
    /// otherwise this one.
    fn type_address(&self, type_name: &str, module: &ModuleCtx) -> (String, String) {
        match self.model.lookup_import(&module.key, type_name) {
            Some(Import::Item { container, name }) => (container.clone(), name.clone()),
            _ => (module.key.clone(), type_name.to_string()),
        }
    }

    fn macro_invocation(&mut self, node: Node, module: &ModuleCtx, from: &str) {
        let Some(name) = node.child_by_field_name("macro") else { return };
        // A macro invocation's arguments are a token tree, not an expression:
        // the calls written inside it have no `call_expression` node to find,
        // which is the honest half of the documented macro gap.
        match name.kind() {
            "identifier" => {
                self.bare_use(name, module, None, from, Some(NodeKind::Function), EdgeKind::Calls)
            }
            "scoped_identifier" => {
                self.path_use(name, module, None, from, Some(NodeKind::Function), EdgeKind::Calls)
            }
            _ => {}
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            if child.kind() == "token_tree" {
                self.token_tree_imports(child, module);
            }
        }
    }

    /// [`Self::path_import`] for every outermost path written under `node`
    /// (itself included), for syntax walked by name resolution of its own:
    /// a trait clause, an impl's self type, a supertrait bound, a qualified
    /// self.
    fn nested_path_imports(&mut self, node: Node, module: &ModuleCtx) {
        if matches!(node.kind(), "scoped_identifier" | "scoped_type_identifier") {
            if let Some(segments) = flatten_path(node, self.source) {
                self.path_import(&segments, module, node);
                return;
            }
        }
        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        for child in children {
            self.nested_path_imports(child, module);
        }
    }

    /// The `IMPORTS` edges of an attribute's module paths: its own path
    /// (`#[crate::a::attr]`) and those in its arguments
    /// (`#[derive(crate::a::Derive)]`).
    fn attribute_imports(&mut self, node: Node, module: &ModuleCtx) {
        let mut cursor = node.walk();
        let Some(attribute) = node.named_children(&mut cursor).find(|child| child.kind() == "attribute")
        else {
            return;
        };
        let mut cursor = attribute.walk();
        let children: Vec<Node> = attribute.named_children(&mut cursor).collect();
        for child in children {
            match child.kind() {
                "token_tree" => self.token_tree_imports(child, module),
                _ => self.nested_path_imports(child, module),
            }
        }
    }

    /// The `IMPORTS` edges of the module paths written in a macro's
    /// arguments (`log!("{}", crate::a::f())`), read off the token sequence
    /// `seg (:: seg)+`, since a token tree has no path nodes. Only the
    /// import: what such a path names stays unasked.
    fn token_tree_imports(&mut self, tree: Node, module: &ModuleCtx) {
        let mut path: Vec<Seg<'_>> = Vec::new();
        let mut start = tree;
        let mut after_separator = false;
        let mut cursor = tree.walk();
        let children: Vec<Node> = tree.children(&mut cursor).collect();
        for child in children {
            let seg = match child.kind() {
                "identifier" => Some(Seg::Name(text(child, self.source))),
                "crate" => Some(Seg::Crate),
                "self" => Some(Seg::SelfMod),
                "super" => Some(Seg::Super),
                _ => None,
            };
            match seg {
                Some(seg) if path.is_empty() || after_separator => {
                    if path.is_empty() {
                        start = child;
                    }
                    path.push(seg);
                    after_separator = false;
                    continue;
                }
                None if child.kind() == "::" && !path.is_empty() && !after_separator => {
                    after_separator = true;
                    continue;
                }
                _ => {}
            }
            self.path_import(&path, module, start);
            path.clear();
            after_separator = false;
            if let Some(seg) = seg {
                start = child;
                path.push(seg);
            } else if child.kind() == "token_tree" {
                self.token_tree_imports(child, module);
            }
        }
        self.path_import(&path, module, start);
    }

    // --- name resolution ------------------------------------------------------

    /// A single-segment name used as a value or a type.
    fn bare_use(
        &mut self,
        node: Node,
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
        from: &str,
        want: Option<NodeKind>,
        kind: EdgeKind,
    ) {
        let name = text(node, self.source);
        let bound = self.resolve_bare(name, module, block, want);
        self.emit(bound, kind, from, node, module, OpenSiteKind::Reference);
    }

    fn resolve_bare(
        &self,
        name: &str,
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
        want: Option<NodeKind>,
    ) -> Bound {
        if self.scopes.binds(name) {
            #[cfg(test)]
            crate::census::record(crate::census::Reason::BareLocal, name, &module.key);
            return Bound::Nothing;
        }
        // `Self` in type position is the impl's own type; as a path root it
        // is handled by `resolve_type_qualified`.
        if name == "Self" {
            return match (block, want) {
                (Some(block), Some(NodeKind::Type)) => {
                    match self.model.lookup_name(&module.key, &block.self_type, Some(NodeKind::Type)) {
                        Some(decl) => Bound::Here(decl.id.clone()),
                        None => {
                            #[cfg(test)]
                            crate::census::record(crate::census::Reason::BareSelf, name, &module.key);
                            Bound::Nothing
                        }
                    }
                }
                _ => {
                    #[cfg(test)]
                    crate::census::record(crate::census::Reason::BareSelf, name, &module.key);
                    Bound::Nothing
                }
            };
        }
        if let Some(decl) = self.model.lookup_name(&module.key, name, want) {
            return Bound::Here(decl.id.clone());
        }
        match self.model.lookup_import(&module.key, name) {
            Some(Import::Item { container, name }) => Bound::There {
                target: container_target(container, TargetKey::Name(name.clone()), &module.key),
                name: name.clone(),
            },
            Some(Import::External) => {
                #[cfg(test)]
                crate::census::record(crate::census::Reason::BareExternalImport, name, &module.key);
                Bound::Nothing
            }
            // A crate alias (`use krate as x;`) names a module, not a value.
            Some(Import::Module { .. }) => Bound::Nothing,
            // A type nothing here declares or imports is almost always from
            // another crate; a *call* to such a name came through a glob
            // import or the prelude, and only the semantic tier knows which.
            None => {
                if want == Some(NodeKind::Function) {
                    #[cfg(test)]
                    crate::census::record(crate::census::Reason::OpenUnresolvedCall, name, &module.key);
                    Bound::Open
                } else {
                    #[cfg(test)]
                    crate::census::record(
                        if want == Some(NodeKind::Type) {
                            crate::census::Reason::BareUnknownType
                        } else {
                            crate::census::Reason::BareUnknownValue
                        },
                        name,
                        &module.key,
                    );
                    Bound::Nothing
                }
            }
        }
    }

    /// A multi-segment path used as a value or a type.
    fn path_use(
        &mut self,
        node: Node,
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
        from: &str,
        want: Option<NodeKind>,
        kind: EdgeKind,
    ) {
        let Some(segments) = flatten_path(node, self.source) else {
            // `<S as crate::a::Tr>::m`: the paths inside the qualified self.
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                self.nested_path_imports(child, module);
            }
            return;
        };
        self.path_import(&segments, module, node);
        let bound = self.resolve_path(&segments, module, block, want);
        self.emit(bound, kind, from, node, module, OpenSiteKind::Reference);
    }

    /// The `IMPORTS` edge a module-qualified path draws onto the module it
    /// goes through (`crate::a::b::f()`, `crate::a::b::T::new()`, `b::f()`
    /// for a child module `b`): a dependency on `crate::a::b` as real as a
    /// `use crate::a::b::f;` would record. Only a container the project's
    /// module registry holds, and never the path's own module; or a known
    /// external crate ([`Self::is_known_crate`]: `serde_json::to_string(x)`,
    /// `std::mem::take(..)`), drawn onto that crate's `external_module` as a
    /// `use` of it would. Any other root (`nodep::f()`, `u32::MAX`, a module
    /// a glob may have brought in) draws nothing.
    ///
    /// The path of a `pub(in crate::a)` is a visibility, not a use: no edge.
    fn path_import(&mut self, segments: &[Seg<'_>], module: &ModuleCtx, at: Node) {
        if at.parent().is_some_and(|parent| parent.kind() == "visibility_modifier") {
            return;
        }
        let Some(qualifier) = segments.len().checked_sub(1).filter(|&end| end > 0) else { return };
        let end =
            if self.is_type_qualifier(&segments[..qualifier], module) { qualifier - 1 } else { qualifier };
        if end == 0 {
            return;
        }
        let prefix = &segments[..end];
        let target = match resolve_module_path(prefix, module, self.model, self.project) {
            PathTarget::Container(container) => {
                if container == module.key || !self.project.has_container(&container) {
                    return;
                }
                PathTarget::Container(container)
            }
            PathTarget::ExternalCrate(name)
                if self.is_known_crate(&name, module) && !self.glob_may_shadow_crate(&name, module) =>
            {
                PathTarget::ExternalCrate(name)
            }
            PathTarget::ExternalCrate(_) | PathTarget::Unresolved => return,
        };
        let range = self.emitter.positions().node_range(at);
        self.emitter.module_import(target, &spell(prefix), range);
    }

    fn resolve_path(
        &self,
        segments: &[Seg<'_>],
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
        want: Option<NodeKind>,
    ) -> Bound {
        let Some(tail) = path_tail(segments) else { return Bound::Nothing };
        if segments.len() == 1 {
            return self.resolve_bare(tail, module, block, want);
        }
        if self.is_type_qualifier(&segments[..segments.len() - 1], module) {
            if let Some(qualifier) = segments[segments.len() - 2].name() {
                return self.resolve_type_qualified(
                    &segments[..segments.len() - 2],
                    qualifier,
                    tail,
                    module,
                    block,
                );
            }
        }
        match resolve_module_path(&segments[..segments.len() - 1], module, self.model, self.project) {
            PathTarget::Container(container) => {
                if let Some(decl) = self.model.lookup_name(&container, tail, want) {
                    return Bound::Here(decl.id.clone());
                }
                Bound::There {
                    target: container_target(&container, TargetKey::Name(tail.to_string()), &module.key),
                    name: tail.to_string(),
                }
            }
            PathTarget::ExternalCrate(first) if self.glob_may_bind(&first, module) => {
                #[cfg(test)]
                crate::census::record(crate::census::Reason::OpenGlobPath, tail, &module.key);
                Bound::Open
            }
            PathTarget::ExternalCrate(_) => {
                #[cfg(test)]
                crate::census::record(crate::census::Reason::DottedExternal, tail, &module.key);
                Bound::Nothing
            }
            PathTarget::Unresolved => {
                #[cfg(test)]
                crate::census::record(crate::census::Reason::OpenUnresolvedPath, tail, &module.key);
                Bound::Open
            }
        }
    }

    /// Whether `first`, the first segment of a path that names no workspace
    /// crate, declared `mod` or named import of `module`, may name something
    /// a glob `use` of `module` brought in (`use super::*;` then
    /// `schema::f()` for a parent's `use crate::storage::schema;`) - so only
    /// the semantic tier can say what the path names. Not when `module` has
    /// no glob, nor for a name that is never a project item: `std`, `core`,
    /// `alloc`, `proc_macro`, a primitive type (`u32::MAX`), a name a `use`
    /// of this module binds to another crate, or a Cargo dependency of this
    /// crate's package ([`ProjectContext::is_dependency`]).
    fn glob_may_bind(&self, first: &str, module: &ModuleCtx) -> bool {
        self.model.has_glob(&module.key)
            && !PRIMITIVE_TYPES.contains(&first)
            && self.model.lookup_import(&module.key, first).is_none()
            && !self.is_known_crate(first, module)
    }

    /// Whether `name`, a known crate, may instead name a project module a
    /// glob `use` of `module` brought in (`pub mod core;` in the crate root,
    /// then `use crate::*;` and `core::f()`): the conditions of
    /// [`Self::glob_may_bind`] other than the known-crate exclusion, and a
    /// module of that name somewhere in this crate. Such a root draws no
    /// crate edge: a missing edge, never a wrong one.
    fn glob_may_shadow_crate(&self, name: &str, module: &ModuleCtx) -> bool {
        self.model.has_glob(&module.key)
            && self.model.lookup_import(&module.key, name).is_none()
            && self.project.has_module_named(&module.crate_root, name)
    }

    /// Whether `name`, a path root that names no workspace crate, declared
    /// `mod` or named import of `module`, is a crate this module can reach:
    /// a sysroot crate ([`SYSROOT_CRATES`]) or a Cargo dependency of its
    /// crate's package ([`ProjectContext::is_dependency`]).
    fn is_known_crate(&self, name: &str, module: &ModuleCtx) -> bool {
        SYSROOT_CRATES.contains(&name) || self.project.is_dependency(&module.crate_root, name)
    }

    /// Whether `path`'s last segment, the qualifier of a `path::member`, is a
    /// type (`Self`, or spelled like one) rather than a module. The one
    /// place the body pass splits the two, so `resolve_path`, `call_type`,
    /// `resolve_written` and `struct_address` cannot disagree.
    fn is_type_qualifier(&self, path: &[Seg<'_>], module: &ModuleCtx) -> bool {
        match path.last().and_then(Seg::name) {
            Some("Self") => true,
            Some(name) => looks_like_type(name) && !self.names_module(path, module),
            None => false,
        }
    }

    /// Whether `path` names a module of this project - a `mod` item this
    /// file declares, or a container the project's module registry holds
    /// (inline modules included). Rust keeps modules and types in one
    /// namespace (E0428), so a capitalized module (`pub mod Keys { … }`) is
    /// told from a type of the same spelling by this alone (GM-637).
    ///
    /// A capitalized module reached only through a glob `use` (`use a::*;
    /// Keys::f()`) as the path's first segment has no import record, so its
    /// path does not resolve here and it is still read as a type; so is one
    /// a `macro_rules!` body declares, which the module-tree scan does not
    /// see. Both are a missing edge, never a wrong one. A lowercase module
    /// reached the same way (`schema::f()`) is an open site instead - see
    /// the module doc, Decision 7.
    fn names_module(&self, path: &[Seg<'_>], module: &ModuleCtx) -> bool {
        let PathTarget::Container(key) = resolve_module_path(path, module, self.model, self.project) else {
            return false;
        };
        if self.project.has_container(&key) {
            return true;
        }
        match (parent_key(&key), path.last().and_then(Seg::name)) {
            (Some(parent), Some(name)) => self.model.declares_module(parent, name),
            _ => false,
        }
    }

    /// `[prefix::]T::member`, where `T` is a type: addressed by
    /// `qualifiedName`, because a container holds one `T::member` and can
    /// hold many things merely *named* `member`.
    fn resolve_type_qualified(
        &self,
        prefix: &[Seg<'_>],
        type_name: &str,
        member: &str,
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
    ) -> Bound {
        if type_name == "Self" {
            return match block {
                Some(block) if prefix.is_empty() => self.self_member(block, member, module),
                _ => {
                    #[cfg(test)]
                    crate::census::record(crate::census::Reason::OpenUnresolvedPath, member, &module.key);
                    Bound::Open
                }
            };
        }

        let (container, type_name) = if prefix.is_empty() {
            if self.scopes.binds(type_name) {
                // An associated function on a generic parameter - `T::new()`.
                // Which type that is at each call site is exactly what a
                // structural tier cannot know.
                #[cfg(test)]
                crate::census::record(crate::census::Reason::OpenUnresolvedPath, member, &module.key);
                return Bound::Open;
            }
            match self.model.lookup_import(&module.key, type_name) {
                Some(Import::Item { container, name }) => (container.clone(), name.clone()),
                Some(Import::External) => {
                    #[cfg(test)]
                    crate::census::record(crate::census::Reason::DottedExternal, member, &module.key);
                    return Bound::Nothing;
                }
                // A crate alias the project holds no container for: a module
                // the index does not have, so nothing to address.
                Some(Import::Module { .. }) => return Bound::Nothing,
                // Declared here, or reached through a glob import: the own
                // module is the only address worth trying, and a wrong guess
                // simply finds nothing.
                None => (module.key.clone(), type_name.to_string()),
            }
        } else {
            match resolve_module_path(prefix, module, self.model, self.project) {
                PathTarget::Container(container) => (container, type_name.to_string()),
                PathTarget::ExternalCrate(first) if self.glob_may_bind(&first, module) => {
                    #[cfg(test)]
                    crate::census::record(crate::census::Reason::OpenGlobPath, member, &module.key);
                    return Bound::Open;
                }
                PathTarget::ExternalCrate(_) => {
                    #[cfg(test)]
                    crate::census::record(crate::census::Reason::DottedExternal, member, &module.key);
                    return Bound::Nothing;
                }
                PathTarget::Unresolved => {
                    #[cfg(test)]
                    crate::census::record(crate::census::Reason::OpenUnresolvedPath, member, &module.key);
                    return Bound::Open;
                }
            }
        };

        self.member_of(&container, &type_name, member, module)
    }

    /// `Self::m` / `self.m` inside a block: the trait impl's own member
    /// first, then the type's inherent one.
    ///
    /// The order is Rust's, near enough: inside `impl Tr for T`, `self.m()`
    /// most often means the very method the block is implementing or a
    /// sibling of it. Where it means an inherent `T::m` instead, the second
    /// rung finds it. Where the two genuinely disagree - an inherent method
    /// shadowing a trait method of the same name - only name resolution
    /// settles it, and that is the semantic tier's.
    fn self_member(&self, block: &BlockCtx, member: &str, module: &ModuleCtx) -> Bound {
        if let Some(prefix) = &block.trait_prefix {
            if let Some(decl) = self.model.lookup_tail(&module.key, &format!("{prefix}::{member}")) {
                return Bound::Here(decl.id.clone());
            }
        }
        if block.family == Family::TraitDecl {
            // Inside a trait's own default method, `self.m()` is one of the
            // trait's methods - `Tr::m`, which is this block's prefix.
            if let Some(decl) = self.model.lookup_tail(&module.key, &format!("{}::{member}", block.prefix)) {
                return Bound::Here(decl.id.clone());
            }
        }
        self.member_of(&module.key, &block.self_type, member, module)
    }

    /// The address of `T::member` in `container`, as a same-file declaration
    /// when this file makes it and as a `qualifiedName` placeholder
    /// otherwise.
    fn member_of(&self, container: &str, type_name: &str, member: &str, module: &ModuleCtx) -> Bound {
        self.tail_in(container, &QualifiedPath::root(type_name).child("::", member), member, module)
    }

    /// The address of the field `T.field` (`T.0` for a positional one) in `container`, the same way
    /// as [`member_of`](Self::member_of) - never a same-named method.
    fn field_of(&self, container: &str, type_name: &str, field: &str, module: &ModuleCtx) -> Bound {
        self.tail_in(container, &field_tail_path(type_name, field), field, module)
    }

    fn tail_in(&self, container: &str, tail: &QualifiedPath, member: &str, module: &ModuleCtx) -> Bound {
        if let Some(decl) = self.model.lookup_tail(container, &tail.display()) {
            return Bound::Here(decl.id.clone());
        }
        let key_path = qualified_path_in(container, tail);
        let mut target = container_target(
            container,
            TargetKey::QualifiedName(qualified_in(container, &tail.display())),
            &module.key,
        );
        target.key_path = Some(key_path);
        Bound::There { target, name: member.to_string() }
    }

    // --- emission -------------------------------------------------------------

    fn emit(
        &mut self,
        bound: Bound,
        kind: EdgeKind,
        from: &str,
        at: Node,
        module: &ModuleCtx,
        open: OpenSiteKind,
    ) {
        match bound {
            Bound::Here(_) | Bound::There { .. } => {
                self.edge(bound, kind, from, at);
            }
            Bound::Open => {
                let name = text(at, self.source).to_string();
                self.open_site(from, at, &name, module, open, kind, None);
            }
            Bound::Nothing => {}
        }
    }

    /// The edge a [`Bound::Here`] or [`Bound::There`] stands for, and its id.
    /// `None`, emitting nothing, for the other two.
    fn edge(&mut self, bound: Bound, kind: EdgeKind, from: &str, at: Node) -> Option<String> {
        match bound {
            Bound::Here(to) => Some(self.emitter.resolved_edge(kind, from, &to)),
            Bound::There { target, name } => {
                let range = self.emitter.positions().node_range(at);
                let placeholder =
                    self.emitter.placeholder(PlaceholderKind::PendingSymbol, &name, target, range);
                Some(self.emitter.placeholder_edge(kind, from, &placeholder))
            }
            Bound::Open | Bound::Nothing => None,
        }
    }

    /// `replaces` is the id of the structural edge this tier wrote for the
    /// same site, which a semantic answer landing elsewhere retracts; `None`
    /// when it wrote none.
    ///
    /// Every site is asked at its path's last segment, whatever the edge
    /// kind: asked at the path's start (`ContextMode::Limited(..)`,
    /// `T::new()`, `deep::K`, `T::C`, `impl deep::Tr for Foo`) the engine
    /// answers the qualifier - a module, a type or a generic parameter - not
    /// the item the path names. A single-token site is asked where it is.
    #[allow(clippy::too_many_arguments)]
    fn open_site(
        &mut self,
        from: &str,
        at: Node,
        name: &str,
        module: &ModuleCtx,
        kind: OpenSiteKind,
        edge_kind: EdgeKind,
        replaces: Option<String>,
    ) {
        let asked = path_last_segment(at);
        let position = self.emitter.positions().point(asked.start_position());
        self.emitter.open_site(OpenSite {
            from_id: from.to_string(),
            position,
            name: name.to_string(),
            kind,
            edge_kind,
            from_container: Some(module.key.clone()),
            replaces,
            trailing_comma: None,
        });
    }

    /// `impl Tr for T` - `SUPERTYPE_OF` from `T` to `Tr`, the direction
    /// `find_implementations` walks.
    ///
    /// # Decision 8 (GM-361): a blanket impl starts its edge at the block
    ///
    /// The edge has to start at a node of *this* file, and for most impls
    /// that is `T`'s own declaration. Two shapes have no such node and never
    /// will, because they implement the trait for something that is not a
    /// declaration of this project at all:
    ///
    /// - `impl<'a, S: Sink> Sink for &'a mut S` - the self type is not a
    ///   path, so no name can be looked up;
    /// - `impl<S: Sink + ?Sized> Sink for Box<S>` - the head is a path, but
    ///   it is neither declared here nor imported, which is exactly what
    ///   [`Bound::Nothing`] means (see `resolve_bare`: "a type nothing here
    ///   declares or imports is almost always from another crate").
    ///
    /// Measured on ripgrep, those two were simply absent from
    /// `find_implementations("Sink")`, while their methods were present
    /// under `sink::<&'a mut S as Sink>::matched` - the block already has a
    /// *name* in this plugin's scheme ([`BlockCtx::prefix`]), it just had no
    /// node carrying it. So it gets one, and the edge starts there.
    ///
    /// The `Bound::There`/`Bound::Open` cases keep the old open site
    /// untouched: those are `impl Tr for T` where `T` is a declaration this
    /// project *does* make, in another file, and the answer a reader wants
    /// there is `T` - which the semantic tier's trait sweep already
    /// produces. Declaring a block node for them too would be a second row
    /// describing the same impl.
    ///
    /// `resolved` is the trait clause as [`Self::resolve_supertype`] read it,
    /// resolved once by the caller because the block's members need it too.
    #[allow(clippy::too_many_arguments)]
    fn supertype_edge(
        &mut self,
        item: Node,
        self_type: Node,
        trait_clause: Node,
        trait_bound: Option<Bound>,
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
        from: &str,
    ) {
        let segments = flatten_path(self_type, self.source);
        let subtype = segments
            .as_deref()
            .filter(|segments| segments.len() == 1)
            .and_then(path_tail)
            .and_then(|name| self.model.lookup_name(&module.key, name, Some(NodeKind::Type)))
            .map(|decl| decl.id.clone());
        if let Some(subtype) = subtype {
            if let Some(bound) = trait_bound {
                self.emit(
                    bound,
                    EdgeKind::SupertypeOf,
                    &subtype,
                    trait_clause,
                    module,
                    OpenSiteKind::Implementation,
                );
            }
            return;
        }

        // Nothing this project declares can be behind the self type, so the
        // impl block itself is the only honest start for the edge.
        let names_nothing = match segments.as_deref() {
            None => true,
            Some(segments) => {
                matches!(self.resolve_path(segments, module, block, Some(NodeKind::Type)), Bound::Nothing)
            }
        };
        if names_nothing {
            if let Some(subtype) = self.declare_impl_block(item, module, block) {
                if let Some(bound) = trait_bound {
                    self.emit(
                        bound,
                        EdgeKind::SupertypeOf,
                        &subtype,
                        trait_clause,
                        module,
                        OpenSiteKind::Implementation,
                    );
                }
                return;
            }
        }

        // The implemented type is declared in another file, so no edge of
        // this file may start at it - see the module doc, Decision 7.
        let name = segments
            .as_deref()
            .and_then(path_tail)
            .unwrap_or_else(|| text(self_type, self.source))
            .to_string();
        self.open_site(
            from,
            self_type,
            &name,
            module,
            OpenSiteKind::Implementation,
            EdgeKind::SupertypeOf,
            None,
        );
    }

    /// The node for an `impl Tr for T` block whose `T` names no declaration -
    /// see [`Self::supertype_edge`]'s Decision 8.
    ///
    /// Its name is the block's own prefix, `<&'a mut S as Sink>`, which is
    /// already the prefix every method of the block carries, so the block
    /// and its members read as one thing rather than two naming schemes. A
    /// `Type`, because that is the kind `find_implementations` reports and
    /// the kind the SDK bridge accepts as an implementor; `nativeKind` is
    /// `impl`, which is what tells it apart from a `struct`.
    ///
    /// A block inside a fn body is qualified by the fns it is inside, as
    /// rustc's def paths are (`m::first::<Nothing as Tr>`): two fns of one
    /// module may each declare a local `Nothing` with its own impl, and one
    /// shared name would make the two one node.
    ///
    /// The `#2`, `#3`, ... ordinal names an anonymous scope, as rustc's
    /// `{const#0}`, `{const#1}` do: a block whose name is already taken by
    /// another scope of this file - two `const _: () = { struct K; impl Tr
    /// for K {} };` in one module, or two `{ struct K; impl Tr for K {} }`
    /// blocks in one fn - is named with the next ordinal in source order
    /// (`m::<K as Tr>#2`), so it is a node of its own rather than dropped by
    /// [`Emitter::declare`]'s first-wins rule. A non-colliding block keeps
    /// its plain name.
    ///
    /// Blocks with one name in one scope (see [`impl_block_scope`]: the
    /// anonymous `{ }` blocks within a named owner, such as a fn or a module
    /// body) are one block, as with every other item: `#[cfg(a)]` and
    /// `#[cfg(not(a))]` alternatives are siblings, and the blocks nested in
    /// their bodies are one scope, so they resolve to the name the first of
    /// them was given.
    ///
    /// `public`, because a trait impl's reach is the trait's and the type's,
    /// never narrower - the same reasoning [`impl_block`] already applies to
    /// the block's members (Rust forbids a visibility modifier on either).
    fn declare_impl_block(
        &mut self,
        item: Node,
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
    ) -> Option<String> {
        let prefix = block.map(|block| block.prefix.clone())?;
        let base = self.impl_block_spec(item, module, prefix.clone());
        let key = (base.qualified_name.clone(), impl_block_scope(item));
        let mut spec = match self.impl_block_names.get(&key) {
            Some(name) => self.impl_block_spec(item, module, name.clone()),
            None => {
                let mut spec = base;
                let mut ordinal = 2;
                while self.emitter.is_declared(&spec) {
                    spec = self.impl_block_spec(item, module, format!("{prefix}#{ordinal}"));
                    ordinal += 1;
                }
                self.impl_block_names.insert(key, spec.name.clone());
                spec
            }
        };
        spec.signature = signature(item, self.source);
        spec.doc_comment = outer_doc_comment(item, self.source);
        Some(self.emitter.declare(spec, true))
    }

    /// The node [`Self::declare_impl_block`] declares for `item` under `name`.
    fn impl_block_spec(&self, item: Node, module: &ModuleCtx, name: String) -> NodeSpec {
        NodeSpec::with_path(
            NodeKind::Type,
            name.clone(),
            module.qualified_path(&self.fn_local_path(&name)),
            self.emitter.positions().node_range(item),
        )
        .native_kind("impl")
        .visibility(Visibility::Public)
        .in_container(module.key.clone(), module.parent.clone())
    }

    /// The name [`Self::declare_impl_block`] gave the impl block holding the
    /// member fn `member`, or `None` when the block is not a node of its own.
    /// It is the prefix the member's body is qualified by, so a block nested
    /// in a member of `<K as Tr>#2` reads `<K as Tr>#2::x::<M as U>` and not
    /// the first scope's `<K as Tr>::x::<M as U>`. Must be read with
    /// [`Self::enclosing_fns`] as it was when the block was declared.
    fn assigned_impl_block_name(&self, member: Node, module: &ModuleCtx, block: &BlockCtx) -> Option<String> {
        let item = member.parent()?.parent().filter(|owner| owner.kind() == "impl_item")?;
        if self.impl_block_names.is_empty() {
            return None;
        }
        let base = self.impl_block_spec(item, module, block.prefix.clone());
        self.impl_block_names.get(&(base.qualified_name, impl_block_scope(item))).cloned()
    }

    /// `name` as a path inside the fns the walk is in - see
    /// [`Self::enclosing_fns`] - or alone at module level.
    fn fn_local_path(&self, name: &str) -> QualifiedPath {
        let mut segments = self.enclosing_fns.iter().flat_map(|path| {
            path.segments().iter().enumerate().map(|(index, segment)| {
                let sep = if index == 0 { "::".to_string() } else { segment.sep.clone().unwrap_or_default() };
                (sep, segment.name.clone())
            })
        });
        let Some((_, first)) = segments.next() else { return QualifiedPath::root(name) };
        segments
            .fold(QualifiedPath::root(first), |path, (sep, segment)| path.child(sep, segment))
            .child("::", name)
    }

    fn supertype_to(&mut self, subtype: &str, supertype: Node, module: &ModuleCtx, block: Option<&BlockCtx>) {
        self.nested_path_imports(supertype, module);
        let Some(bound) = self.resolve_supertype(supertype, module, block) else { return };
        let subtype = subtype.to_string();
        self.emit(bound, EdgeKind::SupertypeOf, &subtype, supertype, module, OpenSiteKind::Implementation);
    }

    /// What a supertype clause (`Tr`, `m::Tr<X>`) names; `None` for a clause
    /// that spells no path.
    fn resolve_supertype(
        &self,
        supertype: Node,
        module: &ModuleCtx,
        block: Option<&BlockCtx>,
    ) -> Option<Bound> {
        let segments = flatten_path(supertype, self.source)?;
        #[cfg(test)]
        crate::census::push_ctx(crate::census::Ctx::Supertype);
        let bound = match segments.as_slice() {
            [Seg::Name(name)] if self.reaches_only_through_glob(name, module) => {
                #[cfg(test)]
                crate::census::record(crate::census::Reason::SupertypeViaGlob, name, &module.key);
                Bound::There {
                    target: container_target(&module.key, TargetKey::Name((*name).to_string()), &module.key),
                    name: (*name).to_string(),
                }
            }
            _ => self.resolve_path(&segments, module, block, Some(NodeKind::Type)),
        };
        #[cfg(test)]
        crate::census::pop_ctx();
        Some(bound)
    }

    /// GM-537: whether a bare trait name in a supertype clause can only have
    /// come in through a glob `use` of this module - nothing here binds,
    /// declares or imports it by item, and the module has a glob.
    ///
    /// Such a clause is addressed as a `name` key in the module itself; core
    /// follows the module's private `*` re-export row to the declaring
    /// container (through further re-exports), and refuses when two globs
    /// both offer the name. Only supertype clauses get this: a bare *type*
    /// elsewhere (`Vec`, `String`) stays unaddressed (Decision 7), while a
    /// trait clause is rare enough to afford a placeholder that may not link
    /// (`impl Display for X` under `use super::*`).
    fn reaches_only_through_glob(&self, name: &str, module: &ModuleCtx) -> bool {
        name != "Self"
            && !self.scopes.binds(name)
            && self.model.has_glob(&module.key)
            && self.model.lookup_name(&module.key, name, Some(NodeKind::Type)).is_none()
            && self.model.lookup_import(&module.key, name).is_none()
    }

    /// `impl Tr for T { fn m() }` - `SUPERTYPE_OF` from `<T as Tr>::m` to
    /// `Tr::m`, the method the member implements, so a caller
    /// of the trait method can be found from the impl's.
    ///
    /// Only for a trait this project declares: `trait_bound` is the clause's
    /// own resolution, and a trait from another crate (`Bound::Nothing`)
    /// has no node to land on. A trait that reaches the module only through
    /// a glob `use` (GM-537) resolves to a `name` placeholder in the module
    /// itself, so `Tr::m` is addressed through the module too - core walks
    /// the head `Tr` through the glob to the declaring container. An unresolved clause (`Bound::Open`) gets no
    /// member edge either: its open site would be answered with the trait
    /// itself, not the trait's method. The member's address is the clause's
    /// path plus one `::m` segment, resolved the way a written `Tr::m` path
    /// is - same-file `Here`, otherwise a `qualifiedName` placeholder.
    fn member_supertypes(
        &mut self,
        body: Node,
        trait_clause: Node,
        trait_bound: &Bound,
        module: &ModuleCtx,
        block: &BlockCtx,
    ) {
        if !matches!(trait_bound, Bound::Here(_) | Bound::There { .. }) {
            return;
        }
        let Some(segments) = flatten_path(trait_clause, self.source) else { return };
        let mut cursor = body.walk();
        for member in body.named_children(&mut cursor) {
            if member.kind() != "function_item" {
                continue;
            }
            let (Some(name_node), Some(id)) =
                (member.child_by_field_name("name"), self.declaration_id(member, module, Some(block)))
            else {
                continue;
            };
            let mut path = segments.clone();
            path.push(Seg::Name(text(name_node, self.source)));
            let bound = self.resolve_path(&path, module, Some(block), Some(NodeKind::Function));
            self.edge(bound, EdgeKind::SupertypeOf, &id, name_node);
        }
    }
}

/// The scope an impl block sits in, as [`Bodies::impl_block_names`] keys it:
/// for each `{ }` block around it, innermost first, that block's ordinal
/// among the blocks of its owner (the enclosing fn, module or file), counted
/// in source order without descending into nested owners. The key does not
/// depend on byte offsets, so the bodies of `#[cfg]` alternatives that merge
/// into one node are one scope, while distinct blocks of one owner stay
/// distinct.
fn impl_block_scope(item: Node) -> Vec<u32> {
    let mut key = Vec::new();
    let mut node = item.parent();
    while let Some(current) = node {
        if current.kind() == "block" {
            key.push(block_ordinal(current));
        }
        node = current.parent();
    }
    key
}

fn is_scope_owner(node: Node) -> bool {
    matches!(node.kind(), "function_item" | "source_file" | "mod_item")
}

fn block_ordinal(block: Node) -> u32 {
    let mut owner = block.parent();
    while let Some(o) = owner {
        if is_scope_owner(o) {
            break;
        }
        owner = o.parent();
    }
    let Some(owner) = owner else { return 0 };
    let mut count = 0;
    count_blocks_before(owner, block, &mut count);
    count
}

fn count_blocks_before(node: Node, target: Node, count: &mut u32) -> bool {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.id() == target.id() {
            return true;
        }
        if child.start_byte() > target.start_byte() {
            return true;
        }
        if is_scope_owner(child) {
            continue;
        }
        if child.kind() == "block" {
            *count += 1;
        }
        if count_blocks_before(child, target, count) {
            return true;
        }
    }
    false
}

/// What a typed receiver is, for the census: a local, a field, or a call,
/// seen through `&` and parentheses.
#[cfg(test)]
fn receiver_shape(value: Node) -> crate::census::Shape {
    match value.kind() {
        "reference_expression" => {
            value.child_by_field_name("value").map_or(crate::census::Shape::Local, receiver_shape)
        }
        "parenthesized_expression" => {
            value.named_child(0).map_or(crate::census::Shape::Local, receiver_shape)
        }
        "field_expression" => crate::census::Shape::Field,
        "call_expression" | "try_expression" => crate::census::Shape::Chain,
        _ => crate::census::Shape::Local,
    }
}
