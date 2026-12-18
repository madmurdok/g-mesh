//! `IMPORTS` edges for the module dependencies a `use` at module level does
//! not show: a `use` inside a fn body, closure or block, and a module path
//! written inline (`crate::a::b::f()`), in a macro's arguments, in a trait
//! clause, a supertrait bound, a qualified self or an attribute; and a
//! known external crate named only inline (`serde_json::to_string(x)`).
//!
//! Its own module, so these tests stay apart from the parent file's; the
//! helpers are the parent's.

use g_mesh_plugin_sdk::wire::EdgeKind;

use super::{reexport_rows, Crate};

/// A crate whose module `c` is the file under test and whose other modules
/// are the targets: `a` (with the child module `a::b`), `d`.
fn crate_with_c(c: &str) -> Crate {
    Crate::new(&[
        ("src/lib.rs", "pub mod a;\npub mod c;\npub mod d;\n"),
        (
            "src/a.rs",
            "pub mod b;\npub fn f() {}\npub struct T;\nimpl T { pub fn new() -> T { T } }\n\
             pub trait Tr { fn m(&self); }\npub trait Sup {}\n",
        ),
        ("src/a/b.rs", "pub fn f() {}\n"),
        ("src/d.rs", "pub struct S2;\n"),
        ("src/c.rs", c),
    ])
}

/// The distinct `IMPORTS` targets of `src/c.rs`, sorted.
fn imported_by_c(c: &str) -> Vec<String> {
    let krate = crate_with_c(c);
    let graph = krate.extract("src/c.rs");
    let mut targets = graph.targets(EdgeKind::Imports, "src/c.rs");
    targets.dedup();
    targets
}

fn modules(keys: &[&str]) -> Vec<String> {
    keys.iter().map(|key| format!("resolved_module krate::{key}::*")).collect()
}

/// A `use` in a closure, a fn body or a nested block imports like a module
/// level one (`get_dependencies` is answered from `IMPORTS` edges).
///
/// Control: make `Bodies::visit`'s `use_declaration` arm do nothing - every
/// case below reads empty.
#[test]
fn a_use_inside_a_closure_fn_body_or_block_draws_the_imports_edge() {
    let cases = [
        ("closure", "pub fn go() { let g = || { use crate::a::f; f() }; g(); }\n", vec!["a"]),
        ("fn body", "pub fn go() { use crate::a::b::f; f() }\n", vec!["a::b"]),
        ("nested block", "pub fn go() { { use crate::a::T; let _ = T; } }\n", vec!["a"]),
    ];
    for (label, source, expected) in cases {
        assert_eq!(imported_by_c(source), modules(&expected), "{label}");
    }
}

/// A module-level `use` still draws exactly its own edges, and a block `use`
/// binds no name in the module (no `reexport` for it).
///
/// Control: have `Declarer` skip module-level `use` - the first assertion
/// reads empty.
#[test]
fn a_module_level_use_is_unchanged() {
    let krate = crate_with_c("pub use crate::a::f;\npub fn go() { f() }\n");
    let graph = krate.extract("src/c.rs");
    assert_eq!(graph.targets(EdgeKind::Imports, "src/c.rs"), modules(&["a"]));
    assert_eq!(reexport_rows(&graph).len(), 1);

    let krate = crate_with_c("pub fn go() { use crate::a::f; f() }\n");
    let graph = krate.extract("src/c.rs");
    assert_eq!(graph.targets(EdgeKind::Imports, "src/c.rs"), modules(&["a"]));
    assert!(reexport_rows(&graph).is_empty(), "a block `use` binds no name in the module");
}

/// `crate::a::b::f()` imports `a::b`; `crate::a::T::new()` imports `a`, the
/// type segment stripped.
///
/// Control: make `Bodies::path_import` return at once - both read empty.
/// Control for the type strip: skip `is_type_qualifier` there - the second
/// stops being exactly `a`.
#[test]
fn an_inline_module_path_imports_the_module_it_goes_through() {
    assert_eq!(imported_by_c("pub fn go() { crate::a::b::f(); }\n"), modules(&["a::b"]));
    assert_eq!(imported_by_c("pub fn go() { let _ = crate::a::T::new(); }\n"), modules(&["a"]));
}

/// A path through a child module (`b::f()` in `a`) imports it; a path
/// through the file's own module imports nothing.
///
/// Control: drop the `container == module.key` test in `path_import` - the
/// own-module case gains an edge onto itself.
#[test]
fn a_child_module_path_imports_the_child_and_an_own_module_path_nothing() {
    let krate = Crate::new(&[
        ("src/lib.rs", "pub mod a;\n"),
        ("src/a.rs", "pub mod b;\npub fn f() {}\npub fn run() { b::f(); }\n"),
        ("src/a/b.rs", "pub fn f() {}\n"),
    ]);
    let graph = krate.extract("src/a.rs");
    assert_eq!(graph.targets(EdgeKind::Imports, "src/a.rs"), modules(&["a::b"]));

    let krate = Crate::new(&[
        ("src/lib.rs", "pub mod a;\n"),
        ("src/a.rs", "pub fn f() {}\npub fn run() { crate::a::f(); self::f(); }\n"),
    ]);
    let graph = krate.extract("src/a.rs");
    assert!(graph.targets(EdgeKind::Imports, "src/a.rs").is_empty(), "{:#?}", graph.names());
}

/// Paths in a macro's arguments, nested macros included, import their
/// modules (a token tree has no path nodes).
///
/// Control: drop the `token_tree` loop after the `match` in `Bodies::visit`'s
/// expression walk - the macro cases read empty.
#[test]
fn a_path_in_macro_arguments_imports_its_module() {
    assert_eq!(
        imported_by_c("pub fn go() { println!(\"{}\", crate::a::T::new()); }\n"),
        modules(&["a"]),
        "a type-qualified path in a macro"
    );
    assert_eq!(
        imported_by_c("pub fn go() { let _ = vec![format!(\"{}\", crate::a::b::f())]; }\n"),
        modules(&["a::b"]),
        "a path inside a nested macro"
    );
    assert_eq!(
        imported_by_c("pub fn go() { println!(\"{} {}\", crate::a::f(), crate::d::S2); }\n"),
        modules(&["a", "d"])
    );
}

/// An impl's trait clause, its self type and a supertrait bound each draw an
/// edge.
///
/// Control: remove the two `nested_path_imports` calls in the impl branch of
/// `Bodies` - the first two cases read empty; remove the one in
/// `supertype_to` - the third does.
#[test]
fn impl_clauses_and_supertrait_bounds_import_their_modules() {
    assert_eq!(
        imported_by_c("pub struct L;\nimpl crate::a::Tr for L { fn m(&self) {} }\n"),
        modules(&["a"]),
        "trait clause"
    );
    assert_eq!(imported_by_c("impl crate::d::S2 { pub fn z() {} }\n"), modules(&["d"]), "self type");
    assert_eq!(imported_by_c("pub trait X: crate::a::Sup {}\n"), modules(&["a"]), "supertrait bound");
}

/// `<S as crate::a::Tr>::m()` imports the paths on both sides of `as`.
///
/// Control: remove the `nested_path_imports` loop in `Bodies::path_use`'s
/// `flatten_path` fallback - reads empty.
#[test]
fn a_qualified_self_path_imports_both_of_its_paths() {
    assert_eq!(
        imported_by_c("pub fn go(s: &crate::d::S2) { <crate::d::S2 as crate::a::Tr>::m(s); }\n"),
        modules(&["a", "d"])
    );
}

/// `pub(in crate::a)` names a visibility, not a dependency.
///
/// Control: drop the `visibility_modifier` guard in `path_import` - an edge
/// onto `a` appears.
#[test]
fn a_restricted_visibility_path_draws_no_edge() {
    assert!(imported_by_c("pub(in crate::a) fn h() {}\n").is_empty());
}

/// `#[derive(crate::a::D)]` and an attribute's own path and arguments import
/// their modules.
///
/// Control: drop the `attribute_imports` call in `Bodies::visit` - reads
/// empty.
#[test]
fn attribute_paths_and_arguments_import_their_modules() {
    assert_eq!(imported_by_c("#[derive(crate::a::D)]\npub struct X;\n"), modules(&["a"]), "derive argument");
    assert_eq!(
        imported_by_c("#[crate::d::attr(crate::a::arg)]\npub fn q() {}\n"),
        modules(&["a", "d"]),
        "attribute path and argument"
    );
}

/// The package manifest the crate-path tests share: one crate per
/// dependency table.
const MANIFEST: &str = "[package]\nname = \"krate\"\nversion = \"0.1.0\"\n\n\
                        [dependencies]\nserde_json = \"1\"\n\n\
                        [dev-dependencies]\ntempfile = \"3\"\n\n\
                        [build-dependencies]\ncc = \"1\"\n";

/// The `IMPORTS` targets of `path` in a crate of `files` under [`MANIFEST`],
/// sorted and not deduplicated.
fn imports_of(files: &[(&str, &str)], path: &str) -> Vec<String> {
    let mut all = vec![("Cargo.toml", MANIFEST)];
    all.extend_from_slice(files);
    Crate::new(&all).extract(path).targets(EdgeKind::Imports, path)
}

/// The `IMPORTS` targets of `src/c.rs`, a module of a crate with no other
/// modules, under [`MANIFEST`].
fn imports_of_c(c: &str) -> Vec<String> {
    imports_of(&[("src/lib.rs", "pub mod c;\n"), ("src/c.rs", c)], "src/c.rs")
}

fn crates(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| format!("external_module {name}")).collect()
}

/// A Cargo dependency named only inline, with no `use`, is a dependency of
/// the file: one edge onto its `external_module`, for `[dependencies]` and
/// `[dev-dependencies]` alike.
///
/// Control: restore the `Container`-only `let ... else { return }` in
/// `Bodies::path_import` - both read empty.
#[test]
fn a_dependency_named_only_inline_draws_an_edge_onto_its_crate() {
    assert_eq!(imports_of_c("pub fn go() { serde_json::to_string(&1).ok(); }\n"), crates(&["serde_json"]));
    assert_eq!(
        imports_of_c("pub fn go() { tempfile::tempdir().ok(); }\n"),
        crates(&["tempfile"]),
        "dev-dependency"
    );
}

/// `std` and `core` need no Cargo entry: the crate's manifest has none.
///
/// Controls: restore the `Container`-only `let ... else { return }` in
/// `Bodies::path_import`, or leave `SYSROOT_CRATES` out of
/// `Bodies::is_known_crate` (Cargo dependencies only) - reads empty.
#[test]
fn a_sysroot_crate_named_only_inline_draws_an_edge_with_no_cargo_entry() {
    let krate = Crate::new(&[
        ("src/lib.rs", "pub mod c;\n"),
        (
            "src/c.rs",
            "pub fn go() {\n    let mut v = vec![1];\n    let _ = std::mem::take(&mut v);\n    \
             let (mut a, mut b) = (1, 2);\n    core::mem::swap(&mut a, &mut b);\n}\n",
        ),
    ]);
    assert_eq!(krate.extract("src/c.rs").targets(EdgeKind::Imports, "src/c.rs"), crates(&["core", "std"]));
}

/// A macro's own path and a path in a macro's arguments each name the crate.
///
/// Control: restore the `Container`-only `let ... else { return }` in
/// `Bodies::path_import` - both read empty.
#[test]
fn a_crate_path_in_a_macro_or_its_arguments_draws_the_crate_edge() {
    assert_eq!(
        imports_of_c("pub fn go() { let _ = serde_json::json!({ \"a\": 1 }); }\n"),
        crates(&["serde_json"]),
        "macro path"
    );
    assert_eq!(
        imports_of_c("pub fn go() -> String { format!(\"{}\", serde_json::to_string(&1).unwrap()) }\n"),
        crates(&["serde_json"]),
        "macro argument"
    );
}

/// A root that is no known crate draws nothing: a crate missing from the
/// manifest, a primitive type, and a project module a glob `use` brought in.
///
/// Control: drop the `is_known_crate` gate from `Bodies::path_import` (an
/// edge for every `ExternalCrate`) - `nodep` and `u32` rows appear; `schema`
/// stays out through the glob-shadow check.
#[test]
fn a_root_that_is_no_known_crate_draws_no_crate_edge() {
    assert!(imports_of_c("pub fn go() { nodep::f(); }\n").is_empty(), "not in Cargo.toml");
    assert!(imports_of_c("pub fn go() -> u32 { u32::MAX }\n").is_empty(), "primitive");
    let glob = imports_of(
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            ("src/a.rs", "pub mod schema;\n"),
            ("src/a/schema.rs", "pub fn f() {}\n"),
            ("src/c.rs", "use crate::a::*;\npub fn go() { schema::f(); }\n"),
        ],
        "src/c.rs",
    );
    assert_eq!(glob, modules(&["a"]), "a glob-reached project module is no crate");
}

/// A file that `use`s a crate and names it inline three times depends on it
/// once: one `IMPORTS` edge and one `external_module` node.
#[test]
fn a_crate_used_and_named_inline_is_one_edge_and_one_node() {
    let krate = Crate::new(&[
        ("Cargo.toml", MANIFEST),
        ("src/lib.rs", "pub mod c;\n"),
        (
            "src/c.rs",
            "use serde_json::Value;\n\
             pub fn go() -> Value {\n    let _ = serde_json::to_string(&1);\n    \
             let _ = serde_json::to_string(&2);\n    serde_json::json!(null)\n}\n",
        ),
    ]);
    let graph = krate.extract("src/c.rs");
    assert_eq!(graph.targets(EdgeKind::Imports, "src/c.rs"), crates(&["serde_json"]));
    let nodes = graph
        .0
        .nodes
        .iter()
        .filter(|node| node.native_kind.as_deref() == Some("external_module") && node.name == "serde_json")
        .count();
    assert_eq!(nodes, 1, "{:#?}", graph.names());
}

/// A file outside the lib/bin targets (an integration test, an example, a
/// bench, the build script) depends on its package's crates from every
/// dependency table; an unknown root still draws nothing.
///
/// Control: make `ProjectContext::is_dependency` answer `false` for an
/// `orphan:` key - only `std` is left.
#[test]
fn a_test_example_bench_or_build_script_draws_its_package_dependencies() {
    let lib = ("src/lib.rs", "pub fn f() {}\n");
    assert_eq!(
        imports_of(
            &[
                lib,
                ("tests/it.rs", "fn t() { let _ = tempfile::tempdir(); serde_json::to_string(&1).ok(); }\n")
            ],
            "tests/it.rs"
        ),
        crates(&["serde_json", "tempfile"]),
        "integration test"
    );
    assert_eq!(
        imports_of(
            &[lib, ("examples/ex.rs", "fn main() { serde_json::to_string(&1).ok(); }\n")],
            "examples/ex.rs"
        ),
        crates(&["serde_json"]),
        "example"
    );
    assert_eq!(
        imports_of(
            &[lib, ("benches/b.rs", "fn main() { serde_json::to_string(&1).ok(); }\n")],
            "benches/b.rs"
        ),
        crates(&["serde_json"]),
        "bench"
    );
    assert_eq!(
        imports_of(&[lib, ("build.rs", "fn main() { cc::Build::new(); std::mem::drop(1); }\n")], "build.rs"),
        crates(&["cc", "std"]),
        "build script"
    );
    assert!(
        imports_of(&[lib, ("tests/it.rs", "fn t() { nodep::f(); }\n")], "tests/it.rs").is_empty(),
        "not in Cargo.toml"
    );
}

/// A workspace member's integration test reads its own package's manifest,
/// not the workspace root package's.
///
/// Control: make `ProjectContext::is_dependency` answer `false` for an
/// `orphan:` key - reads empty.
#[test]
fn a_member_packages_test_draws_its_own_package_dependencies() {
    let krate = Crate::new(&[
        (
            "Cargo.toml",
            "[package]\nname = \"krate\"\nversion = \"0.1.0\"\n\n[workspace]\nmembers = [\"crates/a\"]\n\n\
             [dependencies]\nserde_json = \"1\"\n",
        ),
        ("src/lib.rs", "pub fn f() {}\n"),
        (
            "crates/a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dev-dependencies]\ntempfile = \"3\"\n",
        ),
        ("crates/a/src/lib.rs", "pub fn g() {}\n"),
        ("crates/a/tests/t.rs", "fn t() { let _ = tempfile::tempdir(); serde_json::to_string(&1).ok(); }\n"),
    ]);
    let path = "crates/a/tests/t.rs";
    assert_eq!(krate.extract(path).targets(EdgeKind::Imports, path), crates(&["tempfile"]));
}

/// In a module with a glob `use`, a crate name that is also a project module
/// of the crate (`pub mod core;`, `pub mod serde_json;` beside a
/// `serde_json` dependency) may name that module: no crate edge.
///
/// Control: drop the `glob_may_shadow_crate` check from
/// `Bodies::path_import` - `core` and `serde_json` crate rows appear.
#[test]
fn a_crate_name_a_glob_may_bind_to_a_project_module_draws_no_crate_edge() {
    for name in ["core", "serde_json"] {
        let lib = format!("pub mod c;\npub mod {name};\n");
        let module = format!("src/{name}.rs");
        let c = format!("use crate::*;\npub fn go() {{ {name}::f(); }}\n");
        let targets = imports_of(
            &[("src/lib.rs", lib.as_str()), (module.as_str(), "pub fn f() {}\n"), ("src/c.rs", c.as_str())],
            "src/c.rs",
        );
        assert_eq!(targets, vec!["resolved_module krate::*".to_string()], "{name}");
    }
}

/// A glob module with no project module of a crate's name still draws its
/// sysroot and dependency crate edges.
#[test]
fn a_glob_module_still_draws_crate_edges_no_project_module_shadows() {
    let targets = imports_of(
        &[
            ("src/lib.rs", "pub mod a;\npub mod c;\n"),
            ("src/a.rs", "pub fn f() {}\n"),
            (
                "src/c.rs",
                "use crate::a::*;\npub fn go() { std::mem::drop(1); serde_json::to_string(&1).ok(); }\n",
            ),
        ],
        "src/c.rs",
    );
    let mut expected = crates(&["serde_json", "std"]);
    expected.extend(modules(&["a"]));
    assert_eq!(targets, expected);
}
