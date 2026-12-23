//! The whole-response byte ceiling (`MAX_RESPONSE_BYTES`) on the edge tools
//! that page rows (`find_callers`, `find_callees`, `find_references`,
//! single-hop `find_implementations`) and on the `files` answer, through their
//! real handlers over an in-memory index: every response fits, rows are only
//! cut (never lost) at the budget, and every tally the byte caps shorten says
//! so.

use crate::context::QueryCtx;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rusqlite::Connection;

use super::unlinked::CandidateTally;
use super::{find_callers_callees, find_implementations, find_references};
use super::{Answer, FindImplementationsParams, SymbolQueryParams};
use crate::query::test_support::Rendered;
use crate::response_bound::{self, EXCLUDED_TALLY_MAX_BYTES, FILE_TALLY_MAX_BYTES, MAX_RESPONSE_BYTES};
use g_mesh_index::graph::pagination::decode_cursor;
use g_mesh_index::model::{Diff, EdgeRecord, NodeRecord};
use g_mesh_index::plugin_manifest::{Capabilities, ReceiverCallResolution};
use g_mesh_index::storage::index_store::IndexStore;
use g_mesh_index::storage::schema;
use g_mesh_index::storage::write::apply_diff;

/// `provenance::PENDING_FILES_MAX_BYTES`.
const PENDING_FILES_MAX_BYTES: usize = 1_500;

/// `unlinked::MAX_UNLINKED_FILE_TALLY_BYTES`, private to that module.
const UNLINKED_FILE_TALLY_MAX_BYTES: usize = 1_000;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tool {
    Callers,
    Callees,
    References,
    Implementations,
}

impl Tool {
    /// The row field naming the far end of each edge.
    fn row_id(self) -> &'static str {
        match self {
            Tool::Callers => "callerSymbolId",
            Tool::Callees => "calleeSymbolId",
            Tool::References => "referencingSymbolId",
            Tool::Implementations => "implementingSymbolId",
        }
    }

    /// The edge kind and direction (true: into the anchor) its rows walk.
    fn edges(self) -> (&'static str, bool) {
        match self {
            Tool::Callers | Tool::References => ("CALLS", true),
            Tool::Callees => ("CALLS", false),
            Tool::Implementations => ("SUPERTYPE_OF", true),
        }
    }
}

/// One fixture: `rows` far-end functions `n000..` (qualified names padded by
/// `row_pad` bytes, each in its own file `f000<fpad z's>.rs`), plus `ex`
/// `REFERENCES` edges in the same direction to functions `h00..` in distinct
/// files `h00<ex_pad y's>.rs`. `pending` puts the language's semantic pass
/// in flight with every one of those files pending.
#[derive(Clone, Copy, Debug)]
struct Shape {
    rows: usize,
    row_pad: usize,
    fpad: usize,
    ex: usize,
    ex_pad: usize,
    pending: bool,
}

impl Shape {
    fn rows(rows: usize) -> Self {
        Shape { rows, row_pad: 0, fpad: 0, ex: 0, ex_pad: 0, pending: false }
    }
}

fn row_file(i: usize, fpad: usize) -> String {
    format!("f{i:03}{}.rs", "z".repeat(fpad))
}

fn excluded_file(j: usize, ex_pad: usize) -> String {
    format!("h{j:02}{}.rs", "y".repeat(ex_pad))
}

fn build(shape: Shape, tool: Tool) -> Arc<IndexStore> {
    let (kind, incoming) = tool.edges();
    let mut conn = Connection::open_in_memory().unwrap();
    schema::apply(&conn).unwrap();
    let mut diff = Diff::default();
    diff.upsert_nodes.push(NodeRecord::new("t", "Function", "t", "pkg::t", "t.rs", "rust"));
    let mut pending_files = Vec::new();
    let mut far_end =
        |diff: &mut Diff, id: String, qualified: String, file: String, edge: String, kind: &str| {
            diff.upsert_nodes.push(NodeRecord::new(&id, "Function", &id, qualified, &file, "rust"));
            let (from, to) = if incoming { (id.as_str(), "t") } else { ("t", id.as_str()) };
            diff.upsert_edges.push(EdgeRecord::new(edge, from, to, kind, "tree-sitter", true));
            pending_files.push(file);
        };
    for i in 0..shape.rows {
        let id = format!("n{i:03}");
        let qualified = format!("pkg::{id}{}", "x".repeat(shape.row_pad));
        far_end(&mut diff, id, qualified, row_file(i, shape.fpad), format!("e{i:03}"), kind);
    }
    for j in 0..shape.ex {
        let id = format!("h{j:02}");
        let qualified = format!("pkg::{id}");
        far_end(&mut diff, id, qualified, excluded_file(j, shape.ex_pad), format!("r{j:02}"), "REFERENCES");
    }
    apply_diff(&mut conn, &diff).unwrap();
    if shape.pending {
        conn.execute(
            "INSERT INTO semantic_pending (language, since) VALUES ('rust', '2026-09-26T10:14:03Z')",
            [],
        )
        .unwrap();
        for file in &pending_files {
            conn.execute(
                "INSERT INTO semantic_pending_files (language, filePath) VALUES ('rust', ?1)",
                [file],
            )
            .unwrap();
        }
    }
    Arc::new(IndexStore::new(conn))
}

fn capabilities(pending: bool) -> HashMap<String, Capabilities> {
    if !pending {
        return HashMap::new();
    }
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

/// `tool` on anchor `t` with a fresh session (so every once-per-session
/// sentence rides along: the widest response).
fn ask(
    tool: Tool,
    store: &Arc<IndexStore>,
    pending: bool,
    limit: u32,
    cursor: Option<String>,
    answer: Option<Answer>,
) -> (serde_json::Value, usize) {
    let ctx = QueryCtx { capabilities: capabilities(pending), ..QueryCtx::for_test(store) };
    let params = SymbolQueryParams {
        symbol_id: Some("t".into()),
        limit: Some(limit),
        cursor: cursor.clone(),
        answer,
        ..Default::default()
    };
    let result = match tool {
        Tool::Callers => {
            ctx.resolve_lazily(find_callers_callees::handle_callers, params).map(|answer| answer.rendered())
        }
        Tool::Callees => {
            ctx.resolve_lazily(find_callers_callees::handle_callees, params).map(|answer| answer.rendered())
        }
        Tool::References => {
            ctx.resolve_lazily(find_references::handle, params).map(|answer| answer.rendered())
        }
        Tool::Implementations => ctx
            .resolve_lazily(
                find_implementations::dispatch,
                FindImplementationsParams {
                    symbol_id: Some("t".into()),
                    limit: Some(limit),
                    cursor,
                    ..Default::default()
                },
            )
            .map(|answer| answer.rendered()),
    };
    body(&result.unwrap())
}

fn rows(body: &serde_json::Value) -> &Vec<serde_json::Value> {
    body["results"].as_array().unwrap_or_else(|| panic!("no results array: {body}"))
}

fn json_len(value: &serde_json::Value) -> usize {
    value.to_string().len()
}

// --- 1. every response fits ---------------------------------------------------

/// Row paddings swept per configuration: fine steps (each shifts where the
/// byte cut lands relative to the envelope), then rows of hundreds and
/// thousands of bytes, where only a handful fit beside the tallies.
fn row_pads() -> Vec<usize> {
    (0..40).step_by(3).chain([97, 401, 1_999, 6_000]).collect()
}

/// `tool` over 300 rows at `limit: 200` for every row padding and each of
/// `configs` (`fpad`, `ex`, `ex_pad`, `pending`): the whole response is
/// inside `MAX_RESPONSE_BYTES` and carries at least one row.
fn sweep(tool: Tool, configs: &[(usize, usize, usize, bool)]) {
    let mut cut_by_bytes = 0;
    for &(fpad, ex, ex_pad, pending) in configs {
        for row_pad in row_pads() {
            let shape = Shape { rows: 300, row_pad, fpad, ex, ex_pad, pending };
            let (body, bytes) = ask(tool, &build(shape, tool), pending, 200, None, None);
            assert!(bytes <= MAX_RESPONSE_BYTES, "{tool:?} {shape:?}: {bytes} bytes");
            let n = rows(&body).len();
            assert!(n >= 1, "{tool:?} {shape:?}: no row although one fits");
            assert_eq!(body["hasMore"], true, "{tool:?} {shape:?}");
            if n < 200 {
                cut_by_bytes += 1;
            }
        }
    }
    assert!(cut_by_bytes > 0, "{tool:?}: the sweep never reached the byte budget");
}

/// 50 excluded files of 30-char paths (once ~1.6 KB over the ceiling) and longer
/// excluded paths, with and without a pending pass naming every file.
/// Control: measure the rows alone in `handle_callees`' `response_len`
/// (`wire_len(&candidate.results)`) -> over.
#[test]
fn every_callee_page_fits_the_ceiling() {
    sweep(Tool::Callees, &[(0, 0, 0, false), (0, 50, 30, false), (60, 50, 100, true)]);
}

/// Long caller file paths fill the `files` tally (200 files of ~205-char
/// paths beside 50 excluded files once came to ~59 KB). Control as for
/// callees, in `handle_callers_in`.
#[test]
fn every_caller_page_fits_the_ceiling() {
    sweep(Tool::Callers, &[(0, 0, 0, false), (200, 50, 30, false), (60, 50, 100, true)]);
}

/// Control as for callees, in `find_references::handle`.
#[test]
fn every_reference_page_fits_the_ceiling() {
    sweep(Tool::References, &[(0, 0, 0, false), (200, 50, 30, false), (60, 0, 0, true)]);
}

/// Control as for callees, in `find_implementations::handle`.
#[test]
fn every_single_hop_implementation_page_fits_the_ceiling() {
    sweep(Tool::Implementations, &[(0, 0, 0, false), (60, 0, 0, false), (200, 0, 0, true)]);
}

/// The `files` answer over 1..250 distinct files and path lengths up to 200
/// bytes, beside a 50-file excluded tally and a pending block: inside the
/// ceiling, at least one file named, and `total` exact. Control: build the
/// sent `Summary` at `MAX_RESPONSE_BYTES` instead of `fit_budget`'s budget
/// in `answer::respond` -> over.
#[test]
fn every_files_answer_fits_the_ceiling() {
    for tool in [Tool::Callers, Tool::Callees, Tool::References] {
        for files in [1usize, 50, 200, 250] {
            for fpad in [0usize, 60, 200] {
                for (ex, ex_pad, pending) in [(0usize, 0usize, false), (50, 100, true)] {
                    let shape = Shape { rows: files, row_pad: 0, fpad, ex, ex_pad, pending };
                    let (body, bytes) =
                        ask(tool, &build(shape, tool), pending, 200, None, Some(Answer::Files));
                    assert!(bytes <= MAX_RESPONSE_BYTES, "{tool:?} {shape:?}: {bytes} bytes");
                    let named = body["files"].as_array().unwrap_or_else(|| panic!("{tool:?}: {body}"));
                    assert!(!named.is_empty(), "{tool:?} {shape:?}: no file although one fits");
                    // `find_references` counts the REFERENCES edges too.
                    let expected = if tool == Tool::References { files + ex } else { files };
                    assert_eq!(body["total"], expected, "{tool:?} {shape:?}");
                }
            }
        }
    }
}

/// A row longer than the ceiling still comes back, alone, with a cursor:
/// the page is never emptied by its budget.
#[test]
fn a_row_wider_than_the_ceiling_is_sent_alone() {
    for tool in [Tool::Callers, Tool::Callees, Tool::References, Tool::Implementations] {
        let shape = Shape { row_pad: MAX_RESPONSE_BYTES + 100, ..Shape::rows(3) };
        let (body, _) = ask(tool, &build(shape, tool), false, 200, None, None);
        assert_eq!(rows(&body).len(), 1, "{tool:?}");
        assert_eq!(body["hasMore"], true, "{tool:?}");
    }
}

// --- 2. a byte-cut tally says so -------------------------------------------

/// 150 caller files of ~65-byte paths on a 5-row page - under the 200-entry
/// cap, so only the byte cap can cut it: the `files` tally is cut to
/// `FILE_TALLY_MAX_BYTES`, flagged, and names fewer files than the walk
/// reaches while `total` stays exact. Controls: drop the `truncate_to_bytes`
/// call in `tally_edge_files_bounded`, or leave its byte cut out of the
/// flag it returns.
#[test]
fn a_files_tally_cut_by_bytes_is_flagged() {
    for tool in [Tool::Callers, Tool::References] {
        let shape = Shape { fpad: 60, ..Shape::rows(150) };
        let (body, bytes) = ask(tool, &build(shape, tool), false, 5, None, None);
        assert!(bytes <= MAX_RESPONSE_BYTES, "{tool:?}: {bytes}");
        let files = &body["files"];
        assert!(json_len(files) <= FILE_TALLY_MAX_BYTES, "{tool:?}: {} bytes", json_len(files));
        assert_eq!(body["filesTruncated"], true, "{tool:?}: {body}");
        let named = files.as_array().unwrap();
        assert!(!named.is_empty() && named.len() < 200, "{tool:?}: {} files", named.len());
        let tallied: i64 = named.iter().map(|tally| tally["refs"].as_i64().unwrap()).sum();
        assert_eq!(body["total"], 150, "{tool:?}");
        assert!((tallied as usize) < 150, "{tool:?}");
    }
}

/// 201 short-path caller files: the tally holds 200 and says one was left
/// out. Control: query `tally_edge_files_bounded` at `MAX_FILE_TALLY`
/// instead of one past it (200 files, no flag).
#[test]
fn a_files_tally_cut_by_its_entry_cap_is_flagged() {
    for tool in [Tool::Callers, Tool::References] {
        let (body, _) = ask(tool, &build(Shape::rows(201), tool), false, 5, None, None);
        assert_eq!(body["files"].as_array().unwrap().len(), 200, "{tool:?}");
        assert_eq!(body["filesTruncated"], true, "{tool:?}");
    }
}

/// A tally neither cap touches: every file named, refs summing to `total`,
/// and no `filesTruncated` key.
#[test]
fn a_complete_files_tally_has_no_truncation_key() {
    for tool in [Tool::Callers, Tool::References] {
        let (body, _) = ask(tool, &build(Shape::rows(30), tool), false, 5, None, None);
        let named = body["files"].as_array().unwrap();
        assert_eq!(named.len(), 30, "{tool:?}");
        let tallied: i64 = named.iter().map(|tally| tally["refs"].as_i64().unwrap()).sum();
        assert_eq!(body["total"], tallied, "{tool:?}");
        assert!(body.get("filesTruncated").is_none(), "{tool:?}: {body}");
    }
}

/// 30 excluded files of ~105-byte paths - under the 50-entry cap, so only
/// the byte cap can cut it: `excludedReferences.files` is cut to
/// `EXCLUDED_TALLY_MAX_BYTES` and flagged, its `count` still exact; a short
/// one is complete and unflagged. Controls: drop the `truncate_to_bytes` call
/// in `ExcludedReferences::naming_only_new`, or leave its cut out of the flag.
#[test]
fn an_excluded_tally_cut_by_bytes_is_flagged() {
    for tool in [Tool::Callers, Tool::Callees] {
        let shape = Shape { ex: 30, ex_pad: 100, ..Shape::rows(3) };
        let (body, _) = ask(tool, &build(shape, tool), false, 200, None, None);
        let excluded = &body["excludedReferences"];
        assert_eq!(excluded["count"], 30, "{tool:?}: {body}");
        assert!(json_len(&excluded["files"]) <= EXCLUDED_TALLY_MAX_BYTES, "{tool:?}: {excluded}");
        assert!(!excluded["files"].as_array().unwrap().is_empty(), "{tool:?}");
        assert_eq!(excluded["filesTruncated"], true, "{tool:?}: {excluded}");

        let shape = Shape { ex: 10, ex_pad: 1, ..Shape::rows(3) };
        let (body, _) = ask(tool, &build(shape, tool), false, 200, None, None);
        let excluded = &body["excludedReferences"];
        assert_eq!(excluded["count"], 10, "{tool:?}");
        assert_eq!(excluded["files"].as_array().unwrap().len(), 10, "{tool:?}");
        assert!(excluded.get("filesTruncated").is_none(), "{tool:?}: {excluded}");
    }
}

/// 30 pending files of ~105-byte paths, all on the page: `pendingFiles` is
/// cut to `PENDING_FILES_MAX_BYTES` and the rest are counted, so listed plus
/// omitted is every pending file the response touches. Control: drop the
/// `truncate_to_bytes` call in `Resolved::disclose`.
#[test]
fn pending_files_cut_by_bytes_are_counted() {
    for tool in [Tool::Callers, Tool::Callees, Tool::References, Tool::Implementations] {
        let shape = Shape { fpad: 100, pending: true, ..Shape::rows(30) };
        let (body, bytes) = ask(tool, &build(shape, tool), true, 200, None, None);
        assert!(bytes <= MAX_RESPONSE_BYTES, "{tool:?}: {bytes}");
        assert_eq!(rows(&body).len(), 30, "{tool:?}");
        let provenance = &body["provenance"];
        let listed = provenance["pendingFiles"].as_array().unwrap_or_else(|| panic!("{tool:?}: {body}"));
        assert!(
            json_len(&provenance["pendingFiles"]) <= PENDING_FILES_MAX_BYTES,
            "{tool:?}: {}",
            json_len(&provenance["pendingFiles"])
        );
        assert!(!listed.is_empty() && listed.len() < 25, "{tool:?}: {} listed", listed.len());
        let omitted =
            provenance["pendingFilesOmitted"].as_u64().unwrap_or_else(|| panic!("{tool:?}: {body}"));
        assert_eq!(listed.len() + omitted as usize, 30, "{tool:?}: {provenance}");
    }
}

/// The candidate tallies (`unlinkedUsages`, `untypedReceiverCalls`) are
/// capped in bytes as well as entries: twenty ~105-byte paths are cut to the
/// byte cap and flagged, `count` untouched. Control: drop the
/// `truncate_to_bytes` call in `CandidateTally::from_files`.
#[test]
fn a_candidate_tally_cut_by_bytes_is_flagged() {
    let by_file: Vec<(String, i64)> =
        (0..20).map(|i| (format!("f{i:02}{}.rs", "p".repeat(100)), 1)).collect();
    let tally = CandidateTally::from_files(20, by_file, "hint").unwrap();
    let wire = serde_json::to_value(&tally).unwrap();
    assert!(json_len(&wire["files"]) <= UNLINKED_FILE_TALLY_MAX_BYTES, "{}", json_len(&wire["files"]));
    assert!(!wire["files"].as_array().unwrap().is_empty());
    assert_eq!(wire["filesTruncated"], true, "{wire}");
    assert_eq!(wire["count"], 20);
}

/// The `files` answer cut to fit the ceiling says so; one that fits whole
/// does not. Control: in `answer::respond`, report only
/// `counted.files_truncated` (drop `|| cut`).
#[test]
fn a_files_answer_cut_by_the_ceiling_is_flagged() {
    for tool in [Tool::Callers, Tool::Callees, Tool::References] {
        let shape = Shape { fpad: 200, ..Shape::rows(200) };
        let (body, bytes) = ask(tool, &build(shape, tool), false, 200, None, Some(Answer::Files));
        assert!(bytes <= MAX_RESPONSE_BYTES, "{tool:?}: {bytes}");
        assert_eq!(body["total"], 200, "{tool:?}");
        assert!(body["files"].as_array().unwrap().len() < 200, "{tool:?}");
        assert_eq!(body["filesTruncated"], true, "{tool:?}");

        let (body, _) = ask(tool, &build(Shape::rows(40), tool), false, 200, None, Some(Answer::Files));
        assert_eq!(body["files"].as_array().unwrap().len(), 40, "{tool:?}");
        assert!(body.get("filesTruncated").is_none(), "{tool:?}: {body}");
    }
}

/// A `files` or `count` answer carrying `provenance` also carries the
/// once-per-session sentence explaining it, on the first ask of a fresh
/// session: measuring candidate budgets must not spend it before the answer
/// that is sent. Control: in `answer::respond`, measure with `build(budget,
/// true)` -> the sent answer has `provenance` but no sentence.
#[test]
fn a_non_row_answer_keeps_the_provenance_sentence() {
    for tool in [Tool::Callers, Tool::Callees, Tool::References] {
        for answer in [Answer::Files, Answer::Count] {
            let shape = Shape { pending: true, ..Shape::rows(3) };
            let (body, _) = ask(tool, &build(shape, tool), true, 200, None, Some(answer));
            assert!(body.get("provenance").is_some(), "{tool:?} {answer:?}: {body}");
            let hint = body["hint"].as_str().unwrap_or_else(|| panic!("{tool:?} {answer:?}: {body}"));
            assert!(hint.contains(super::session_hints::PROVENANCE), "{tool:?} {answer:?}: {hint}");
        }
    }
}

// --- 3. paging after a byte cut -----------------------------------------------

/// Pages cut by bytes (wide rows beside full tallies and a pending block)
/// still hand every row back exactly once across the cursor chain, each page
/// inside the ceiling. Control: in `bound_page_in_response`, drop the last
/// row of a cut page without moving its cursor -> a row is lost.
#[test]
fn paging_through_byte_cut_pages_returns_every_row_once() {
    for tool in [Tool::Callers, Tool::Callees, Tool::References, Tool::Implementations] {
        let (ex, ex_pad) = if tool == Tool::Implementations { (0, 0) } else { (50, 100) };
        let shape = Shape { rows: 300, row_pad: 300, fpad: 60, ex, ex_pad, pending: true };
        let store = build(shape, tool);
        let mut seen: Vec<String> = Vec::new();
        let mut cursor = None;
        let mut cut_pages = 0;
        for _ in 0..100 {
            let (body, bytes) = ask(tool, &store, true, 200, cursor.take(), None);
            assert!(bytes <= MAX_RESPONSE_BYTES, "{tool:?}: {bytes}");
            let page = rows(&body);
            assert!(!page.is_empty(), "{tool:?}: empty page mid-walk");
            seen.extend(page.iter().map(|row| row[tool.row_id()].as_str().unwrap().to_string()));
            if body["hasMore"] != true {
                break;
            }
            if page.len() < 200 {
                cut_pages += 1;
            }
            cursor = Some(body["nextCursor"].as_str().unwrap().to_string());
        }
        assert!(cut_pages >= 2, "{tool:?}: fixture must cut pages by bytes ({cut_pages})");
        let unique: HashSet<&String> = seen.iter().collect();
        assert_eq!(unique.len(), seen.len(), "{tool:?}: a row came back twice");
        // `find_references` walks the REFERENCES edges as rows too.
        let expected = if tool == Tool::References { 300 + ex } else { 300 };
        assert_eq!(seen.len(), expected, "{tool:?}: rows lost or added");
    }
}

// --- fit_budget -----------------------------------------------------------------

/// The search returns the largest budget at which the whole fits: here the
/// rest of the response is a fixed 5,000 bytes over a part that takes its
/// budget up to 30,000.
#[test]
fn fit_budget_finds_the_budget_at_which_the_whole_fits() {
    let measure = |budget: usize| {
        let part = budget.min(30_000);
        (part, part + 5_000)
    };
    let budget = response_bound::fit_budget(measure);
    assert_eq!(budget, MAX_RESPONSE_BYTES - 5_000);
    assert!(measure(budget).1 <= MAX_RESPONSE_BYTES);
}

/// A part at its floor (it no longer shrinks with the budget) ends the
/// search after one more round instead of walking the budget down to 0.
/// Control: drop `part >= last_part` from `fit_budget`'s stop condition
/// (~100 rounds).
#[test]
fn fit_budget_stops_at_a_part_that_no_longer_shrinks() {
    let mut rounds = 0;
    response_bound::fit_budget(|_| {
        rounds += 1;
        (1_000, MAX_RESPONSE_BYTES + 10)
    });
    assert!(rounds <= 2, "{rounds} rounds");
}

/// An empty slice is never cut, even at a budget below the 2 bytes of `[]`.
#[test]
fn an_empty_slice_is_never_cut_whatever_the_budget() {
    let empty: &[u32] = &[];
    assert_eq!(response_bound::longest_prefix_fitting(empty, 0), None);
    assert_eq!(response_bound::longest_prefix_fitting(empty, 1), None);
}

/// The byte cut of a bare page (`bound_page`).
mod bound_page {
    use super::*;
    use crate::response_bound::bound_page;
    use g_mesh_index::graph::pagination::{EdgeRank, EdgeRow, Page};
    use serde::Serialize;

    #[derive(Serialize)]
    struct Item {
        id: String,
        blob: String,
    }

    fn rank(edge_id: String, resolved: bool) -> EdgeRank {
        EdgeRank { resolved, locality: 0, file_row: 0, file_path: String::new(), start_line: 0, id: edge_id }
    }

    fn edge_row(id: &str, blob_len: usize) -> EdgeRow<Item> {
        EdgeRow {
            item: Item { id: id.to_string(), blob: "x".repeat(blob_len) },
            rank: rank(format!("e_{id}"), true),
        }
    }

    fn edge_row_resolved(id: &str, resolved: bool) -> EdgeRow<Item> {
        EdgeRow {
            item: Item { id: id.to_string(), blob: String::new() },
            rank: rank(format!("e_{id}"), resolved),
        }
    }

    #[test]
    fn a_page_that_already_fits_the_byte_budget_is_returned_completely_unchanged() {
        let rows = vec![edge_row("a", 10), edge_row("b", 10)];
        let page = bound_page(rows, true, Some("upstream-cursor".to_string()));

        assert_eq!(page.results.len(), 2);
        assert_eq!(page.results[0].id, "a");
        assert_eq!(page.results[1].id, "b");
        assert!(page.has_more, "has_more must pass through untouched when nothing needed truncating");
        assert_eq!(
            page.next_cursor.as_deref(),
            Some("upstream-cursor"),
            "an upstream cursor must not be replaced just because bound_page ran"
        );
    }

    #[test]
    fn an_oversized_page_truncates_to_the_longest_prefix_that_fits_the_budget() {
        // Each row's blob is ~1000 bytes: comfortably under budget alone, but
        // 30 of them together blow past MAX_RESPONSE_BYTES (20,000).
        let rows: Vec<EdgeRow<Item>> = (0..30).map(|i| edge_row(&format!("n{i:02}"), 1000)).collect();
        let page = bound_page(rows, false, None);

        assert!(page.results.len() < 30, "the full 30 rows must not fit in one page: {}", page.results.len());
        assert!(!page.results.is_empty());
        assert!(page.has_more, "a byte-truncated page must always report more");
        let cursor = page.next_cursor.expect("a byte-truncated page must carry a resumable cursor");

        let raw = serde_json::to_vec(&page.results).unwrap();
        assert!(
            raw.len() <= MAX_RESPONSE_BYTES,
            "the truncated page itself must respect the budget: {}",
            raw.len()
        );

        // The cursor must resume right after the last row actually returned,
        // not an arbitrary or off-by-one boundary.
        let last_included = page.results.last().unwrap().id.clone();
        let decoded: EdgeRank = decode_cursor(&cursor).unwrap();
        assert_eq!(decoded.id, format!("e_{last_included}"));
    }

    #[test]
    fn a_single_row_that_alone_exceeds_the_budget_is_still_returned_rather_than_an_empty_page() {
        let rows = vec![edge_row("huge", MAX_RESPONSE_BYTES + 1000)];
        let page = bound_page(rows, false, None);

        assert_eq!(page.results.len(), 1, "at least one row must survive even if it alone busts the budget");
        assert!(page.has_more, "an oversized single row is still a truncation, not a complete page");
        assert!(page.next_cursor.is_some());
    }

    #[test]
    fn an_empty_page_is_returned_unchanged_regardless_of_has_more() {
        let page: Page<Item> = bound_page(Vec::new(), false, None);
        assert!(page.results.is_empty());
        assert!(!page.has_more);
        assert!(page.next_cursor.is_none());
        assert!(!page.all_unresolved, "an empty page has nothing to be suspicious of");
    }

    #[test]
    fn a_page_where_every_row_is_unresolved_is_flagged_all_unresolved() {
        let rows = vec![edge_row_resolved("a", false), edge_row_resolved("b", false)];
        let page = bound_page(rows, false, None);
        assert!(page.all_unresolved, "every row unresolved must set the marker");
    }

    #[test]
    fn a_page_with_at_least_one_resolved_row_is_not_flagged_even_if_most_rows_are_unresolved() {
        let rows = vec![
            edge_row_resolved("resolved", true),
            edge_row_resolved("b", false),
            edge_row_resolved("c", false),
            edge_row_resolved("d", false),
        ];
        let page = bound_page(rows, false, None);
        assert!(!page.all_unresolved, "a single resolved row must be enough to clear the marker");
    }

    #[test]
    fn an_empty_result_set_is_never_flagged_all_unresolved() {
        let page: Page<Item> = bound_page(Vec::new(), false, None);
        assert!(!page.all_unresolved, "nothing to be suspicious of when there are no rows at all");
    }

    #[test]
    fn all_unresolved_reflects_the_truncated_prefix_actually_returned() {
        // Every row is unresolved and, individually, blows the byte budget -
        // forcing bound_page down its truncation path. The marker must still
        // come out true: truncation cuts the tail, but resolved:true rows
        // always sort first, so a cut prefix can only ever contain a subset
        // of an already-all-unresolved set.
        let rows: Vec<EdgeRow<Item>> = (0..5)
            .map(|i| EdgeRow {
                item: Item { id: format!("n{i}"), blob: "x".repeat(MAX_RESPONSE_BYTES / 3) },
                rank: rank(format!("e_n{i}"), false),
            })
            .collect();
        let page = bound_page(rows, false, None);
        assert!(page.results.len() < 5, "must actually have truncated for this test to prove anything");
        assert!(page.all_unresolved);
    }
}

/// The response bound over pages `graph::pagination` serves from a store.
mod over_graph_pages {
    use rusqlite::{params, Connection};
    use serde::Serialize;

    use crate::response_bound::{bound_page_within, tally_edge_files_bounded};
    use g_mesh_index::graph::pagination::{
        paginate_edges, Distinctness, EdgeRow, Page, ScoredEdge, FILE_KIND, MAX_PAGE_SIZE,
    };
    use g_mesh_index::graph::Direction;
    use g_mesh_index::storage::schema;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        schema::apply(&conn).unwrap();
        conn
    }

    fn make_ranked_node(conn: &Connection, id: &str, kind: &str, file_path: &str, start_line: i64) {
        conn.execute(
            "INSERT INTO nodes (id, kind, name, qualifiedName, filePath, startLine, startCol, endLine, endCol, language)
             VALUES (?1, ?2, ?1, ?1, ?3, ?4, 0, ?4, 0, 'rust')",
            params![id, kind, file_path, start_line],
        )
        .unwrap();
    }

    fn make_edge(conn: &Connection, id: &str, from: &str, to: &str, resolved: bool) {
        conn.execute(
            "INSERT INTO edges (id, fromId, toId, kind, source, engine, resolved) VALUES (?1, ?2, ?3, 'CALLS', 'syntactic', 'tree-sitter', ?4)",
            params![id, from, to, resolved],
        )
        .unwrap();
    }

    /// Every rank key varies somewhere in the fixture, and within one file
    /// the edge ids run against the line order, so a cursor that dropped any
    /// key would skip or repeat a row.
    fn mixed_fixture() -> Connection {
        let conn = setup();
        make_ranked_node(&conn, "root", "Function", "src/a/root.rs", 0);
        for (edge, file, line, resolved) in [
            ("e9", "src/a/x.rs", 2, true),
            ("e1", "src/a/x.rs", 5, true),
            ("e8", "src/a/root.rs", 7, true),
            ("e2", "src/a/root.rs", 3, false),
            ("e7", "lib/m.rs", 1, true),
            ("e3", "lib/m.rs", 1, true),
            ("e6", "src/ab/y.rs", 4, false),
            ("e4", "src/a/sub/z.rs", 4, true),
        ] {
            let node = format!("n_{edge}");
            make_ranked_node(&conn, &node, "Function", file, line);
            make_edge(&conn, edge, "root", &node, resolved);
        }
        make_ranked_node(&conn, "importer", FILE_KIND, "src/a/w.rs", 0);
        make_edge(&conn, "e5", "root", "importer", true);
        conn
    }

    fn ranked_page(
        conn: &Connection,
        anchor_file: &str,
        page_size: usize,
        cursor: Option<&str>,
    ) -> Page<ScoredEdge> {
        paginate_edges(
            conn,
            "root",
            Direction::Outgoing,
            &[],
            &[],
            anchor_file,
            Distinctness::Edges,
            page_size,
            cursor,
        )
        .unwrap()
    }

    #[derive(Serialize)]
    struct Item {
        id: String,
        blob: String,
    }

    /// A page cut for bytes rather than rows hands back a cursor built from
    /// the last kept row's whole rank, so the next SQL page starts exactly
    /// after it.
    #[test]
    fn a_page_cut_for_bytes_resumes_exactly_after_its_last_kept_row() {
        let conn = mixed_fixture();
        let page = ranked_page(&conn, "src/a/root.rs", MAX_PAGE_SIZE, None);
        let whole: Vec<String> = page.results.iter().map(|row| row.edge.id.clone()).collect();
        let rows: Vec<EdgeRow<Item>> = page
            .results
            .into_iter()
            .map(|row| EdgeRow {
                item: Item { id: row.edge.id.clone(), blob: "x".repeat(100) },
                rank: row.rank,
            })
            .collect();
        let budget =
            serde_json::to_vec(&rows.iter().take(3).map(|row| &row.item).collect::<Vec<_>>()).unwrap().len();

        let cut = bound_page_within(rows, false, None, budget);
        assert_eq!(cut.results.len(), 3, "precondition: the budget keeps three rows");
        assert!(cut.has_more);

        let mut served: Vec<String> = cut.results.into_iter().map(|item| item.id).collect();
        let rest = ranked_page(&conn, "src/a/root.rs", MAX_PAGE_SIZE, cut.next_cursor.as_deref());
        served.extend(rest.results.into_iter().map(|row| row.edge.id));

        assert_eq!(served, whole);
    }

    /// A collapsed `CALLS` edge (no `toDeclaration`) beside a bound one from
    /// the same caller onto the same callee is tallied once by the bounded
    /// file tally too, through the bound edge.
    #[test]
    fn a_collapsed_call_beside_its_bound_sibling_is_tallied_once_within_the_bound() {
        const CALLER: &str = "useString";
        const CALLEE: &str = "parse";
        let conn = setup();
        make_ranked_node(&conn, CALLER, "Function", "use.ts", 0);
        make_ranked_node(&conn, CALLEE, "Function", "lib.ts", 0);
        make_ranked_node(&conn, "other", "Function", "other.ts", 0);
        for (id, source, to_declaration) in [("collapsed", "syntactic", None), ("bound", "semantic", Some(0))]
        {
            conn.execute(
                "INSERT INTO edges (id, fromId, toId, kind, source, engine, resolved, toDeclaration)
                 VALUES (?1, ?2, ?3, 'CALLS', ?4, 'test', 1, ?5)",
                params![id, CALLER, CALLEE, source, to_declaration],
            )
            .unwrap();
        }

        let (files, truncated) =
            tally_edge_files_bounded(&conn, CALLEE, Direction::Incoming, &["CALLS"], &[]).unwrap();
        assert_eq!(files.iter().map(|file| file.refs).sum::<i64>(), 1);
        assert!(!truncated);
    }
}
