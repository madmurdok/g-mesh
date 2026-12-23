//! The `pending` provenance block (ADR 0009) on the four edge-walking tools,
//! through their real handlers.

use crate::context::QueryCtx;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rusqlite::Connection;

use super::session_hints::SessionHints;
use super::{find_callers_callees, find_implementations, find_references};
use super::{FindImplementationsParams, SymbolQueryParams};
use crate::query::test_support::Rendered;
use crate::response_bound::MAX_RESPONSE_BYTES;
use g_mesh_embed::text::TextRule;
use g_mesh_embed::EmbeddingPipeline;
use g_mesh_index::model::{Diff, EdgeRecord, NodeRecord};
use g_mesh_index::plugin_manifest::{Capabilities, ReceiverCallResolution};
use g_mesh_index::storage::connection::open_staging;
use g_mesh_index::storage::index_store::IndexStore;
use g_mesh_index::storage::language_swap::{self, SwapBookkeeping};
use g_mesh_index::storage::schema;
use g_mesh_index::storage::write::apply_diff;

fn rust_with_a_semantic_tier() -> HashMap<String, Capabilities> {
    HashMap::from([(
        "rust".to_string(),
        Capabilities {
            semantic_pass: true,
            semantic_sweep: false,
            semantic_prepare: false,
            files_created: false,
            resolution_delta: false,
            receiver_calls: ReceiverCallResolution::Resolved,
            receiver_calls_structural: ReceiverCallResolution::Unresolved,
            member_overrides: g_mesh_index::plugin_manifest::MemberOverrides::None,
        },
    )])
}

fn body(result: &impl Rendered) -> (serde_json::Value, usize) {
    let result = &result.rendered();
    assert_ne!(result.is_error, Some(true), "expected a success result: {:?}", result.content);
    match &result.content[0] {
        rmcp::model::ContentBlock::Text(text) => (serde_json::from_str(&text.text).unwrap(), text.text.len()),
        other => panic!("expected text/json content, got {other:?}"),
    }
}

fn node(id: &str, file: &str, signature: &str) -> NodeRecord {
    let mut node = NodeRecord::new(id, "Function", id, format!("pkg::{id}"), file, "rust");
    node.signature = Some(signature.to_string());
    node
}

fn file_node(file: &str) -> NodeRecord {
    NodeRecord::new(format!("file-{file}"), "File", file, file, file, "rust")
}

/// One walk of the fixture: `a1` (in `p.rs`) and `c1` (in `c.rs`) call
/// `target`, so `c1` pages first by file path; `a_impl`/`c_impl` implement
/// `iface`. `a_signature` is `a1`'s.
fn walk(a_signature: &str) -> Diff {
    let mut upsert_nodes: Vec<NodeRecord> = ["p.rs", "c.rs", "t.rs"].iter().map(|f| file_node(f)).collect();
    upsert_nodes.extend([
        node("target", "t.rs", "fn target()"),
        node("iface", "t.rs", "trait Iface"),
        node("a1", "p.rs", a_signature),
        node("a_impl", "p.rs", "struct AImpl"),
        node("c1", "c.rs", "fn c()"),
        node("c_impl", "c.rs", "struct CImpl"),
    ]);
    Diff {
        upsert_nodes,
        upsert_edges: vec![
            EdgeRecord::new("e1-c", "c1", "target", "CALLS", "tree-sitter", true),
            EdgeRecord::new("e2-a", "a1", "target", "CALLS", "tree-sitter", true),
            EdgeRecord::new("s1-c", "c_impl", "iface", "SUPERTYPE_OF", "tree-sitter", true),
            EdgeRecord::new("s2-a", "a_impl", "iface", "SUPERTYPE_OF", "tree-sitter", true),
        ],
        ..Default::default()
    }
}

/// A live index after a workspace reindex of `rust` swapped in a walk where
/// only `a1`'s signature changed, before the semantic pass: `p.rs` pending.
fn after_a_swap() -> (tempfile::TempDir, Arc<IndexStore>) {
    let dir = tempfile::tempdir().unwrap();
    let live_path = dir.path().join("index.db");
    let staging_path = dir.path().join("staging-rust.db");
    let mut live = open_staging(&live_path).unwrap();
    live.execute(
        "INSERT INTO meta (id, schema_version, indexer_version, lastUsed) VALUES (1, 'x', 'x', 'x')",
        [],
    )
    .unwrap();
    apply_diff(&mut live, &walk("fn a()")).unwrap();
    schema::record_language_semantic_pass(&live, "rust").unwrap();

    let mut staging = open_staging(&staging_path).unwrap();
    apply_diff(&mut staging, &walk("fn a(x: u32)")).unwrap();
    language_swap::plan(
        &mut staging,
        live_path.to_str().unwrap(),
        "rust",
        &TextRule { version: "model" },
        true,
    )
    .unwrap();
    drop(staging);
    let capable = HashSet::from(["rust".to_string()]);
    language_swap::swap(
        &mut live,
        &staging_path,
        None,
        &SwapBookkeeping {
            language: "rust",
            plugin_fingerprint: "fp",
            semantic_pass_languages: &capable,
            retried: false,
        },
    )
    .unwrap();
    (dir, Arc::new(IndexStore::new(live)))
}

fn by_id(id: &str) -> SymbolQueryParams {
    SymbolQueryParams { symbol_id: Some(id.to_string()), ..Default::default() }
}

fn callers(store: &Arc<IndexStore>, params: SymbolQueryParams) -> serde_json::Value {
    let result = QueryCtx { capabilities: rust_with_a_semantic_tier(), ..QueryCtx::for_test(store) }
        .resolve_lazily(find_callers_callees::handle_callers, params)
        .unwrap();
    body(&result).0
}

fn callees(store: &Arc<IndexStore>, id: &str) -> serde_json::Value {
    let result = QueryCtx { capabilities: rust_with_a_semantic_tier(), ..QueryCtx::for_test(store) }
        .resolve_lazily(find_callers_callees::handle_callees, by_id(id))
        .unwrap();
    body(&result).0
}

fn references(store: &Arc<IndexStore>, id: &str) -> serde_json::Value {
    let result = QueryCtx { capabilities: rust_with_a_semantic_tier(), ..QueryCtx::for_test(store) }
        .resolve_lazily(find_references::handle, by_id(id))
        .unwrap();
    body(&result).0
}

fn implementations(store: &Arc<IndexStore>, params: FindImplementationsParams) -> (serde_json::Value, usize) {
    let result = QueryCtx { capabilities: rust_with_a_semantic_tier(), ..QueryCtx::for_test(store) }
        .resolve_lazily(find_implementations::dispatch, params)
        .unwrap();
    body(&result)
}

fn implementations_of(store: &Arc<IndexStore>, id: &str) -> serde_json::Value {
    implementations(
        store,
        FindImplementationsParams { symbol_id: Some(id.to_string()), ..Default::default() },
    )
    .0
}

fn pending_files(body: &serde_json::Value) -> serde_json::Value {
    assert_eq!(body["provenance"]["semanticTier"], "pending", "{body}");
    body["provenance"]["pendingFiles"].clone()
}

/// Between the swap and the pass, each of the four tools names the pending
/// file a response touches. Controls: disclose with an empty touched set
/// (`p.rs` is not named where it is only a row's file); don't write the rows
/// in the swap (`semanticTier` reads `absent`).
#[test]
fn during_the_pass_each_tool_names_the_pending_files_it_touches() {
    let (_dir, store) = after_a_swap();

    assert_eq!(pending_files(&callers(&store, by_id("target"))), serde_json::json!(["p.rs"]));
    assert_eq!(pending_files(&references(&store, "target")), serde_json::json!(["p.rs"]));
    assert_eq!(pending_files(&implementations_of(&store, "iface")), serde_json::json!(["p.rs"]));
    assert_eq!(pending_files(&callees(&store, "a1")), serde_json::json!(["p.rs"]), "the anchor's file");
}

/// A response touching no pending file still says the language is pending,
/// with `since`, and no `pendingFiles` key.
#[test]
fn a_response_touching_no_pending_file_carries_the_language_level_fact() {
    let (_dir, store) = after_a_swap();

    let body = callees(&store, "c1");

    let provenance = body["provenance"].as_object().unwrap_or_else(|| panic!("{body}"));
    assert_eq!(provenance["language"], "rust");
    assert_eq!(provenance["semanticTier"], "pending");
    assert!(provenance["since"].as_str().is_some_and(|since| since.ends_with('Z')), "{body}");
    assert!(!provenance.contains_key("pendingFiles"), "{body}");
    assert!(!provenance.contains_key("pendingFilesOmitted"), "{body}");
}

/// `p.rs` only in the `files` tally, not in the one row of the page, is still
/// named. Control: leave the tally out of the touched set.
#[test]
fn a_pending_file_named_only_by_the_tally_is_disclosed() {
    let (_dir, store) = after_a_swap();

    let body = callers(&store, SymbolQueryParams { limit: Some(1), ..by_id("target") });

    assert_eq!(body["results"][0]["filePath"], "c.rs", "{body}");
    assert!(
        body["files"].as_array().is_some_and(|files| files.iter().any(|f| f["path"] == "p.rs")),
        "{body}"
    );
    assert_eq!(pending_files(&body), serde_json::json!(["p.rs"]));
}

/// Once the pass completes, the block is gone entirely.
#[test]
fn after_the_pass_no_provenance_key_remains() {
    let (_dir, store) = after_a_swap();
    store.with(|conn| schema::record_language_semantic_pass(conn, "rust")).unwrap();

    for body in [
        callers(&store, by_id("target")),
        callees(&store, "a1"),
        references(&store, "target"),
        implementations_of(&store, "iface"),
    ] {
        assert!(body.get("provenance").is_none(), "{body}");
    }
}

/// An in-memory index with `rust` pending since a fixed time and `files`
/// pending.
fn pending_index(diff: &Diff, files: &[String]) -> Arc<IndexStore> {
    let mut conn = Connection::open_in_memory().unwrap();
    schema::apply(&conn).unwrap();
    apply_diff(&mut conn, diff).unwrap();
    conn.execute(
        "INSERT INTO semantic_pending (language, since) VALUES ('rust', '2026-09-26T10:14:03Z')",
        [],
    )
    .unwrap();
    for file in files {
        conn.execute("INSERT INTO semantic_pending_files (language, filePath) VALUES ('rust', ?1)", [file])
            .unwrap();
    }
    Arc::new(IndexStore::new(conn))
}

/// `iface` in `src/anchor.rs` with `count` implementors whose qualified names
/// are `name_bytes` long, implementor `i` in `file(i)`.
fn many_implementors(count: usize, name_bytes: usize, file: impl Fn(usize) -> String) -> Diff {
    let mut diff =
        Diff { upsert_nodes: vec![node("iface", "src/anchor.rs", "trait Iface")], ..Default::default() };
    for i in 0..count {
        let id = format!("impl{i:03}");
        let mut implementor = node(&id, &file(i), "struct Impl");
        implementor.qualified_name = format!("{id}_{}", "x".repeat(name_bytes));
        diff.upsert_nodes.push(implementor);
        diff.upsert_edges.push(EdgeRecord::new(
            format!("s{i:03}"),
            id,
            "iface",
            "SUPERTYPE_OF",
            "tree-sitter",
            true,
        ));
    }
    diff
}

/// Thirty pending files in a page cut at the byte budget: 25 listed, the
/// other 5 counted, and the whole response inside `MAX_RESPONSE_BYTES`. One
/// implementor per file; the pending ones sort first by path, so all thirty
/// are on the page. Controls: measure candidate pages without their
/// `provenance` block (single-hop `find_implementations::handle`) -> over
/// budget; drop the entry cap -> 30 listed.
#[test]
fn the_pending_list_is_capped_and_the_page_keeps_its_budget() {
    let file = |i: usize| format!("src/pending/module_{i:02}/implementation.rs");
    let files: Vec<String> = (0..30).map(file).collect();
    let store = pending_index(&many_implementors(60, 430, file), &files);

    let (body, bytes) = implementations(
        &store,
        FindImplementationsParams {
            symbol_id: Some("iface".to_string()),
            limit: Some(200),
            ..Default::default()
        },
    );

    assert_eq!(body["hasMore"], true, "rows reach the budget: {body}");
    assert!(body["results"].as_array().unwrap().len() >= 30, "every file is on the page: {body}");
    assert_eq!(body["provenance"]["pendingFiles"].as_array().unwrap().len(), 25, "{body}");
    assert_eq!(body["provenance"]["pendingFilesOmitted"], 5, "{body}");
    assert!(bytes <= MAX_RESPONSE_BYTES, "{bytes} bytes");
}

/// A resumed transitive page resolves no anchor, and still names a pending
/// file among its rows. Control: keep resumed pages silent.
#[test]
fn a_resumed_transitive_page_names_its_pending_files() {
    let store = pending_index(
        &many_implementors(120, 400, |i| if i < 20 { "c.rs".to_string() } else { "a.rs".to_string() }),
        &["a.rs".to_string()],
    );

    let (first, _) = implementations(
        &store,
        FindImplementationsParams {
            symbol_id: Some("iface".to_string()),
            transitive: Some(true),
            ..Default::default()
        },
    );
    let token =
        first["resumeToken"].as_str().unwrap_or_else(|| panic!("the walk is cut: {first}")).to_string();
    let (resumed, _) = implementations(
        &store,
        FindImplementationsParams { resume_token: Some(token), ..Default::default() },
    );

    assert!(resumed.get("anchor").is_none(), "{resumed}");
    let rows = resumed["results"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["filePath"] == "a.rs"), "the resumed rows reach a.rs: {resumed}");
    assert_eq!(pending_files(&resumed), serde_json::json!(["a.rs"]));
}

/// A resumed page whose pending files cannot be read stays silent rather
/// than falling back to `absent`. Control: drop `continued`'s tier filter.
#[test]
fn a_resumed_transitive_page_stays_silent_when_pending_files_fail() {
    let store = pending_index(
        &many_implementors(120, 400, |i| if i < 20 { "c.rs".to_string() } else { "a.rs".to_string() }),
        &["a.rs".to_string()],
    );

    let (first, _) = implementations(
        &store,
        FindImplementationsParams {
            symbol_id: Some("iface".to_string()),
            transitive: Some(true),
            ..Default::default()
        },
    );
    let token =
        first["resumeToken"].as_str().unwrap_or_else(|| panic!("the walk is cut: {first}")).to_string();
    store.with(|conn| conn.execute("DROP TABLE semantic_pending_files", [])).unwrap();
    let (resumed, _) = implementations(
        &store,
        FindImplementationsParams { resume_token: Some(token), ..Default::default() },
    );

    let rows = resumed["results"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["filePath"] == "a.rs"), "the resumed rows reach a.rs: {resumed}");
    assert!(resumed.get("provenance").is_none(), "{resumed}");
}

/// A resumed page of a language that is `absent`, not pending, stays silent:
/// the fresh page already said so.
#[test]
fn a_resumed_transitive_page_never_says_absent() {
    let store = pending_index(&many_implementors(120, 400, |_| "a.rs".to_string()), &[]);
    store.with(|conn| conn.execute("DELETE FROM semantic_pending", [])).unwrap();

    let (first, _) = implementations(
        &store,
        FindImplementationsParams {
            symbol_id: Some("iface".to_string()),
            transitive: Some(true),
            ..Default::default()
        },
    );
    assert_eq!(first["provenance"]["semanticTier"], "absent", "{first}");
    let token = first["resumeToken"].as_str().unwrap().to_string();
    let (resumed, _) = implementations(
        &store,
        FindImplementationsParams { resume_token: Some(token), ..Default::default() },
    );

    assert!(resumed.get("provenance").is_none(), "{resumed}");
}

// ---------------------------------------------------------------------------
// GM-330/S3 (ADR 0022): the statements moved out of the instructions ride on
// the answers as once-per-session hints.
// ---------------------------------------------------------------------------

use super::session_hints::{ALL_UNRESOLVED, PROVENANCE, UNRESOLVED_ROW};

/// Rust nodes with a declared semantic tier that has never run (so every
/// page carries `provenance: absent`), and one cross-file edge per tool the
/// linker could not confirm beside a confirmed one:
/// - callers/references of `target`: `c1` (resolved), `a1` (unresolved);
/// - callees of `a1`: `target` (unresolved), `helper` (resolved);
/// - implementations of `iface`: `c_impl` (resolved), `a_impl` (unresolved);
/// - callers of `lonely`: `a1` only, unresolved (an `allUnresolved` page).
fn hint_index() -> Arc<IndexStore> {
    let mut conn = Connection::open_in_memory().unwrap();
    schema::apply(&conn).unwrap();
    let mut upsert_nodes: Vec<NodeRecord> = ["a.rs", "c.rs", "t.rs"].iter().map(|f| file_node(f)).collect();
    upsert_nodes.extend([
        node("target", "t.rs", "fn target()"),
        node("helper", "t.rs", "fn helper()"),
        node("lonely", "t.rs", "fn lonely()"),
        node("iface", "t.rs", "trait Iface"),
        node("a1", "a.rs", "fn a()"),
        node("a_impl", "a.rs", "struct AImpl"),
        node("c1", "c.rs", "fn c()"),
        node("c_impl", "c.rs", "struct CImpl"),
    ]);
    let diff = Diff {
        upsert_nodes,
        upsert_edges: vec![
            EdgeRecord::new("e1", "c1", "target", "CALLS", "tree-sitter", true),
            EdgeRecord::new("e2", "a1", "target", "CALLS", "tree-sitter", false),
            EdgeRecord::new("e3", "a1", "helper", "CALLS", "tree-sitter", true),
            EdgeRecord::new("e4", "a1", "lonely", "CALLS", "tree-sitter", false),
            EdgeRecord::new("s1", "c_impl", "iface", "SUPERTYPE_OF", "tree-sitter", true),
            EdgeRecord::new("s2", "a_impl", "iface", "SUPERTYPE_OF", "tree-sitter", false),
        ],
        ..Default::default()
    };
    apply_diff(&mut conn, &diff).unwrap();
    Arc::new(IndexStore::new(conn))
}

/// The four tools through the handlers the server calls, all on one
/// session's `hints`.
#[derive(Clone, Copy, Debug)]
enum Tool {
    Callers,
    References,
    Callees,
    Implementations,
}

const TOOLS: [Tool; 4] = [Tool::Callers, Tool::References, Tool::Callees, Tool::Implementations];

fn ask(store: &Arc<IndexStore>, hints: &SessionHints, tool: Tool, id: &str) -> serde_json::Value {
    let ctx = QueryCtx {
        capabilities: rust_with_a_semantic_tier(),
        hints: hints.clone(),
        ..QueryCtx::for_test(store)
    };
    let result = match tool {
        Tool::Callers => ctx
            .resolve_lazily(find_callers_callees::handle_callers, by_id(id))
            .map(|answer| answer.rendered()),
        Tool::References => {
            ctx.resolve_lazily(find_references::handle, by_id(id)).map(|answer| answer.rendered())
        }
        Tool::Callees => ctx
            .resolve_lazily(find_callers_callees::handle_callees, by_id(id))
            .map(|answer| answer.rendered()),
        Tool::Implementations => ctx
            .resolve_lazily(
                find_implementations::dispatch,
                FindImplementationsParams { symbol_id: Some(id.to_string()), ..Default::default() },
            )
            .map(|answer| answer.rendered()),
    }
    .unwrap();
    body(&result).0
}

/// The anchor each tool is asked about in [`hint_index`] to get one
/// confirmed and one unconfirmed row.
fn mixed_anchor(tool: Tool) -> &'static str {
    match tool {
        Tool::Callers | Tool::References => "target",
        Tool::Callees => "a1",
        Tool::Implementations => "iface",
    }
}

fn hint_of(body: &serde_json::Value) -> String {
    body.get("hint").and_then(|hint| hint.as_str()).unwrap_or_default().to_string()
}

/// On each of the four tools, a page with one `resolved: false` row (and
/// not `allUnresolved`) and a `provenance` block carries both moved
/// sentences the first time, and neither on the same session's second
/// call. Controls: pass a fresh `SessionHints::default()` inside a handler
/// (the second call repeats); set the `UnresolvedRow` or `SemanticTier`
/// trigger to `false` (the first call lacks it).
#[test]
fn each_tool_sends_the_moved_sentences_once_per_session() {
    let store = hint_index();
    for tool in TOOLS {
        let hints = SessionHints::default();
        let first = ask(&store, &hints, tool, mixed_anchor(tool));
        assert_eq!(first["allUnresolved"], false, "{tool:?}: {first}");
        assert_eq!(first["provenance"]["semanticTier"], "absent", "{tool:?}: {first}");
        let rows = first["results"].as_array().unwrap();
        assert!(rows.iter().any(|row| row["resolved"] == false), "{tool:?}: {first}");
        assert!(rows.iter().any(|row| row["resolved"] == true), "{tool:?}: {first}");
        let hint = hint_of(&first);
        assert!(hint.contains(UNRESOLVED_ROW), "{tool:?}: {first}");
        assert!(hint.contains(PROVENANCE), "{tool:?}: {first}");

        let second = ask(&store, &hints, tool, mixed_anchor(tool));
        assert_eq!(second["provenance"]["semanticTier"], "absent", "{tool:?}: {second}");
        let hint = hint_of(&second);
        assert!(!hint.contains(UNRESOLVED_ROW), "{tool:?}: sent once: {second}");
        assert!(!hint.contains(PROVENANCE), "{tool:?}: sent once: {second}");
    }
}

/// Once per session, not once per tool: after `find_callers` sent both
/// sentences, the other three tools on the same session send neither.
/// Control: give each tool its own `HintKey` (or its own `SessionHints`).
#[test]
fn the_moved_sentences_are_sent_once_across_the_four_tools() {
    let store = hint_index();
    let hints = SessionHints::default();
    let first = ask(&store, &hints, Tool::Callers, "target");
    assert!(hint_of(&first).contains(UNRESOLVED_ROW) && hint_of(&first).contains(PROVENANCE), "{first}");
    for tool in [Tool::References, Tool::Callees, Tool::Implementations] {
        let body = ask(&store, &hints, tool, mixed_anchor(tool));
        let hint = hint_of(&body);
        assert!(!hint.contains(UNRESOLVED_ROW) && !hint.contains(PROVENANCE), "{tool:?}: {body}");
    }
}

/// An `allUnresolved` page carries `ALL_UNRESOLVED`, never the row sentence,
/// and does not spend it: the next mixed page on the session still gets it.
/// Controls: drop `!all_unresolved &&` from the trigger (both sentences on
/// the first page); record the key even when the trigger is false.
#[test]
fn an_all_unresolved_page_carries_its_own_sentence_and_does_not_spend_the_row_hint() {
    let store = hint_index();
    let hints = SessionHints::default();
    let lonely = ask(&store, &hints, Tool::Callers, "lonely");
    assert_eq!(lonely["allUnresolved"], true, "{lonely}");
    let hint = hint_of(&lonely);
    assert!(hint.contains(ALL_UNRESOLVED), "{lonely}");
    assert!(!hint.contains(UNRESOLVED_ROW), "{lonely}");

    let mixed = ask(&store, &hints, Tool::Callers, "target");
    assert!(hint_of(&mixed).contains(UNRESOLVED_ROW), "{mixed}");
}

/// No `provenance` (the pass has run), no provenance sentence, on any of the
/// four tools - and the key is not spent. Control: trigger the
/// `SemanticTier` hint unconditionally.
#[test]
fn no_provenance_means_no_provenance_sentence() {
    let store = hint_index();
    store.with(|conn| schema::record_language_semantic_pass(conn, "rust")).unwrap();
    let hints = SessionHints::default();
    for tool in TOOLS {
        let body = ask(&store, &hints, tool, mixed_anchor(tool));
        assert!(body.get("provenance").is_none(), "{tool:?}: {body}");
        assert!(!hint_of(&body).contains(PROVENANCE), "{tool:?}: {body}");
    }
    store.with(|conn| conn.execute("DELETE FROM language_state", [])).unwrap();
    let body = ask(&store, &hints, Tool::Callers, "target");
    assert!(hint_of(&body).contains(PROVENANCE), "the key was not spent: {body}");
}

fn transitive(
    store: &Arc<IndexStore>,
    hints: &SessionHints,
    params: FindImplementationsParams,
) -> serde_json::Value {
    let ctx = QueryCtx {
        capabilities: rust_with_a_semantic_tier(),
        hints: hints.clone(),
        ..QueryCtx::for_test(store)
    };
    let result = ctx.resolve_lazily(find_implementations::dispatch, params).unwrap();
    body(&result).0
}

/// A transitive walk (`from_root`) and its resumed page (`continued`) carry
/// the provenance sentence once per session too: the fresh walk sends it,
/// its continuation on the same session does not, and a continuation on a
/// session that has not seen it does. Controls: drop the `append` in
/// `from_root` or in `continued`; use a fresh `SessionHints` there.
#[test]
fn transitive_walks_send_the_provenance_sentence_once_per_session() {
    let store = pending_index(
        &many_implementors(120, 400, |i| if i < 20 { "c.rs".to_string() } else { "a.rs".to_string() }),
        &["a.rs".to_string()],
    );
    let hints = SessionHints::default();
    let first = transitive(
        &store,
        &hints,
        FindImplementationsParams {
            symbol_id: Some("iface".to_string()),
            transitive: Some(true),
            ..Default::default()
        },
    );
    assert!(first["provenance"].is_object(), "{first}");
    assert!(hint_of(&first).contains(PROVENANCE), "the fresh walk sends it: {first}");
    let token =
        first["resumeToken"].as_str().unwrap_or_else(|| panic!("the walk is cut: {first}")).to_string();

    let resume = || FindImplementationsParams { resume_token: Some(token.clone()), ..Default::default() };
    let same_session = transitive(&store, &hints, resume());
    assert_eq!(same_session["provenance"]["semanticTier"], "pending", "{same_session}");
    assert!(!hint_of(&same_session).contains(PROVENANCE), "already sent: {same_session}");

    let other_session = transitive(&store, &SessionHints::default(), resume());
    assert!(hint_of(&other_session).contains(PROVENANCE), "a new session gets it: {other_session}");
}

/// Candidate pages are measured with the provenance sentence in their
/// `hint`: the whole response stays within `MAX_RESPONSE_BYTES`. With rows
/// shorter than that field, a cut that ignored it would stop less than one
/// row short of the ceiling, so adding the field would go over. With `provenance: absent` there is no pending
/// list. Control: measure candidate pages with no `hint` (single-hop
/// `find_implementations::handle`).
#[test]
fn a_page_at_the_budget_edge_keeps_room_for_the_provenance_sentence() {
    let store = pending_index(&many_implementors(300, 4, |i| format!("m{i:03}.rs")), &[]);
    store.with(|conn| conn.execute("DELETE FROM semantic_pending", [])).unwrap();

    let (body, bytes) = implementations(
        &store,
        FindImplementationsParams {
            symbol_id: Some("iface".to_string()),
            limit: Some(200),
            ..Default::default()
        },
    );

    assert_eq!(body["provenance"]["semanticTier"], "absent", "{body}");
    assert_eq!(body["hasMore"], true, "rows reach the budget: {body}");
    let rows = body["results"].as_array().unwrap();
    assert!(rows.len() < 200, "the byte budget, not the limit, cut the page: {} rows", rows.len());
    let longest_row = rows.iter().map(|row| row.to_string().len() + 1).max().unwrap();
    assert_eq!(hint_of(&body), PROVENANCE, "{body}");
    let hint_field = r#","hint":"#.len() + body["hint"].to_string().len();
    assert!(
        longest_row < hint_field,
        "fixture: rows ({longest_row} bytes) shorter than the hint ({hint_field})"
    );
    assert!(bytes <= MAX_RESPONSE_BYTES, "{bytes} bytes, hint {hint_field}, over {MAX_RESPONSE_BYTES}");
}

// ---------------------------------------------------------------------------
// GM-330/S14: the session's `SessionHints` is the server's own (`self.hints`),
// reached through the same handler an MCP `tools/call` uses.
// ---------------------------------------------------------------------------

/// A server over `store` (no plugins discovered, index ready), so each call
/// below goes through `GMeshMcpServer`'s tool handler over a real session.
fn hint_server(dir: &std::path::Path, store: Arc<IndexStore>) -> super::GMeshMcpServer {
    use crate::host_fake::FakeHost;
    use crate::McpHost;
    use g_mesh_base::indexing_status::{IndexingStatus, Phase};
    let root = dir.join("project");
    std::fs::create_dir_all(&root).unwrap();
    let indexing = IndexingStatus::structural();
    indexing.set_phase(Phase::Ready);
    let host: Arc<dyn McpHost> = Arc::new(FakeHost::new(&root));
    super::GMeshMcpServer::new(store, host, indexing, Arc::new(EmbeddingPipeline::disabled()))
}

/// One MCP call on `client`'s session, as its JSON body.
async fn served(
    client: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
    tool: &str,
    id: &str,
) -> serde_json::Value {
    let result =
        super::search_code_worker_tests::call(client, tool, serde_json::json!({ "symbol_id": id })).await;
    body(&result).0
}

/// Through the server, `find_callees` and `find_implementations` each send
/// the `resolved: false` sentence on the session's first qualifying page
/// only. Each tool gets its own server (its own session), so the first
/// call is the one that must carry it. Controls: in `GMeshMcpServer::find_callees`
/// (resp. `find_implementations`), pass `SessionHints::default()` instead
/// of `self.hints.clone()` - that tool's second call repeats the sentence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_sends_the_row_hint_once_per_session_on_callees_and_implementations() {
    for (tool, anchor) in [("find_callees", "a1"), ("find_implementations", "iface")] {
        let dir = tempfile::tempdir().unwrap();
        let client = super::search_code_worker_tests::connect(hint_server(dir.path(), hint_index())).await;

        let first = served(&client, tool, anchor).await;
        let rows = first["results"].as_array().unwrap_or_else(|| panic!("{tool}: {first}"));
        assert!(rows.iter().any(|row| row["resolved"] == false), "{tool}: {first}");
        assert_eq!(first["allUnresolved"], false, "{tool}: {first}");
        assert!(hint_of(&first).contains(UNRESOLVED_ROW), "{tool}: the first page sends it: {first}");

        let second = served(&client, tool, anchor).await;
        assert!(second["results"].as_array().unwrap().iter().any(|row| row["resolved"] == false), "{second}");
        assert!(!hint_of(&second).contains(UNRESOLVED_ROW), "{tool}: sent once per session: {second}");
    }
}

/// Once per session across tools, through the server: after `find_callers`
/// spent the sentence, `find_callees` and `find_implementations` on the
/// same session do not repeat it, while a new session's `find_callees`
/// does. Controls: the `SessionHints::default()` swap above in either
/// handler (that tool sends it again).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_row_hint_spent_by_find_callers_is_not_repeated_by_the_other_tools() {
    let dir = tempfile::tempdir().unwrap();
    let client = super::search_code_worker_tests::connect(hint_server(dir.path(), hint_index())).await;

    let callers = served(&client, "find_callers", "target").await;
    assert!(hint_of(&callers).contains(UNRESOLVED_ROW), "{callers}");
    for (tool, anchor) in [("find_callees", "a1"), ("find_implementations", "iface")] {
        let page = served(&client, tool, anchor).await;
        assert!(
            page["results"].as_array().unwrap().iter().any(|row| row["resolved"] == false),
            "{tool}: {page}"
        );
        assert!(!hint_of(&page).contains(UNRESOLVED_ROW), "{tool}: already sent: {page}");
    }

    let other_dir = tempfile::tempdir().unwrap();
    let other = super::search_code_worker_tests::connect(hint_server(other_dir.path(), hint_index())).await;
    let callees = served(&other, "find_callees", "a1").await;
    assert!(hint_of(&callees).contains(UNRESOLVED_ROW), "a new session gets it: {callees}");
}

// ---------------------------------------------------------------------------
// Why the tier is absent: a recorded failure versus a pass still owed.
// ---------------------------------------------------------------------------

use super::session_hints::{PROVENANCE_EMPTY, PROVENANCE_STALE, PROVENANCE_UNAVAILABLE};
use super::Answer;

/// A recorded engine-start failure, its remedy at the end.
const NO_ENGINE: &str = "the plugin reported an incomplete whole-project semantic pass: the semantic engine \
     could not be started: no usable rust-analyzer. Install it with `rustup component add rust-analyzer`";

fn record_failure(store: &Arc<IndexStore>, error: &str) {
    store.with(|conn| schema::record_language_semantic_pass_failure(conn, "rust", error)).unwrap();
}

/// [`ask`] with the whole parameter set: `answer` for the three symbol
/// tools, `transitive` for `find_implementations`.
fn ask_as(
    store: &Arc<IndexStore>,
    hints: &SessionHints,
    tool: Tool,
    id: &str,
    answer: Option<Answer>,
    transitive: bool,
) -> serde_json::Value {
    let ctx = QueryCtx {
        capabilities: rust_with_a_semantic_tier(),
        hints: hints.clone(),
        ..QueryCtx::for_test(store)
    };
    let params = SymbolQueryParams { answer, ..by_id(id) };
    let result = match tool {
        Tool::Callers => {
            ctx.resolve_lazily(find_callers_callees::handle_callers, params).map(|answer| answer.rendered())
        }
        Tool::References => {
            ctx.resolve_lazily(find_references::handle, params).map(|answer| answer.rendered())
        }
        Tool::Callees => {
            ctx.resolve_lazily(find_callers_callees::handle_callees, params).map(|answer| answer.rendered())
        }
        Tool::Implementations => ctx
            .resolve_lazily(
                find_implementations::dispatch,
                FindImplementationsParams {
                    symbol_id: Some(id.to_string()),
                    transitive: Some(transitive),
                    ..Default::default()
                },
            )
            .map(|answer| answer.rendered()),
    }
    .unwrap();
    body(&result).0
}

/// An anchor in [`hint_index`] each tool answers with no rows.
fn empty_anchor(tool: Tool) -> &'static str {
    match tool {
        Tool::Callers | Tool::References => "a1",
        Tool::Callees => "lonely",
        Tool::Implementations => "c_impl",
    }
}

/// On each of the four tools, a recorded failure is disclosed as `absent`
/// with the failure as `reason`, and the hint says the tier is unavailable
/// rather than to ask again later.
#[test]
fn each_tool_discloses_a_recorded_failure_and_says_not_to_wait() {
    let store = hint_index();
    record_failure(&store, NO_ENGINE);
    for tool in TOOLS {
        let body = ask(&store, &SessionHints::default(), tool, mixed_anchor(tool));
        assert_eq!(
            body["provenance"],
            serde_json::json!({ "language": "rust", "semanticTier": "absent", "reason": NO_ENGINE }),
            "{tool:?}: {body}"
        );
        let hint = hint_of(&body);
        assert!(hint.contains(PROVENANCE_UNAVAILABLE), "{tool:?}: {body}");
        assert!(!hint.contains(PROVENANCE), "{tool:?}: not the running sentence: {body}");
    }
}

/// With no failure recorded, or only the plugin-asleep marker, each tool
/// discloses the tier as running and sends the running sentence.
#[test]
fn each_tool_discloses_an_owed_pass_as_running() {
    for asleep in [false, true] {
        let store = hint_index();
        if asleep {
            record_failure(&store, schema::NOT_RUN_REASON);
        }
        for tool in TOOLS {
            let body = ask(&store, &SessionHints::default(), tool, mixed_anchor(tool));
            assert_eq!(
                body["provenance"],
                serde_json::json!({ "language": "rust", "semanticTier": "absent", "reason": "running" }),
                "{tool:?}, asleep {asleep}: {body}"
            );
            let hint = hint_of(&body);
            assert!(hint.contains(PROVENANCE), "{tool:?}, asleep {asleep}: {body}");
            assert!(!hint.contains(PROVENANCE_UNAVAILABLE), "{tool:?}, asleep {asleep}: {body}");
        }
    }
}

/// The running sentence spent on a session does not suppress the
/// unavailable one once the pass fails.
#[test]
fn a_failure_after_the_running_sentence_still_sends_its_own() {
    let store = hint_index();
    let hints = SessionHints::default();
    let running = ask(&store, &hints, Tool::Callers, "target");
    assert!(hint_of(&running).contains(PROVENANCE), "{running}");

    record_failure(&store, NO_ENGINE);
    let failed = ask(&store, &hints, Tool::References, "target");

    assert!(hint_of(&failed).contains(PROVENANCE_UNAVAILABLE), "{failed}");
}

/// Every empty page carrying `provenance` says that empty is not none, on
/// every call of one session, for both causes, on rows pages, on count and
/// files answers and on a transitive walk; a page with rows does not.
#[test]
fn an_empty_page_says_empty_is_not_none_on_every_call() {
    for failed in [false, true] {
        let store = hint_index();
        if failed {
            record_failure(&store, NO_ENGINE);
        }
        let hints = SessionHints::default();
        for call in 0..2 {
            for tool in TOOLS {
                let empty = ask(&store, &hints, tool, empty_anchor(tool));
                assert_eq!(empty["results"], serde_json::json!([]), "{tool:?}: {empty}");
                assert!(empty["provenance"].is_object(), "{tool:?}: {empty}");
                assert!(
                    hint_of(&empty).contains(PROVENANCE_EMPTY),
                    "{tool:?}, failed {failed}, call {call}: {empty}"
                );

                let rows = ask(&store, &hints, tool, mixed_anchor(tool));
                assert!(!hint_of(&rows).contains(PROVENANCE_EMPTY), "{tool:?}: {rows}");
            }
            for tool in [Tool::Callers, Tool::References, Tool::Callees] {
                for answer in [Answer::Count, Answer::Files] {
                    let empty = ask_as(&store, &hints, tool, empty_anchor(tool), Some(answer), false);
                    assert_eq!(empty["total"], 0, "{tool:?} {answer:?}: {empty}");
                    assert!(
                        hint_of(&empty).contains(PROVENANCE_EMPTY),
                        "{tool:?} {answer:?}, failed {failed}, call {call}: {empty}"
                    );
                    let counted = ask_as(&store, &hints, tool, mixed_anchor(tool), Some(answer), false);
                    assert!(!hint_of(&counted).contains(PROVENANCE_EMPTY), "{tool:?} {answer:?}: {counted}");
                }
            }
            let walk = ask_as(&store, &hints, Tool::Implementations, "c_impl", None, true);
            assert_eq!(walk["results"], serde_json::json!([]), "{walk}");
            assert!(
                hint_of(&walk).contains(PROVENANCE_EMPTY),
                "transitive, failed {failed}, call {call}: {walk}"
            );
        }
    }
}

/// [`after_a_swap`], with `prior` run on the live index before the swap.
fn swapped_after(prior: impl FnOnce(&Connection)) -> (tempfile::TempDir, Arc<IndexStore>) {
    let dir = tempfile::tempdir().unwrap();
    let live_path = dir.path().join("index.db");
    let staging_path = dir.path().join("staging-rust.db");
    let mut live = open_staging(&live_path).unwrap();
    live.execute(
        "INSERT INTO meta (id, schema_version, indexer_version, lastUsed) VALUES (1, 'x', 'x', 'x')",
        [],
    )
    .unwrap();
    apply_diff(&mut live, &walk("fn a()")).unwrap();
    prior(&live);

    let mut staging = open_staging(&staging_path).unwrap();
    apply_diff(&mut staging, &walk("fn a(x: u32)")).unwrap();
    language_swap::plan(
        &mut staging,
        live_path.to_str().unwrap(),
        "rust",
        &TextRule { version: "model" },
        true,
    )
    .unwrap();
    drop(staging);
    let capable = HashSet::from(["rust".to_string()]);
    language_swap::swap(
        &mut live,
        &staging_path,
        None,
        &SwapBookkeeping {
            language: "rust",
            plugin_fingerprint: "fp",
            semantic_pass_languages: &capable,
            retried: false,
        },
    )
    .unwrap();
    (dir, Arc::new(IndexStore::new(live)))
}

/// A reindex after a recorded failure makes a new pass owed: the language
/// reads `pending`, with `since` and its `pendingFiles`, not failed. A pass
/// that then fails again reads as failed, its files as `staleFiles`, and
/// the hint explains both.
#[test]
fn a_reindex_after_a_failure_reads_pending_until_the_pass_fails_again() {
    let (_dir, store) =
        swapped_after(|conn| schema::record_language_semantic_pass_failure(conn, "rust", NO_ENGINE).unwrap());

    let pending = callers(&store, by_id("target"));
    assert_eq!(pending_files(&pending), serde_json::json!(["p.rs"]));
    assert!(pending["provenance"]["since"].is_string(), "{pending}");
    assert!(pending["provenance"].get("reason").is_none(), "{pending}");

    record_failure(&store, NO_ENGINE);
    let failed = callers(&store, by_id("target"));
    assert_eq!(
        failed["provenance"],
        serde_json::json!({
            "language": "rust",
            "semanticTier": "absent",
            "reason": NO_ENGINE,
            "staleFiles": ["p.rs"],
        }),
        "{failed}"
    );
    let hint = hint_of(&failed);
    assert!(hint.contains(PROVENANCE_UNAVAILABLE), "{failed}");
    assert!(hint.contains(PROVENANCE_STALE), "{failed}");
}

/// `iface` in `src/anchor.rs`, implemented by 50 types (the walk's fan-out
/// cap), the first of which is implemented by 50 more; implementor `i` of
/// each level is in `file(i)`.
fn two_levels_of_implementors(file: impl Fn(usize) -> String) -> Diff {
    let mut diff =
        Diff { upsert_nodes: vec![node("iface", "src/anchor.rs", "trait Iface")], ..Default::default() };
    for (level, parent) in [("m", "iface"), ("l", "m00")] {
        for i in 0..50 {
            let id = format!("{level}{i:02}");
            diff.upsert_nodes.push(node(&id, &file(i), "struct Impl"));
            diff.upsert_edges.push(EdgeRecord::new(
                format!("s{id}"),
                id,
                parent,
                "SUPERTYPE_OF",
                "tree-sitter",
                true,
            ));
        }
    }
    diff
}

/// A transitive page cut at the byte budget, disclosing a failure whose
/// capped reason JSON escapes to twice its bytes, a stale list cut by its
/// cap, and the unavailable and stale sentences: its rows, its `provenance`
/// block and those sentences fit `MAX_RESPONSE_BYTES` together. Rows are
/// shorter than the reason on the wire, so a reserve that left the reason
/// out would overflow. The whole page, `anchor` and `resumeToken` included,
/// fits too.
#[test]
fn a_page_disclosing_the_largest_failed_block_keeps_its_budget() {
    let file = |i: usize| format!("src/stale/module_{i:02}/a_fairly_long_implementation_name.rs");
    let files: Vec<String> = (0..30).map(file).collect();
    let store = pending_index(&two_levels_of_implementors(file), &files);
    let error = format!("{}Install it with `rustup component add rust-analyzer`", "\"\\".repeat(400));
    record_failure(&store, &error);

    let (body, bytes) = implementations(
        &store,
        FindImplementationsParams {
            symbol_id: Some("iface".to_string()),
            transitive: Some(true),
            ..Default::default()
        },
    );

    let provenance = &body["provenance"];
    assert_eq!(provenance["semanticTier"], "absent", "{body}");
    let reason = provenance["reason"].as_str().unwrap_or_else(|| panic!("{body}"));
    assert!(reason.ends_with("rust-analyzer`"), "{reason}");
    assert!(provenance["staleFilesOmitted"].as_u64().is_some(), "the stale list is cut: {body}");
    let hint = hint_of(&body);
    assert!(hint.contains(PROVENANCE_UNAVAILABLE) && hint.contains(PROVENANCE_STALE), "{body}");
    assert_eq!(body["truncatedBy"], "responseSize", "rows reach the budget: {body}");
    let longest_row =
        body["results"].as_array().unwrap().iter().map(|row| row.to_string().len() + 1).max().unwrap();
    let escaped_reason = serde_json::to_string(reason).unwrap().len();
    assert!(longest_row < escaped_reason, "fixture: rows {longest_row} bytes, reason {escaped_reason}");
    let sentences = serde_json::to_string(&format!("{PROVENANCE_UNAVAILABLE} {PROVENANCE_STALE}")).unwrap();
    let rows_and_block = body["results"].to_string().len()
        + r#","provenance":"#.len()
        + provenance.to_string().len()
        + r#","hint":"#.len()
        + sentences.len();
    assert!(
        rows_and_block <= MAX_RESPONSE_BYTES,
        "rows, block and sentences take {rows_and_block} bytes, over {MAX_RESPONSE_BYTES} (page {bytes})"
    );
    assert!(bytes <= MAX_RESPONSE_BYTES, "the whole page takes {bytes} bytes, over {MAX_RESPONSE_BYTES}");
}
