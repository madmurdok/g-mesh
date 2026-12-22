//! `search_code`'s cross-encoder rerank through the real handler, with a stub
//! scorer standing in for the model (`embedding::rerank`).

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use rmcp::model::CallToolResult;

use rusqlite::Connection;

use super::context::QueryCtx;
use super::query::test_support::Rendered;
use super::query_shapes::QueryShapes;
use super::search_code::handle;
use super::SearchCodeParams;
use crate::embedding::pipeline::test_support::{fake_model_dir, fake_pipeline, fake_vector, Counters};
use crate::embedding::rerank::{self, RerankSettings, Reranker, Scorer};
use crate::embedding::EmbeddingPipeline;
use crate::storage::index_store::IndexStore;
use crate::storage::schema;
use crate::storage::vectors::{insert, register_extension};

/// The handler's output with the rerank switched off, captured from the
/// handler as it was before the rerank existed.
const GOLDEN: &str = "src/mcp/testdata/search_code_golden.json";

/// Rewrites [`GOLDEN`] instead of comparing against it.
const WRITE_GOLDEN_ENV: &str = "G_MESH_WRITE_SEARCH_GOLDEN";

const LANGUAGES: [&str; 4] = ["rust", "typescript", "python", "go"];

fn unit(v: Vec<f64>) -> Vec<f64> {
    let norm = v.iter().map(|x| x * x).sum::<f64>().sqrt();
    v.into_iter().map(|x| x / norm).collect()
}

/// A stored vector whose cosine to `query`'s fake query vector is `cosine`.
fn vector_at(query: &str, cosine: f64) -> Vec<f32> {
    let u = unit(fake_vector(query).into_iter().map(f64::from).collect());
    let e: Vec<f64> = fake_vector(&format!("{query}#orthogonal")).into_iter().map(f64::from).collect();
    let along: f64 = e.iter().zip(&u).map(|(a, b)| a * b).sum();
    let w = unit(e.iter().zip(&u).map(|(a, b)| a - along * b).collect());
    let sine = (1.0 - cosine * cosine).sqrt();
    u.iter().zip(&w).map(|(a, b)| (cosine * a + sine * b) as f32).collect()
}

/// One node of a fixture: id, language and the cosine its vector has to the
/// query.
pub(super) struct Row {
    pub(super) id: String,
    pub(super) language: &'static str,
    pub(super) cosine: f64,
}

/// A store holding `rows` for `query`. Each node's signature is `fn <id>()`,
/// so a stub scorer can tell the rows apart by text.
pub(super) fn store_for(query: &str, rows: &[Row]) -> Arc<IndexStore> {
    let version = crate::embedding::model::embedding_version(crate::embedding::DEFAULT_MODEL_NAME);
    let tagged: Vec<(&Row, &str)> = rows.iter().map(|row| (row, version.as_str())).collect();
    store_tagged(query, &tagged)
}

/// [`store_for`] with each row's vector stored under its own
/// `embeddingVersion`; `query` is the text the fake model embeds.
fn store_tagged(query: &str, rows: &[(&Row, &str)]) -> Arc<IndexStore> {
    register_extension();
    let conn = Connection::open_in_memory().unwrap();
    schema::apply(&conn).unwrap();
    for (row, version) in rows {
        conn.execute(
            "INSERT INTO nodes (id, kind, name, qualifiedName, filePath, startLine, startCol, endLine, endCol, \
             language, docComment, signature)
             VALUES (?1, 'Function', ?1, ?2, 'a.src', 1, 0, 3, 1, ?3, ?4, ?5)",
            rusqlite::params![
                row.id,
                format!("pkg::{}", row.id),
                row.language,
                format!("Does {}.", row.id),
                format!("fn {}()", row.id)
            ],
        )
        .unwrap();
        insert(&conn, &row.id, &vector_at(query, row.cosine), version).unwrap();
    }
    Arc::new(IndexStore::new(conn))
}

/// `count` rows from `top` down in steps of `step`, languages in turn; rows
/// 10 and 11 tie.
fn descending(count: usize, top: f64, step: f64) -> Vec<Row> {
    (0..count)
        .map(|i| {
            let rank = if i == 11 { 10 } else { i };
            Row { id: format!("n{i:02}"), language: LANGUAGES[i % 4], cosine: top - step * rank as f64 }
        })
        .collect()
}

/// A context over `store` answering through `embedding`; an empty project
/// root, so no snippet bodies.
fn ctx_for(store: &Arc<IndexStore>, embedding: &Arc<EmbeddingPipeline>) -> QueryCtx {
    QueryCtx { embedding: Arc::clone(embedding), ..QueryCtx::for_test(store) }
}

pub(super) fn call(
    store: &Arc<IndexStore>,
    embedding: &Arc<EmbeddingPipeline>,
    query: &str,
    limit: Option<u32>,
    cursor: Option<String>,
) -> CallToolResult {
    let params = SearchCodeParams { query: query.to_string(), cursor, limit };
    handle(&ctx_for(store, embedding), params, None).unwrap().rendered()
}

/// The JSON body of a one-block result.
pub(super) fn body(result: &impl Rendered) -> serde_json::Value {
    let result = &result.rendered();
    match &result.content[0] {
        rmcp::model::ContentBlock::Text(text) => serde_json::from_str(&text.text).unwrap(),
        other => panic!("expected text/json content, got {other:?}"),
    }
}

/// Every call the golden file records, as (label, result), through
/// `embedding`.
fn golden_calls(embedding: &Arc<EmbeddingPipeline>) -> Vec<(String, serde_json::Value)> {
    let mut out = Vec::new();
    for query in ["parseConfig", "parses the config file"] {
        let high = store_for(query, &descending(64, 0.9, 0.01));
        for limit in [5, 20, 30, 50] {
            let result = call(&high, embedding, query, Some(limit), None);
            out.push((format!("{query} high limit {limit}"), serde_json::to_value(&result).unwrap()));
        }
        let mut cursor = None;
        for page in 1..=3 {
            let result = call(&high, embedding, query, None, cursor);
            cursor = body(&result)["nextCursor"].as_str().map(str::to_string);
            out.push((
                format!("{query} high default limit page {page}"),
                serde_json::to_value(&result).unwrap(),
            ));
        }
        let low = store_for(query, &descending(40, 0.5, 0.005));
        for limit in [20, 30] {
            let result = call(&low, embedding, query, Some(limit), None);
            out.push((format!("{query} low limit {limit}"), serde_json::to_value(&result).unwrap()));
        }
    }
    out
}

fn golden_json(calls: &[(String, serde_json::Value)]) -> String {
    let map: serde_json::Map<String, serde_json::Value> = calls.iter().cloned().collect();
    serde_json::to_string_pretty(&serde_json::Value::Object(map)).unwrap() + "\n"
}

/// The pipeline the golden calls go through: the fake query model, and the
/// rerank switched off.
fn fake(dir: &Path) -> EmbeddingPipeline {
    fake_pipeline(&fake_model_dir(dir, "weights"), None, &Counters::default())
}

/// How far a `score`, or a cursor's score, may drift from [`GOLDEN`]'s. The
/// golden was captured on x86_64; the cosine differs around the 7th digit
/// on aarch64 (GM-478), which no ranking in the fixture depends on.
const SCORE_TOLERANCE: f64 = 1e-6;

/// Compares `embedding`'s golden calls with [`GOLDEN`] structurally:
/// everything exactly except scores, which may differ by
/// [`SCORE_TOLERANCE`], including the ones cursors carry.
pub(super) fn assert_matches_golden(embedding: &Arc<EmbeddingPipeline>) {
    let calls = golden_calls(embedding);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(GOLDEN);
    if std::env::var_os(WRITE_GOLDEN_ENV).is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, golden_json(&calls)).unwrap();
        return;
    }
    let expected: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let labels: Vec<&str> = calls.iter().map(|(label, _)| label.as_str()).collect();
    let mut golden_labels: Vec<&str> = expected.as_object().unwrap().keys().map(String::as_str).collect();
    let mut sorted = labels.clone();
    sorted.sort_unstable();
    golden_labels.sort_unstable();
    assert_eq!(sorted, golden_labels, "search_code's golden calls differ from {GOLDEN}'s");
    for (label, actual) in &calls {
        if let Err(mismatch) = golden_diff(label, actual, &expected[label]) {
            panic!("search_code output differs from {GOLDEN}: {mismatch}");
        }
    }
}

/// The first place `actual` differs from `expected`, as a readable line.
/// A `text` string holding JSON is compared as JSON, a `score` within
/// [`SCORE_TOLERANCE`], a `nextCursor` by its decoded parts.
fn golden_diff(path: &str, actual: &serde_json::Value, expected: &serde_json::Value) -> Result<(), String> {
    use serde_json::Value;
    let differ = || format!("at {path}:\n  actual:   {actual}\n  expected: {expected}");
    match (actual, expected) {
        (Value::Object(a), Value::Object(e)) => {
            let mut keys: Vec<&String> = a.keys().collect();
            let mut golden_keys: Vec<&String> = e.keys().collect();
            keys.sort_unstable();
            golden_keys.sort_unstable();
            if keys != golden_keys {
                return Err(format!("{} (keys {keys:?} vs {golden_keys:?})", differ()));
            }
            for (key, value) in a {
                let at = format!("{path}.{key}");
                match (key.as_str(), value, &e[key]) {
                    ("score", Value::Number(x), Value::Number(y)) => {
                        let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
                        if (x - y).abs() > SCORE_TOLERANCE {
                            return Err(format!(
                                "at {at}: score {x} vs golden {y}, beyond {SCORE_TOLERANCE}"
                            ));
                        }
                    }
                    ("nextCursor", Value::String(x), Value::String(y)) => cursor_diff(&at, x, y)?,
                    ("text", Value::String(x), Value::String(y)) => {
                        match (serde_json::from_str::<Value>(x), serde_json::from_str::<Value>(y)) {
                            (Ok(x), Ok(y)) => golden_diff(&at, &x, &y)?,
                            _ if x == y => {}
                            _ => return Err(format!("at {at}:\n  actual:   {x:?}\n  expected: {y:?}")),
                        }
                    }
                    (_, value, golden) => golden_diff(&at, value, golden)?,
                }
            }
            Ok(())
        }
        (Value::Array(a), Value::Array(e)) => {
            for (i, (value, golden)) in a.iter().zip(e).enumerate() {
                golden_diff(&format!("{path}[{i}]"), value, golden)?;
            }
            if a.len() == e.len() {
                Ok(())
            } else {
                Err(format!("at {path}: {} items vs golden {}", a.len(), e.len()))
            }
        }
        _ if actual == expected => Ok(()),
        _ => Err(differ()),
    }
}

/// Compares two cursors by what they decode to: ids exactly, scores within
/// [`SCORE_TOLERANCE`].
fn cursor_diff(path: &str, actual: &str, expected: &str) -> Result<(), String> {
    use super::search_code::{cursor_parts, CursorParts};
    fn same(a: &CursorParts, e: &CursorParts) -> bool {
        match (a, e) {
            (CursorParts::Score { score: x, id: a }, CursorParts::Score { score: y, id: e }) => {
                a == e && (x - y).abs() <= SCORE_TOLERANCE
            }
            (CursorParts::Rerank { rest: a, after: x }, CursorParts::Rerank { rest: e, after: y }) => {
                a == e
                    && match (x, y) {
                        (Some(x), Some(y)) => same(x, y),
                        (x, y) => x.is_none() && y.is_none(),
                    }
            }
            (CursorParts::Partial { stored: a, inner: x }, CursorParts::Partial { stored: e, inner: y }) => {
                a == e && same(x, y)
            }
            _ => false,
        }
    }
    match (cursor_parts(actual), cursor_parts(expected)) {
        (Ok(a), Ok(e)) if same(&a, &e) => Ok(()),
        (a, e) => Err(format!(
            "at {path}: cursor {actual:?} vs golden {expected:?}\n  actual:   {a:?}\n  expected: {e:?}"
        )),
    }
}

/// Scores a row by its id alone: the stub's logit for `nXX` is `logit(XX)`.
/// Node texts end in `fn nXX()` (see [`store_for`]).
struct Stub(Arc<dyn Fn(usize) -> f32 + Send + Sync>);

impl Scorer for Stub {
    fn score(&self, _query: &str, texts: &[String]) -> anyhow::Result<Vec<f32>> {
        Ok(texts.iter().map(|text| (self.0)(row_number(text))).collect())
    }

    fn count_tokens(&self, text: &str) -> usize {
        text.split_whitespace().count()
    }
}

fn row_number(text: &str) -> usize {
    let name = text.rsplit("fn n").next().unwrap();
    name.trim_end_matches("()").parse().unwrap_or_else(|_| panic!("not a fixture row: {text:?}"))
}

/// Every line the rerank logged.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);

impl Lines {
    fn sink(&self) -> impl Fn(&str) + Send + Sync + 'static {
        let lines = Arc::clone(&self.0);
        move |line: &str| lines.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_string())
    }

    fn count(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
    }
}

fn stub_reranker(
    enabled: bool,
    logit: impl Fn(usize) -> f32 + Send + Sync + 'static,
    lines: &Lines,
) -> Reranker {
    let logit: Arc<dyn Fn(usize) -> f32 + Send + Sync> = Arc::new(logit);
    Reranker::with_parts(
        move || RerankSettings::l6(enabled, Ok("/stub".into())),
        move |_| Ok(Box::new(Stub(Arc::clone(&logit))) as Box<dyn Scorer>),
        lines.sink(),
    )
}

/// A logit that reverses the window: later rows score far higher.
fn reversing(row: usize) -> f32 {
    row as f32 * 100.0
}

/// T3. With the switch off, a stub that would reorder every window changes
/// nothing: the output is the handler's from before the rerank existed.
///
/// *Control:* ignore the switch (`Reranker::scorer` loading regardless of
/// `enabled`), and the stub reorders the first pages.
#[test]
fn with_the_switch_off_the_output_equals_todays() {
    let dir = tempfile::tempdir().unwrap();
    let lines = Lines::default();
    assert_matches_golden(&Arc::new(fake(dir.path()).with_reranker(stub_reranker(false, reversing, &lines))));
    assert_eq!(lines.count(), 0);
}

/// The control's own arm: the same stub switched on does change the output,
/// so the golden comparison above can tell the arms apart.
#[test]
fn with_the_switch_on_the_stub_changes_the_first_page() {
    let dir = tempfile::tempdir().unwrap();
    let lines = Lines::default();
    let embedding = Arc::new(fake(dir.path()).with_reranker(stub_reranker(true, reversing, &lines)));
    let store = store_for("parseConfig", &descending(64, 0.9, 0.01));
    let page = body(&call(&store, &embedding, "parseConfig", Some(5), None));
    assert_eq!(page["results"][0]["symbolId"], "n29", "{page}");
}

/// T4. A rerank switched on whose model directory holds nothing: every
/// call answers exactly as with the switch off, and the failure is logged
/// once across all of them, not per call and never as a tool error.
///
/// *Control:* return the load error as a tool error from `handle`, or log
/// it on every call (resolve outside the `OnceLock`).
#[test]
fn a_missing_model_keeps_todays_output_and_logs_once() {
    let dir = tempfile::tempdir().unwrap();
    let lines = Lines::default();
    let missing = dir.path().join("no-rerank-model-here");
    let embedding = Arc::new(fake(dir.path()).with_reranker(Reranker::real_at(&missing, lines.sink())));
    // The once-per-daemon missing-model hint is the only output change; spent
    // here so the golden pins the ranking alone.
    assert!(embedding.reranker().take_unavailable_hint().is_some());
    assert_matches_golden(&embedding);
    let logged = lines.0.lock().unwrap().clone();
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(logged[0].contains("rerank model l6 is not available"), "{logged:?}");
    assert!(logged[0].contains("g-mesh model fetch"), "{logged:?}");
}

/// A scorer that fails on one call falls back to the embedding order for
/// that call, with one log line for it.
#[test]
fn a_failing_call_keeps_the_embedding_order_for_that_call() {
    let dir = tempfile::tempdir().unwrap();
    let lines = Lines::default();
    let failing = stub_reranker(true, |_| f32::NAN, &lines);
    let embedding = Arc::new(fake(dir.path()).with_reranker(failing));
    let store = store_for("parseConfig", &descending(64, 0.9, 0.01));
    let plain = Arc::new(fake(dir.path()));
    for _ in 0..2 {
        assert_eq!(
            serde_json::to_value(call(&store, &embedding, "parseConfig", Some(5), None)).unwrap(),
            serde_json::to_value(call(&store, &plain, "parseConfig", Some(5), None)).unwrap()
        );
    }
    assert_eq!(lines.count(), 2, "one line per failing call");
}

/// The verdict fields of a page.
fn verdict_of(page: &serde_json::Value) -> (serde_json::Value, serde_json::Value) {
    (page.get("noMatch").cloned().unwrap_or_default(), page.get("lowSimilarity").cloned().unwrap_or_default())
}

fn row(i: usize, language: &'static str, cosine: f64) -> Row {
    Row { id: format!("n{i:02}"), language, cosine }
}

/// T2. The verdict is the same with the rerank on and off, in both
/// directions a reranked page could flip it, for a name query (`noMatch`)
/// and a prose one (`lowSimilarity`). The stub pulls embedding row 25 to the
/// top of page 1 and pushes row 0 past it. The reranker runs off the fitted
/// stack (an equal beta override), so the prose page keeps the floor verdict;
/// the learned prose verdict on the fitted stack is pinned in
/// `nl_verdict_tests`.
///
/// - Only row 0 clears its floor (typescript 0.56 >= 0.53; every other row
///   is python under 0.59): the embedding page is not judged below the
///   floor, the reranked page would be.
/// - No row of the embedding page clears its floor, and row 25 does
///   (typescript 0.536): the embedding page is judged below the floor, the
///   reranked page would not be.
///
/// *Control:* judge the verdict on the reranked page (`judged: None` in
/// `first_page_reranked`).
#[test]
fn the_verdict_is_the_same_with_the_rerank_on_and_off() {
    let only_row_0_clears: Vec<Row> = (0..40)
        .map(|i| if i == 0 { row(0, "typescript", 0.56) } else { row(i, "python", 0.555 - 0.002 * i as f64) })
        .collect();
    let only_row_25_clears: Vec<Row> = (0..40)
        .map(|i| match i {
            0..=24 => row(i, "python", 0.585 - 0.002 * i as f64),
            25 => row(25, "typescript", 0.536),
            _ => row(i, "python", 0.535 - 0.002 * (i - 25) as f64),
        })
        .collect();
    let pull_25_push_0 = |row: usize| match row {
        25 => 1000.0,
        0 => -1000.0,
        _ => 0.0,
    };

    let dir = tempfile::tempdir().unwrap();
    let lines = Lines::default();
    let off = Arc::new(fake(dir.path()));
    let logit: Arc<dyn Fn(usize) -> f32 + Send + Sync> = Arc::new(pull_25_push_0);
    let off_the_fitted_stack = Reranker::with_parts(
        || RerankSettings { beta_override: Some(20.0), ..RerankSettings::l6(true, Ok("/stub".into())) },
        move |_| Ok(Box::new(Stub(Arc::clone(&logit))) as Box<dyn Scorer>),
        lines.sink(),
    );
    let on = Arc::new(fake(dir.path()).with_reranker(off_the_fitted_stack));
    for (rows, judged_below) in [(&only_row_0_clears, false), (&only_row_25_clears, true)] {
        for query in ["parseConfig", "parses the config file"] {
            let store = store_for(query, rows);
            let plain = body(&call(&store, &off, query, Some(20), None));
            let reranked = body(&call(&store, &on, query, Some(20), None));
            let ids: Vec<&str> = reranked["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["symbolId"].as_str().unwrap())
                .collect();
            assert_eq!(ids[0], "n25", "the fixture must pull row 25 onto page 1: {ids:?}");
            assert!(!ids.contains(&"n00"), "the fixture must push row 0 off page 1: {ids:?}");

            assert_eq!(verdict_of(&reranked), verdict_of(&plain), "{query}: {reranked}");
            let (no_match, low_similarity) = verdict_of(&plain);
            assert_eq!(!no_match.is_null() || !low_similarity.is_null(), judged_below, "{query}: {plain}");
        }
    }
    assert_eq!(lines.count(), 0);
}

/// The stub for pagination: a permutation of the window that no cosine can
/// overturn (logit steps of 100 against cosine spreads under 0.3 * 80).
fn permuting(row: usize) -> f32 {
    ((row * 7) % 30) as f32 * 100.0
}

/// The order every walk must produce over [`descending`]'s 64 rows under
/// [`permuting`]: the window by the stub's logit, then rows 30 to 63.
fn expected_walk() -> Vec<String> {
    let mut window: Vec<usize> = (0..30).collect();
    window.sort_by(|&a, &b| permuting(b).partial_cmp(&permuting(a)).unwrap());
    window.into_iter().chain(30..64).map(|i| format!("n{i:02}")).collect()
}

/// Every row of a search, page by page from a first page of `limit`.
/// `between` runs after the first page.
fn walk(
    store: &Arc<IndexStore>,
    embedding: &Arc<EmbeddingPipeline>,
    limit: u32,
    between: impl FnOnce(&Arc<IndexStore>),
) -> Vec<String> {
    let mut seen = Vec::new();
    let mut cursor = None;
    let mut between = Some(between);
    for _ in 0..200 {
        let page = body(&call(store, embedding, "parseConfig", Some(limit), cursor));
        let rows = page["results"].as_array().unwrap();
        assert!(rows.len() <= limit as usize, "{page}");
        seen.extend(rows.iter().map(|r| r["symbolId"].as_str().unwrap().to_string()));
        if !page["hasMore"].as_bool().unwrap() {
            assert!(page.get("nextCursor").is_none_or(|c| c.is_null()), "{page}");
            return seen;
        }
        cursor = Some(page["nextCursor"].as_str().unwrap().to_string());
        if let Some(between) = between.take() {
            between(store);
        }
    }
    panic!("the walk did not end");
}

/// T5. At every page size, the pages of a reranked search concatenate to
/// the reranked window followed by the embedding order after it: no row
/// twice, none skipped.
///
/// *Control:* hand out `search`'s own cosine cursor on a reranked first page
/// when `limit < 30`, and rows repeat or go missing.
#[test]
fn every_page_size_walks_the_reranked_window_then_the_rest_exactly_once() {
    let dir = tempfile::tempdir().unwrap();
    let lines = Lines::default();
    let embedding = Arc::new(fake(dir.path()).with_reranker(stub_reranker(true, permuting, &lines)));
    let store = store_for("parseConfig", &descending(64, 0.9, 0.01));
    for limit in [1, 5, 20, 29, 30, 50] {
        assert_eq!(walk(&store, &embedding, limit, |_| {}), expected_walk(), "limit {limit}");
    }
}

/// A row the cursor still holds but that was deleted between the pages is
/// skipped, and nothing else changes.
#[test]
fn a_row_deleted_between_pages_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let lines = Lines::default();
    let embedding = Arc::new(fake(dir.path()).with_reranker(stub_reranker(true, permuting, &lines)));
    let store = store_for("parseConfig", &descending(64, 0.9, 0.01));
    let expected = expected_walk();
    let deleted = expected[7].clone();

    let seen = walk(&store, &embedding, 5, |store| {
        let writer = store.lock().unwrap();
        writer.execute("DELETE FROM vectors WHERE nodeId = ?1", [&deleted]).unwrap();
        writer.execute("DELETE FROM nodes WHERE id = ?1", [&deleted]).unwrap();
    });

    let remaining: Vec<String> = expected.into_iter().filter(|id| *id != deleted).collect();
    assert_eq!(seen, remaining);
}

/// D6. A partial page (the embedding pass still running) is ranked exactly
/// as with the rerank off: the stub would reorder it, and does not.
///
/// *Control:* rerank whenever `cursor` is `None`, whatever `coverage` says.
#[test]
fn a_partial_page_is_not_reranked() {
    use crate::indexing_status::Phase;

    let dir = tempfile::tempdir().unwrap();
    let lines = Lines::default();
    let on = Arc::new(fake(dir.path()).with_reranker(stub_reranker(true, reversing, &lines)));
    let off = Arc::new(fake(dir.path()));
    let store = store_for("parseConfig", &descending(64, 0.9, 0.01));
    let coverage = super::search_code::Coverage::partial(
        &Phase::Embedding,
        40,
        64,
        Some(std::time::Duration::ZERO),
        dir.path(),
    );
    let partial = |embedding: &Arc<EmbeddingPipeline>| {
        let params = SearchCodeParams { query: "parseConfig".to_string(), cursor: None, limit: Some(5) };
        serde_json::to_value(
            handle(&ctx_for(&store, embedding), params, coverage.as_ref()).unwrap().rendered(),
        )
        .unwrap()
    };
    assert_eq!(partial(&on), partial(&off));
    let complete = body(&call(&store, &on, "parseConfig", Some(5), None));
    assert_eq!(
        complete["results"][0]["symbolId"], "n29",
        "the same stub reorders a complete page: {complete}"
    );
}

/// One case of `core-embed/src/testdata/rerank_parity.json`: the Python
/// reference's query and window, each row with its node columns, source
/// span and text.
#[derive(serde::Deserialize)]
struct ParityCase {
    #[serde(rename = "queryId")]
    query_id: String,
    query: String,
    rows: Vec<ParityRow>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParityRow {
    id: String,
    kind: Option<String>,
    native_kind: Option<String>,
    name: Option<String>,
    qualified_name: Option<String>,
    file_path: Option<String>,
    start_line: i64,
    end_line: i64,
    language: Option<String>,
    doc_comment: Option<String>,
    signature: Option<String>,
    /// The node's source span from `start_line` (cut after the last line
    /// its text reads); `None` when the reference had no source file.
    src_lines: Option<Vec<String>>,
    /// The reference's text, its body counted in whitespace words.
    words_text: String,
    cosine: f64,
}

#[derive(serde::Deserialize)]
struct Parity {
    cases: Vec<ParityCase>,
}

/// Every `(query, texts)` the handler handed the scorer; scores all zero,
/// so the blend keeps the embedding order.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<ScoringCall>>>);

/// One scoring call: the query and the window's texts, in window order.
type ScoringCall = (String, Vec<String>);

impl Scorer for Capture {
    fn score(&self, query: &str, texts: &[String]) -> anyhow::Result<Vec<f32>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push((query.to_string(), texts.to_vec()));
        Ok(vec![0.0; texts.len()])
    }

    fn count_tokens(&self, text: &str) -> usize {
        text.split_whitespace().count()
    }
}

/// A store holding one parity case's window: each row's own node columns,
/// its vector at the reference's cosine; and under `root` one file per
/// `filePath`, every row's source span written at its `startLine` (lines no
/// span covers are empty).
fn store_for_parity(case: &ParityCase, root: &Path) -> Arc<IndexStore> {
    register_extension();
    let conn = Connection::open_in_memory().unwrap();
    schema::apply(&conn).unwrap();
    let mut files: std::collections::BTreeMap<&str, Vec<&str>> = std::collections::BTreeMap::new();
    for row in &case.rows {
        conn.execute(
            "INSERT INTO nodes (id, kind, nativeKind, name, qualifiedName, filePath, startLine, startCol, \
             endLine, endCol, language, docComment, signature)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, 0, ?9, ?10, ?11)",
            rusqlite::params![
                row.id,
                row.kind,
                row.native_kind,
                row.name,
                row.qualified_name,
                row.file_path,
                row.start_line,
                row.end_line,
                row.language,
                row.doc_comment,
                row.signature
            ],
        )
        .unwrap();
        insert(
            &conn,
            &row.id,
            &vector_at(&case.query, row.cosine),
            &crate::embedding::model::embedding_version(crate::embedding::DEFAULT_MODEL_NAME),
        )
        .unwrap();
        if let (Some(path), Some(span)) = (&row.file_path, &row.src_lines) {
            let lines = files.entry(path.as_str()).or_default();
            let start = usize::try_from(row.start_line).unwrap();
            if lines.len() < start + span.len() {
                lines.resize(start + span.len(), "");
            }
            for (i, line) in span.iter().enumerate() {
                lines[start + i] = line;
            }
        }
    }
    for (path, lines) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, lines.join("\n")).unwrap();
    }
    Arc::new(IndexStore::new(conn))
}

/// The product path feeds the cross-encoder the Python reference's texts:
/// for every parity case, the handler's own window texts, read from the
/// store and the files under the project root and matched to rows through
/// the page it returns, equal the reference's text built with the same
/// (whitespace-word) counter as the stub's. This ties `window_texts` to the
/// fixture that `the_real_model_reproduces_the_reference_logits_and_order`
/// checks the model against (that test builds its texts itself). A case
/// whose first row's name is the query is not scored at all
/// (`rerank::confident`).
///
/// *Control:* have `window_texts` return `text_to_embed` of the doc
/// comment and signature alone.
#[test]
fn the_handler_scores_the_texts_the_reference_scored() {
    let parity: Parity =
        serde_json::from_str(include_str!("../../../core-embed/src/testdata/rerank_parity.json")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    for case in &parity.cases {
        let capture = Capture::default();
        let scorer = capture.clone();
        let lines = Lines::default();
        let reranker = Reranker::with_parts(
            || RerankSettings::l6(true, Ok("/stub".into())),
            move |_| Ok(Box::new(scorer.clone()) as Box<dyn Scorer>),
            lines.sink(),
        );
        let embedding = Arc::new(fake(dir.path()).with_reranker(reranker));
        let root = tempfile::tempdir().unwrap();
        let store = store_for_parity(case, root.path());
        let window = case.rows.len() as u32;
        let params = SearchCodeParams { query: case.query.clone(), cursor: None, limit: Some(window) };
        let ctx = QueryCtx { project_root: root.path().to_path_buf(), ..ctx_for(&store, &embedding) };
        let result = handle(&ctx, params, None).unwrap();
        let page = body(&result);

        let calls = capture.0.lock().unwrap().clone();
        let top_name = case.rows[0].qualified_name.as_deref().unwrap_or_default();
        if rerank::confident(&case.query, top_name) {
            assert!(calls.is_empty(), "{}: an exact-name window is not scored", case.query_id);
            continue;
        }
        assert_eq!(calls.len(), 1, "{}: one scoring call", case.query_id);
        let (query, texts) = &calls[0];
        assert_eq!(query, &case.query, "{}", case.query_id);
        let ids: Vec<&str> =
            page["results"].as_array().unwrap().iter().map(|r| r["symbolId"].as_str().unwrap()).collect();
        assert_eq!((ids.len(), texts.len()), (case.rows.len(), case.rows.len()), "{}", case.query_id);
        for (id, text) in ids.iter().zip(texts) {
            let row = case.rows.iter().find(|row| row.id == *id).unwrap();
            assert_eq!(
                text, &row.words_text,
                "{} {id}: the text scored differs from the reference's",
                case.query_id
            );
        }
        assert_eq!(lines.count(), 0, "{}", case.query_id);
    }
}

/// The texts the handler hands a [`Capture`] scorer for one first page of
/// `store`, by row id, with `project_root`; panics if the call fails.
fn scored_texts(store: &Arc<IndexStore>, query: &str, project_root: Option<&Path>) -> Vec<(String, String)> {
    let capture = Capture::default();
    let scorer = capture.clone();
    let lines = Lines::default();
    let reranker = Reranker::with_parts(
        || RerankSettings::l6(true, Ok("/stub".into())),
        move |_| Ok(Box::new(scorer.clone()) as Box<dyn Scorer>),
        lines.sink(),
    );
    let dir = tempfile::tempdir().unwrap();
    let embedding = Arc::new(fake(dir.path()).with_reranker(reranker));
    let params = SearchCodeParams { query: query.to_string(), cursor: None, limit: Some(10) };
    let ctx = QueryCtx {
        project_root: project_root.map(Path::to_path_buf).unwrap_or_default(),
        ..ctx_for(store, &embedding)
    };
    let result =
        handle(&ctx, params, None).unwrap_or_else(|err| panic!("the call failed: {err:?}")).rendered();
    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert_eq!(lines.count(), 0, "the rerank fell back: {:?}", lines.0.lock().unwrap());
    let page = body(&result);
    let ids = page["results"].as_array().unwrap().iter().map(|r| r["symbolId"].as_str().unwrap().to_string());
    let calls = capture.0.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "one scoring call");
    ids.zip(calls[0].1.clone()).collect()
}

/// A source file the handler cannot read as the node's span says gives a
/// text, never a failed call: a missing file and a directory give no body,
/// a span past the end of its file is clipped, invalid UTF-8 is read lossily
/// and a `\r\n` as a newline. With no project root no file is read, even
/// one at an absolute `filePath`. Expected texts are
/// `gm462_ce_text.build(row, read_text(errors="replace").split("\n"),
/// "EPB", whitespace words)`.
///
/// *Control:* `source_lines` with `read_to_string` and `?` in
/// `window_texts` (the call fails); or, with no root, read `filePath` as
/// given.
#[test]
fn an_unreadable_file_or_span_gives_a_text_and_no_root_gives_no_body() {
    let query = "parseConfig";
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("short.rs"), "fn n01() {\n    first();\n    second();").unwrap();
    std::fs::write(root.path().join("bad.rs"), b"fn n02() {\n    a(\"\xff\xfe\");\r\n}\n").unwrap();
    std::fs::create_dir(root.path().join("dir.rs")).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let absolute = elsewhere.path().join("four.rs");
    std::fs::write(&absolute, "fn n04() {\n    fourth();\n}").unwrap();
    let absolute = absolute.to_str().unwrap();

    register_extension();
    let conn = Connection::open_in_memory().unwrap();
    schema::apply(&conn).unwrap();
    let nodes = [
        ("n00", "gone.rs", 3),
        ("n01", "short.rs", 40),
        ("n02", "bad.rs", 2),
        ("n03", "dir.rs", 3),
        ("n04", absolute, 2),
    ];
    for (i, (id, file_path, end_line)) in nodes.iter().enumerate() {
        conn.execute(
            "INSERT INTO nodes (id, kind, name, qualifiedName, filePath, startLine, startCol, endLine, endCol, \
             language, signature)
             VALUES (?1, 'Function', ?1, ?2, ?3, 0, 0, ?4, 0, 'rust', ?5)",
            rusqlite::params![id, format!("pkg::{id}"), file_path, end_line, format!("fn {id}()")],
        )
        .unwrap();
        insert(
            &conn,
            id,
            &vector_at(query, 0.9 - 0.01 * i as f64),
            &crate::embedding::model::embedding_version(crate::embedding::DEFAULT_MODEL_NAME),
        )
        .unwrap();
    }
    let store = Arc::new(IndexStore::new(conn));

    let with_root = scored_texts(&store, query, Some(root.path()));
    let by_id = |texts: &[(String, String)], id: &str| texts.iter().find(|(i, _)| i == id).unwrap().1.clone();
    assert_eq!(with_root.len(), nodes.len(), "{with_root:?}");
    assert_eq!(by_id(&with_root, "n00"), "function pkg\ngone rs\nfn n00()");
    assert_eq!(by_id(&with_root, "n01"), "function pkg\nshort rs\nfn n01()\nfirst();\nsecond();");
    assert_eq!(by_id(&with_root, "n02"), "function pkg\nbad rs\nfn n02()\na(\"\u{fffd}\u{fffd}\");");
    assert_eq!(by_id(&with_root, "n03"), "function pkg\ndir rs\nfn n03()");
    assert!(by_id(&with_root, "n04").ends_with("\nfn n04()\nfourth();"), "{with_root:?}");

    let without_root = scored_texts(&store, query, None);
    assert_eq!(without_root.len(), nodes.len(), "{without_root:?}");
    for (id, text) in &without_root {
        assert!(text.ends_with(&format!("\nfn {id}()")), "{id} has a body without a root: {text:?}");
    }
}

/// The `search_code` tool, called through the served `GMeshMcpServer`,
/// reads each node's file under the registry's project root: the texts it
/// scores, in window (cosine) order, carry the bodies, which the handler
/// adds only from a root.
///
/// *Control:* pass `None` for the project root in
/// `GMeshMcpServer::search_code`.
#[tokio::test]
async fn the_tool_reads_the_body_under_the_project_root() {
    use super::search_code_worker_tests::{call, connect};
    use super::GMeshMcpServer;
    use crate::indexing_status::{IndexingStatus, Phase};
    use crate::mcp::host_fake::FakeHost;
    use crate::mcp::McpHost;

    let query = "parseConfig";
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/config.rs"), "fn n00() {\n    read_the_file();\n}\n").unwrap();
    std::fs::write(root.join("src/other.rs"), "fn n01() {\n    parse_it();\n}\n").unwrap();

    register_extension();
    let conn = Connection::open_in_memory().unwrap();
    schema::apply(&conn).unwrap();
    for (i, (id, file_path)) in [("n00", "src/config.rs"), ("n01", "src/other.rs")].into_iter().enumerate() {
        conn.execute(
            "INSERT INTO nodes (id, kind, name, qualifiedName, filePath, startLine, startCol, endLine, endCol, \
             language, signature)
             VALUES (?1, 'Function', ?1, ?2, ?3, 0, 0, 2, 0, 'rust', ?4)",
            rusqlite::params![id, format!("pkg::{id}"), file_path, format!("fn {id}()")],
        )
        .unwrap();
        insert(
            &conn,
            id,
            &vector_at(query, 0.9 - 0.1 * i as f64),
            &crate::embedding::model::embedding_version(crate::embedding::DEFAULT_MODEL_NAME),
        )
        .unwrap();
    }
    let store = Arc::new(IndexStore::new(conn));

    let capture = Capture::default();
    let scorer = capture.clone();
    let lines = Lines::default();
    let reranker = Reranker::with_parts(
        || RerankSettings::l6(true, Ok("/stub".into())),
        move |_| Ok(Box::new(scorer.clone()) as Box<dyn Scorer>),
        lines.sink(),
    );
    let embedding = Arc::new(fake(&dir.path().join("model")).with_reranker(reranker));
    let indexing = IndexingStatus::structural();
    indexing.set_phase(Phase::Ready);
    let host: Arc<dyn McpHost> = Arc::new(FakeHost::new(&root));
    let server = GMeshMcpServer::new(store, host, indexing, embedding);

    let client = connect(server).await;
    let result = call(&client, "search_code", serde_json::json!({ "query": query })).await;
    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert_eq!(lines.count(), 0, "the rerank fell back: {:?}", lines.0.lock().unwrap());
    let calls = capture.0.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "one scoring call");
    assert_eq!(
        calls[0].1,
        [
            "function pkg\nsrc config rs\nfn n00()\nread_the_file();",
            "function pkg\nsrc other rs\nfn n01()\nparse_it();"
        ]
    );
}

/// `search_code` never applies a strip prefix (GM-482, decision D4): an
/// `@`-query is embedded and answered as typed, exactly as with no
/// `[plugin.symbol_query_prefixes]` declared anywhere.
///
/// Control: in `search_code::handle`, embed the first rewrite's remainder
/// (`shapes.rewrites(&params.query).first().map_or(params.query.as_str(),
/// |(_, rest)| *rest)`) in place of `params.query` - the stripping arm embeds
/// `Component`, its page differs from the other arm's, and this fails.
#[test]
fn search_code_embeds_a_prefixed_query_as_typed() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_for(
        "@Component",
        &[
            Row { id: "Component".to_string(), language: "typescript", cosine: 0.9 },
            Row { id: "other".to_string(), language: "python", cosine: 0.5 },
        ],
    );
    let stripping = QueryShapes::shipped();
    let base = stripping.clone().with_strip("typescript", &[]).with_strip("python", &[]);
    assert_ne!(stripping.rewrites("@Component"), base.rewrites("@Component"), "the arms must differ");

    let run = |shapes: &QueryShapes| {
        let counters = Counters::default();
        let embedding = Arc::new(fake_pipeline(&fake_model_dir(dir.path(), "weights"), None, &counters));
        let params = SearchCodeParams { query: "@Component".to_string(), cursor: None, limit: None };
        let result = handle(
            &QueryCtx { shapes: Arc::new(shapes.clone()), ..ctx_for(&store, &embedding) },
            params,
            None,
        )
        .unwrap();
        (body(&result), counters.received())
    };
    let (with_strip, embedded) = run(stripping);
    let (without_strip, embedded_base) = run(&base);

    assert_eq!(embedded, vec!["@Component".to_string()]);
    assert_eq!(embedded, embedded_base);
    assert_eq!(with_strip, without_strip);
}

// --- the unavailable-model hint ------------------------------------------

/// The page's `hint`, or "" when it has none.
fn hint_of(page: &serde_json::Value) -> String {
    page["hint"].as_str().unwrap_or_default().to_string()
}

fn mentions_the_rerank_model(page: &serde_json::Value) -> bool {
    let hint = hint_of(page);
    hint.contains(super::session_hints::RERANK_MODEL_MISSING)
        || hint.contains(super::session_hints::RERANK_MODEL_FAILED)
}

/// A rerank switched on whose loader fails, with `model_dir` as given.
fn failing_reranker(model_dir: Option<std::path::PathBuf>) -> Reranker {
    Reranker::with_parts(
        move || {
            RerankSettings::l6(true, model_dir.clone().ok_or_else(|| anyhow::anyhow!("no home directory")))
        },
        |_| anyhow::bail!("the loader refused"),
        |_| {},
    )
}

/// A first complete page under `embedding`, as a fresh session asks it.
fn first_page(embedding: &Arc<EmbeddingPipeline>) -> serde_json::Value {
    let store = store_for("parseConfig", &descending(64, 0.9, 0.01));
    body(&call(&store, embedding, "parseConfig", Some(5), None))
}

/// An absent model: the first full page names `g-mesh model fetch` after
/// the search hint; no later first page does, from a new session either
/// (`call` builds a fresh `SessionHints` each time).
///
/// *Control:* return `None` from `rerank_model_hint` -> no hint.
#[test]
fn an_absent_model_is_named_once_on_the_first_full_page() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("no-rerank-model-here");
    let embedding = Arc::new(fake(dir.path()).with_reranker(Reranker::real_at(&missing, |_| {})));

    let page = first_page(&embedding);
    let hint = hint_of(&page);
    assert!(hint.contains(super::session_hints::RERANK_MODEL_MISSING), "{page}");
    assert!(hint.contains("`g-mesh model fetch`"), "{page}");
    assert!(!hint.contains(super::session_hints::RERANK_MODEL_FAILED), "{page}");
    assert!(
        hint.find(super::session_hints::SEARCH_HITS) < hint.find(super::session_hints::RERANK_MODEL_MISSING),
        "joined after the search hint: {page}"
    );

    for _ in 0..3 {
        let later = first_page(&embedding);
        assert!(!mentions_the_rerank_model(&later), "{later}");
        assert!(hint_of(&later).contains(super::session_hints::SEARCH_HITS), "{later}");
    }
}

/// Files present that fail to load get the other sentence, which says to
/// delete the directory first; so does a directory that cannot be resolved.
///
/// *Control:* map every unavailable outcome to `RERANK_MODEL_MISSING` in
/// `rerank_model_hint` -> the failed arm names the wrong sentence.
#[test]
fn a_model_that_fails_to_load_gets_the_failed_wording() {
    let dir = tempfile::tempdir().unwrap();
    let model = tempfile::tempdir().unwrap();
    std::fs::write(model.path().join("model.onnx"), "weights").unwrap();
    std::fs::write(model.path().join("tokenizer.json"), "{}").unwrap();
    for reranker in [failing_reranker(Some(model.path().to_path_buf())), failing_reranker(None)] {
        let page = first_page(&Arc::new(fake(dir.path()).with_reranker(reranker)));
        let hint = hint_of(&page);
        assert!(hint.contains(super::session_hints::RERANK_MODEL_FAILED), "{page}");
        assert!(!hint.contains(super::session_hints::RERANK_MODEL_MISSING), "{page}");
    }
}

/// A switched-off rerank and a loaded one never get the hint.
///
/// *Control:* have `take_unavailable_hint` return the outcome for `Off`
/// too -> the switched-off arm gets a hint.
#[test]
fn a_switched_off_or_loaded_rerank_gets_no_hint() {
    let dir = tempfile::tempdir().unwrap();
    let lines = Lines::default();
    for embedding in [
        Arc::new(fake(dir.path())),
        Arc::new(fake(dir.path()).with_reranker(stub_reranker(false, reversing, &lines))),
        Arc::new(fake(dir.path()).with_reranker(stub_reranker(true, reversing, &lines))),
    ] {
        for _ in 0..2 {
            let page = first_page(&embedding);
            assert!(!mentions_the_rerank_model(&page), "{page}");
        }
    }
}

/// A first page of 0 or 1 rows gets no hint and leaves it for the next
/// full one.
///
/// *Control:* drop the `rows < 2` check from `rerank_model_hint` -> the
/// one-row page takes the hint.
#[test]
fn a_page_of_fewer_than_two_rows_does_not_spend_the_hint() {
    let dir = tempfile::tempdir().unwrap();
    let embedding = Arc::new(fake(dir.path()).with_reranker(failing_reranker(None)));
    let empty = store_for("parseConfig", &[]);
    let page = body(&call(&empty, &embedding, "parseConfig", Some(5), None));
    assert!(!mentions_the_rerank_model(&page), "{page}");
    let one = store_for("parseConfig", &descending(1, 0.9, 0.01));
    let page = body(&call(&one, &embedding, "parseConfig", Some(5), None));
    assert_eq!(page["results"].as_array().map(Vec::len), Some(1), "{page}");
    assert!(!mentions_the_rerank_model(&page), "{page}");

    let page = first_page(&embedding);
    assert!(mentions_the_rerank_model(&page), "the hint is still owed: {page}");
}

/// A continuation page gets no hint and leaves it for the next first page.
///
/// *Control:* drop the `cursor.is_some()` check from `rerank_model_hint`
/// -> the continuation page takes the hint.
#[test]
fn a_continuation_page_does_not_spend_the_hint() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_for("parseConfig", &descending(64, 0.9, 0.01));
    let plain = Arc::new(fake(dir.path()));
    let cursor = body(&call(&store, &plain, "parseConfig", Some(5), None))["nextCursor"]
        .as_str()
        .map(str::to_string)
        .expect("a 64-row store has a second page");

    let embedding = Arc::new(fake(dir.path()).with_reranker(failing_reranker(None)));
    let next = body(&call(&store, &embedding, "parseConfig", Some(5), Some(cursor)));
    assert!(next["results"].as_array().is_some_and(|rows| rows.len() >= 2), "{next}");
    assert!(!mentions_the_rerank_model(&next), "{next}");

    let page = first_page(&embedding);
    assert!(mentions_the_rerank_model(&page), "the hint is still owed: {page}");
}

/// A partial page (the embedding pass still running) gets no hint and
/// leaves it for the next complete page.
///
/// *Control:* in `handle`, join `rerank_model_hint` for a partial page too
/// -> the partial page takes the hint.
#[test]
fn a_partial_page_does_not_spend_the_hint() {
    use crate::indexing_status::Phase;

    let dir = tempfile::tempdir().unwrap();
    let embedding = Arc::new(fake(dir.path()).with_reranker(failing_reranker(None)));
    let store = store_for("parseConfig", &descending(64, 0.9, 0.01));
    let coverage = super::search_code::Coverage::partial(
        &Phase::Embedding,
        40,
        64,
        Some(std::time::Duration::ZERO),
        dir.path(),
    );
    assert!(coverage.is_some(), "the fixture must be a partial page");
    let params = SearchCodeParams { query: "parseConfig".to_string(), cursor: None, limit: Some(5) };
    let result = handle(&ctx_for(&store, &embedding), params, coverage.as_ref()).unwrap().rendered();
    // A partial result may lead with a plain-text note; the page is the JSON block.
    let partial = result
        .content
        .iter()
        .find_map(|block| match block {
            rmcp::model::ContentBlock::Text(text) => {
                serde_json::from_str::<serde_json::Value>(&text.text).ok()
            }
            _ => None,
        })
        .expect("a JSON page");
    assert!(partial["results"].as_array().is_some_and(|rows| rows.len() >= 2), "{partial}");
    assert!(!mentions_the_rerank_model(&partial), "{partial}");

    let page = first_page(&embedding);
    assert!(mentions_the_rerank_model(&page), "the hint is still owed: {page}");
}

/// The hint is the only difference an unavailable model makes: the rows and
/// the cursor equal the switched-off rerank's.
#[test]
fn an_unavailable_model_changes_nothing_but_the_hint() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("no-rerank-model-here");
    let absent = Arc::new(fake(dir.path()).with_reranker(Reranker::real_at(&missing, |_| {})));
    let plain = Arc::new(fake(dir.path()));
    let mut with_hint = first_page(&absent);
    assert!(mentions_the_rerank_model(&with_hint), "{with_hint}");
    let mut without = first_page(&plain);
    with_hint.as_object_mut().unwrap().remove("hint");
    without.as_object_mut().unwrap().remove("hint");
    assert_eq!(with_hint, without);
}

// --- the confident skip and the old weights ------------------------------

/// Scores the window in reverse and counts its calls.
struct Counting(Arc<std::sync::atomic::AtomicUsize>);

impl Scorer for Counting {
    fn score(&self, _query: &str, texts: &[String]) -> anyhow::Result<Vec<f32>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok((0..texts.len()).map(|i| i as f32 * 100.0).collect())
    }

    fn count_tokens(&self, text: &str) -> usize {
        text.split_whitespace().count()
    }
}

/// A window whose first row is named `parseConfig`.
fn window_named_parse_config() -> Vec<Row> {
    let mut rows = descending(64, 0.9, 0.01);
    rows[0].id = "parseConfig".to_string();
    rows
}

/// An exact-name first row gives the page the rerank-off handler gives,
/// byte for byte, and the scorer is never called; a query that is not that
/// name reranks the same window.
///
/// *Controls:* `confident` always `false` -> the scorer is called on the
/// exact-name query; `confident` always `true` -> the other query is not
/// scored.
#[test]
fn an_exact_name_first_row_skips_the_scorer_and_gives_the_plain_page() {
    let dir = tempfile::tempdir().unwrap();
    let plain = Arc::new(fake(dir.path()));
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let reranker = Reranker::with_parts(
        || RerankSettings::l6(true, Ok("/stub".into())),
        move |_| Ok(Box::new(Counting(Arc::clone(&counted))) as Box<dyn Scorer>),
        |_| {},
    );
    let reranking = Arc::new(fake(dir.path()).with_reranker(reranker));

    let exact = store_for("parseConfig", &window_named_parse_config());
    let skipped = call(&exact, &reranking, "parseConfig", Some(5), None);
    let off = call(&exact, &plain, "parseConfig", Some(5), None);
    assert_eq!(serde_json::to_string(&skipped).unwrap(), serde_json::to_string(&off).unwrap());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);

    let other = store_for("loadConfig", &window_named_parse_config());
    let reranked = body(&call(&other, &reranking, "loadConfig", Some(5), None));
    let unranked = body(&call(&other, &plain, "loadConfig", Some(5), None));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_ne!(reranked["results"], unranked["results"]);
}

/// A model directory holding the old fp32 file (its size, other bytes)
/// fails to load once, names `g-mesh model fetch` in the log, and every
/// page keeps the embedding order.
///
/// *Controls:* remove the `Replace it: g-mesh model fetch` line from
/// `check_rerank_files` -> the log line lacks the command; classify a
/// present-but-unloadable model as absent in `Reranker::outcome` -> the
/// hint is the missing wording.
#[test]
fn a_directory_with_the_old_fp32_file_fails_once_and_keeps_the_embedding_order() {
    let dir = tempfile::tempdir().unwrap();
    let model = tempfile::tempdir().unwrap();
    std::fs::File::create(model.path().join("model.onnx")).unwrap().set_len(91_011_230).unwrap();
    std::fs::write(model.path().join("tokenizer.json"), "{}").unwrap();
    let lines = Lines::default();
    let embedding = Arc::new(fake(dir.path()).with_reranker(Reranker::real_at(model.path(), lines.sink())));
    let plain = Arc::new(fake(dir.path()));

    let first = first_page(&embedding);
    assert!(hint_of(&first).contains(super::session_hints::RERANK_MODEL_FAILED), "{first}");
    let store = store_for("parseConfig", &descending(64, 0.9, 0.01));
    for _ in 0..2 {
        let page = body(&call(&store, &embedding, "parseConfig", Some(5), None));
        let expected = body(&call(&store, &plain, "parseConfig", Some(5), None));
        assert_eq!(page["results"], expected["results"]);
    }
    let logged = lines.0.lock().unwrap().clone();
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(logged[0].contains("Replace it: g-mesh model fetch"), "{logged:?}");
}

// --- embedding variants -----------------------------------------------------

use crate::embedding::pipeline::test_support::fake_pipeline_of;
use crate::embedding::EmbedVariant;

const CRE_PREFIX: &str = "Represent this query for searching relevant code: ";

/// A fake `variant` pipeline over `dir`'s stand-in model files.
fn fake_of(dir: &Path, variant: EmbedVariant, counters: &Counters) -> Arc<EmbeddingPipeline> {
    Arc::new(fake_pipeline_of(&fake_model_dir(dir, "weights"), variant, None, counters))
}

fn ids_on(page: &serde_json::Value) -> Vec<String> {
    page["results"].as_array().unwrap().iter().map(|r| r["symbolId"].as_str().unwrap().to_string()).collect()
}

/// Under `cre`, `search_code` embeds the query behind CRE's prefix and
/// ranks only CRE's vectors: a jina vector nearer the query never appears,
/// and under jina it is the only one.
///
/// *Control:* drop `WHERE v.embeddingVersion = ?2` from
/// `graph::search::by_vector` -> the jina row leads the `cre` page.
#[test]
fn search_code_ranks_only_the_loaded_variants_vectors_behind_its_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let embedded = format!("{CRE_PREFIX}parseConfig");
    let (jina_row, cre_row) = (row(0, "rust", 0.95), row(1, "rust", 0.7));
    let store = store_tagged(
        &embedded,
        &[
            (&jina_row, EmbedVariant::Jina.embedding_version().as_str()),
            (&cre_row, EmbedVariant::Cre.embedding_version().as_str()),
        ],
    );

    let counters = Counters::default();
    let cre = fake_of(dir.path(), EmbedVariant::Cre, &counters);
    let page = body(&call(&store, &cre, "parseConfig", Some(10), None));
    assert_eq!(ids_on(&page), ["n01"], "{page}");
    assert_eq!(counters.received(), [embedded]);

    let counters = Counters::default();
    let jina = fake_of(dir.path(), EmbedVariant::Jina, &counters);
    let page = body(&call(&store, &jina, "parseConfig", Some(10), None));
    assert_eq!(ids_on(&page), ["n00"], "{page}");
    assert_eq!(counters.received(), ["parseConfig"]);
}

/// The verdict judges a row against the loaded variant's floors: a
/// TypeScript row between the two tables' floors is told no under the
/// variant whose floor is above it, and nothing under the other.
///
/// *Control:* make `similarity::floor` read jina's table whatever the
/// variant -> both pages get the jina verdict.
#[test]
fn the_verdict_uses_the_loaded_variants_floors() {
    use super::similarity::floor;
    let dir = tempfile::tempdir().unwrap();
    let (jina, cre) = (floor(EmbedVariant::Jina, "typescript"), floor(EmbedVariant::Cre, "typescript"));
    assert!((jina - cre).abs() > 0.01, "the tables must differ for this test to tell them apart");
    let between = row(0, "typescript", (jina + cre) / 2.0);
    for (variant, embedded) in [
        (EmbedVariant::Jina, "parseConfig".to_string()),
        (EmbedVariant::Cre, format!("{CRE_PREFIX}parseConfig")),
    ] {
        let store = store_tagged(&embedded, &[(&between, variant.embedding_version().as_str())]);
        let pipeline = fake_of(dir.path(), variant, &Counters::default());
        let page = body(&call(&store, &pipeline, "parseConfig", Some(10), None));
        assert_eq!(ids_on(&page), ["n00"], "{variant}: {page}");
        let no_match = !page.get("noMatch").unwrap_or(&serde_json::Value::Null).is_null();
        assert_eq!(no_match, between.cosine < floor(variant, "typescript"), "{variant}: {page}");
    }
}
