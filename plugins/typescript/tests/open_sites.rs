//! The open sites the structural pass leaves for a semantic tier, through the
//! full extractor: namespace member uses, overload calls and receiver calls.

mod common;

use common::{extract, extract_in, position, Graph};
use g_mesh_plugin_sdk::ids::edge_id;
use g_mesh_plugin_sdk::wire::EdgeKind::{self, Calls, References};
use g_mesh_plugin_sdk::wire::Position;
use g_mesh_plugin_sdk::OpenSiteKind::{OverloadCall, ReceiverCall, Reference};

const PATH: &str = "src/a.ts";

/// The module every namespace import in these tests reaches.
const B: &str =
    "export function m() {}\nexport function top() {}\nexport const v = 1;\nexport const r = 1;\n";

fn with_b(source: &str) -> Graph {
    extract_in(&[(PATH, source), ("src/b.ts", B)], PATH)
}

/// `needle`'s first occurrence, moved right by `offset` characters.
fn at(source: &str, needle: &str, offset: u32) -> Position {
    let start = position(source, needle, 0);
    Position { line: start.line, col: start.col + offset }
}

/// `items` in a fixed order, for comparing sites whose order the code does
/// not promise.
fn sorted<T: std::fmt::Debug>(mut items: Vec<T>) -> Vec<T> {
    items.sort_by_key(|item| format!("{item:?}"));
    items
}

// --- namespace member uses ------------------------------------------------------

#[test]
fn a_namespace_member_use_is_a_reference_site_that_calls_only_inside_a_function() {
    let source =
        "import * as ns from \"./b\";\nns.v;\nns.top();\nfunction g() {\n  ns.m();\n  return ns.r;\n}\n";
    let graph = with_b(source);
    let sites: Vec<_> = graph
        .sites(Reference)
        .into_iter()
        .map(|site| {
            (
                graph.label(&site.from_id),
                site.name.clone(),
                site.edge_kind,
                site.position,
                site.replaces.clone(),
            )
        })
        .collect();
    let expected = vec![
        ("<file>".to_string(), "v".to_string(), References, at(source, "ns.v", 3), None),
        ("<file>".to_string(), "top".to_string(), References, at(source, "ns.top", 3), None),
        ("g".to_string(), "m".to_string(), Calls, at(source, "ns.m", 3), None),
        ("g".to_string(), "r".to_string(), References, at(source, "ns.r", 3), None),
    ];
    assert_eq!(sorted(sites), sorted(expected));
    assert!(graph.sites(ReceiverCall).is_empty(), "{:?}", graph.site_summary(ReceiverCall));
}

#[test]
fn a_local_or_a_declaration_of_the_namespace_name_suppresses_its_site() {
    let local = with_b("import * as ns from \"./b\";\nfunction h(ns) { ns.m(); return ns.v; }\n");
    assert!(local.sites(Reference).is_empty(), "{:?}", local.site_summary(Reference));
    let declared = with_b("import * as ns from \"./b\";\nfunction ns() {}\nns.v;\n");
    assert!(declared.sites(Reference).is_empty(), "{:?}", declared.site_summary(Reference));
}

#[test]
fn a_namespace_import_of_no_project_file_leaves_no_reference_site() {
    let graph = with_b("import * as ext from \"lodash\";\next.v;\n");
    assert!(graph.sites(Reference).is_empty(), "{:?}", graph.site_summary(Reference));
}

#[test]
fn a_member_access_outside_a_call_is_recorded_and_its_object_still_walked() {
    let graph = with_b(
        "import * as ns from \"./b\";\n\
         function f() { return {}; }\n\
         const cfg = {};\n\
         function g() { const a = ns.v; const b = f().p; return cfg.q; }\n",
    );
    assert_eq!(graph.site_summary(Reference), vec![("g".to_string(), "v".to_string(), References)]);
    assert_edge!(graph, Calls, "g", "f");
    assert_edge!(graph, References, "g", "cfg");
}

// --- overload calls ------------------------------------------------------------

#[test]
fn each_call_of_an_overload_set_is_one_overload_call_site_refining_its_edge() {
    let source = "function o(a: string): void;\n\
                  function o(a: number): void;\n\
                  function o(a: any) {}\n\
                  function s() {}\n\
                  function g() { o(\"x\"); o(1); s(); }\n\
                  o(2);\n";
    let graph = extract(PATH, source);
    let calls = edge_id(&graph.id("g"), Calls, &graph.id("o"), None);
    assert!(graph.graph.edges.iter().any(|edge| edge.id == calls), "{:?}", graph.pairs(Calls));
    let sites: Vec<_> = graph
        .sites(OverloadCall)
        .into_iter()
        .map(|site| {
            (
                graph.label(&site.from_id),
                site.name.clone(),
                site.edge_kind,
                site.position,
                site.replaces.clone(),
            )
        })
        .collect();
    let expected = vec![
        ("g".to_string(), "o".to_string(), Calls, at(source, "o(\"x\")", 0), Some(calls.clone())),
        ("g".to_string(), "o".to_string(), Calls, at(source, "o(1)", 0), Some(calls.clone())),
    ];
    assert_eq!(sorted(sites), sorted(expected));
}

#[test]
fn a_call_of_an_imported_function_is_an_overload_call_site() {
    let source = "import { m } from \"./b\";\nfunction k() { m(); }\nm();\n";
    let graph = with_b(source);
    let pending = graph.id("pending_symbol:src/b.ts#m");
    let calls = edge_id(&graph.id("k"), Calls, &pending, None);
    let sites: Vec<_> = graph
        .sites(OverloadCall)
        .into_iter()
        .map(|site| (graph.label(&site.from_id), site.position, site.replaces.clone()))
        .collect();
    assert_eq!(sites, vec![("k".to_string(), at(source, "m();", 0), Some(calls))]);
}

// --- receiver calls ------------------------------------------------------------

#[test]
fn a_call_through_an_unknown_receiver_is_a_receiver_call_site() {
    let source = "class X { static m() {} }\n\
                  const a = { b: { m() {} } };\n\
                  function f() { return a; }\n\
                  function g(X) { a.b.m(); f().n(); unknown.u(); X.m(); }\n\
                  function h() { new Unknown(); new X(); }\n\
                  X.m();\n\
                  unknown.top();\n\
                  const z = unknown.w();\n";
    let graph = extract(PATH, source);
    let sites: Vec<_> = graph
        .sites(ReceiverCall)
        .into_iter()
        .map(|site| {
            (
                graph.label(&site.from_id),
                site.name.clone(),
                site.edge_kind,
                site.position,
                site.replaces.clone(),
            )
        })
        .collect();
    let site = |from: &str, name: &str, needle: &str, offset: u32| {
        (from.to_string(), name.to_string(), Calls, at(source, needle, offset), None)
    };
    let expected = vec![
        site("g", "m", "a.b.m()", 4),
        site("g", "n", "f().n()", 4),
        site("g", "u", "unknown.u", 8),
        site("g", "m", "X.m(); }", 2),
        site("<file>", "top", "unknown.top", 8),
        site("z", "w", "unknown.w", 8),
    ];
    assert_eq!(sorted(sites), sorted(expected));
    assert_edge!(graph, References, "<file>", "X.m");
    assert_no_edge!(graph, Calls, "g", "X.m");
}

#[test]
fn receiver_calls_are_folded_into_their_callers_untyped_calls() {
    let graph = extract(PATH, "function g(x) { x.m(); }\nunknown.top();\n");
    assert_eq!(graph.sites(ReceiverCall).len(), 2, "{:?}", graph.site_summary(ReceiverCall));
    let untyped: Vec<(&str, Vec<String>)> = graph
        .graph
        .nodes
        .iter()
        .filter(|node| !node.untyped_calls.is_empty())
        .map(|node| (node.name.as_str(), node.untyped_calls.clone()))
        .collect();
    let file_name = PATH.rsplit('/').next().unwrap_or(PATH);
    assert_eq!(untyped, vec![(file_name, vec!["top".to_string()]), ("g", vec!["m".to_string()])]);
}

// --- trailing commas (GM-518) ---------------------------------------------------

/// What an argument list the extractor cannot vouch for records: a position
/// no file reaches, so no bridge can find a `,` there.
const UNREADABLE: Position = Position { line: u32::MAX, col: u32::MAX };

/// Where the `,` ending `needle` is written: the last `,` of the first
/// occurrence of `needle`, in characters.
fn comma_in(source: &str, needle: &str) -> Position {
    let (start, _) = source.match_indices(needle).next().unwrap_or_else(|| panic!("{needle:?}"));
    let comma = start + needle.rfind(',').unwrap_or_else(|| panic!("no comma in {needle:?}"));
    let before = &source[..comma];
    Position {
        line: before.matches('\n').count() as u32,
        col: before.rsplit('\n').next().unwrap().chars().count() as u32,
    }
}

/// `(name, trailing comma)` of every overload-call and receiver-call site, in
/// source order.
fn commas(graph: &Graph) -> Vec<(String, Option<Position>)> {
    let mut sites: Vec<_> = graph
        .sites(OverloadCall)
        .into_iter()
        .chain(graph.sites(ReceiverCall))
        .map(|site| (site.position, site.name.clone(), site.trailing_comma))
        .collect();
    sites.sort_by_key(|(position, _, _)| (position.line, position.col));
    sites.into_iter().map(|(_, name, comma)| (name, comma)).collect()
}

fn named(name: &str, comma: Option<Position>) -> (String, Option<Position>) {
    (name.to_string(), comma)
}

/// **GM-518, behaviour 1.** The `,` that ends an argument list is recorded on
/// the call's site, on one line and across several; a call of an in-file
/// overload set and one of an imported function alike.
///
/// Control: `Declarer::trailing_comma` returns `None`.
#[test]
fn a_comma_after_the_last_argument_is_recorded_on_the_calls_site() {
    let source = "import { m } from \"./b\";\n\
                  function o(a: string): void;\n\
                  function o(a: number): void;\n\
                  function o(a: any) {}\n\
                  function g() {\n\
                  \x20 m(1, 2,);\n\
                  \x20 o(1,);\n\
                  \x20 m(\n\
                  \x20   1,\n\
                  \x20   2,\n\
                  \x20 );\n\
                  }\n";
    let graph = with_b(source);
    assert_eq!(
        commas(&graph),
        vec![
            named("m", Some(comma_in(source, "2,);"))),
            named("o", Some(comma_in(source, "1,);"))),
            named("m", Some(comma_in(source, "2,\n  );"))),
        ]
    );
}

/// **GM-518, behaviour 1.** Columns are characters: a `\r` before the newline
/// and non-ASCII text before the comma do not move it.
///
/// Control: record the tree-sitter byte column instead of `self.columns.at`.
#[test]
fn the_comma_position_is_in_characters_across_crlf_and_non_ascii_text() {
    let source = "import { m } from \"./b\";\r\n\
                  function g() {\r\n\
                  \x20 const s = \"h\u{e9}llo\u{1f980}\"; m(s, \"\u{e9}\",);\r\n\
                  \x20 m(\r\n\
                  \x20   1,\r\n\
                  \x20   \"\u{1f980}\",\r\n\
                  \x20 );\r\n\
                  }\r\n";
    let graph = with_b(source);
    let first = comma_in(source, "\"\u{e9}\",);");
    let second = comma_in(source, "\"\u{1f980}\",\r\n");
    assert_eq!(first.line, 2);
    assert_eq!(second, Position { line: 5, col: 7 });
    assert_eq!(commas(&graph), vec![named("m", Some(first)), named("m", Some(second))]);
}

/// **GM-518, behaviour 2.** A comment between the last argument's comma and
/// the `)` does not hide the comma.
///
/// Control: do not skip extras (`is_extra`) when taking the argument list's
/// last two tokens.
#[test]
fn a_comment_between_the_comma_and_the_paren_does_not_hide_it() {
    let source = "import { m } from \"./b\";\n\
                  function g() {\n\
                  \x20 m(1, // last\n\
                  \x20 );\n\
                  \x20 m(2, /* last */);\n\
                  }\n";
    let graph = with_b(source);
    assert_eq!(
        commas(&graph),
        vec![named("m", Some(comma_in(source, "1,"))), named("m", Some(comma_in(source, "2,")))]
    );
}

/// **GM-518, behaviour 3.** No trailing comma, no record: an ordinary list,
/// an empty one, a `,` inside a string or a template, and a tagged template.
///
/// Control: record the position of the last `,` token anywhere in the
/// arguments rather than the one directly before `)`.
#[test]
fn a_call_without_a_trailing_comma_records_none() {
    let source = "import { m } from \"./b\";\n\
                  function g(x) {\n\
                  \x20 m(1, 2);\n\
                  \x20 m();\n\
                  \x20 m(\",)\");\n\
                  \x20 m(`${x},`);\n\
                  \x20 m(1, [2,], { a: 1, });\n\
                  \x20 m`a,`;\n\
                  \x20 unknown.u(1, 2);\n\
                  }\n";
    let graph = with_b(source);
    let found = commas(&graph);
    assert!(found.len() >= 6, "every real call has a site: {found:?}");
    assert!(found.iter().all(|(_, comma)| comma.is_none()), "{found:?}");
}

/// **GM-518, behaviour 4.** In a nested call each site gets its own list's
/// comma: only the call whose callee is the site's name counts.
///
/// Control: take the first call expression above the name that has a comma
/// before its `)`, instead of `call_of_callee`'s callee test.
#[test]
fn a_nested_call_records_its_own_lists_comma_only() {
    let source = "import { m } from \"./b\";\n\
                  function o(a: string): void;\n\
                  function o(a: number): void;\n\
                  function o(a: any) {}\n\
                  function g() {\n\
                  \x20 m(o(1,), 2);\n\
                  \x20 m(o(1), 2,);\n\
                  }\n";
    let graph = with_b(source);
    assert_eq!(
        commas(&graph),
        vec![
            named("m", None),
            named("o", Some(comma_in(source, "1,)"))),
            named("m", Some(comma_in(source, "2,)"))),
            named("o", None),
        ]
    );
}

/// **GM-518, behaviour 5.** A callee spelled with type arguments is still the
/// call, and so is an optional chain or a nested member. (The extractor
/// records no site for a `!`- or parenthesis-wrapped callee, so those arms of
/// `call_of_callee` are not reachable from a site.) A name that is the
/// object of a member callee (`m.x(1,)`: `m` is no callee, `x` is) or the
/// class of a `new` expression records none.
///
/// Controls: `call_of_callee` returns `None` for a `function` child that is
/// followed by type arguments (`m<number>` loses its comma); it treats the
/// object of a member callee as the callee (`m.x(6,)` gives `m` a record, and
/// `new` too).
#[test]
fn a_callee_with_type_arguments_or_a_member_chain_still_finds_its_call() {
    let source = "import { m } from \"./b\";\n\
                  class K { constructor(a) {} }\n\
                  function g(a) {\n\
                  \x20 m<number>(1,);\n\
                                                      \x20 a?.u(4,);\n\
                  \x20 a.b.u(5,);\n\
                  \x20 m.x(6,);\n\
                  \x20 new K(7,);\n\
                  \x20 new m(8,);\n\
                  }\n";
    let graph = with_b(source);
    assert_eq!(
        commas(&graph),
        vec![
            named("m", Some(comma_in(source, "1,)"))),
            named("u", Some(comma_in(source, "4,)"))),
            named("u", Some(comma_in(source, "5,)"))),
            named("x", Some(comma_in(source, "6,)"))),
        ]
    );
}

/// **GM-518, behaviour 6 and 21.** An argument list with a syntax error, or
/// with an empty argument that tree-sitter accepts (`f(1,,)`, `f(,)`,
/// `f(,1)`), records the unreadable marker: the call is never bound by
/// `signatureHelp`.
///
/// Controls: drop the `has_error` return (the first case); drop the `elided`
/// return (the other three).
#[test]
fn an_unreadable_argument_list_records_the_unreadable_marker() {
    for (case, call) in [
        ("a syntax error", "m(1, 2 3,);"),
        ("a second comma", "m(1,,);"),
        ("only a comma", "m(,);"),
        ("a leading comma", "m(,1);"),
    ] {
        let source = format!("import {{ m }} from \"./b\";\nfunction g() {{\n  {call}\n}}\n");
        let graph = with_b(&source);
        let found = commas(&graph);
        assert_eq!(found, vec![named("m", Some(UNREADABLE))], "{case}: {found:?}");
    }
}

/// **GM-518, behaviour 7 and 8.** A receiver call carries its comma too;
/// namespace member uses (`Reference` sites) never do.
///
/// Controls: pass `None` for `ReceiverCall` in `add_site`; record the comma
/// on `Reference` sites.
#[test]
fn receiver_calls_carry_the_comma_and_reference_sites_never_do() {
    let source = "import * as ns from \"./b\";\n\
                  function g(x) {\n\
                  \x20 x.m(1,);\n\
                  \x20 unknown.u(\n\
                  \x20   1,\n\
                  \x20 );\n\
                  \x20 ns.m(1,);\n\
                  \x20 ns.top(2,);\n\
                  }\n";
    let graph = with_b(source);
    assert_eq!(
        graph.sites(ReceiverCall).iter().map(|site| site.trailing_comma).collect::<Vec<_>>(),
        vec![Some(comma_in(source, "1,);")), Some(comma_in(source, "1,\n  );"))]
    );
    let references = graph.sites(Reference);
    assert_eq!(references.len(), 2, "{:?}", graph.site_summary(Reference));
    assert!(references.iter().all(|site| site.trailing_comma.is_none()));
}

// --- NUL -------------------------------------------------------------------------

#[test]
fn a_nul_keeps_names_and_the_edges_written_after_it() {
    let graph =
        extract(PATH, "import \"./x\0y\";\nconst a = \"\0\";\nfunction f() {}\nfunction g() { f(); }\n");
    assert_edge!(graph, EdgeKind::Imports, "<file>", "resolved_module:./x\0y");
    assert_edge!(graph, Calls, "g", "f");
}
