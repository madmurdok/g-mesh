//! The resolution ladder's semantic rung (`find_definition::by_semantic_neighbours`,
//! reached by every name-resolving tool) embeds its query lazily, with no store
//! lock held and off the async workers: while one call's inference is
//! blocked, the daemon still serves other calls and other lock takers, and the
//! answers are the ones the ladder gave before.

use crate::context::QueryCtx;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};

use super::search_code_worker_tests::{call, connect, Gate, GatedEmbedder};
use super::{find_definition, FindDefinitionParams, GMeshMcpServer};
use crate::host_fake::FakeHost;
use crate::query::test_support::Rendered;
use crate::McpHost;
use g_mesh_base::indexing_status::{IndexingStatus, Phase};
use g_mesh_base::protocol::types::QualifiedPath;
use g_mesh_embed::model::EMBEDDING_DIM;
use g_mesh_embed::pipeline::Embedder;
use g_mesh_embed::EmbeddingPipeline;
use g_mesh_index::model::NodeRecord;
use g_mesh_index::plugin_manifest::{DiscoveredPlugins, NonSymbolShapes, PluginManifest};
use g_mesh_index::storage::index_store::IndexStore;
use g_mesh_index::storage::schema;
use g_mesh_index::storage::vectors::{insert, register_extension};
use g_mesh_index::storage::write::upsert_node;

/// A name nothing declares, no file carries and nothing imports: only the
/// semantic rung can answer it.
const UNNAMED: &str = "NoSuchSymbolAnywhere";

/// One declaration per structural rung the samples below reach, and one
/// stored vector for the semantic rung to find.
fn fixture() -> Connection {
    register_extension();
    let mut conn = Connection::open_in_memory().unwrap();
    schema::apply(&conn).unwrap();
    // Exact: `run` is its name, `pkg::run` its whole qualifiedName.
    upsert_node(&mut conn, NodeRecord::new("run", "Function", "run", "pkg::run", "a.rs", "rust")).unwrap();
    // Suffix: `Stream::read` is neither its name nor its qualifiedName.
    let mut read = NodeRecord::new("read", "Function", "read", "ipc::Stream::read", "b.rs", "rust");
    read.qualified_path = Some(QualifiedPath::root("ipc").child("::", "Stream").child("::", "read"));
    upsert_node(&mut conn, read).unwrap();
    // Every test embedder answers `[1.0; DIM]`, so this scores 1.0.
    insert(
        &conn,
        "run",
        &vec![1.0; EMBEDDING_DIM],
        &g_mesh_embed::model::embedding_version(g_mesh_embed::DEFAULT_MODEL_NAME),
    )
    .unwrap();
    conn
}

/// Answers every query with the fixture's vector and counts how often it
/// was asked.
struct CountingEmbedder(Arc<AtomicUsize>);

impl Embedder for CountingEmbedder {
    fn embed(&self, _text: &str) -> Result<Vec<f32>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(vec![1.0; EMBEDDING_DIM])
    }
}

fn pipeline(
    dir: &Path,
    make: impl Fn() -> Box<dyn Embedder> + Send + Sync + 'static,
) -> Arc<EmbeddingPipeline> {
    Arc::new(EmbeddingPipeline::with_loader(&dir.join("model"), move |_: &Path| Ok(make()), None))
}

fn server(dir: &Path, store: Arc<IndexStore>, embedding: Arc<EmbeddingPipeline>) -> GMeshMcpServer {
    server_with(dir, store, embedding, DiscoveredPlugins::default())
}

fn server_with(
    dir: &Path,
    store: Arc<IndexStore>,
    embedding: Arc<EmbeddingPipeline>,
    discovered: DiscoveredPlugins,
) -> GMeshMcpServer {
    let root = dir.join("project");
    std::fs::create_dir_all(&root).unwrap();
    let indexing = IndexingStatus::structural();
    indexing.set_phase(Phase::Ready);
    let host: Arc<dyn McpHost> = Arc::new(FakeHost::over(&root, discovered));
    GMeshMcpServer::new(store, host, indexing, embedding)
}

fn body(result: &impl Rendered) -> Value {
    let result = &result.rendered();
    assert_ne!(result.is_error, Some(true), "{:?}", result.content);
    let text = &result.content[0].as_text().expect("text content").text;
    serde_json::from_str(text).expect("a JSON body")
}

/// One worker: a `find_definition` blocked in the semantic rung's inference
/// leaves nothing to serve any other call, so another session's structural
/// call and `tools/list` return while the gate is still shut only if the
/// inference is off the worker.
///
/// Control: in `GMeshMcpServer::find_definition`, call
/// `QueryCtx::resolve_lazily` (the synchronous driver, which embeds
/// on the calling thread) instead of `resolve_lazily_off_worker` - both calls
/// stall behind the inference until the watchdog opens the gate, and the
/// first assertion fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn another_session_is_served_while_a_semantic_rung_inference_is_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let gate = Arc::new(Gate::default());
    let loader_gate = Arc::clone(&gate);
    let embedding = pipeline(dir.path(), move || Box::new(GatedEmbedder(Arc::clone(&loader_gate))));
    let server = server(dir.path(), Arc::new(IndexStore::new(fixture())), embedding);

    let resolving = connect(server.clone()).await;
    let other = connect(server).await;

    let entered = gate.entered.notified();
    let definition = tokio::spawn(async move {
        let result = call(&resolving, "find_definition", json!({ "symbol_name": UNNAMED })).await;
        drop(resolving);
        result
    });
    tokio::time::timeout(Duration::from_secs(30), entered)
        .await
        .expect("the semantic rung never reached the embedder");
    gate.open_after_watchdog();

    let outline = call(&other, "get_file_outline", json!({ "file_path": "a.rs" })).await;
    let tools = other.list_all_tools().await.expect("tools/list must answer");
    let served_while_blocked = !gate.is_open();
    gate.open();

    assert!(
        served_while_blocked,
        "get_file_outline and tools/list must be answered while the inference is blocked"
    );
    assert!(
        format!("{:?}", outline.content).contains("no file 'a.rs' found in the index"),
        "the outline handler itself answered: {:?}",
        outline.content
    );
    assert!(tools.iter().any(|tool| tool.name == "find_definition"), "a real tool list");
    let definition = body(&definition.await.unwrap());
    assert_eq!(definition["resolvedBy"], "semanticNeighbours", "{definition}");
}

/// While the semantic rung's inference is blocked, another thread takes the
/// store: the inference runs with no store lock held.
///
/// Control: in `by_semantic_neighbours`' `Deferred` arm, embed there and
/// search with the result instead of recording the name (the old
/// order: inference inside the handler's `store.read()`) - the probe cannot
/// take the store until the watchdog opens the gate, and the assertion fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_semantic_rung_embeds_with_no_store_lock_held() {
    let dir = tempfile::tempdir().unwrap();
    let gate = Arc::new(Gate::default());
    let loader_gate = Arc::clone(&gate);
    let embedding = pipeline(dir.path(), move || Box::new(GatedEmbedder(Arc::clone(&loader_gate))));
    let store = Arc::new(IndexStore::new(fixture()));
    let server = server(dir.path(), Arc::clone(&store), embedding);

    let resolving = connect(server).await;
    let entered = gate.entered.notified();
    let definition = tokio::spawn(async move {
        let result = call(&resolving, "find_callers", json!({ "symbol_name": UNNAMED })).await;
        drop(resolving);
        result
    });
    tokio::time::timeout(Duration::from_secs(30), entered)
        .await
        .expect("the semantic rung never reached the embedder");
    gate.open_after_watchdog();

    let (taken, probe) = mpsc::channel();
    let probe_store = Arc::clone(&store);
    std::thread::spawn(move || {
        probe_store.with(|_| ());
        let _ = taken.send(());
    });
    let free_while_embedding = probe.recv_timeout(Duration::from_secs(2)).is_ok() && !gate.is_open();
    gate.open();

    assert!(free_while_embedding, "the store must be free while the semantic rung's query is embedded");
    let callers = body(&definition.await.unwrap());
    assert_eq!(callers["resolvedBy"], "semanticNeighbours", "{callers}");
}

/// The ladder answers exactly as before on a sample of rungs: exact (by
/// qualifiedName and by name), suffix
/// and semantic, through the server (`resolve_lazily_off_worker`)
/// and through the synchronous driver (`resolve_lazily`) alike.
///
/// Control: in `resolve_lazily_off_worker`, return the first pass's answer
/// even when it reached the semantic rung (ignore `first.reached()`) - the
/// semantic sample answers the terse refusal instead of its candidate page,
/// and its assertion fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_ladder_answers_as_before_on_exact_suffix_and_semantic_rungs() {
    let dir = tempfile::tempdir().unwrap();
    let embedding = pipeline(dir.path(), || Box::new(CountingEmbedder(Arc::default())));
    let store = Arc::new(IndexStore::new(fixture()));
    let server = server(dir.path(), Arc::clone(&store), Arc::clone(&embedding));
    let client = connect(server).await;

    let samples = [
        ("pkg::run", "qualifiedName", "run"),
        ("run", "name", "run"),
        ("Stream::read", "qualifiedNameSuffix", "read"),
        (UNNAMED, "semanticNeighbours", "run"),
    ];
    for (query, rung, id) in samples {
        let served = body(
            &call(&client, "find_definition", json!({ "symbol_name": query, "include_source": false })).await,
        );
        let params = FindDefinitionParams {
            symbol_id: None,
            symbol_name: Some(query.to_string()),
            file_path: None,
            position: None,
            cursor: None,
            include_source: Some(false),
        };
        let direct = body(
            &QueryCtx {
                embedding: Arc::clone(&embedding),
                project_root: Path::new(".").to_path_buf(),
                ..QueryCtx::for_test(&store)
            }
            .resolve_lazily(find_definition::handle, params)
            .unwrap(),
        );

        assert_eq!(served["resolvedBy"], rung, "{query}: {served}");
        let served_id =
            if rung == "semanticNeighbours" { &served["results"][0]["id"] } else { &served["id"] };
        assert_eq!(served_id, id, "{query}: {served}");
        assert_eq!(served, direct, "{query}: both drivers answer alike");
    }
    let semantic = body(&call(&client, "find_definition", json!({ "symbol_name": UNNAMED })).await);
    assert_eq!(
        semantic["explanation"],
        format!(
            "Nothing is named '{UNNAMED}'. These are the closest declarations by meaning, not by \
             name - they may be what you meant, or may merely be nearby. Check one before \
             relying on it, and re-query by its id."
        ),
        "{semantic}"
    );
    assert_eq!(semantic["ambiguous"], false, "{semantic}");
}

/// A resolution an earlier rung settles embeds nothing; only one that falls
/// through to the semantic rung embeds, once. The last call is this test's
/// own check that the counter sees an inference at all.
///
/// Control: embed eagerly - call `embedding.embed_query(name)` at the top of
/// `resolve_symbol_name` (or before the first pass in either driver), as
/// `search_code` does - and the count after the structural calls is no
/// longer zero.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_embedding_happens_when_an_earlier_rung_resolves() {
    let dir = tempfile::tempdir().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&count);
    let embedding = pipeline(dir.path(), move || Box::new(CountingEmbedder(Arc::clone(&counted))));
    let server = server(dir.path(), Arc::new(IndexStore::new(fixture())), embedding);
    let client = connect(server).await;

    for (tool, query) in [
        ("find_definition", "run"),
        ("find_definition", "Stream::read"),
        ("find_callers", "run"),
        ("find_callees", "Stream::read"),
        ("find_references", "pkg::run"),
        ("find_implementations", "run"),
    ] {
        call(&client, tool, json!({ "symbol_name": query })).await;
    }
    assert_eq!(count.load(Ordering::SeqCst), 0, "no structural resolution may embed");

    call(&client, "find_references", json!({ "symbol_name": UNNAMED })).await;
    assert_eq!(count.load(Ordering::SeqCst), 1, "the semantic rung embeds its query once");
}

/// The server reads each discovered plugin's `[plugin.non_symbol_queries]`
/// and hands it to the rung: with the fixture's only language refusing `@`,
/// a scoped package is refused without being embedded, while a plain name
/// on the same server still is.
///
/// Control: in `GMeshMcpServer::new`, build `shapes` as
/// `QueryShapes::default()` instead of from the registry - the specifier is
/// embedded and offered the fixture's 1.0 hit, and both assertions on it fail.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_applies_the_discovered_plugins_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let embedded = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&embedded);
    let embedding = pipeline(dir.path(), move || Box::new(CountingEmbedder(Arc::clone(&counter))));
    let rust = PluginManifest {
        non_symbol_queries: NonSymbolShapes { starts_with: vec!["@".into()], contains: vec!["/".into()] },
        ..g_mesh_index::plugin_manifest::bare_manifest("rust")
    };
    let discovered = DiscoveredPlugins {
        manifests: [("rust".to_string(), rust)].into_iter().collect(),
        routing: [(".rs".to_string(), "rust".to_string())].into_iter().collect(),
    };
    let server = server_with(dir.path(), Arc::new(IndexStore::new(fixture())), embedding, discovered);
    let client = connect(server).await;

    let refused = call(&client, "find_definition", json!({ "symbol_name": "@scope/pkg" })).await;
    assert_eq!(refused.is_error, Some(true), "{:?}", refused.content);
    assert_eq!(embedded.load(Ordering::SeqCst), 0, "a refused shape is never embedded");

    let plain = body(&call(&client, "find_definition", json!({ "symbol_name": UNNAMED })).await);
    assert_eq!(plain["resolvedBy"], "semanticNeighbours", "{plain}");
    assert!(embedded.load(Ordering::SeqCst) > 0, "the same server embeds a plain name");
}
