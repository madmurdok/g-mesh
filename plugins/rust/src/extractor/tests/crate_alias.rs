//! A crate re-exported or imported under another name (`pub use wirec as
//! wire;`): the alias binds inside the module, a `pub` one is republished as
//! a named row keyed `*` that core reads as "`wire` here is the module
//! `wirec`", and every placeholder carries a `scopePath` core can rebase.
//!
//! Its own module; the helpers are the parent's. Every test is a workspace of
//! two packages so that the aliased crate is one this project models.

use g_mesh_plugin_sdk::wire::{EdgeKind, TargetKey, TargetScope, Visibility};

use super::{container, reexport_rows, Crate, Graph};

/// `core1` (the crate under test, whose `lib.rs` is `lib`) beside `wirec`.
fn workspace(lib: &str) -> Crate {
    Crate::new(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"core1\", \"wirec\"]\n"),
        ("core1/Cargo.toml", "[package]\nname = \"core1\"\nversion = \"0.1.0\"\n"),
        ("core1/src/lib.rs", lib),
        ("wirec/Cargo.toml", "[package]\nname = \"wirec\"\nversion = \"0.1.0\"\n"),
        ("wirec/src/lib.rs", "pub fn make_edge() {}\n"),
    ])
}

/// The `(published name, target, visibility)` of every `reexport` row of
/// `graph` that names a module: key `*`, published under a name other than
/// `*` (a glob publishes `*` too).
fn crate_rows(graph: &Graph) -> Vec<(String, (TargetScope, TargetKey), Visibility)> {
    reexport_rows(graph)
        .into_iter()
        .filter(|(_, published, _, _)| published != "*")
        .filter(|(_, _, (_, key), _)| *key == TargetKey::Name("*".into()))
        .map(|(_, published, target, visibility)| (published, target, visibility))
        .collect()
}

fn named_crate_row(published: &str) -> (String, (TargetScope, TargetKey), Visibility) {
    (published.to_string(), (container("wirec"), TargetKey::Name("*".into())), Visibility::File)
}

/// A call through each spelling of a crate alias lands on a placeholder
/// addressed at the aliased crate's container, not dropped.
///
/// Control: make `Declarer::bind_crate_alias` bind nothing - no call is a
/// placeholder.
#[test]
fn a_call_through_a_crate_alias_is_addressed_at_the_aliased_crate() {
    let krate = workspace(
        "use wirec as w1;\nuse wirec::{self as w2};\nextern crate wirec as w3;\n\
         pub fn one() { w1::make_edge(); }\npub fn two() { w2::make_edge(); }\npub fn three() { w3::make_edge(); }\n",
    );
    let graph = krate.extract("core1/src/lib.rs");
    // One placeholder per address, one edge from each caller.
    let placeholder = graph.placeholder("pending_symbol", "make_edge");
    assert_eq!(graph.target_of(placeholder), (container("wirec"), TargetKey::Name("make_edge".into())));
    for caller in ["one", "two", "three"] {
        let from = graph.node(caller).id.clone();
        let calls = graph.edges(EdgeKind::Calls);
        assert!(calls.iter().any(|edge| edge.from_id == from && edge.to_id == placeholder.id), "{caller}");
    }
}

/// `pub use krate as x;` and `pub extern crate krate as x;` republish the
/// crate: a `file`-visible row published `x`, aimed at the crate's container
/// under the key `*`.
///
/// Control: make `Declarer::republish_crate` emit nothing - no row.
#[test]
fn a_pub_crate_alias_is_republished_as_a_named_row_keyed_star() {
    let krate = workspace("pub use wirec as wire;\npub extern crate wirec as wire2;\n");
    let rows = crate_rows(&krate.extract("core1/src/lib.rs"));
    assert_eq!(rows, vec![named_crate_row("wire"), named_crate_row("wire2")]);
}

/// A private alias, a bare `pub use wirec;` and an alias of a crate the
/// project does not model publish nothing.
///
/// Control: drop the `visibility_modifier(..).is_some()` test in
/// `extern_crate`, or `republishes` in `use_leaf` - the private rows appear.
#[test]
fn only_a_pub_alias_of_a_modelled_crate_is_republished() {
    let krate = workspace(
        "use wirec as private_alias;\npub use wirec;\npub use serde as external;\n\
         extern crate wirec as private_extern;\n",
    );
    assert_eq!(crate_rows(&krate.extract("core1/src/lib.rs")), Vec::new());
}

/// A placeholder in a module two or more segments deep carries the
/// segments of its container key; a root-level one carries none. The path
/// joins back to the key exactly, which is the promise core relies on.
///
/// Control: make `emit::scope_path` return `None` - no placeholder has a path.
#[test]
fn a_placeholder_carries_its_containers_segments_as_a_scope_path() {
    let krate = Crate::new(&[
        ("src/lib.rs", "pub mod a;\npub fn root() { a::f(); }\n"),
        ("src/a.rs", "pub mod b;\npub fn f() { b::g(); }\n"),
        ("src/a/b.rs", "pub fn g() {}\n"),
    ]);
    let in_a = krate.extract("src/a.rs");
    let target = in_a.placeholder("pending_symbol", "g").target.clone().unwrap();
    assert_eq!(target.scope, container("krate::a::b"));
    let path = target.scope_path.expect("a three-segment scope has a path");
    assert_eq!(path.display(), "krate::a::b");
    assert_eq!(path.len(), 3);
    assert_eq!(path.check_joins_to("krate::a::b"), Ok(()));

    let in_root = krate.extract("src/lib.rs");
    let target = in_root.placeholder("pending_symbol", "f").target.clone().unwrap();
    assert_eq!(target.scope, container("krate::a"));
    assert_eq!(target.scope_path.expect("a two-segment scope has a path").len(), 2);
}
