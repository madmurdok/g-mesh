//! Real logic behind the `search_code` MCP tool: embed the caller's free-text
//! query with the project's [`EmbeddingPipeline`], then rank stored node
//! vectors against it by cosine similarity via
//! `graph::pagination::paginate_by_score` - the generic score-ranked cursor
//! this tool was always meant to drive (see that function's own doc comment).
//!
//! Unlike every other tool in this module, there is no anchor node: the query
//! is arbitrary text, not a symbol already in the graph, so there is nothing
//! to resolve before searching and no `still_indexing`-style staleness check
//! beyond the shared one `prepare` already runs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use base64::prelude::{Engine, BASE64_STANDARD};
use rmcp::ErrorData;
use rusqlite::Connection;
use serde::Serialize;

use g_mesh_base::indexing_status::Phase;
use g_mesh_embed::ce_text::{ce_text, has_doc, source_lines, CeNode};
use g_mesh_embed::rerank::{self, RerankOutcome, Scorer};
use g_mesh_embed::EmbeddingPipeline;
use g_mesh_index::graph::pagination;
use g_mesh_index::graph::search::{self, NodeTextColumns};
use g_mesh_index::storage::vectors;

use super::context::QueryCtx;
use super::nl_verdict::{self, NlWindow};
use super::query::{ToolAnswer, WirePage};
use super::session_hints::{self, HintKey, SessionHints};
use super::similarity;
use super::tool_result::internal_error;
use super::{human_duration, SearchCodeParams};

/// One matched symbol, ranked by relevance to the query.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SearchResult {
    pub(super) symbol_id: String,
    pub(super) qualified_name: String,
    pub(super) kind: String,
    pub(super) file_path: String,
    start_line: i64,
    start_col: i64,
    /// Cosine similarity to the query, in `[-1.0, 1.0]` (in practice close to
    /// `[0.0, 1.0]` for related code text - both sides are L2-normalized, so
    /// this is exactly `1 - cosine_distance`). Higher is more similar; this
    /// is also the column `paginate_by_score` orders and pages by. Within a
    /// reranked window (`embedding::rerank`) the rows are ordered by the
    /// cross-encoder's blend, so this score need not fall monotonically
    /// there.
    pub(super) score: f64,
    /// The declaration's own `nodes.language`, read for
    /// [`super::similarity::floor`] and never serialized: the floor a row is
    /// judged against is a property of the language its text was written in,
    /// and the caller is handed the verdict rather than the inputs to it -
    /// see `super::similarity`'s doc comment on why the constant stays off
    /// the wire. Twenty copies of `"language":"typescript"` on a page whose
    /// rows are nearly always one language would also be the per-row
    /// repetition of a per-call fact that `super::provenance` argues against.
    #[serde(skip)]
    pub(super) language: String,
}

impl From<search::VectorHit> for SearchResult {
    fn from(hit: search::VectorHit) -> Self {
        SearchResult {
            symbol_id: hit.id,
            qualified_name: hit.qualified_name,
            kind: hit.kind,
            file_path: hit.file_path,
            start_line: hit.start_line,
            start_col: hit.start_col,
            score: hit.score,
            language: hit.language,
        }
    }
}

#[cfg(test)]
impl SearchResult {
    /// The two fields `super::similarity`'s tests vary, with the rest filled
    /// in. A constructor rather than `..Default::default()` because the two
    /// that matter are then impossible to omit by accident - a row with a
    /// default score of `0.0` would make every one of those tests pass for
    /// the wrong reason.
    pub(super) fn for_test(score: f64, language: &str) -> Self {
        Self {
            symbol_id: "n".to_string(),
            qualified_name: "pkg::n".to_string(),
            kind: "Function".to_string(),
            file_path: "a.rs".to_string(),
            start_line: 1,
            start_col: 0,
            score,
            language: language.to_string(),
        }
    }
}

/// The standard cursor-pagination envelope, serialized: `Page<T>` itself
/// isn't `Serialize` since it's shared by every list-shaped tool and none of
/// them agree on an item type. No `all_unresolved` field - unlike an edge
/// walk, a similarity-ranked page has no per-row linker-confidence concept to
/// report (mirrors `get_file_outline`'s `OutlinePage`, ranked by source
/// position for the same reason).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SearchPage {
    results: Vec<SearchResult>,
    has_more: bool,
    next_cursor: Option<String>,
    /// The verdict [`super::similarity::verdict`] reached about this page, and
    /// the only shape this tool has ever had that means *no* - see that
    /// module's doc comment. Absent on a page that matched, and absent on a
    /// continuation page, where the scores this verdict is computed from are
    /// not in hand.
    #[serde(skip_serializing_if = "Option::is_none")]
    no_match: Option<similarity::NoMatch>,
    /// [`super::similarity::low_similarity`]'s sentence: the same below-floor
    /// page asked in prose, where the top row may still be right. Never
    /// present together with `noMatch`; absent wherever `noMatch` would be.
    #[serde(skip_serializing_if = "Option::is_none")]
    low_similarity: Option<&'static str>,
    /// `session_hints::SEARCH_HITS`, once per session, on a page with hits
    /// and neither `noMatch` nor `lowSimilarity`; then
    /// `session_hints::RERANK_MODEL_MISSING` or `RERANK_MODEL_FAILED`, once
    /// per daemon, on a first, complete page ranked without the unavailable
    /// rerank model.
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
    /// Present only when the embedding pass was still owed: the rows were
    /// ranked from the vectors stored so far.
    #[serde(skip_serializing_if = "Option::is_none")]
    partial: Option<PartialCounts>,
}

/// What `search_code` answers: the page, led by a prose note while
/// embeddings are owed. Serialized as the page alone.
pub(crate) struct SearchAnswer {
    note: Option<String>,
    page: SearchPage,
}

impl Serialize for SearchAnswer {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.page.serialize(serializer)
    }
}

impl WirePage for SearchAnswer {
    fn lead_note(&self) -> Option<&str> {
        self.note.as_deref()
    }
}

/// `IndexingStatus::embed_progress` at the moment the page was ranked.
#[derive(Serialize)]
struct PartialCounts {
    embedded: u64,
    total: u64,
}

/// Where the embedding pass stood when a `search_code` call stopped waiting
/// for it.
enum PassState {
    /// Counting done: `embedded` of `total` computed.
    Running,
    /// Started, with nothing counted yet (`total` is 0).
    Counting,
    /// Not started ([`Phase::Structural`], or a walk under way again).
    NotStarted,
}

/// Why a `search_code` page is partial: the embedding pass had not finished
/// when the call's bounded wait ran out.
pub(crate) struct Coverage {
    state: PassState,
    embedded: u64,
    total: u64,
    /// How long this call waited; `None` when it did not wait because an
    /// earlier call had already waited the bound out for this pass.
    waited: Option<Duration>,
    root: PathBuf,
}

impl Coverage {
    /// `None` once `phase` is [`Phase::Ready`]: every embeddable node has its
    /// vector and the page is complete.
    pub(super) fn partial(
        phase: &Phase,
        embedded: u64,
        total: u64,
        waited: Option<Duration>,
        root: &Path,
    ) -> Option<Self> {
        let state = match phase {
            Phase::Ready => return None,
            Phase::Embedding if total > 0 => PassState::Running,
            Phase::Embedding => PassState::Counting,
            _ => PassState::NotStarted,
        };
        Some(Self { state, embedded, total, waited, root: root.to_path_buf() })
    }

    /// The text that leads a partial page, from the pass's own counts and
    /// `stored`, the number of vectors the page was ranked from.
    fn note(&self, stored: u64) -> String {
        let root = self.root.display();
        let waited = match self.waited {
            Some(waited) => format!("this call waited {}", human_duration(waited)),
            None => "this call did not wait: an earlier call already waited for this pass".to_string(),
        };
        let head = match self.state {
            PassState::Running => format!(
                "g-mesh: the embedding pass for {root} is still running (embeddings {} of {} computed, \
                 {waited}). Only symbols embedded so far were ranked",
                self.embedded, self.total
            ),
            PassState::Counting => format!(
                "g-mesh: the embedding pass for {root} has started but has not yet counted what needs \
                 embedding ({waited}); {stored} symbols from an earlier pass were ranked"
            ),
            PassState::NotStarted => format!(
                "g-mesh: the embedding pass for {root} has not started yet ({waited}); \
                 {stored} symbols from an earlier pass were ranked"
            ),
        };
        format!(
            "{head}. A symbol missing from these results may simply not be embedded yet. Call again later \
             for complete results."
        )
    }
}

/// Marks a cursor issued on a partial page: `partial:<stored>:<cursor>`,
/// where `<stored>` is the vector count the page was ranked from. `<stored>`
/// never contains `:`, so the inner cursor is everything after its first
/// `:` after the prefix (it may itself be a `rerank:` cursor).
const PARTIAL_CURSOR_PREFIX: &str = "partial:";

fn partial_cursor(stored: u64, cursor: &str) -> String {
    format!("{PARTIAL_CURSOR_PREFIX}{stored}:{cursor}")
}

/// `(stored, inner cursor)` for a cursor issued on a partial page; `None`
/// for any other cursor.
fn split_partial_cursor(cursor: &str) -> Option<(u64, &str)> {
    let (stored, inner) = cursor.strip_prefix(PARTIAL_CURSOR_PREFIX)?.split_once(':')?;
    Some((stored.parse().ok()?, inner))
}

/// Ranks every node embedded under `version` against `query` and
/// paginates the result.
/// Split out from `handle` so tests can drive it with a small `page_size`
/// without needing a page-size field on the public tool parameters - and,
/// since the resolution ladder's semantic rung was added, so that rung asks
/// the same question this tool does rather than growing a second copy of the
/// SQL that would drift from it.
pub(super) fn search(
    conn: &Connection,
    query: &[f32],
    version: &str,
    page_size: usize,
    cursor: Option<&str>,
) -> anyhow::Result<pagination::Page<SearchResult>> {
    let page = search::by_vector(conn, &vectors::pack(query), version, page_size, cursor)?;
    Ok(pagination::Page {
        results: page.results.into_iter().map(SearchResult::from).collect(),
        has_more: page.has_more,
        next_cursor: page.next_cursor,
        all_unresolved: page.all_unresolved,
    })
}

/// The first `k` rows [`search`] returns for `query`, as (node id, score):
/// exactly what `search_code` would rank. The embedding eval's harness-parity
/// check (`cli::embed_eval`) compares its own ranking against this.
#[cfg(feature = "embed-eval")]
pub fn top_k_for_eval(
    conn: &Connection,
    query: &[f32],
    version: &str,
    k: usize,
) -> anyhow::Result<Vec<(String, f64)>> {
    let page = search(conn, query, version, k, None)?;
    Ok(page.results.into_iter().map(|row| (row.symbol_id, row.score)).collect())
}

/// [`handle`] on the blocking pool. Query inference (and the model's load on
/// first use) and the store read block their thread for as long as they
/// take; on an async worker that would stall every other call the daemon is
/// serving. Dropping the returned future (a cancelled call) does not stop
/// the blocking work: it runs to completion and its answer is discarded.
pub(super) async fn handle_off_worker(
    ctx: QueryCtx,
    params: SearchCodeParams,
    coverage: Option<Coverage>,
) -> Result<ToolAnswer<SearchAnswer>, ErrorData> {
    tokio::task::spawn_blocking(move || handle(&ctx, params, coverage.as_ref()))
        .await
        .map_err(|e| internal_error("search_code task failed", e.into()))?
}

/// Answers one `search_code` call. `coverage` is `Some` when the embedding
/// pass is still owed: the page is then ranked from the stored vectors, led
/// by a note, marked `partial`, carries no floor verdict, and its cursor is
/// refused once the stored vector count changes (the continuation would rank
/// a different set).
///
/// Only a first, complete page is reranked (`embedding::rerank`), and its
/// verdict is judged on the embedding order's page, so the verdict never
/// depends on the rerank. The reranker's texts read their body lines from
/// the files under `ctx.project_root`; an empty root has no body.
pub(super) fn handle(
    ctx: &QueryCtx,
    params: SearchCodeParams,
    coverage: Option<&Coverage>,
) -> Result<ToolAnswer<SearchAnswer>, ErrorData> {
    let QueryCtx { store, embedding, shapes, hints, .. } = ctx;
    let project_root = Some(ctx.project_root.as_path()).filter(|root| !root.as_os_str().is_empty());
    let Some(query_vector) = embedding.embed_query(&params.query) else {
        return Ok(ToolAnswer::refused(
            "g-mesh: semantic search is not available for this project - no embedding model \
             is loaded. Run `g-mesh model fetch` and restart the daemon, or use the \
             structural tools (find_references, find_definition, ...) instead.",
        ));
    };

    let conn = store.read();
    let partial_cursor_in = params.cursor.as_deref().and_then(split_partial_cursor);
    let stored = if coverage.is_some() || partial_cursor_in.is_some() {
        vectors::count_embedded_nodes(&conn, embedding.embedding_version())
            .map_err(|e| internal_error("failed to count stored vectors", e))?
    } else {
        0
    };
    let cursor = match partial_cursor_in {
        Some((issued, _)) if issued != stored => {
            return Ok(ToolAnswer::refused(format!(
                "g-mesh: this cursor came from a page ranked while the embedding pass was still running \
                 ({issued} symbols embedded then, {stored} now), so its continuation would rank a different \
                 set. Call search_code again without `cursor`."
            )));
        }
        Some((_, inner)) => Some(inner),
        None => params.cursor.as_deref(),
    };

    let page_size = pagination::resolve_page_size(params.limit);
    // A first, complete page reranks when the cross-encoder is on and
    // loaded; every other call is ranked exactly as without a rerank.
    let scorer = match (cursor, coverage) {
        (None, None) => embedding.reranker().scorer(),
        _ => None,
    };
    let ranked = match (scorer, cursor.and_then(split_rerank_cursor)) {
        (Some(scorer), _) => first_page_reranked(
            &conn,
            embedding,
            scorer,
            &params.query,
            &query_vector,
            page_size,
            project_root,
        ),
        (None, Some(rerank_cursor)) => {
            continue_rerank(&conn, &query_vector, embedding.embedding_version(), page_size, rerank_cursor)
        }
        (None, None) => {
            search(&conn, &query_vector, embedding.embedding_version(), page_size, cursor).map(Ranked::plain)
        }
    }
    .map_err(|e| internal_error("failed to search code", e))?;
    let Ranked { page, judged, nl } = ranked;
    let judged = judged.as_deref().unwrap_or(&page.results);

    let no_match = match coverage {
        None => similarity::verdict(embedding.variant(), shapes, &params.query, cursor, judged),
        Some(_) => similarity::partial_verdict(embedding.variant(), shapes, &params.query, cursor, judged),
    };
    let low_similarity = match coverage {
        None => similarity::prose_low_similarity(
            embedding.variant(),
            shapes,
            &params.query,
            cursor,
            judged,
            nl.as_ref(),
        ),
        Some(_) => None,
    };
    let next_cursor = match coverage {
        None => page.next_cursor,
        Some(_) => page.next_cursor.map(|next| partial_cursor(stored, &next)),
    };
    let hint = match coverage {
        None => session_hints::join([
            search_hint(&page.results, no_match.is_some() || low_similarity.is_some(), hints),
            rerank_model_hint(cursor, page.results.len(), embedding),
        ]),
        Some(_) => None,
    };
    let body = SearchPage {
        results: page.results,
        has_more: page.has_more,
        next_cursor,
        no_match,
        low_similarity,
        hint,
        partial: coverage.map(|c| PartialCounts { embedded: c.embedded, total: c.total }),
    };
    let note = coverage.map(|coverage| coverage.note(stored));
    Ok(ToolAnswer::Page(SearchAnswer { note, page: body }))
}

/// A page ready to answer with, and the rows its verdict is judged on when
/// those are not the page's own: a reranked first page is judged on the
/// embedding order's page, the rows and the page size the verdict has
/// always seen. `nl` is the reranked window the learned prose verdict
/// reads, set only when the loaded stack is the one it was fitted on.
struct Ranked {
    page: pagination::Page<SearchResult>,
    judged: Option<Vec<SearchResult>>,
    nl: Option<NlWindow>,
}

impl Ranked {
    fn plain(page: pagination::Page<SearchResult>) -> Self {
        Self { page, judged: None, nl: None }
    }
}

/// Marks a cursor issued on a reranked first page whose window did not fit:
/// `rerank:<base64 JSON RerankCursor>`.
const RERANK_CURSOR_PREFIX: &str = "rerank:";

/// What a page after a reranked first page continues from: the window rows
/// not shown yet, in reranked order, then the embedding order after the
/// window's last row.
#[derive(Serialize, serde::Deserialize)]
struct RerankCursor {
    rest: Vec<String>,
    /// [`search`]'s cursor at the window's last row; `None` when nothing
    /// ranked after it.
    after: Option<String>,
}

fn rerank_cursor(cursor: &RerankCursor) -> String {
    let json = serde_json::to_vec(cursor).expect("a rerank cursor always serializes");
    format!("{RERANK_CURSOR_PREFIX}{}", BASE64_STANDARD.encode(json))
}

/// The payload of a `rerank:` cursor; `None` for any other cursor.
fn split_rerank_cursor(cursor: &str) -> Option<&str> {
    cursor.strip_prefix(RERANK_CURSOR_PREFIX)
}

fn decode_rerank_cursor(payload: &str) -> anyhow::Result<RerankCursor> {
    let bytes = BASE64_STANDARD.decode(payload).context("invalid rerank cursor encoding")?;
    serde_json::from_slice(&bytes).context("invalid rerank cursor payload")
}

/// What a `search_code` cursor carries, decoded through the product's own
/// decoders, for tests that compare cursors with a float tolerance (a score
/// cursor holds the score's exact bits, which differ across platforms).
#[cfg(test)]
#[derive(Debug)]
pub(super) enum CursorParts {
    Score { score: f64, id: String },
    Rerank { rest: Vec<String>, after: Option<Box<CursorParts>> },
    Partial { stored: u64, inner: Box<CursorParts> },
}

#[cfg(test)]
pub(super) fn cursor_parts(cursor: &str) -> anyhow::Result<CursorParts> {
    if let Some((stored, inner)) = split_partial_cursor(cursor) {
        return Ok(CursorParts::Partial { stored, inner: Box::new(cursor_parts(inner)?) });
    }
    if let Some(payload) = split_rerank_cursor(cursor) {
        let RerankCursor { rest, after } = decode_rerank_cursor(payload)?;
        let after = after.as_deref().map(cursor_parts).transpose()?.map(Box::new);
        return Ok(CursorParts::Rerank { rest, after });
    }
    let (score, id) = pagination::score_cursor_parts(cursor)?;
    Ok(CursorParts::Score { score, id })
}

/// A first page with the window reranked (`embedding::rerank`): the
/// embedding ranking's first `max(page_size, WINDOW)` rows, the first
/// `WINDOW` of them reordered. A `page_size` under the window shows the
/// first `page_size` reranked rows and hands out a `rerank:` cursor for the
/// rest. When this call's scoring fails, or the first row already answers
/// the query ([`rerank::confident`]), the page is the plain one.
fn first_page_reranked(
    conn: &Connection,
    embedding: &EmbeddingPipeline,
    scorer: &dyn Scorer,
    query: &str,
    query_vector: &[f32],
    page_size: usize,
    project_root: Option<&Path>,
) -> anyhow::Result<Ranked> {
    let version = embedding.embedding_version();
    let mut window = search(conn, query_vector, version, page_size.max(rerank::WINDOW), None)?;
    let reranked = window.results.len().min(rerank::WINDOW);
    if reranked < 2 || rerank::confident(query, &window.results[0].qualified_name) {
        return search(conn, query_vector, version, page_size, None).map(Ranked::plain);
    }
    let (texts, has_doc) =
        window_texts(conn, &window.results[..reranked], project_root, &|text| scorer.count_tokens(text))?;
    let cosines: Vec<f64> = window.results[..reranked].iter().map(|row| row.score).collect();
    let reranker = embedding.reranker();
    let Some(rerank::Scored { order, logits }) = reranker.scored(scorer, query, &texts, &cosines) else {
        return search(conn, query_vector, version, page_size, None).map(Ranked::plain);
    };
    let nl = reranker
        .fitted_stack()
        .and_then(|(variant, beta, overridden)| {
            nl_verdict::fitted_model(embedding.variant(), variant, beta, overridden)
        })
        .map(|model| NlWindow {
            model,
            languages: window.results[..reranked].iter().map(|row| row.language.clone()).collect(),
            cosines,
            logits: logits.iter().copied().map(f64::from).collect(),
            order: order.clone(),
            has_doc,
        });

    let judged = window.results[..page_size.min(window.results.len())].to_vec();
    let mut rows: Vec<Option<SearchResult>> = window.results.drain(..).map(Some).collect();
    let tail = rows.split_off(reranked);
    let mut ordered: Vec<SearchResult> =
        order.iter().map(|&i| rows[i].take().expect("the order is a permutation")).collect();
    ordered.extend(tail.into_iter().flatten());

    if ordered.len() <= page_size {
        // The whole window is on this page: `search`'s own cursor, at the
        // page's last embedding-order row, continues after the same set.
        let page = pagination::Page { results: ordered, ..window };
        return Ok(Ranked { page, judged: Some(judged), nl });
    }
    let rest = ordered.split_off(page_size).into_iter().map(|row| row.symbol_id).collect();
    let next = rerank_cursor(&RerankCursor { rest, after: window.next_cursor.take() });
    let page = pagination::Page { results: ordered, has_more: true, next_cursor: Some(next), ..window };
    Ok(Ranked { page, judged: Some(judged), nl })
}

/// The cross-encoder's text of each row ([`ce_text`]), from the node's
/// current columns and its file under `project_root` (no body without a
/// root, or for a file that cannot be read). Each distinct file is read
/// once per call. A row whose node is gone gets an empty text. Beside each
/// text, whether the row's doc comment keeps text once trimmed
/// ([`has_doc`]); `false` for a row whose node is gone.
fn window_texts(
    conn: &Connection,
    rows: &[SearchResult],
    project_root: Option<&Path>,
    tok: &dyn Fn(&str) -> usize,
) -> anyhow::Result<(Vec<String>, Vec<bool>)> {
    let columns = search::node_text_columns(conn, rows.iter().map(|row| row.symbol_id.as_str()))?;
    let mut files: HashMap<String, Option<Vec<String>>> = HashMap::new();
    Ok(columns
        .into_iter()
        .map(|columns| {
            let Some(columns) = columns else {
                return (String::new(), false);
            };
            let lines = match (project_root, columns.file_path.as_deref()) {
                (Some(root), Some(file_path)) => files
                    .entry(file_path.to_string())
                    .or_insert_with(|| source_lines(&root.join(file_path)))
                    .as_deref(),
                _ => None,
            };
            (ce_text(&ce_node(&columns), lines, tok), has_doc(columns.doc_comment.as_deref()))
        })
        .unzip())
}

/// [`ce_text`]'s view of a node's columns.
fn ce_node(columns: &NodeTextColumns) -> CeNode<'_> {
    CeNode {
        kind: columns.kind.as_deref(),
        native_kind: columns.native_kind.as_deref(),
        name: columns.name.as_deref(),
        qualified_name: columns.qualified_name.as_deref(),
        file_path: columns.file_path.as_deref(),
        start_line: usize::try_from(columns.start_line).unwrap_or(0),
        end_line: usize::try_from(columns.end_line).unwrap_or(0),
        language: columns.language.as_deref(),
        signature: columns.signature.as_deref(),
        doc_comment: columns.doc_comment.as_deref(),
    }
}

/// A page after a reranked first page: the window rows the cursor still
/// holds, in its order, each re-read with its cosine recomputed and skipped
/// if it no longer has a vector; then the embedding order after the window.
/// No scoring runs here.
fn continue_rerank(
    conn: &Connection,
    query_vector: &[f32],
    version: &str,
    page_size: usize,
    payload: &str,
) -> anyhow::Result<Ranked> {
    let RerankCursor { rest, after } = decode_rerank_cursor(payload)?;
    let mut results = rows_by_id(conn, query_vector, version, &rest)?;
    if results.len() > page_size {
        let remaining = results.split_off(page_size).into_iter().map(|row| row.symbol_id).collect();
        let next = rerank_cursor(&RerankCursor { rest: remaining, after });
        return Ok(Ranked::plain(pagination::Page {
            results,
            has_more: true,
            next_cursor: Some(next),
            all_unresolved: false,
        }));
    }
    let page = match after {
        None => pagination::Page { results, has_more: false, next_cursor: None, all_unresolved: false },
        Some(after) if results.len() == page_size => {
            pagination::Page { results, has_more: true, next_cursor: Some(after), all_unresolved: false }
        }
        Some(after) => {
            let tail = search(conn, query_vector, version, page_size - results.len(), Some(&after))?;
            results.extend(tail.results);
            pagination::Page { results, ..tail }
        }
    };
    Ok(Ranked::plain(page))
}

/// The rows for `ids` that still have a vector under `version`, in `ids`'
/// order, scored as [`search`] scores them.
fn rows_by_id(
    conn: &Connection,
    query_vector: &[f32],
    version: &str,
    ids: &[String],
) -> anyhow::Result<Vec<SearchResult>> {
    let hits = search::hits_by_id(conn, &vectors::pack(query_vector), version, ids)?;
    Ok(hits.into_iter().map(SearchResult::from).collect())
}

/// `judged` is true when the page carries `noMatch` or `lowSimilarity`: the
/// hint's "once one plausibly matches ... stop" must not sit beside either.
fn search_hint(results: &[SearchResult], judged: bool, hints: &SessionHints) -> Option<&'static str> {
    hints.once(!results.is_empty() && !judged, HintKey::SearchHits, session_hints::SEARCH_HITS)
}

/// `RERANK_MODEL_MISSING` or `RERANK_MODEL_FAILED` on a first page (`cursor`
/// is `None`) of at least 2 rows, the fewest a rerank reorders, when the
/// rerank model is unavailable: at most once per daemon. The caller asks only
/// for a complete page; a switched-off rerank never gets it.
fn rerank_model_hint(
    cursor: Option<&str>,
    rows: usize,
    embedding: &EmbeddingPipeline,
) -> Option<&'static str> {
    if cursor.is_some() || rows < 2 {
        return None;
    }
    match embedding.reranker().take_unavailable_hint()? {
        RerankOutcome::Absent => Some(session_hints::RERANK_MODEL_MISSING),
        _ => Some(session_hints::RERANK_MODEL_FAILED),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::query::test_support::Rendered;
    use crate::query_shapes::QueryShapes;
    use g_mesh_index::storage::index_store::IndexStore;
    use g_mesh_index::storage::schema;
    use g_mesh_index::storage::vectors::{insert, register_extension};

    fn setup() -> Connection {
        register_extension();
        let conn = Connection::open_in_memory().unwrap();
        schema::apply(&conn).unwrap();
        conn
    }

    fn insert_node(conn: &Connection, id: &str, qualified_name: &str, file_path: &str) {
        conn.execute(
            "INSERT INTO nodes (id, kind, name, qualifiedName, filePath, startLine, startCol, endLine, endCol, language)
             VALUES (?1, 'Function', ?1, ?2, ?3, 1, 0, 3, 1, 'rust')",
            rusqlite::params![id, qualified_name, file_path],
        )
        .unwrap();
    }

    fn json_body(result: &impl Rendered) -> serde_json::Value {
        let result = &result.rendered();
        assert_ne!(result.is_error, Some(true), "expected a success result: {:?}", result.content);
        match &result.content[0] {
            rmcp::model::ContentBlock::Text(text) => serde_json::from_str(&text.text).unwrap(),
            other => panic!("expected text/json content, got {other:?}"),
        }
    }

    fn error_text(result: &impl Rendered) -> String {
        let result = &result.rendered();
        assert_eq!(result.is_error, Some(true), "expected an error result: {:?}", result.content);
        match &result.content[0] {
            rmcp::model::ContentBlock::Text(text) => text.text.clone(),
            other => panic!("expected text content, got {other:?}"),
        }
    }

    /// The unit-level half of the ranking behavior: given vectors already in
    /// the table (no real model needed here - see `search`'s split-out from
    /// `handle`), the nearest one by direction ranks first and carries the
    /// highest score.
    #[test]
    fn the_nearest_vector_ranks_first_with_the_highest_score() {
        let conn = setup();
        insert_node(&conn, "alpha", "pkg::alpha", "a.rs");
        insert_node(&conn, "beta", "pkg::beta", "b.rs");
        insert_node(&conn, "gamma", "pkg::gamma", "c.rs");
        insert(&conn, "alpha", &[1.0, 0.0, 0.0], "v1").unwrap();
        insert(&conn, "beta", &[0.0, 1.0, 0.0], "v1").unwrap();
        insert(&conn, "gamma", &[0.0, 0.0, 1.0], "v1").unwrap();

        let page = search(&conn, &[0.9, 0.05, 0.05], "v1", 10, None).unwrap();
        assert_eq!(page.results.len(), 3);
        assert_eq!(page.results[0].symbol_id, "alpha");
        assert!(
            page.results[0].score > page.results[1].score && page.results[0].score > page.results[2].score,
            "the nearest result must carry the highest score: {:?}",
            page.results.iter().map(|r| (r.symbol_id.as_str(), r.score)).collect::<Vec<_>>()
        );
    }

    /// A node with no vector row at all (nothing to embed - see
    /// `embedding::pipeline::text_to_embed`) must never appear, without a
    /// separate filter beyond the inner join.
    #[test]
    fn a_node_with_no_vector_row_never_appears() {
        let conn = setup();
        insert_node(&conn, "embedded", "pkg::embedded", "a.rs");
        insert_node(&conn, "unembedded", "pkg::unembedded", "b.rs");
        insert(&conn, "embedded", &[1.0, 0.0, 0.0], "v1").unwrap();

        let page = search(&conn, &[1.0, 0.0, 0.0], "v1", 10, None).unwrap();
        assert_eq!(page.results.len(), 1);
        assert_eq!(page.results[0].symbol_id, "embedded");
    }

    #[test]
    fn zero_matches_is_an_empty_page_not_an_error() {
        let conn = setup();
        let page = search(&conn, &[1.0, 0.0, 0.0], "v1", 10, None).unwrap();
        assert!(page.results.is_empty());
        assert!(!page.has_more);
    }

    #[test]
    fn search_paginates_across_cursor_continuation() {
        let conn = setup();
        for i in 0..5 {
            let id = format!("n{i}");
            insert_node(&conn, &id, &format!("pkg::{id}"), "a.rs");
            // Distinct, decreasing similarity to [1.0, 0.0, ...] as i grows.
            insert(&conn, &id, &[1.0 - (i as f32) * 0.1, i as f32 * 0.1, 0.0], "v1").unwrap();
        }

        let mut seen = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = search(&conn, &[1.0, 0.0, 0.0], "v1", 2, cursor.as_deref()).unwrap();
            seen.extend(page.results.into_iter().map(|r| r.symbol_id));
            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
        }

        assert_eq!(
            seen,
            vec!["n0", "n1", "n2", "n3", "n4"],
            "every match must appear exactly once, most similar first"
        );
    }

    /// `handle`'s own contract when no model is loaded: a tool-level error
    /// naming the fetch script, not a crash or a silently empty page - an
    /// empty page here would be indistinguishable from "no matches" (the same
    /// reasoning task 104 gives for `allUnresolved`, and GM-394's cold-start
    /// wait gives for never answering a tool call "not ready" instead).
    #[test]
    fn handle_reports_a_tool_error_when_no_embedding_model_is_loaded() {
        let conn = Arc::new(IndexStore::new(setup()));
        let embedding = EmbeddingPipeline::disabled();

        let params = SearchCodeParams { query: "reads a file".to_string(), ..Default::default() };
        let result =
            handle(&QueryCtx { embedding: Arc::new(embedding), ..QueryCtx::for_test(&conn) }, params, None)
                .unwrap();
        assert!(error_text(&result).contains("g-mesh model fetch"));
    }

    /// A pipeline whose model directory holds nothing is the same "not
    /// available" path a project that never fetched weights hits - the load
    /// fails its own `Path::exists()` check before touching the network or
    /// the filesystem further. The directory is given to the pipeline rather
    /// than set through `MODEL_DIR_ENV`, which every other thread in this
    /// process reads.
    #[test]
    fn handle_reports_a_tool_error_when_the_configured_model_is_unavailable() {
        let conn = Arc::new(IndexStore::new(setup()));
        let mut settings =
            g_mesh_embed::settings::embedding_settings(&g_mesh_base::config::EmbeddingConfig::default());
        settings.model.dir_override = Some(Path::new("/nonexistent-g-mesh-test-model-dir").to_path_buf());
        let embedding = EmbeddingPipeline::load(settings);

        let params = SearchCodeParams { query: "reads a file".to_string(), ..Default::default() };
        let result =
            handle(&QueryCtx { embedding: Arc::new(embedding), ..QueryCtx::for_test(&conn) }, params, None)
                .unwrap();
        assert!(error_text(&result).contains("g-mesh model fetch"));
    }

    /// `search`'s own page-size handling, exercised directly the same way
    /// `find_references`' equivalent test drives `list_references` - a real
    /// model is only needed to turn a caller's text into `query`, never to
    /// rank or paginate rows already in `vectors`.
    #[test]
    fn a_large_page_size_returns_every_match_in_one_call() {
        let conn = setup();
        for i in 0..25 {
            let id = format!("n{i}");
            insert_node(&conn, &id, &format!("pkg::{id}"), "a.rs");
            insert(&conn, &id, &[1.0, i as f32 * 0.01, 0.0], "v1").unwrap();
        }

        let page = search(&conn, &[1.0, 0.0, 0.0], "v1", 25, None).unwrap();
        assert_eq!(page.results.len(), 25, "all 25 must come back in one page");
        assert!(!page.has_more);
    }

    /// Inserts a node whose language is `language`, so a test can drive
    /// `similarity::floor`'s per-language table through the real handler.
    fn insert_node_in(conn: &Connection, id: &str, language: &str) {
        conn.execute(
            "INSERT INTO nodes (id, kind, name, qualifiedName, filePath, startLine, startCol, endLine, endCol, language)
             VALUES (?1, 'Function', ?1, ?1, 'a.ts', 1, 0, 3, 1, ?2)",
            rusqlite::params![id, language],
        )
        .unwrap();
    }

    /// GM-381's wire contract, and its control: the same index and the same
    /// page shape, one query that clears TypeScript's floor and one that does
    /// not. The healthy page must carry no `noMatch` key at all - not `null`,
    /// not an empty object - or the field is a footnote rather than a signal.
    #[test]
    fn a_page_below_the_floor_says_no_and_a_page_above_it_says_nothing() {
        let conn = setup();
        insert_node_in(&conn, "ts", "typescript");
        // Cosine 1.0 against [1,0] and 0.0 against [0,1]: comfortably either
        // side of typescript's floor, whatever the table says it is.
        insert(&conn, "ts", &[1.0, 0.0], "v1").unwrap();

        let matched = search(&conn, &[1.0, 0.0], "v1", 10, None).unwrap();
        let missed = search(&conn, &[0.0, 1.0], "v1", 10, None).unwrap();

        assert_eq!(
            super::super::similarity::verdict(
                g_mesh_embed::EmbedVariant::Jina,
                QueryShapes::shipped(),
                "readFile",
                None,
                &matched.results
            ),
            None
        );
        let verdict = super::super::similarity::verdict(
            g_mesh_embed::EmbedVariant::Jina,
            QueryShapes::shipped(),
            "readFile",
            None,
            &missed.results,
        )
        .expect("a page scoring 0.0 cannot be a match");
        let body: serde_json::Value = serde_json::from_str(
            &serde_json::to_string(&SearchPage {
                results: missed.results,
                has_more: false,
                next_cursor: None,
                no_match: Some(verdict),
                low_similarity: None,
                hint: None,
                partial: None,
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(body["noMatch"]["reason"], "belowSimilarityFloor");
        let healthy: serde_json::Value = serde_json::from_str(
            &serde_json::to_string(&SearchPage {
                results: matched.results,
                has_more: false,
                next_cursor: None,
                no_match: None,
                low_similarity: None,
                hint: None,
                partial: None,
            })
            .unwrap(),
        )
        .unwrap();
        assert!(healthy.get("noMatch").is_none(), "a matching page must carry no key at all: {healthy}");
        assert!(healthy.get("lowSimilarity").is_none(), "{healthy}");
    }

    /// The prose counterpart of the test above: the same missed page, asked
    /// in prose, serializes a `lowSimilarity` string beside its rows and no
    /// `noMatch` key.
    #[test]
    fn a_prose_page_below_the_floor_carries_low_similarity_and_its_rows() {
        let conn = setup();
        insert_node_in(&conn, "ts", "typescript");
        insert(&conn, "ts", &[1.0, 0.0], "v1").unwrap();
        let missed = search(&conn, &[0.0, 1.0], "v1", 10, None).unwrap();

        let no_match = similarity::verdict(
            g_mesh_embed::EmbedVariant::Jina,
            QueryShapes::shipped(),
            "reads a file",
            None,
            &missed.results,
        );
        let low_similarity = similarity::low_similarity(
            g_mesh_embed::EmbedVariant::Jina,
            QueryShapes::shipped(),
            "reads a file",
            None,
            &missed.results,
        );
        let body: serde_json::Value = serde_json::from_str(
            &serde_json::to_string(&SearchPage {
                results: missed.results,
                has_more: false,
                next_cursor: None,
                no_match,
                low_similarity,
                hint: None,
                partial: None,
            })
            .unwrap(),
        )
        .unwrap();

        assert!(body.get("noMatch").is_none(), "{body}");
        assert!(body["lowSimilarity"].as_str().is_some_and(|s| s.contains("may still be right")), "{body}");
        assert_eq!(body["results"].as_array().unwrap().len(), 1, "the rows stay: {body}");
    }

    #[test]
    fn a_page_with_hits_and_no_verdict_carries_the_search_hint_once_per_session() {
        let hit = || vec![SearchResult::for_test(0.9, "rust")];
        let session = SessionHints::default();

        assert_eq!(search_hint(&[], false, &session), None, "no hits");
        assert_eq!(search_hint(&hit(), true, &session), None, "noMatch or lowSimilarity");
        assert_eq!(search_hint(&hit(), false, &session), Some(session_hints::SEARCH_HITS));
        assert_eq!(search_hint(&hit(), false, &session), None, "once per session");
        assert_eq!(search_hint(&hit(), false, &SessionHints::default()), Some(session_hints::SEARCH_HITS));
    }

    /// The other half of that contract, against a real paginated index: the
    /// second page of a search holds rows that are all below the floor - it is
    /// the tail of a ranking, so of course it does - and must still carry no
    /// verdict. The first page of the same search is the control, and it does
    /// carry one, so the two arms differ only in the cursor.
    #[test]
    fn a_continuation_page_carries_no_verdict_although_its_rows_are_all_below_the_floor() {
        let conn = setup();
        for i in 0..4 {
            let id = format!("n{i}");
            insert_node_in(&conn, &id, "typescript");
            // Nearly orthogonal to the query below, so every row on both
            // pages scores far under typescript's floor.
            insert(&conn, &id, &[0.01 * (i as f32) + 0.01, 1.0, 0.0], "v1").unwrap();
        }
        let first = search(&conn, &[1.0, 0.0, 0.0], "v1", 2, None).unwrap();
        assert!(first.has_more, "the fixture must produce a second page");
        let cursor = first.next_cursor.clone().unwrap();
        let second = search(&conn, &[1.0, 0.0, 0.0], "v1", 2, Some(&cursor)).unwrap();
        assert!(
            second
                .results
                .iter()
                .all(|r| r.score
                    < super::super::similarity::floor(g_mesh_embed::EmbedVariant::Jina, "typescript")),
            "the fixture must put the whole continuation under the floor: {:?}",
            second.results.iter().map(|r| r.score).collect::<Vec<_>>()
        );

        assert!(
            super::super::similarity::verdict(
                g_mesh_embed::EmbedVariant::Jina,
                QueryShapes::shipped(),
                "readFile",
                None,
                &first.results
            )
            .is_some(),
            "the control: the first page of this same search is a no"
        );
        assert_eq!(
            super::super::similarity::verdict(
                g_mesh_embed::EmbedVariant::Jina,
                QueryShapes::shipped(),
                "readFile",
                Some(&cursor),
                &second.results
            ),
            None,
            "a continuation is never judged"
        );
        assert!(
            similarity::low_similarity(
                g_mesh_embed::EmbedVariant::Jina,
                QueryShapes::shipped(),
                "reads a file",
                None,
                &first.results
            )
            .is_some(),
            "prose control"
        );
        assert_eq!(
            similarity::low_similarity(
                g_mesh_embed::EmbedVariant::Jina,
                QueryShapes::shipped(),
                "reads a file",
                Some(&cursor),
                &second.results
            ),
            None
        );
    }

    /// Task #50's acceptance criterion, end to end: a free-text query
    /// semantically related to a symbol's own doc comment ranks that symbol
    /// above an unrelated one - both sides (the stored node vectors via
    /// `embed_node`, the query vector via `handle`'s call to `embed_query`)
    /// going through the same real model, not synthetic vectors like the
    /// tests above.
    #[test]
    #[ignore = "needs the real model weights; run `g-mesh model fetch` first"]
    fn a_query_related_to_a_docstring_ranks_that_symbol_above_an_unrelated_one() {
        let dir = g_mesh_embed::settings::model_dir(g_mesh_embed::DEFAULT_MODEL_NAME)
            .expect("failed to resolve the default model directory");
        assert!(
            dir.join("model.onnx").exists() && dir.join("tokenizer.json").exists(),
            "real model weights are required for this test; run `g-mesh model fetch` first"
        );
        let model = g_mesh_embed::EmbeddingModel::load(&dir).expect("failed to load the real model");

        let conn = setup();
        insert_node(&conn, "reader", "pkg::readFileAsString", "a.rs");
        insert_node(&conn, "math", "pkg::unrelatedMathHelper", "b.rs");
        g_mesh_embed::pipeline::embed_node(
            &model,
            &conn,
            "reader",
            &g_mesh_embed::text::EmbedInput {
                kind: "Function",
                name: "readFileAsString",
                qualified_name: "pkg::readFileAsString",
                file_path: "a.rs",
                doc: Some("Reads a file from disk and returns its contents as a string."),
                signature: Some("readFileAsString(path: string): string"),
                generated: false,
            },
            "jina-embeddings-v2-base-code",
        )
        .unwrap();
        g_mesh_embed::pipeline::embed_node(
            &model,
            &conn,
            "math",
            &g_mesh_embed::text::EmbedInput {
                kind: "Function",
                name: "unrelatedMathHelper",
                qualified_name: "pkg::unrelatedMathHelper",
                file_path: "b.rs",
                doc: None,
                signature: Some("unrelatedMathHelper(a: number, b: number): number"),
                generated: false,
            },
            "jina-embeddings-v2-base-code",
        )
        .unwrap();

        let conn = Arc::new(IndexStore::new(conn));
        let embedding = EmbeddingPipeline::load(g_mesh_embed::settings::embedding_settings(
            &g_mesh_base::config::EmbeddingConfig::default(),
        ));
        let params = SearchCodeParams {
            query: "load the contents of a file from the filesystem".to_string(),
            ..Default::default()
        };
        let body = json_body(
            &handle(&QueryCtx { embedding: Arc::new(embedding), ..QueryCtx::for_test(&conn) }, params, None)
                .unwrap(),
        );

        let results = body["results"].as_array().unwrap();
        assert_eq!(results.len(), 2, "both embedded symbols must come back");
        assert_eq!(
            results[0]["symbolId"], "reader",
            "the symbol whose docstring matches the query must rank first: {results:?}"
        );
    }

    /// A noise node whose pre-filter vector the one-time purge deleted
    /// leaves `search` but stays in the graph `find_definition` reads.
    /// Control: the purge controls in `embedding::backfill::tests` (its
    /// vector stays, and `search` returns it).
    #[test]
    fn a_purged_noise_node_leaves_search_but_not_the_graph() {
        let conn = setup();
        insert_node(&conn, "alpha", "pkg::alpha", "a.rs");
        conn.execute(
            "INSERT INTO nodes (id, kind, name, qualifiedName, filePath, startLine, startCol, endLine, endCol, signature, language)
             VALUES ('semantic', 'Module', 'semantic', 'crate::semantic', 'src/lib.rs', 1, 0, 1, 1, 'pub mod semantic', 'rust')",
            [],
        )
        .unwrap();
        insert(&conn, "alpha", &[1.0, 0.0, 0.0], "v1").unwrap();
        insert(&conn, "semantic", &[0.9, 0.1, 0.0], "v1").unwrap();
        let ids = |conn: &Connection| -> Vec<String> {
            search(conn, &[1.0, 0.0, 0.0], "v1", 10, None)
                .unwrap()
                .results
                .into_iter()
                .map(|r| r.symbol_id)
                .collect()
        };
        assert_eq!(ids(&conn), vec!["alpha", "semantic"], "before the purge both are searchable");

        let store = g_mesh_index::storage::index_store::IndexStore::new(conn);
        assert_eq!(g_mesh_embed::backfill::purge_noise_vectors(&store), 1);

        store.with(|conn| {
            assert_eq!(ids(conn), vec!["alpha"], "search_code must not return a filtered node");
            let found =
                g_mesh_index::graph::queries::find_by_qualified_name(conn, "crate::semantic", None).unwrap();
            assert_eq!(found.len(), 1, "find_definition's lookup still finds it");
        });
    }

    /// Two nodes, `near` stored under `other` and nearer the query `[1, 0,
    /// 0]` than `far`, stored under `mine`.
    fn two_versions() -> Connection {
        let conn = setup();
        insert_node(&conn, "near", "pkg::near", "a.rs");
        insert_node(&conn, "far", "pkg::far", "b.rs");
        insert(&conn, "near", &[1.0, 0.0, 0.0], "other").unwrap();
        insert(&conn, "far", &[0.6, 0.8, 0.0], "mine").unwrap();
        conn
    }

    fn ids_of(results: &[SearchResult]) -> Vec<&str> {
        results.iter().map(|r| r.symbol_id.as_str()).collect()
    }

    /// A vector another model made is never ranked against this model's
    /// query, however near it scores: two models' cosines do not compare.
    ///
    /// *Control:* drop `WHERE v.embeddingVersion = ?2` from
    /// `graph::search::by_vector` -> `near` leads the `mine` page.
    #[test]
    fn a_vector_from_another_embedding_version_is_never_ranked() {
        let conn = two_versions();
        assert_eq!(ids_of(&search(&conn, &[1.0, 0.0, 0.0], "mine", 10, None).unwrap().results), ["far"]);
        assert_eq!(ids_of(&search(&conn, &[1.0, 0.0, 0.0], "other", 10, None).unwrap().results), ["near"]);
    }

    /// A rerank continuation re-reads its window by id under the same
    /// version: an id whose vector another model made is skipped.
    ///
    /// *Control:* drop `AND v.embeddingVersion = ?3` from
    /// `graph::search::hits_by_id` -> `near` comes back.
    #[test]
    fn rows_by_id_skip_a_vector_from_another_embedding_version() {
        let conn = two_versions();
        let ids = ["near".to_string(), "far".to_string()];
        assert_eq!(ids_of(&rows_by_id(&conn, &[1.0, 0.0, 0.0], "mine", &ids).unwrap()), ["far"]);
        assert_eq!(ids_of(&rows_by_id(&conn, &[1.0, 0.0, 0.0], "other", &ids).unwrap()), ["near"]);
    }

    /// The stored-vector count a partial page's cursor carries counts only
    /// the vectors the search ranks from.
    ///
    /// *Control:* drop the `WHERE` from `vectors::count_embedded_nodes` ->
    /// both rows count.
    #[test]
    fn the_embedded_count_is_of_this_embedding_version_only() {
        let conn = two_versions();
        assert_eq!(vectors::count_embedded_nodes(&conn, "mine").unwrap(), 1);
        assert_eq!(vectors::count_embedded_nodes(&conn, "absent").unwrap(), 0);
    }
}
