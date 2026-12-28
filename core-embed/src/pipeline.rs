//! Turns a written node into a stored vector - the piece that sits between
//! [`storage::write::apply_diff`] (what actually lands a node's row) and
//! [`storage::vectors::insert`] (what actually stores an embedding).
//!
//! # What gets embedded, and what doesn't
//!
//! A node's embeddable text is its doc comment and its signature, in that
//! order, joined by a blank line - the doc comment reads as prose and the
//! signature as code, and putting the prose first is what
//! `jina-embeddings-v2-base-code` (a code-context-aware model) was shown to
//! respond best to for natural-language queries in its own model card. A node
//! with neither (the overwhelming majority - most symbols have no docstring)
//! is skipped entirely rather than embedding an empty string: an empty
//! string still tokenizes to something (see `EmbeddingModel::embed`'s special
//! tokens), and a vector for "nothing" would only ever be a false positive in
//! a similarity search, never a true one. A node whose text is only its
//! name and that is a module declaration or a test gets none either
//! (`embedding::text::is_noise`), and a vector it had is deleted.
//!
//! # Where the model lives
//!
//! Loading the ONNX model is expensive - hundreds of MiB, measured at several
//! seconds on real hardware - so [`EmbeddingPipeline::load`] does not load it
//! at all. It only stores `config` behind an [`OnceLock`]; the first real
//! [`apply`](Self::apply) call is what resolves it, synchronously, on
//! whichever thread that call happens to run on. This is deliberate, not an
//! optimization applied for its own sake: an earlier version loaded the model
//! on a background thread kicked off from `daemon::run`, and even that -
//! never blocking, just *existing* - measurably cost daemon startup enough to
//! blow through `serving_while_indexing`'s 1-second "an already-walked
//! project restarts fast" budget and `cli::clean`'s 10-second "the daemon is
//! listening" wait under load, because a bare `thread::spawn` still competes
//! with the plugin spawn and the accept loop for scheduling. Nothing about
//! daemon startup may cost more than it did before this feature existed;
//! [`EmbeddingPipeline`] is still loaded once and held for a whole daemon's
//! lifetime - the same shape `daemon::plugin_host::PluginSupervisor` already
//! holds its plugin process handle in - it just does not pay for that load
//! until something has actually asked to embed.
//!
//! A model that fails to load (not fetched yet, wrong directory, corrupt
//! files) does not fail the pipeline - it disables it. Indexing without
//! semantic search available is a strictly better outcome than an indexer
//! that refuses to start because an optional model is missing; the daemon
//! logs once and every write from then on simply skips embedding, exactly
//! the way a failed semantic pass is reported and dropped rather than taking
//! the reparse down with it (`ingest::apply::apply_file_change`'s doc
//! comment argues the identical trade-off for the type checker).
//!
//! # The embedding cache
//!
//! [`EmbeddingPipeline::compute`] is the one place every reindex path gets
//! its vectors from, so it is also the one place the machine-wide embedding
//! cache ([`crate::cache`]) sits: a text the cache already holds
//! a vector for, under the same model fingerprint, is never embedded again,
//! and the model is loaded only on the first text it does not hold. Design:
//! ADR 0007 (`docs/adr/0007-embedding-cache.md`).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::Connection;

use crate::cache::{self, EmbeddingCache, Hash, OpenError};
use crate::model::{
    default_model_dir_from, embedding_version, EmbeddingModel, EncoderSpec, InferenceOptions, Pooling,
    DEFAULT_MODEL_NAME, ONNX_FILE_NAME, TOKENIZER_FILE_NAME,
};
use crate::rerank::{RerankSettings, Reranker};
use crate::text::{node_text, EmbedInput, TextRule};
use crate::variant::EmbedVariant;
use g_mesh_index::model::Diff;
use g_mesh_index::storage::embed_row;
use g_mesh_index::storage::vectors::{self, VectorWrite};

/// Turns one text into one vector. [`EmbeddingModel`] in production; a
/// deterministic fake in tests that count inference calls.
pub trait Embedder: Send + Sync {
    fn embed(&self, text: &str) -> Result<Vec<f32>>;

    /// Embeds every text; result `i` belongs to `texts[i]` and one text
    /// failing never fails another.
    fn embed_batch(&self, texts: &[&str]) -> Vec<Result<Vec<f32>>> {
        texts.iter().map(|text| self.embed(text)).collect()
    }
}

impl Embedder for EmbeddingModel {
    fn embed(&self, text: &str) -> Result<Vec<f32>> {
        EmbeddingModel::embed(self, text)
    }

    fn embed_batch(&self, texts: &[&str]) -> Vec<Result<Vec<f32>>> {
        EmbeddingModel::embed_batch(self, texts)
    }
}

type Loader = Box<dyn Fn(&Path, EncoderSpec) -> Result<Box<dyn Embedder>> + Send + Sync>;

/// Where the machine-wide embedding cache ([`crate::cache`])
/// lives and how large it may grow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheSettings {
    pub path: PathBuf,
    pub max_bytes: u64,
}

impl CacheSettings {
    pub fn new(path: PathBuf, max_size_mb: u64) -> Self {
        Self { path, max_bytes: max_size_mb.saturating_mul(1024 * 1024) }
    }
}

/// Which embedding model a pipeline uses, where its weights are and how it
/// runs inference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSettings {
    /// The selected model name: `G_MESH_EMBED_MODEL`, else `[embedding]
    /// model`. A pinned variant's name or alias, or a custom model's name.
    pub name: String,
    /// True when a setting chose `name` rather than the default: such a
    /// choice never falls back to another variant while its files are
    /// missing.
    pub explicit: bool,
    /// The directory to load from instead of `~/.g-mesh/models/<name>`.
    pub dir_override: Option<PathBuf>,
    pub inference: InferenceOptions,
}

impl ModelSettings {
    /// `name` in its default directory, not chosen by a setting, with
    /// default inference options.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            explicit: false,
            dir_override: None,
            inference: InferenceOptions::default(),
        }
    }
}

/// Why a pipeline loads another variant than the one selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandIn {
    /// The selected variant is not published, and no `G_MESH_MODEL_DIR`
    /// names its directory.
    Unpublished(EmbedVariant),
    /// The selected variant is the default, chosen by no setting, its
    /// directory lacks a file, and the fallback's holds both pinned files.
    NotFetched(EmbedVariant),
}

/// The model a pipeline loads, resolved once from its [`ModelSettings`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedModel {
    /// The directory name under `~/.g-mesh/models/` and, for a custom model,
    /// the first part of its `embeddingVersion`: a variant's own name, or the
    /// configured name.
    pub name: String,
    /// The pinned variant loaded; `None` for a custom model.
    pub variant: Option<EmbedVariant>,
    /// `G_MESH_MODEL_DIR`, kept only for the variant selected and loaded.
    pub dir_override: Option<PathBuf>,
    pub stand_in: Option<StandIn>,
}

impl ResolvedModel {
    fn plain(name: &str, dir_override: Option<PathBuf>) -> Self {
        let variant = EmbedVariant::parse(name);
        Self {
            name: variant.map_or_else(|| name.to_string(), |variant| variant.name().to_string()),
            variant,
            dir_override,
            stand_in: None,
        }
    }

    fn standing_in(variant: EmbedVariant, stand_in: StandIn) -> Self {
        Self {
            name: variant.name().to_string(),
            variant: Some(variant),
            dir_override: None,
            stand_in: Some(stand_in),
        }
    }
}

/// Which model `settings` loads, logging one line to `log` when a variant
/// stands in for the selected one.
///
/// An unpublished variant stands in with its fallback unless
/// `G_MESH_MODEL_DIR` is set (it may hold the unpublished model's only copy,
/// so the stand-in neither reads nor advises about it). A default chosen by
/// no setting, with no directory override, falls back while its directory
/// lacks a file and the fallback's holds both at their pinned sizes: a
/// stat, no digest. Any other selection loads as selected.
pub fn resolve_model(settings: &ModelSettings, mut log: impl FnMut(&str)) -> ResolvedModel {
    let Some(selected) = EmbedVariant::parse(&settings.name) else {
        return ResolvedModel::plain(&settings.name, settings.dir_override.clone());
    };
    if let Some(fallback) = selected.fallback() {
        if settings.dir_override.is_none() && !selected.published() {
            log(&format!(
                "embedding model {selected} is not published yet - using {fallback}, with its floors \
                 and rerank blend weights"
            ));
            return ResolvedModel::standing_in(fallback, StandIn::Unpublished(selected));
        }
        if settings.dir_override.is_none() && !settings.explicit {
            let dirs = default_model_dir_from(None, selected.name())
                .and_then(|dir| Ok((dir, default_model_dir_from(None, fallback.name())?)));
            if let Ok((dir, fallback_dir)) = dirs {
                if !model_files_exist(&dir) && fallback.spec().sizes_match(&fallback_dir) {
                    log(&format!(
                        "embedding model {selected} is not fetched - using {fallback} from {} until \
                         g-mesh model fetch adds it",
                        fallback_dir.display()
                    ));
                    return ResolvedModel::standing_in(fallback, StandIn::NotFetched(selected));
                }
            }
        }
    }
    ResolvedModel::plain(selected.name(), settings.dir_override.clone())
}

/// Everything [`EmbeddingPipeline::load`] needs, resolved by its caller.
#[derive(Debug)]
pub struct EmbeddingSettings {
    pub model: ModelSettings,
    /// The machine-wide cache; `None` when it is switched off.
    pub cache: Option<CacheSettings>,
    pub rerank: RerankSettings,
}

/// The cache as one process sees it. Opened on the first `compute` that has
/// something to embed, never by [`EmbeddingPipeline::load`].
enum CacheSlot {
    /// Not opened yet: the settings to open with.
    Unopened(CacheSettings),
    Active(ActiveCache),
    /// Switched off, no model files to fingerprint, or unusable even after
    /// being recreated: every text is embedded, as without a cache.
    Off,
}

fn cache_slot(cache: Option<CacheSettings>) -> CacheSlot {
    match cache {
        Some(settings) => CacheSlot::Unopened(settings),
        None => CacheSlot::Off,
    }
}

struct ActiveCache {
    cache: EmbeddingCache,
    settings: CacheSettings,
    fingerprint: Hash,
    model_id: i64,
}

/// What a run of [`EmbeddingPipeline::compute`] calls did, summed by the
/// caller over one reindex unit and reported by
/// [`EmbeddingPipeline::finish_unit`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct EmbedStats {
    /// Nodes with embeddable text, while a model or a cache was available.
    pub texts: usize,
    /// Vectors served from the cache.
    pub hits: usize,
    /// Vectors computed by the model: the cache's misses.
    pub embedded: usize,
    /// Lookups or inserts the cache failed; each one degraded to "no cache"
    /// for its batch.
    pub cache_errors: usize,
    /// Rows this unit added to the cache.
    pub inserted: usize,
}

/// A lazily-resolved embedding model plus the version string stored rows are
/// tagged with, held for as long as the daemon runs.
///
/// `version` is [`embedding_version`] of the model actually loaded
/// ([`resolve_model`]): a pinned variant's own tag, or a custom model's
/// configured name (ADR 0011). [`apply`](Self::apply) keeps
/// `meta.embedding_model` mirroring this same value on every call (see `storage::schema::set_embedding_model`), so a
/// project's vector rows and its `meta` row always agree on which model
/// produced them.
///
/// The cache's mutex is the innermost lock: it is taken for one batch lookup
/// or one batch insert, never across inference or the model's hashing and
/// never while taking another lock.
pub struct EmbeddingPipeline {
    /// The resolved model name ([`ResolvedModel::name`]).
    model_name: String,
    /// [`embedding_version`] of `model_name`, computed once.
    version: String,
    /// The pinned variant loaded; `None` for a custom model.
    variant: Option<EmbedVariant>,
    /// Set when `variant` stands in for the selected one.
    stand_in: Option<StandIn>,
    /// How the loader runs the encoder: `variant`'s spec, or
    /// [`EncoderSpec::production`] for a custom model. Its pooling is part of
    /// the cache fingerprint.
    spec: EncoderSpec,
    /// The variant whose pinned weights the directory must hold
    /// ([`EmbedVariant::check_weights`]) before it counts as available or
    /// loads: `variant`, or `None` for a custom model and for a test's own
    /// loader.
    pinned_weights: Option<EmbedVariant>,
    /// Passed to [`default_model_dir_from`] with `model_name`.
    model_dir: Option<PathBuf>,
    loader: Loader,
    model: OnceLock<Option<Box<dyn Embedder>>>,
    cache: Mutex<CacheSlot>,
    /// `search_code`'s cross-encoder rerank, resolved like the model: on the
    /// first call that asks.
    reranker: Reranker,
}

impl EmbeddingPipeline {
    /// Stores `settings` for a later load - see the module doc's "Where the
    /// model lives" section for why this does no I/O and returns instantly.
    /// The cache is opened at `settings.cache` when it is first needed, or
    /// never for `None`.
    pub fn load(settings: EmbeddingSettings) -> Self {
        let resolved = resolve_model(&settings.model, |line| g_mesh_base::log_role!("{line}"));
        Self::build(
            resolved,
            settings.model.inference,
            cache_slot(settings.cache),
            Reranker::new(settings.rerank),
        )
    }

    fn build(
        model: ResolvedModel,
        inference: InferenceOptions,
        cache: CacheSlot,
        reranker: Reranker,
    ) -> Self {
        let pinned_weights = model.variant;
        let spec = model.variant.map_or_else(EncoderSpec::production, EmbedVariant::encoder_spec);
        let calibration = model.variant.unwrap_or(EmbedVariant::Jina);
        Self {
            version: embedding_version(&model.name),
            model_name: model.name,
            variant: model.variant,
            stand_in: model.stand_in,
            spec,
            pinned_weights,
            model_dir: model.dir_override,
            loader: Box::new(move |dir, spec| {
                if let Some(variant) = pinned_weights {
                    variant.check_weights(dir)?;
                }
                let model = EmbeddingModel::load_with_options(dir, spec, &inference)?;
                Ok(Box::new(model) as Box<dyn Embedder>)
            }),
            model: OnceLock::new(),
            cache: Mutex::new(cache),
            reranker: reranker.for_embed(calibration),
        }
    }

    /// A pipeline with no model at all - what every caller that does not
    /// care about embeddings (most of the test suite) constructs instead of
    /// depending on real weights being present on disk. Resolves instantly,
    /// same as [`load`](Self::load): nothing is loaded either way until
    /// [`apply`](Self::apply) is actually called, and this pre-fills that
    /// result with "no model" so a disabled pipeline never tries.
    pub fn disabled() -> Self {
        let mut pipeline = Self::build(
            ResolvedModel::plain(DEFAULT_MODEL_NAME, None),
            InferenceOptions::default(),
            CacheSlot::Off,
            Reranker::off(),
        );
        pipeline.model = OnceLock::from(None);
        pipeline
    }

    /// A pipeline whose model is whatever `loader` builds from `model_dir`,
    /// for tests that count inference calls. `model_dir` must hold the two
    /// files the cache fingerprints (`model.onnx`, `tokenizer.json`).
    #[cfg(any(test, feature = "testkit"))]
    pub fn with_loader(
        model_dir: &Path,
        loader: impl Fn(&Path) -> Result<Box<dyn Embedder>> + Send + Sync + 'static,
        cache: Option<CacheSettings>,
    ) -> Self {
        Self::with_spec_loader(model_dir, EmbedVariant::DEFAULT, move |dir, _| loader(dir), cache)
    }

    /// [`Self::with_loader`] for `variant`, whose loader also gets the
    /// encoder spec the production loader would run.
    #[cfg(any(test, feature = "testkit"))]
    pub fn with_spec_loader(
        model_dir: &Path,
        variant: EmbedVariant,
        loader: impl Fn(&Path, EncoderSpec) -> Result<Box<dyn Embedder>> + Send + Sync + 'static,
        cache: Option<CacheSettings>,
    ) -> Self {
        let model = ResolvedModel::plain(variant.name(), Some(model_dir.to_path_buf()));
        let mut pipeline =
            Self::build(model, InferenceOptions::default(), cache_slot(cache), Reranker::off());
        pipeline.loader = Box::new(loader);
        pipeline.pinned_weights = None;
        pipeline
    }

    /// [`Self::build`] of `settings` as [`Self::load`] resolves them, with no
    /// log.
    #[cfg(test)]
    fn build_from(settings: ModelSettings, cache: CacheSlot, reranker: Reranker) -> Self {
        let resolved = resolve_model(&settings, |_| {});
        Self::build(resolved, settings.inference, cache, reranker)
    }

    /// This pipeline with `reranker` in place of its own, blending at this
    /// pipeline's embedding variant's betas.
    #[cfg(any(test, feature = "testkit"))]
    pub fn with_reranker(mut self, reranker: Reranker) -> Self {
        self.reranker = reranker.for_embed(self.variant());
        self
    }

    /// `search_code`'s rerank.
    pub fn reranker(&self) -> &Reranker {
        &self.reranker
    }

    /// The variant whose calibrations (similarity floors, rerank blend
    /// betas) apply to this pipeline's cosines: the variant loaded, or jina
    /// for a custom model.
    pub fn variant(&self) -> EmbedVariant {
        self.variant.unwrap_or(EmbedVariant::Jina)
    }

    /// The pinned variant loaded, `None` for a custom model, and why it
    /// stands in for the selected one when it does.
    pub fn loaded_variant(&self) -> (Option<EmbedVariant>, Option<StandIn>) {
        (self.variant, self.stand_in)
    }

    fn model_dir(&self) -> Result<PathBuf> {
        default_model_dir_from(self.model_dir.as_deref(), &self.model_name)
    }

    /// The loaded model, resolving `config`'s model directory and loading it
    /// the first time this is called. A missing or unreadable model does not
    /// panic or propagate an error - see the module doc for why - it is
    /// reported to stderr once and every call after the first (loaded or not)
    /// returns instantly from the cached result.
    fn model(&self) -> Option<&dyn Embedder> {
        self.model
            .get_or_init(|| match self.model_dir().and_then(|dir| (self.loader)(&dir, self.spec)) {
                Ok(model) => Some(model),
                Err(err) => {
                    g_mesh_base::log_role!(
                        "embedding model {:?} is not available ({err:#}) - \
                         indexing will continue without semantic search",
                        self.model_name
                    );
                    None
                }
            })
            .as_deref()
    }

    /// The `embeddingVersion` this pipeline tags every vector it stores with.
    pub fn embedding_version(&self) -> &str {
        &self.version
    }

    /// This pipeline's text rule, for `storage::language_swap::plan`.
    pub fn text_rule(&self) -> TextRule<'_> {
        TextRule { version: &self.version }
    }

    /// [`EmbeddingPipeline::store`] of `computed` as storage's
    /// [`VectorWrite`] seam. It writes on whatever connection it is handed -
    /// inside a swap, the swap's own transaction - and never opens or
    /// commits one itself.
    pub fn vector_write<'a>(&'a self, computed: &'a ComputedBatch) -> impl VectorWrite + 'a {
        move |conn: &Connection| self.store(conn, computed)
    }

    /// Cheap check for whether the embedding backfill pass
    /// (`embedding::backfill::run`) has anything to do at all, *without*
    /// paying [`model`](Self::model)'s load cost to find out.
    ///
    /// A pipeline this same process has already resolved - loaded, failed to
    /// load, or [`disabled`](Self::disabled) - answers from that cached
    /// outcome (`self.model.get()`), never re-checking the filesystem: once
    /// [`model`](Self::model) has decided, that decision is the one source of
    /// truth, and a `disabled` pipeline in particular must read as
    /// unavailable regardless of what happens to exist under
    /// `default_model_dir_from` (a test's real weights, say) - it was
    /// constructed to never try. Otherwise - the common cold-start case,
    /// nothing has asked to embed yet - this falls back to the one fact that
    /// can be checked without loading anything: do `model.onnx` and
    /// `tokenizer.json` exist in the directory [`model`](Self::model) would
    /// resolve to. `false` from either path means [`model`](Self::model)
    /// would return `None` if called right now; `true` is not a promise it
    /// will *succeed* (the files could still be corrupt), only that there is
    /// something worth the load's cost. For the default model that includes
    /// the size check the load itself makes first ([`EmbedVariant::check_weights`]),
    /// so fp32 weights read as unavailable here too.
    pub fn is_available(&self) -> bool {
        if let Some(loaded) = self.model.get() {
            return loaded.is_some();
        }
        let Ok(dir) = self.model_dir() else { return false };
        self.loadable_files(&dir)
    }

    /// Whether a load was already attempted and gave no model, so
    /// [`embed_query`](Self::embed_query) would return `None` without
    /// trying anything. Unlike [`is_available`](Self::is_available) this
    /// touches no file: it reads the cached outcome only, and `false` says
    /// nothing either way about a model not yet loaded.
    pub fn known_unavailable(&self) -> bool {
        matches!(self.model.get(), Some(None))
    }

    /// Whether `dir` holds model files the loader would accept: both files
    /// present and, for the default model, its pinned weights
    /// ([`EmbedVariant::check_weights`]). The one gate for everything that uses the
    /// weights without loading them - availability and the cache's
    /// fingerprint - so neither trusts a file the load itself refuses.
    fn loadable_files(&self, dir: &Path) -> bool {
        model_files_exist(dir) && self.pinned_weights.is_none_or(|variant| variant.check_weights(dir).is_ok())
    }

    /// Embeds a free-text query (`search_code`'s input) with the same model
    /// and pooling `apply` embeds node text with, so a query vector and a
    /// stored node vector live in the same space and are comparable by cosine
    /// distance. `None` when no model is loaded (see [`model`](Self::model))
    /// or the model itself fails on this input - `search_code` reports either
    /// as "semantic search is unavailable" rather than a tool-level crash, the
    /// same best-effort posture [`apply`](Self::apply) already takes with node
    /// text.
    pub fn embed_query(&self, text: &str) -> Option<Vec<f32>> {
        let model = self.model()?;
        let prefix = self.variant.map_or("", EmbedVariant::query_prefix);
        let embedded =
            if prefix.is_empty() { model.embed(text) } else { model.embed(&format!("{prefix}{text}")) };
        match embedded {
            Ok(embedding) => Some(embedding),
            Err(err) => {
                g_mesh_base::log_role!("failed to embed search query ({err:#})");
                None
            }
        }
    }

    /// Embeds and stores every upserted node in `diff` that has embeddable
    /// text. A no-op, quickly, if no model is loaded (or loadable).
    ///
    /// Best-effort per node, matching how a bulk walk treats one unreadable
    /// line (`daemon::bulk_index::ingest`) and how a reparse treats a failed
    /// semantic pass: one node's inference failing (a pathological input, an
    /// ONNX runtime error) is reported and skipped, not allowed to lose the
    /// rest of the diff's embeddings or - worse - the diff's already-committed
    /// rows.
    ///
    /// [`compute`](Self::compute) then [`store`](Self::store) with no lock
    /// released in between, for a caller that holds none: a disabled
    /// pipeline, or a test. Every production path calls the two halves
    /// itself so inference runs outside the store lock.
    pub fn apply(&self, conn: &Connection, diff: &Diff) -> Result<()> {
        let computed = self.compute(diff, &mut EmbedStats::default());
        self.store(conn, &computed);
        Ok(())
    }

    /// The database-free half of [`apply`](Self::apply): returns one
    /// [`ComputedEmbedding`] for each upserted node in `diff` with embeddable
    /// text ([`node_text`]), in `diff`'s order, plus the ids of the upserted
    /// nodes [`is_noise`](crate::text::is_noise) filtered out, and
    /// adds what it did to `stats`. No embeddings, quickly, if there is
    /// neither a model nor a cache to answer from; the filtered ids are
    /// returned either way, since deleting their vectors needs no model.
    ///
    /// Texts are looked up in the embedding cache first, all of the batch's
    /// keys at once; only the misses reach the model, which is loaded on the
    /// first miss - so a batch the cache fully answers never loads it - and
    /// the misses' vectors are inserted back in one transaction. A cache
    /// failure of any kind degrades to embedding everything, never to an
    /// error.
    ///
    /// Takes no `Connection`: a caller holding the project store's lock can
    /// release it around this call, which is pure CPU (plus the cache's own
    /// short transactions and, once, the model's multi-second load).
    ///
    /// Best-effort per node, exactly as `apply` always was: one node's
    /// inference failing is reported and skipped, never allowed to lose the
    /// rest of the diff's embeddings.
    pub fn compute(&self, diff: &Diff, stats: &mut EmbedStats) -> ComputedBatch {
        let mut dropped = Vec::new();
        let mut pending: Vec<(&str, String)> = Vec::new();
        for node in &diff.upsert_nodes {
            let input = EmbedInput::from(node);
            // A generated node's old vector goes the way a noise node's does.
            if input.generated || crate::text::is_noise(&input) {
                dropped.push(node.id.clone());
            } else if let Some(text) = node_text(&input) {
                pending.push((node.id.as_str(), text));
            }
        }
        if pending.is_empty() || matches!(self.model.get(), Some(None)) {
            return ComputedBatch { embeddings: Vec::new(), dropped };
        }

        let keys: Vec<Hash> = pending.iter().map(|(_, text)| cache::text_hash(text)).collect();
        let mut cached = self.cache_lookup(&keys, stats);
        if cached.is_none() && self.model().is_none() {
            return ComputedBatch { embeddings: Vec::new(), dropped };
        }
        stats.texts += pending.len();

        let hits: Vec<Option<Vec<f32>>> =
            (0..pending.len()).map(|index| cached.as_mut().and_then(|hits| hits[index].take())).collect();
        // One result slot per pending text; filled for the misses only. The
        // model may group and reorder the misses, but its result `i` belongs
        // to its text `i`, so each vector lands on its own node and key.
        let mut results: Vec<Option<Result<Vec<f32>>>> = (0..pending.len()).map(|_| None).collect();
        let misses: Vec<usize> = (0..pending.len()).filter(|&index| hits[index].is_none()).collect();
        if !misses.is_empty() {
            if let Some(model) = self.model() {
                let texts: Vec<&str> = misses.iter().map(|&index| pending[index].1.as_str()).collect();
                let embedded = model.embed_batch(&texts);
                if embedded.len() != misses.len() {
                    g_mesh_base::log_role!(
                        "the model returned {} vectors for {} texts - the rest are left unembedded",
                        embedded.len(),
                        misses.len()
                    );
                }
                for (&index, result) in misses.iter().zip(embedded) {
                    results[index] = Some(result);
                }
            }
        }

        let mut computed = Vec::with_capacity(pending.len());
        let mut fresh: Vec<(Hash, usize)> = Vec::new();
        for ((index, (node_id, text)), hit) in pending.into_iter().enumerate().zip(hits) {
            if let Some(embedding) = hit {
                stats.hits += 1;
                computed.push(ComputedEmbedding { node_id: node_id.to_string(), embedding, text });
                continue;
            }
            let Some(result) = results[index].take() else { continue };
            match result {
                Ok(embedding) => {
                    stats.embedded += 1;
                    fresh.push((keys[index], computed.len()));
                    computed.push(ComputedEmbedding { node_id: node_id.to_string(), embedding, text });
                }
                Err(err) => {
                    g_mesh_base::log_role!("failed to embed node {node_id} ({err:#}) - it is left unembedded")
                }
            }
        }

        if cached.is_some() && !fresh.is_empty() {
            let entries: Vec<(Hash, &[f32])> =
                fresh.iter().map(|(key, at)| (*key, computed[*at].embedding.as_slice())).collect();
            self.cache_insert(&entries, stats);
        }
        ComputedBatch { embeddings: computed, dropped }
    }

    /// Reports one reindex unit's `stats` - a bulk walk, a workspace
    /// reindex, a backfill - as one stderr line, then trims the cache if the
    /// unit added to it. Silent for a unit that had nothing to embed.
    pub fn finish_unit(&self, label: &str, stats: &EmbedStats, elapsed: Duration) {
        if stats.texts == 0 {
            return;
        }
        log_stats(label, stats, elapsed);
        if stats.inserted > 0 {
            self.collect_garbage();
        }
    }

    /// Reports a single file change's `stats`, only when it embedded
    /// something. Never trims the cache: that is a reindex unit's job.
    pub fn finish_file_change(&self, label: &str, stats: &EmbedStats, elapsed: Duration) {
        if stats.embedded > 0 {
            log_stats(label, stats, elapsed);
        }
    }

    /// The cached vector for each key, or `None` when no cache is active. A
    /// failed lookup is an all-miss batch.
    fn cache_lookup(&self, keys: &[Hash], stats: &mut EmbedStats) -> Option<Vec<Option<Vec<f32>>>> {
        self.open_if_unopened();
        let mut slot = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let CacheSlot::Active(active) = &mut *slot else { return None };
        match active.cache.lookup(active.model_id, keys, cache::today()) {
            Ok(found) => Some(found),
            Err(err) => {
                stats.cache_errors += 1;
                recover(&mut slot, &err, "look up");
                Some(vec![None; keys.len()])
            }
        }
    }

    /// Stores freshly computed vectors; a failed insert drops the batch (the
    /// vectors still reach the project index).
    fn cache_insert(&self, entries: &[(Hash, &[f32])], stats: &mut EmbedStats) {
        let mut slot = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let CacheSlot::Active(active) = &mut *slot else { return };
        match active.cache.insert(active.model_id, entries, cache::today()) {
            Ok(inserted) => stats.inserted += inserted,
            Err(err) => {
                stats.cache_errors += 1;
                recover(&mut slot, &err, "store into");
            }
        }
    }

    fn collect_garbage(&self) {
        let mut slot = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let CacheSlot::Active(active) = &mut *slot else { return };
        let max_bytes = active.settings.max_bytes;
        match active.cache.gc(active.model_id, max_bytes, cache::today()) {
            Ok(outcome) if outcome.models_dropped > 0 || outcome.entries_evicted > 0 => {
                g_mesh_base::log_line!(
                    "g-mesh: embedding cache trimmed - {} unused model(s) dropped, {} entries evicted",
                    outcome.models_dropped,
                    outcome.entries_evicted
                )
            }
            Ok(_) => {}
            Err(err) => recover(&mut slot, &err, "trim"),
        }
    }

    /// Opens the cache if this is the first time it is needed. Opening
    /// fingerprints the model, which hashes its weights on a cold memo, so it
    /// runs without the cache's mutex held; the result is installed only if
    /// no other thread installed one meanwhile. Afterwards the slot is
    /// `Active`, `Off` (switched off, no model files to fingerprint, or
    /// unusable), or still `Unopened` (another process held the file; tried
    /// again on the next call).
    fn open_if_unopened(&self) {
        let settings = match &*self.cache.lock().unwrap_or_else(PoisonError::into_inner) {
            CacheSlot::Unopened(settings) => settings.clone(),
            _ => return,
        };
        let opened = match self.open_cache(&settings) {
            Ok(Some(active)) => CacheSlot::Active(active),
            Ok(None) => CacheSlot::Off,
            Err(()) => CacheSlot::Unopened(settings),
        };
        let mut slot = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*slot, CacheSlot::Unopened(_)) {
            *slot = opened;
        }
    }

    /// `Ok(None)` for a cache that cannot be used for this process's life,
    /// `Err(())` for one that is busy right now.
    fn open_cache(&self, settings: &CacheSettings) -> Result<Option<ActiveCache>, ()> {
        let Ok(dir) = self.model_dir() else { return Ok(None) };
        // Without the model's files there is nothing to fingerprint, and no
        // model to have produced a cached vector either. Weights the loader
        // refuses (an fp32 `model.onnx` under the default model) are not
        // fingerprinted: their cached vectors would be stored under the int8
        // `embeddingVersion`, and backfill would never re-embed them.
        if !self.loadable_files(&dir) {
            return Ok(None);
        }
        let mut cache = match EmbeddingCache::open(&settings.path) {
            Ok(cache) => cache,
            Err(OpenError::Busy(_)) => return Err(()),
            Err(OpenError::Failed(err)) => {
                disable_notice(&settings.path, &err);
                return Ok(None);
            }
        };
        let mut identity = identify(&cache, &dir, self.spec.pooling);
        if let Err(err) = &identity {
            if cache::is_corrupt(err) {
                drop(cache);
                cache = match EmbeddingCache::recreate(&settings.path, err) {
                    Ok(cache) => cache,
                    Err(OpenError::Busy(_)) => return Err(()),
                    Err(OpenError::Failed(err)) => {
                        disable_notice(&settings.path, &err);
                        return Ok(None);
                    }
                };
                identity = identify(&cache, &dir, self.spec.pooling);
            }
        }
        match identity {
            Ok((fingerprint, model_id)) => {
                Ok(Some(ActiveCache { cache, settings: settings.clone(), fingerprint, model_id }))
            }
            Err(err) if cache::is_busy(&err) => Err(()),
            Err(err) => {
                disable_notice(&settings.path, &err);
                Ok(None)
            }
        }
    }

    /// The database-writing half of [`apply`](Self::apply): deletes the
    /// vector of every node `compute` filtered out as noise whose current
    /// row still has no [`node_text`], stores every embedding
    /// [`compute`](Self::compute) produced, and records the active
    /// embedding model - the last two no-ops when `computed` holds no
    /// embedding, which also
    /// covers "no model loaded" (`compute` never returns anything in that
    /// case), so a disabled pipeline still never claims an active model,
    /// matching `apply`'s original contract.
    ///
    /// # GM-396: a node's content may have moved on since it was computed
    ///
    /// `compute` and `store` run under two separate `conn` locks with the
    /// lock released in between (`ingest::apply::round_trip`,
    /// `daemon::bulk_index::commit`), precisely so that a slow inference step
    /// never holds up a concurrent reader - but that same gap is a window in
    /// which some *other* writer (a second reparse of the same file replayed
    /// by a relaunched plugin, a workspace-triggered per-language re-walk)
    /// can commit a diff of its own for the very node this one is about to
    /// write a vector for. Blindly storing the embedding this call already
    /// paid for would silently attach a stale vector to fresh content - worse
    /// than skipping it, since nothing about a successful `INSERT` would ever
    /// say so, and `storage::connection::open` runs with `foreign_keys OFF`
    /// (see its own doc comment), so a node that was deleted in the meantime
    /// would not even fail the insert - it would leave a vector row for an id
    /// that no longer names anything.
    ///
    /// So before writing, this re-reads the node's *current* row and recomputes
    /// the same [`node_text`] it derives from - if it no longer exists, or
    /// its doc comment/signature no longer combine to the exact text this
    /// embedding was computed from, the write is skipped: only a node still
    /// present with unchanged content gets its vector stored. A skip here is
    /// not a lost update - whatever wrote the newer content is a diff of its
    /// own, and either already ran (or will run) this same compute-then-store
    /// pair for it, which is what actually keeps the node's vector current.
    ///
    /// Best-effort per node beyond that, same as `compute`'s own inference
    /// step: a single row failing to store is reported and skipped, not
    /// allowed to lose the rest of the batch.
    pub fn store(&self, conn: &Connection, computed: &ComputedBatch) {
        for node_id in &computed.dropped {
            // A node that has text again by now belongs to whichever diff
            // gave it that text; its vector is that diff's to write.
            let deleted = current_embeddable_text(conn, node_id).and_then(|current| match current {
                Some(_) => Ok(()),
                None => vectors::delete(conn, node_id),
            });
            if let Err(err) = deleted {
                g_mesh_base::log_role!("failed to delete the vector of filtered node {node_id} ({err:#})");
            }
        }
        if computed.embeddings.is_empty() {
            return;
        }
        if let Err(err) = g_mesh_index::storage::schema::set_embedding_model(conn, &self.version) {
            g_mesh_base::log_role!("failed to record the active embedding model ({err:#})");
        }
        for entry in &computed.embeddings {
            match current_embeddable_text(conn, &entry.node_id) {
                Ok(Some(current_text)) if current_text == entry.text => {
                    if let Err(err) = vectors::insert(conn, &entry.node_id, &entry.embedding, &self.version) {
                        g_mesh_base::log_role!(
                            "failed to store the embedding for node {} ({err:#}) - it is \
                             left unembedded",
                            entry.node_id
                        );
                    }
                }
                // The node is gone, or its content moved on while this
                // embedding was being computed with the lock released - see
                // this method's own "GM-396" doc section. Whoever wrote the
                // newer content owns re-embedding it; this vector would only
                // ever be stale.
                Ok(_) => {}
                Err(err) => g_mesh_base::log_role!(
                    "failed to verify node {} before storing its embedding ({err:#}) - it is \
                     left unembedded",
                    entry.node_id
                ),
            }
        }
    }
}

/// The model's fingerprint over the files in `dir`, and its row in `cache`.
fn identify(cache: &EmbeddingCache, dir: &Path, pooling: Pooling) -> Result<(Hash, i64)> {
    let onnx = cache.file_sha256(&dir.join(ONNX_FILE_NAME))?;
    let tokenizer = cache.file_sha256(&dir.join(TOKENIZER_FILE_NAME))?;
    let fingerprint = cache::fingerprint(&onnx, &tokenizer, pooling);
    Ok((fingerprint, cache.model_id(&fingerprint, cache::today())?))
}

fn model_files_exist(dir: &Path) -> bool {
    dir.join(ONNX_FILE_NAME).exists() && dir.join(TOKENIZER_FILE_NAME).exists()
}

fn log_stats(label: &str, stats: &EmbedStats, elapsed: Duration) {
    g_mesh_base::log_role!(
        "embeddings [{label}]: {} texts, {} cache hits, {} embedded, {} cache errors, {:.1}s",
        stats.texts,
        stats.hits,
        stats.embedded,
        stats.cache_errors,
        elapsed.as_secs_f64()
    );
}

fn disable_notice(path: &Path, err: &anyhow::Error) {
    g_mesh_base::log_line!(
        "g-mesh: the embedding cache {} cannot be used ({err:#}) - embedding without it until this process exits",
        path.display()
    );
}

/// After a failed cache operation: contention leaves the cache as it is, a
/// corrupt file is moved aside and recreated, anything else switches the
/// cache off for this process.
fn recover(slot: &mut CacheSlot, err: &anyhow::Error, operation: &str) {
    if cache::is_busy(err) {
        return;
    }
    let CacheSlot::Active(active) = std::mem::replace(slot, CacheSlot::Off) else { return };
    let ActiveCache { cache, settings, fingerprint, .. } = active;
    if cache::is_corrupt(err) {
        drop(cache);
        reopen(slot, settings, fingerprint, err);
    } else {
        g_mesh_base::log_line!("g-mesh: failed to {operation} the embedding cache ({err:#})");
        disable_notice(&settings.path, err);
    }
}

/// Moves a corrupt cache aside and opens a fresh one in `slot` under the
/// same `fingerprint`; `slot` stays `Off` if that fails.
fn reopen(slot: &mut CacheSlot, settings: CacheSettings, fingerprint: Hash, cause: &anyhow::Error) {
    let cache = match EmbeddingCache::recreate(&settings.path, cause) {
        Ok(cache) => cache,
        Err(OpenError::Busy(err) | OpenError::Failed(err)) => {
            disable_notice(&settings.path, &err);
            return;
        }
    };
    match cache.model_id(&fingerprint, cache::today()) {
        Ok(model_id) => *slot = CacheSlot::Active(ActiveCache { cache, settings, fingerprint, model_id }),
        Err(err) => disable_notice(&settings.path, &err),
    }
}

/// One embedding [`EmbeddingPipeline::compute`] produced, still waiting to be
/// written by [`EmbeddingPipeline::store`].
///
/// `text` is not the node's raw doc comment/signature - it is the exact
/// string [`node_text`] built and fed to the model, kept around purely so
/// `store` can compare it against the same node's *current* row before
/// writing - see `store`'s own "GM-396" doc section for why that comparison
/// exists.
pub struct ComputedEmbedding {
    node_id: String,
    embedding: Vec<f32>,
    text: String,
}

/// What one [`EmbeddingPipeline::compute`] call hands
/// [`EmbeddingPipeline::store`]: the embeddings to write, and the ids of the
/// upserted nodes it filtered out as noise, whose vectors `store` deletes.
#[derive(Default)]
pub struct ComputedBatch {
    embeddings: Vec<ComputedEmbedding>,
    dropped: Vec<String>,
}

impl ComputedBatch {
    /// How many of the batch's nodes [`is_noise`](crate::text::is_noise)
    /// filtered out.
    pub(crate) fn dropped_len(&self) -> usize {
        self.dropped.len()
    }
}

#[cfg(test)]
impl ComputedBatch {
    /// How many embeddings the batch holds.
    pub(crate) fn len(&self) -> usize {
        self.embeddings.len()
    }

    /// The batch holds no embedding.
    pub(crate) fn is_empty(&self) -> bool {
        self.embeddings.is_empty()
    }
}

/// The text a node's *current* row would embed as, or `None` if it has none
/// (or the node no longer exists at all) - [`EmbeddingPipeline::store`]'s own
/// half of the GM-396 staleness check, re-deriving exactly what
/// [`node_text`] would have produced had `compute` run against this row
/// right now instead of whenever it actually ran.
fn current_embeddable_text(conn: &Connection, node_id: &str) -> Result<Option<String>> {
    let row =
        embed_row::read(conn, node_id).context("failed to read node for its embedding staleness check")?;
    Ok(row.and_then(|row| node_text(&EmbedInput::from_row(&row))))
}

/// Embeds one node's [`node_text`] and stores the result, or does nothing
/// if it has none - the acceptance criterion that a node with neither doc
/// comment nor signature must not embed an empty string.
#[cfg(any(test, feature = "testkit"))]
pub fn embed_node(
    model: &EmbeddingModel,
    conn: &Connection,
    node_id: &str,
    input: &EmbedInput,
    embedding_version: &str,
) -> Result<()> {
    let Some(text) = node_text(input) else { return Ok(()) };
    let embedding = model.embed(&text)?;
    vectors::insert(conn, node_id, &embedding, embedding_version)
}

#[cfg(any(test, feature = "testkit"))]
#[doc(hidden)]
pub mod test_support {
    //! A deterministic stand-in for the model, for tests that count how
    //! often the pipeline actually embeds.

    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};

    use anyhow::Result;

    use super::{CacheSettings, Embedder, EmbeddingPipeline};
    use crate::cache;
    use crate::model::{EncoderSpec, EMBEDDING_DIM, ONNX_FILE_NAME, TOKENIZER_FILE_NAME};
    use crate::variant::EmbedVariant;

    /// How many times the fake model was loaded, and which texts it
    /// embedded, across every pipeline sharing these counters.
    #[derive(Clone, Default)]
    pub struct Counters {
        loads: Arc<AtomicUsize>,
        embeds: Arc<AtomicUsize>,
        received: Arc<Mutex<Vec<String>>>,
        batches: Arc<Mutex<Vec<usize>>>,
        specs: Arc<Mutex<Vec<EncoderSpec>>>,
    }

    impl Counters {
        /// The encoder spec of every load of [`fake_pipeline_of`]'s model.
        pub fn specs(&self) -> Vec<EncoderSpec> {
            self.specs.lock().unwrap_or_else(PoisonError::into_inner).clone()
        }

        /// The size of every `embed_batch` call the batching fake served.
        pub fn batches(&self) -> Vec<usize> {
            self.batches.lock().unwrap_or_else(PoisonError::into_inner).clone()
        }

        pub fn loads(&self) -> usize {
            self.loads.load(Ordering::SeqCst)
        }

        pub fn embeds(&self) -> usize {
            self.embeds.load(Ordering::SeqCst)
        }

        /// Every text the fake model was handed, in order.
        pub fn received(&self) -> Vec<String> {
            self.received.lock().unwrap_or_else(PoisonError::into_inner).clone()
        }
    }

    struct FakeEmbedder {
        embeds: Arc<AtomicUsize>,
        received: Arc<Mutex<Vec<String>>>,
    }

    impl Embedder for FakeEmbedder {
        fn embed(&self, text: &str) -> Result<Vec<f32>> {
            self.embeds.fetch_add(1, Ordering::SeqCst);
            self.received.lock().unwrap_or_else(PoisonError::into_inner).push(text.to_string());
            Ok(fake_vector(text))
        }
    }

    /// A fake that serves `embed_batch` as a real batching model does: it
    /// embeds the texts in its own (reversed) order and writes each result
    /// back to its input position, then drops the last `short_by` results.
    struct BatchingFakeEmbedder {
        inner: FakeEmbedder,
        batches: Arc<Mutex<Vec<usize>>>,
        short_by: usize,
    }

    impl Embedder for BatchingFakeEmbedder {
        fn embed(&self, text: &str) -> Result<Vec<f32>> {
            self.inner.embed(text)
        }

        fn embed_batch(&self, texts: &[&str]) -> Vec<Result<Vec<f32>>> {
            self.batches.lock().unwrap_or_else(PoisonError::into_inner).push(texts.len());
            let mut out: Vec<Option<Result<Vec<f32>>>> = (0..texts.len()).map(|_| None).collect();
            for index in (0..texts.len()).rev() {
                out[index] = Some(self.inner.embed(texts[index]));
            }
            let keep = texts.len().saturating_sub(self.short_by);
            out.into_iter().take(keep).map(Option::unwrap).collect()
        }
    }

    /// A pipeline over [`BatchingFakeEmbedder`] in `model_dir`, counting
    /// into `counters`.
    pub fn fake_batching_pipeline(
        model_dir: &Path,
        cache: Option<CacheSettings>,
        counters: &Counters,
        short_by: usize,
    ) -> EmbeddingPipeline {
        let counters = counters.clone();
        EmbeddingPipeline::with_loader(
            model_dir,
            move |_dir| {
                counters.loads.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(BatchingFakeEmbedder {
                    inner: FakeEmbedder {
                        embeds: Arc::clone(&counters.embeds),
                        received: Arc::clone(&counters.received),
                    },
                    batches: Arc::clone(&counters.batches),
                    short_by,
                }) as Box<dyn Embedder>)
            },
            cache,
        )
    }

    /// The fake model's vector for `text`: a function of the text alone.
    pub fn fake_vector(text: &str) -> Vec<f32> {
        let hash = cache::text_hash(text);
        (0..EMBEDDING_DIM).map(|i| f32::from(hash[i % 32]) / 255.0 + i as f32 * 1e-3).collect()
    }

    /// Writes stand-in model files into `dir`; `weights` decides the
    /// fingerprint.
    pub fn fake_model_dir(dir: &Path, weights: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(ONNX_FILE_NAME), weights).unwrap();
        std::fs::write(dir.join(TOKENIZER_FILE_NAME), "{}").unwrap();
        dir.to_path_buf()
    }

    /// A pipeline over the fake model in `model_dir`, counting into
    /// `counters`.
    pub fn fake_pipeline(
        model_dir: &Path,
        cache: Option<CacheSettings>,
        counters: &Counters,
    ) -> EmbeddingPipeline {
        let counters = counters.clone();
        EmbeddingPipeline::with_loader(
            model_dir,
            move |_dir| {
                counters.loads.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(FakeEmbedder {
                    embeds: Arc::clone(&counters.embeds),
                    received: Arc::clone(&counters.received),
                }) as Box<dyn Embedder>)
            },
            cache,
        )
    }

    /// [`fake_pipeline`] for `variant`, recording the encoder spec each load
    /// is given.
    pub fn fake_pipeline_of(
        model_dir: &Path,
        variant: EmbedVariant,
        cache: Option<CacheSettings>,
        counters: &Counters,
    ) -> EmbeddingPipeline {
        let counters = counters.clone();
        EmbeddingPipeline::with_spec_loader(
            model_dir,
            variant,
            move |_dir, spec| {
                counters.loads.fetch_add(1, Ordering::SeqCst);
                counters.specs.lock().unwrap_or_else(PoisonError::into_inner).push(spec);
                Ok(Box::new(FakeEmbedder {
                    embeds: Arc::clone(&counters.embeds),
                    received: Arc::clone(&counters.received),
                }) as Box<dyn Embedder>)
            },
            cache,
        )
    }

    pub fn cache_at(dir: &Path) -> CacheSettings {
        CacheSettings::new(dir.join("embedding-cache").join("cache.sqlite"), 512)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::text_to_embed;
    use g_mesh_index::model::NodeRecord;

    /// `name`'s settings with its weights in `dir`.
    fn model_at(name: &str, dir: &Path) -> ModelSettings {
        ModelSettings { dir_override: Some(dir.to_path_buf()), ..ModelSettings::new(name) }
    }

    /// A model directory whose `model.onnx` is a sparse file of `onnx_size`
    /// bytes: the weight check reads a length, never the bytes.
    fn sized_model_dir(onnx_size: u64) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::File::create(dir.path().join(ONNX_FILE_NAME)).unwrap().set_len(onnx_size).unwrap();
        std::fs::write(dir.path().join(TOKENIZER_FILE_NAME), b"{}").unwrap();
        dir
    }

    /// The default model's `embeddingVersion` names its int8 weights and the
    /// structured text form, so a vector the fp32 weights stored under the
    /// bare model name, or one the untrimmed text made under `<model>+int8`,
    /// is owed a re-embed (`embedding::backfill`'s
    /// `a_vector_from_another_embedding_version_is_owed_a_re_embed`). Any
    /// other model carries the text form too: its old vectors embedded the
    /// untrimmed text as well.
    ///
    /// *Control:* make `embedding_version` return the model name unchanged,
    /// or drop `TEXT_FORM_TAG` from it, and this fails.
    #[test]
    fn the_embedding_version_names_the_weights_and_the_text_form() {
        let model = DEFAULT_MODEL_NAME;
        let pipeline = EmbeddingPipeline::disabled();
        assert_eq!(pipeline.embedding_version(), format!("{model}+int8+structured"));
        assert_ne!(pipeline.embedding_version(), model, "fp32 vectors were tagged with the bare name");
        assert_ne!(
            pipeline.embedding_version(),
            format!("{model}+int8"),
            "untrimmed-text vectors carry this"
        );

        let other = EmbeddingPipeline::build_from(
            ModelSettings::new("some-other-model"),
            CacheSlot::Off,
            Reranker::off(),
        );
        assert_eq!(other.embedding_version(), "some-other-model+structured");
    }

    /// An fp32 `model.onnx` is neither available nor loaded for the default
    /// model: loading it would tag fp32 vectors
    /// with the int8 version, and nothing would re-embed them after the
    /// weights were replaced. The pinned size is available.
    ///
    /// *Control:* drop the `check_weights` call from the default
    /// loader and from `is_available`: the fp32-sized directory reads as
    /// available, and its load fails on the ONNX bytes instead, without
    /// naming `g-mesh model fetch`.
    #[test]
    fn fp32_weights_are_not_loaded_for_the_default_model() {
        let fp32 = sized_model_dir(641_517_466);
        let pipeline = EmbeddingPipeline::build_from(
            model_at(DEFAULT_MODEL_NAME, fp32.path()),
            CacheSlot::Off,
            Reranker::off(),
        );
        assert!(!pipeline.is_available(), "the fp32 file must not count as the default model");
        let err = match (pipeline.loader)(fp32.path(), pipeline.spec) {
            Ok(_) => panic!("the fp32 file must not load"),
            Err(err) => format!("{err:#}"),
        };
        assert!(err.contains("g-mesh model fetch"), "{err}");
        assert!(err.contains("641517466 bytes"), "{err}");

        let int8 = sized_model_dir(crate::model::DEFAULT_ONNX_SIZE);
        let pipeline = EmbeddingPipeline::build_from(
            model_at(DEFAULT_MODEL_NAME, int8.path()),
            CacheSlot::Off,
            Reranker::off(),
        );
        assert!(pipeline.is_available(), "the pinned size is the default model");

        // Another model's weights are not g-mesh's to pin.
        let pipeline = EmbeddingPipeline::build_from(
            model_at("some-other-model", fp32.path()),
            CacheSlot::Off,
            Reranker::off(),
        );
        assert!(pipeline.is_available());
    }

    #[test]
    fn a_node_with_only_a_doc_comment_embeds_the_doc_comment_alone() {
        assert_eq!(text_to_embed(Some("Reads a file."), None), Some("Reads a file.".to_string()));
    }

    #[test]
    fn a_node_with_only_a_signature_embeds_the_signature_alone() {
        assert_eq!(
            text_to_embed(None, Some("fn read(path: &Path) -> String")),
            Some("fn read(path: &Path) -> String".to_string())
        );
    }

    #[test]
    fn a_node_with_both_embeds_the_doc_comment_before_the_signature() {
        assert_eq!(
            text_to_embed(Some("Reads a file."), Some("fn read(path: &Path) -> String")),
            Some("Reads a file.\n\nfn read(path: &Path) -> String".to_string())
        );
    }

    #[test]
    fn a_node_with_neither_has_nothing_to_embed() {
        assert_eq!(text_to_embed(None, None), None);
    }

    #[test]
    fn whitespace_only_fields_count_as_absent() {
        assert_eq!(text_to_embed(Some("   \n"), Some("\t")), None);
    }

    #[test]
    fn a_disabled_pipeline_has_no_query_embedding() {
        let pipeline = EmbeddingPipeline::disabled();
        assert_eq!(pipeline.embed_query("find a function that reads a file"), None);
    }

    #[test]
    fn a_disabled_pipeline_applies_as_a_no_op() {
        g_mesh_index::storage::vectors::register_extension();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        g_mesh_index::storage::schema::ensure_current(&conn, "test").unwrap();

        let pipeline = EmbeddingPipeline::disabled();
        let diff = Diff {
            upsert_nodes: vec![g_mesh_index::model::NodeRecord::new(
                "n1",
                "Function",
                "foo",
                "foo",
                "src/lib.rs",
                "rust",
            )],
            ..Default::default()
        };
        pipeline.apply(&conn, &diff).unwrap();

        let count: i64 = conn.query_row("SELECT COUNT(*) FROM vectors", [], |row| row.get(0)).unwrap();
        assert_eq!(count, 0, "a disabled pipeline must never write a vector row");

        let recorded: Option<String> =
            conn.query_row("SELECT embedding_model FROM meta WHERE id = 1", [], |row| row.get(0)).unwrap();
        assert_eq!(recorded, None, "a disabled pipeline must never claim an active model either");
    }

    /// GM-394's own split, exercised directly rather than only through
    /// `apply`'s composition: a disabled pipeline's [`EmbeddingPipeline::compute`]
    /// touches no database at all (it takes no `Connection` to touch), and
    /// its empty result makes [`EmbeddingPipeline::store`] a no-op too -
    /// mirroring `a_disabled_pipeline_applies_as_a_no_op` one layer down, so
    /// a regression that reintroduced a `set_embedding_model` write inside
    /// `store` for an empty `computed` slice (or a `compute` that returned
    /// something for a disabled pipeline) would fail here without needing a
    /// real model.
    #[test]
    fn compute_and_store_compose_to_the_same_no_op_a_disabled_pipeline_gives_apply() {
        g_mesh_index::storage::vectors::register_extension();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        g_mesh_index::storage::schema::ensure_current(&conn, "test").unwrap();

        let pipeline = EmbeddingPipeline::disabled();
        let diff = Diff {
            upsert_nodes: vec![g_mesh_index::model::NodeRecord::new(
                "n1",
                "Function",
                "foo",
                "foo",
                "src/lib.rs",
                "rust",
            )],
            ..Default::default()
        };

        let computed = pipeline.compute(&diff, &mut EmbedStats::default());
        assert!(computed.is_empty(), "a disabled pipeline must compute no embeddings");

        pipeline.store(&conn, &computed);

        let count: i64 = conn.query_row("SELECT COUNT(*) FROM vectors", [], |row| row.get(0)).unwrap();
        assert_eq!(count, 0, "storing an empty computed list must write no vector row");

        let recorded: Option<String> =
            conn.query_row("SELECT embedding_model FROM meta WHERE id = 1", [], |row| row.get(0)).unwrap();
        assert_eq!(recorded, None, "storing an empty computed list must not claim an active model");
    }

    /// Seeds a bare `nodes` row directly (no `apply_diff`, which needs a
    /// `&mut Connection` this module's tests have no other use for) with the
    /// given doc comment/signature - the two columns [`current_embeddable_text`]
    /// reads back to judge staleness.
    fn insert_node(conn: &Connection, id: &str, doc_comment: &str, signature: &str) {
        conn.execute(
            "INSERT INTO nodes (id, kind, name, qualifiedName, filePath, startLine, startCol, endLine, endCol, docComment, signature, language)
             VALUES (?1, 'Function', ?1, ?1, 'src/lib.rs', 1, 0, 3, 1, ?2, ?3, 'rust')",
            rusqlite::params![id, doc_comment, signature],
        )
        .unwrap();
    }

    fn vector_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM vectors", [], |row| row.get(0)).unwrap()
    }

    /// GM-396's own control at the unit level, for the staleness check
    /// [`EmbeddingPipeline::store`]'s doc comment describes: a node whose
    /// *current* row still matches the exact text a [`ComputedEmbedding`] was
    /// computed from gets its vector stored - the ordinary, no-race case the
    /// lock-free window is supposed to cost nothing.
    #[test]
    fn store_writes_the_vector_when_the_nodes_current_content_still_matches_what_was_computed() {
        g_mesh_index::storage::vectors::register_extension();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        g_mesh_index::storage::schema::ensure_current(&conn, "test").unwrap();
        insert_node(&conn, "n1", "Reads a file.", "fn foo()");

        let pipeline = EmbeddingPipeline::disabled();
        let computed = ComputedBatch {
            embeddings: vec![ComputedEmbedding {
                node_id: "n1".to_string(),
                embedding: vec![1.0, 0.0, 0.0],
                text: "Reads a file.\n\nfn foo()".to_string(),
            }],
            dropped: Vec::new(),
        };
        pipeline.store(&conn, &computed);

        assert_eq!(
            vector_count(&conn),
            1,
            "a node whose content still matches what was embedded must get its vector stored"
        );
    }

    /// The actual regression this check exists for: `compute` ran against a
    /// node's *old* doc comment/signature, and by the time `store` runs (with
    /// the connection lock reacquired, per `ingest::apply::round_trip`'s own
    /// "GM-396" doc section) some other writer has already committed newer
    /// content for that same node id. Storing the stale embedding anyway
    /// would silently attach it to content it was never computed from - this
    /// asserts it is skipped instead.
    ///
    /// Disabling the check this test is about is exactly "compare the
    /// current row's text against `entry.text` with `==`" in `store`'s match
    /// arm - replacing it with an unconditional `Ok(_) => { store it anyway }`
    /// makes this test fail (a row appears) while
    /// `store_writes_the_vector_when_the_nodes_current_content_still_matches_what_was_computed`
    /// above still passes, which is what shows this test is actually
    /// exercising the staleness check and not some other reason.
    #[test]
    fn store_skips_a_node_whose_content_changed_since_the_embedding_was_computed() {
        g_mesh_index::storage::vectors::register_extension();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        g_mesh_index::storage::schema::ensure_current(&conn, "test").unwrap();
        // The node's *current* row - as if a second writer already committed
        // an edit to this file's signature after `compute` read the old one.
        insert_node(&conn, "n1", "Reads a file, now with a path argument.", "fn foo(path: &Path)");

        let pipeline = EmbeddingPipeline::disabled();
        // What `compute` produced against the *old* text.
        let computed = ComputedBatch {
            embeddings: vec![ComputedEmbedding {
                node_id: "n1".to_string(),
                embedding: vec![1.0, 0.0, 0.0],
                text: "Reads a file.\n\nfn foo()".to_string(),
            }],
            dropped: Vec::new(),
        };
        pipeline.store(&conn, &computed);

        assert_eq!(
            vector_count(&conn),
            0,
            "a node whose content moved on since it was computed must not get a stale vector"
        );
    }

    /// The other half of the same window: the node was deleted entirely (a
    /// second reparse removed it, or a bulk re-walk replaced the whole file)
    /// before `store` got to it. `storage::connection::open` runs with
    /// `foreign_keys OFF` (see its own doc comment), so nothing would stop
    /// `vectors::insert` from writing a row for an id that names nothing -
    /// `store`'s own existence check is what actually prevents that orphan.
    #[test]
    fn store_skips_a_node_that_no_longer_exists() {
        g_mesh_index::storage::vectors::register_extension();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        g_mesh_index::storage::schema::ensure_current(&conn, "test").unwrap();
        // No `nodes` row for "n1" at all.

        let pipeline = EmbeddingPipeline::disabled();
        let computed = ComputedBatch {
            embeddings: vec![ComputedEmbedding {
                node_id: "n1".to_string(),
                embedding: vec![1.0, 0.0, 0.0],
                text: "Reads a file.".to_string(),
            }],
            dropped: Vec::new(),
        };
        pipeline.store(&conn, &computed);

        assert_eq!(
            vector_count(&conn),
            0,
            "a node that no longer exists must not get an orphaned vector row"
        );
    }

    // -----------------------------------------------------------------
    // The embedding cache seam, over the fake model in `test_support`.
    // -----------------------------------------------------------------

    use super::test_support::{
        cache_at, fake_batching_pipeline, fake_model_dir, fake_pipeline, fake_vector, Counters,
    };

    fn documented(id: &str, doc: &str) -> g_mesh_index::model::NodeRecord {
        let mut node = g_mesh_index::model::NodeRecord::new(id, "Function", id, id, "src/lib.rs", "rust");
        node.doc_comment = Some(doc.to_string());
        node.signature = Some(format!("fn {id}()"));
        node
    }

    fn diff_of(count: usize) -> Diff {
        Diff {
            upsert_nodes: (0..count)
                .map(|i| documented(&format!("n{i}"), &format!("Does thing {i}.")))
                .collect(),
            ..Default::default()
        }
    }

    fn bits(vector: &[f32]) -> Vec<u32> {
        vector.iter().map(|value| value.to_bits()).collect()
    }

    /// A second process over a warm cache: every text hits, nothing is
    /// embedded, and the model is never even loaded.
    ///
    /// Control: disable the lookup in `compute` (treat `cache_lookup` as
    /// always `None`) and the second pipeline embeds all 5; resolve the model
    /// before the lookup and `loads` becomes 1.
    #[test]
    fn a_warm_cache_answers_every_text_without_loading_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&dir.path().join("model"), "weights v1");
        let diff = diff_of(5);

        let cold = Counters::default();
        let mut cold_stats = EmbedStats::default();
        let first =
            fake_pipeline(&model_dir, Some(cache_at(dir.path())), &cold).compute(&diff, &mut cold_stats);
        assert_eq!(cold.embeds(), 5);
        assert_eq!(
            (cold_stats.texts, cold_stats.hits, cold_stats.embedded, cold_stats.inserted),
            (5, 0, 5, 5)
        );

        let warm = Counters::default();
        let mut warm_stats = EmbedStats::default();
        let second =
            fake_pipeline(&model_dir, Some(cache_at(dir.path())), &warm).compute(&diff, &mut warm_stats);

        assert_eq!(warm.embeds(), 0, "every text is in the cache");
        assert_eq!(warm.loads(), 0, "an all-hit batch must not load the model");
        assert_eq!((warm_stats.texts, warm_stats.hits, warm_stats.embedded), (5, 5, 0));
        let ids: Vec<&str> = second.embeddings.iter().map(|entry| entry.node_id.as_str()).collect();
        assert_eq!(ids, ["n0", "n1", "n2", "n3", "n4"], "results keep the diff's order");
        for (cached, fresh) in second.embeddings.iter().zip(&first.embeddings) {
            assert_eq!(bits(&cached.embedding), bits(&fresh.embedding));
            assert_eq!(cached.text, fresh.text);
        }
    }

    /// A warm cache built from weights the default model refuses (not the
    /// pinned size, as an fp32 `model.onnx` left over from 3.16 is) serves
    /// nothing to the default pipeline: no vector is computed, and nothing is
    /// stored under the int8 `embeddingVersion`.
    ///
    /// Control: drop the `check_weights` half of `loadable_files`
    /// from `open_cache`'s early return (test `model_files_exist` alone) and
    /// the pinned pipeline serves all 3 cached vectors and stores them.
    #[test]
    fn a_warm_cache_of_refused_weights_serves_nothing_to_the_default_model() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&dir.path().join("model"), "fp32 weights");
        assert_ne!(
            std::fs::metadata(model_dir.join(ONNX_FILE_NAME)).unwrap().len(),
            crate::model::DEFAULT_ONNX_SIZE
        );
        let diff = diff_of(3);

        let counters = Counters::default();
        fake_pipeline(&model_dir, Some(cache_at(dir.path())), &counters)
            .compute(&diff, &mut EmbedStats::default());
        assert_eq!(counters.embeds(), 3, "the cache is warm for these weights");

        let pinned = EmbeddingPipeline::build_from(
            model_at(DEFAULT_MODEL_NAME, &model_dir),
            CacheSlot::Unopened(cache_at(dir.path())),
            Reranker::off(),
        );
        let conn = index_with(&diff);
        let mut stats = EmbedStats::default();
        let computed = pinned.compute(&diff, &mut stats);
        pinned.store(&conn, &computed);

        assert_eq!(computed.len(), 0, "cached vectors of refused weights must not be served");
        assert_eq!((stats.texts, stats.hits), (0, 0));
        assert_eq!(vector_count(&conn), 0, "nothing is stored under {}", pinned.embedding_version());
    }

    /// `load` opens the cache its settings name at the first `compute`, and
    /// creates no cache file for `None`. The weights are stand-ins, so the
    /// model itself never loads; the cache is opened before that is tried.
    #[test]
    fn load_creates_a_cache_file_only_when_its_settings_name_one() {
        for wants_cache in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let model_dir = fake_model_dir(&dir.path().join("model"), "weights v1");
            let settings = cache_at(dir.path());
            let pipeline = EmbeddingPipeline::load(EmbeddingSettings {
                model: model_at("a-custom-model", &model_dir),
                cache: wants_cache.then(|| settings.clone()),
                rerank: RerankSettings::l6(false, Ok(dir.path().join("rerank"))),
            });
            pipeline.compute(&diff_of(1), &mut EmbedStats::default());
            assert_eq!(settings.path.exists(), wants_cache, "cache file with settings.cache = {wants_cache}");
        }
    }

    /// Same texts under a second fingerprint: nothing is shared.
    ///
    /// Control: drop the fingerprint from the key (e.g. make
    /// `cache::fingerprint` ignore its inputs) and the second model gets 0
    /// calls.
    #[test]
    fn a_different_model_embeds_every_text_again() {
        let dir = tempfile::tempdir().unwrap();
        let first_model = fake_model_dir(&dir.path().join("model-a"), "weights v1");
        let second_model = fake_model_dir(&dir.path().join("model-b"), "weights v2");
        let diff = diff_of(4);

        let counters = Counters::default();
        fake_pipeline(&first_model, Some(cache_at(dir.path())), &counters)
            .compute(&diff, &mut EmbedStats::default());
        assert_eq!(counters.embeds(), 4);

        let mut stats = EmbedStats::default();
        fake_pipeline(&second_model, Some(cache_at(dir.path())), &counters).compute(&diff, &mut stats);
        assert_eq!(counters.embeds(), 8, "a new fingerprint must not reuse the first model's vectors");
        assert_eq!(stats.hits, 0);
    }

    /// Control: stop checking the pre-resolved `None` model at the top of
    /// `compute` and a disabled pipeline opens the cache and counts texts.
    #[test]
    fn a_pipeline_without_a_cache_embeds_everything_and_reports_no_hits() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&dir.path().join("model"), "weights v1");
        let counters = Counters::default();
        let pipeline = fake_pipeline(&model_dir, None, &counters);
        let mut stats = EmbedStats::default();
        pipeline.compute(&diff_of(3), &mut stats);
        pipeline.compute(&diff_of(3), &mut stats);
        assert_eq!(counters.embeds(), 6);
        assert_eq!((stats.texts, stats.hits, stats.embedded), (6, 0, 6));
        assert!(!dir.path().join("embedding-cache").exists(), "no cache means no cache file");
    }

    fn index_with(diff: &Diff) -> Connection {
        g_mesh_index::storage::vectors::register_extension();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        g_mesh_index::storage::schema::ensure_current(&conn, "test").unwrap();
        for node in &diff.upsert_nodes {
            insert_node(
                &conn,
                &node.id,
                node.doc_comment.as_deref().unwrap(),
                node.signature.as_deref().unwrap(),
            );
        }
        conn
    }

    /// A garbage cache file does not fail indexing: it is moved aside, a
    /// fresh cache takes its place, and every vector is still stored.
    ///
    /// Control: propagate the open failure instead of degrading (e.g. make
    /// `open_cache` return early with nothing computed, or panic, on
    /// `OpenError::Failed`) and the vectors are missing.
    #[test]
    fn a_garbage_cache_file_still_indexes_every_node() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&dir.path().join("model"), "weights v1");
        let settings = cache_at(dir.path());
        std::fs::create_dir_all(settings.path.parent().unwrap()).unwrap();
        std::fs::write(&settings.path, vec![0x42u8; 16384]).unwrap();
        let diff = diff_of(3);
        let conn = index_with(&diff);

        let counters = Counters::default();
        let mut stats = EmbedStats::default();
        let pipeline = fake_pipeline(&model_dir, Some(settings.clone()), &counters);
        let computed = pipeline.compute(&diff, &mut stats);
        pipeline.store(&conn, &computed);

        assert_eq!(vector_count(&conn), 3, "indexing must store every vector despite the garbage cache");
        assert_eq!(stats.inserted, 3, "the recreated cache takes this run's vectors");
        let warm = Counters::default();
        fake_pipeline(&model_dir, Some(settings), &warm).compute(&diff, &mut EmbedStats::default());
        assert_eq!(warm.embeds(), 0, "the recreated cache serves the next run");
    }

    /// Another process holding the cache's writer drops this batch's
    /// inserts and nothing else: indexing stores every vector, and the cache
    /// stays enabled for the batches after it.
    ///
    /// Control: propagate the busy insert (e.g. return no embeddings from
    /// `compute` when `cache_insert` fails) and the vectors are missing;
    /// drop the busy guard at the top of `recover` (a busy insert then
    /// switches the cache off) and the next batch inserts nothing.
    #[test]
    fn a_held_cache_writer_still_indexes_every_node() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&dir.path().join("model"), "weights v1");
        let settings = cache_at(dir.path());
        let counters = Counters::default();
        let pipeline = fake_pipeline(&model_dir, Some(settings.clone()), &counters);
        // Opens the cache before the lock is taken.
        pipeline.compute(
            &Diff { upsert_nodes: vec![documented("warm", "Warms up.")], ..Default::default() },
            &mut EmbedStats::default(),
        );

        let holder = rusqlite::Connection::open(&settings.path).unwrap();
        holder.execute_batch("BEGIN EXCLUSIVE").unwrap();

        let diff = diff_of(4);
        let conn = index_with(&diff);
        let mut stats = EmbedStats::default();
        let computed = pipeline.compute(&diff, &mut stats);
        pipeline.store(&conn, &computed);
        holder.execute_batch("COMMIT").unwrap();

        assert_eq!(vector_count(&conn), 4, "indexing must store every vector while the cache is held");
        assert_eq!(stats.cache_errors, 1, "the busy insert is counted");
        assert_eq!(stats.inserted, 0, "the busy batch's inserts are dropped");

        let mut next = EmbedStats::default();
        pipeline.compute(&diff, &mut next);
        assert_eq!((next.inserted, next.cache_errors), (4, 0), "the next batch is stored");
        let mut again = EmbedStats::default();
        pipeline.compute(&diff, &mut again);
        assert_eq!((again.hits, again.embedded), (4, 0), "and served from the cache after that");
    }

    /// A cache that cannot be opened even after moving the file aside (its
    /// directory is a regular file) is switched off for the process: every
    /// vector is still stored, and later batches never try the cache again,
    /// so its notice is logged once.
    ///
    /// Control: panic or return nothing from `open_cache` on
    /// `OpenError::Failed` and the vectors are missing; treat `Failed` like
    /// `Busy` (leave the slot `Unopened`) and the second batch opens the
    /// cache once the obstacle is gone.
    #[test]
    fn a_cache_that_cannot_be_created_is_off_for_the_process() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&dir.path().join("model"), "weights v1");
        let settings = cache_at(dir.path());
        let cache_dir = settings.path.parent().unwrap().to_path_buf();
        std::fs::write(&cache_dir, "not a directory").unwrap();
        let diff = diff_of(3);
        let conn = index_with(&diff);

        let counters = Counters::default();
        let pipeline = fake_pipeline(&model_dir, Some(settings.clone()), &counters);
        let mut stats = EmbedStats::default();
        let computed = pipeline.compute(&diff, &mut stats);
        pipeline.store(&conn, &computed);

        assert_eq!(vector_count(&conn), 3, "indexing must store every vector without a cache");
        assert_eq!((stats.texts, stats.embedded, stats.inserted), (3, 3, 0));
        assert!(
            matches!(*pipeline.cache.lock().unwrap(), CacheSlot::Off),
            "the cache is off for the process"
        );

        std::fs::remove_file(&cache_dir).unwrap();
        let mut later = EmbedStats::default();
        pipeline.compute(&diff, &mut later);
        assert_eq!((later.embedded, later.inserted), (3, 0), "a disabled cache is never retried");
        assert!(!settings.path.exists(), "no cache file is created after the cache was switched off");
    }

    /// Opening the cache fingerprints the model's files without holding the
    /// cache's mutex: while the weights are being read, the mutex is free.
    /// The weights are a FIFO, so the read blocks until this test writes
    /// them. The write end is opened non-blocking and retried until the
    /// reader has the FIFO open; a pipeline that finishes without reading
    /// the weights fails the test instead of hanging it. There is no time
    /// limit: a panic inside `thread::scope` joins the computing thread,
    /// which would stay blocked opening the FIFO forever (GM-641), so a
    /// slow pipeline is waited out rather than failed.
    ///
    /// Control: open the cache under the mutex (call `open_cache` from
    /// inside the locked section of `open_if_unopened`) and `try_lock` fails.
    #[cfg(unix)]
    #[test]
    fn the_model_is_hashed_without_holding_the_cache_mutex() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&dir.path().join("model"), "unused");
        let onnx = model_dir.join(crate::model::ONNX_FILE_NAME);
        std::fs::remove_file(&onnx).unwrap();
        let status = std::process::Command::new("mkfifo").arg(&onnx).status().unwrap();
        assert!(status.success(), "mkfifo failed");

        let counters = Counters::default();
        let pipeline = fake_pipeline(&model_dir, Some(cache_at(dir.path())), &counters);
        std::thread::scope(|scope| {
            let computing = scope.spawn(|| {
                let mut stats = EmbedStats::default();
                pipeline.compute(&diff_of(2), &mut stats);
                stats
            });
            let mut weights = loop {
                use std::os::unix::fs::OpenOptionsExt;
                match std::fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&onnx) {
                    Ok(file) => break file,
                    Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                        assert!(
                            !computing.is_finished(),
                            "the pipeline never opened the model's weights for reading"
                        );
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(error) => panic!("opening the FIFO's write end: {error}"),
                }
            };
            let free = pipeline.cache.try_lock().is_ok();
            weights.write_all(b"weights v1").unwrap();
            drop(weights);
            let stats = computing.join().unwrap();
            assert!(free, "the cache's mutex must be free while the model is being hashed");
            assert_eq!(stats.inserted, 2, "the cache opened once the weights were read");
        });
    }

    /// A cache held before this process first opens it: the open is retried
    /// on the next call rather than the cache being switched off.
    ///
    /// Control: treat `OpenError::Busy` like `Failed` (switch the cache
    /// `Off`) and the second call inserts nothing.
    #[test]
    fn a_cache_busy_at_first_open_is_opened_on_a_later_call() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&dir.path().join("model"), "weights v1");
        let settings = cache_at(dir.path());
        drop(super::cache::EmbeddingCache::open(&settings.path).map_err(|err| format!("{err:?}")).unwrap());

        let holder = rusqlite::Connection::open(&settings.path).unwrap();
        holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let counters = Counters::default();
        let pipeline = fake_pipeline(&model_dir, Some(settings), &counters);
        let diff = diff_of(2);
        let conn = index_with(&diff);
        let computed = pipeline.compute(&diff, &mut EmbedStats::default());
        pipeline.store(&conn, &computed);
        assert_eq!(vector_count(&conn), 2, "a busy cache at open still indexes every node");
        holder.execute_batch("COMMIT").unwrap();

        let mut stats = EmbedStats::default();
        pipeline.compute(&diff, &mut stats);
        assert_eq!(stats.inserted, 2, "the cache opens once the holder is gone");
    }

    /// A reindex unit that added to the cache trims it to its bound.
    ///
    /// Control: skip `collect_garbage` in `finish_unit` and every entry
    /// stays.
    #[test]
    fn finishing_a_unit_that_inserted_trims_the_cache_to_its_bound() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&dir.path().join("model"), "weights v1");
        let settings = CacheSettings { max_bytes: 1, ..cache_at(dir.path()) };
        let counters = Counters::default();
        let pipeline = fake_pipeline(&model_dir, Some(settings.clone()), &counters);
        let mut stats = EmbedStats::default();
        pipeline.compute(&diff_of(20), &mut stats);

        pipeline.finish_unit("test", &stats, Duration::ZERO);

        let conn = rusqlite::Connection::open(&settings.path).unwrap();
        let remaining: i64 = conn.query_row("SELECT COUNT(*) FROM entries", [], |row| row.get(0)).unwrap();
        assert!(remaining < 20, "the unit's end must evict down toward the bound, {remaining} left");
    }

    /// `TEXT_FORM_TAG` is part of every stored vector's `embeddingVersion`
    /// and must change whenever `text_to_embed`'s output does, or the project
    /// indexes keep vectors made from text formatted the old way. This pins
    /// the two together: a format change fails here until the tag is changed
    /// and the digest below updated with it. `PIPELINE_EPOCH` stays as it is:
    /// the cache key is the text itself.
    ///
    /// Control: change `full_text`'s separator, or `structured_doc`'s rules
    /// (e.g. stop dropping `# Examples`), and this fails.
    #[test]
    fn the_text_form_tag_is_pinned_to_the_text_format() {
        use sha2::{Digest, Sha256};
        let inputs: [(Option<&str>, Option<&str>); 7] = [
            (Some("  Reads a file.  "), Some(" fn read(path: &Path) -> String ")),
            (Some("Reads a file."), None),
            (None, Some("fn read()")),
            (Some(" \n"), Some("\tfn x()")),
            (None, None),
            (Some("Reads a file.\n\n# Examples\n\n```\nread(p);\n```\n\n@param p path"), Some("fn read(p)")),
            (Some("```\nread(p);\n```"), None),
        ];
        let mut hasher = Sha256::new();
        for (doc, signature) in inputs {
            hasher.update(format!("{:?}\u{0}", text_to_embed(doc, signature)).as_bytes());
        }
        let digest: String = hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(
            (crate::model::TEXT_FORM_TAG, digest.as_str()),
            ("structured", "e01665d9df57555d954646f4c91bee489f90d6e07648c9acc4e72a2632d9bb89"),
            "text_to_embed's output changed: change TEXT_FORM_TAG and update this digest"
        );
    }

    /// Every text the model receives is cached under the hash of exactly
    /// that text, and nothing else is cached: the key and the inference
    /// input are one string.
    ///
    /// Control: in `compute`, pass the model a rewritten text (e.g.
    /// `model.embed(&format!("passage: {text}"))`) while the key stays
    /// `text_hash(text)`, and this fails.
    #[test]
    fn the_cache_key_is_the_hash_of_the_text_the_model_receives() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&dir.path().join("model"), "weights v1");
        let counters = Counters::default();
        let settings = cache_at(dir.path());
        fake_pipeline(&model_dir, Some(settings.clone()), &counters)
            .compute(&diff_of(4), &mut EmbedStats::default());

        let received = counters.received();
        assert_eq!(received.len(), 4);
        let mut expected: Vec<Hash> = received.iter().map(|text| cache::text_hash(text)).collect();
        expected.sort();

        let conn = rusqlite::Connection::open(&settings.path).unwrap();
        let mut keys: Vec<Hash> = conn
            .prepare("SELECT text_hash FROM entries")
            .unwrap()
            .query_map([], |row| row.get::<_, Vec<u8>>(0))
            .unwrap()
            .map(|key| <Hash>::try_from(key.unwrap().as_slice()).unwrap())
            .collect();
        keys.sort();
        assert_eq!(keys, expected, "the cache must key each vector by the text the model embedded");
    }

    /// A text-format change re-plans every node under a new
    /// `embeddingVersion`, but the cache still answers each text that came
    /// out the same: only the changed text is embedded again.
    ///
    /// Control: make the fingerprint depend on the `embeddingVersion` (e.g.
    /// fold the pipeline's `version` into `identify`'s `cache::fingerprint`
    /// call) and the second run
    /// embeds all 5.
    #[test]
    fn across_a_text_format_change_only_the_changed_text_misses() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&dir.path().join("model"), "weights v1");
        let before = diff_of(5);

        let old_format = Counters::default();
        fake_pipeline(&model_dir, Some(cache_at(dir.path())), &old_format)
            .compute(&before, &mut EmbedStats::default());
        assert_eq!(old_format.embeds(), 5);

        let mut after = diff_of(5);
        after.upsert_nodes[2].doc_comment = Some("Does thing 2, formatted the new way.".to_string());
        let new_format = Counters::default();
        let mut pipeline = fake_pipeline(&model_dir, Some(cache_at(dir.path())), &new_format);
        let old_version = pipeline.version.clone();
        pipeline.version = format!("{old_version}+next-text-form");

        let mut stats = EmbedStats::default();
        let computed = pipeline.compute(&after, &mut stats);
        let changed = &after.upsert_nodes[2];
        let changed_text =
            text_to_embed(changed.doc_comment.as_deref(), changed.signature.as_deref()).unwrap();
        assert_eq!(new_format.received(), [changed_text]);
        assert_eq!((stats.texts, stats.hits, stats.embedded), (5, 4, 1));
        for entry in &computed.embeddings {
            assert_eq!(bits(&entry.embedding), bits(&fake_vector(&entry.text)), "{}", entry.node_id);
        }
    }

    /// Seeds an undocumented `pub mod {id}` node: noise under the GM-437 rule.
    fn insert_noise_module(conn: &Connection, id: &str) {
        conn.execute(
            "INSERT INTO nodes (id, kind, name, qualifiedName, filePath, startLine, startCol, endLine, endCol, signature, language)
             VALUES (?1, 'Module', ?1, ?1, 'src/lib.rs', 1, 0, 1, 1, 'pub mod ' || ?1, 'rust')",
            rusqlite::params![id],
        )
        .unwrap();
    }

    fn vector_ids(conn: &Connection) -> Vec<String> {
        let mut stmt = conn.prepare("SELECT nodeId FROM vectors ORDER BY nodeId").unwrap();
        stmt.query_map([], |row| row.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap()
    }

    fn noise_module_record(id: &str) -> NodeRecord {
        let mut node = NodeRecord::new(id, "Module", id, id, "src/lib.rs", "rust");
        node.signature = Some(format!("pub mod {id}"));
        node
    }

    /// Without a model, `compute` still returns the filtered ids - through
    /// both of its no-model returns (a model known missing, and a cache miss
    /// whose model fails to load) - and `store` deletes their vectors while
    /// keeping a non-noise node's.
    /// Control: either early return giving `ComputedBatch::default()` fails
    /// its pipeline's case.
    #[test]
    fn without_a_model_compute_still_drops_the_noise_and_store_deletes_its_vector() {
        g_mesh_index::storage::vectors::register_extension();
        let scratch = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&scratch.path().join("model"), "weights v1");
        let failing =
            || EmbeddingPipeline::with_loader(&model_dir, |_dir| anyhow::bail!("no weights here"), None);
        for (label, pipeline) in [("disabled", EmbeddingPipeline::disabled()), ("failing load", failing())] {
            let conn = rusqlite::Connection::open_in_memory().unwrap();
            g_mesh_index::storage::schema::ensure_current(&conn, "test").unwrap();
            insert_noise_module(&conn, "semantic");
            insert_node(&conn, "read", "Reads a file.", "fn read()");
            vectors::insert(&conn, "semantic", &[1.0, 0.0, 0.0], "v1").unwrap();
            vectors::insert(&conn, "read", &[0.0, 1.0, 0.0], "v1").unwrap();
            let mut read = NodeRecord::new("read", "Function", "read", "read", "src/lib.rs", "rust");
            read.doc_comment = Some("Reads a file.".to_string());
            read.signature = Some("fn read()".to_string());
            let diff =
                Diff { upsert_nodes: vec![noise_module_record("semantic"), read], ..Default::default() };

            let computed = pipeline.compute(&diff, &mut EmbedStats::default());
            assert_eq!(computed.dropped_len(), 1, "{label}");
            assert!(computed.is_empty(), "{label}: no model, no embedding");
            pipeline.store(&conn, &computed);

            assert_eq!(vector_ids(&conn), vec!["read"], "{label}: the noise vector goes, the rest stays");
        }
    }

    /// `store`'s staleness check judges the current row by `node_text`: a
    /// vector computed from a node's old text is not stored once the row
    /// is noise, even though `text_to_embed` of that row equals the
    /// computed text.
    /// Control: `current_embeddable_text` calling `text_to_embed(doc,
    /// signature)` instead of `node_text` stores it.
    #[test]
    fn store_skips_a_vector_for_a_node_that_turned_into_noise() {
        g_mesh_index::storage::vectors::register_extension();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        g_mesh_index::storage::schema::ensure_current(&conn, "test").unwrap();
        insert_noise_module(&conn, "semantic");

        let computed = ComputedBatch {
            embeddings: vec![ComputedEmbedding {
                node_id: "semantic".to_string(),
                embedding: vec![1.0, 0.0, 0.0],
                text: "pub mod semantic".to_string(),
            }],
            dropped: Vec::new(),
        };
        EmbeddingPipeline::disabled().store(&conn, &computed);

        assert_eq!(vector_count(&conn), 0, "a node that is noise now must get no vector");
    }

    // -----------------------------------------------------------------
    // Batched inference: `compute` hands the misses to `embed_batch`.
    // -----------------------------------------------------------------

    /// Asserts each computed entry carries its own node's text and the
    /// fake's vector of that text.
    fn assert_paired(batch: &ComputedBatch) {
        for entry in &batch.embeddings {
            assert!(
                entry.text.starts_with(&format!("Does thing {}.", &entry.node_id[1..])),
                "node {} carries text {:?}",
                entry.node_id,
                entry.text
            );
            assert_eq!(bits(&entry.embedding), bits(&fake_vector(&entry.text)), "node {}", entry.node_id);
        }
    }

    /// B8: with cache hits mixed in, the misses go to the model in one
    /// `embed_batch` call, and each vector stays on its own node id and is
    /// cached under its own text's key: a later all-hit pass serves every
    /// node the vector of its own text.
    ///
    /// Control: in `compute`, pair the batch results with pending positions
    /// `0..` instead of the miss indices (`misses.iter().zip(embedded)` ->
    /// `(0..).zip(embedded)`) and vectors land on the wrong nodes.
    #[test]
    fn batched_misses_keep_their_node_and_cache_key_with_hits_mixed_in() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&dir.path().join("model"), "weights v1");
        let full = diff_of(6);
        let warm_part = Diff {
            upsert_nodes: vec![documented("n1", "Does thing 1."), documented("n4", "Does thing 4.")],
            ..Default::default()
        };
        fake_pipeline(&model_dir, Some(cache_at(dir.path())), &Counters::default())
            .compute(&warm_part, &mut EmbedStats::default());

        let counters = Counters::default();
        let mut stats = EmbedStats::default();
        let batch = fake_batching_pipeline(&model_dir, Some(cache_at(dir.path())), &counters, 0)
            .compute(&full, &mut stats);

        assert_eq!(counters.batches(), vec![4], "the four misses go to the model in one call");
        assert_eq!((stats.texts, stats.hits, stats.embedded, stats.inserted), (6, 2, 4, 4));
        let ids: Vec<&str> = batch.embeddings.iter().map(|entry| entry.node_id.as_str()).collect();
        assert_eq!(ids, ["n0", "n1", "n2", "n3", "n4", "n5"], "results keep the diff's order");
        assert_paired(&batch);

        let replay = Counters::default();
        let cached = fake_pipeline(&model_dir, Some(cache_at(dir.path())), &replay)
            .compute(&full, &mut EmbedStats::default());
        assert_eq!(replay.embeds(), 0, "every text is cached now");
        assert_eq!(cached.embeddings.len(), 6);
        assert_paired(&cached);
    }

    /// B8: without a cache every text is a miss, and the batch still pairs
    /// each vector with its node.
    #[test]
    fn batched_compute_without_a_cache_pairs_every_node() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&dir.path().join("model"), "weights v1");
        let counters = Counters::default();
        let mut stats = EmbedStats::default();
        let batch = fake_batching_pipeline(&model_dir, None, &counters, 0).compute(&diff_of(5), &mut stats);

        assert_eq!(counters.batches(), vec![5]);
        assert_eq!((stats.texts, stats.hits, stats.embedded), (5, 0, 5));
        assert_eq!(batch.embeddings.len(), 5);
        assert_paired(&batch);
    }

    /// B8: a model that returns fewer results than texts leaves the
    /// unanswered nodes unembedded; nothing panics and no other node gets a
    /// wrong vector or cache entry.
    #[test]
    fn a_short_batch_result_leaves_the_rest_unembedded() {
        let dir = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&dir.path().join("model"), "weights v1");
        let counters = Counters::default();
        let mut stats = EmbedStats::default();
        let batch = fake_batching_pipeline(&model_dir, Some(cache_at(dir.path())), &counters, 2)
            .compute(&diff_of(5), &mut stats);

        let ids: Vec<&str> = batch.embeddings.iter().map(|entry| entry.node_id.as_str()).collect();
        assert_eq!(ids, ["n0", "n1", "n2"]);
        assert_eq!((stats.embedded, stats.inserted), (3, 3));
        assert_paired(&batch);

        let replay = Counters::default();
        let mut replay_stats = EmbedStats::default();
        let again = fake_pipeline(&model_dir, Some(cache_at(dir.path())), &replay)
            .compute(&diff_of(5), &mut replay_stats);
        assert_eq!((replay_stats.hits, replay.embeds()), (3, 2), "only the answered texts were cached");
        assert_paired(&again);
    }

    /// GM-646: marks the row of `id` as a node of a generated file.
    fn mark_generated(conn: &Connection, id: &str, generated: bool) {
        conn.execute("UPDATE nodes SET generated = ?2 WHERE id = ?1", rusqlite::params![id, generated])
            .unwrap();
    }

    fn generated_record(id: &str, doc: &str) -> NodeRecord {
        let mut node = documented(id, doc);
        node.generated = true;
        node
    }

    /// A generated node in a batch never reaches the model and gets no
    /// vector; its unmarked sibling in the same batch does.
    /// Control: drop `input.generated ||` from `compute` (and from
    /// `node_text`, which then embeds it): the generated text reaches the model.
    #[test]
    fn compute_gives_a_generated_node_no_vector_and_embeds_its_sibling() {
        g_mesh_index::storage::vectors::register_extension();
        let scratch = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&scratch.path().join("model"), "weights v1");
        let counters = Counters::default();
        let pipeline = fake_pipeline(&model_dir, None, &counters);
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        g_mesh_index::storage::schema::ensure_current(&conn, "test").unwrap();
        insert_node(&conn, "stub", "Gets the stub.", "fn stub()");
        mark_generated(&conn, "stub", true);
        insert_node(&conn, "hand", "Written by hand.", "fn hand()");
        let diff = Diff {
            upsert_nodes: vec![
                generated_record("stub", "Gets the stub."),
                documented("hand", "Written by hand."),
            ],
            ..Default::default()
        };

        let computed = pipeline.compute(&diff, &mut EmbedStats::default());
        pipeline.store(&conn, &computed);

        assert_eq!(vector_ids(&conn), vec!["hand"]);
        assert_eq!(
            counters.received(),
            vec!["Written by hand.\n\nfn hand()".to_string()],
            "only `hand` is embedded"
        );
    }

    /// The incremental path: a node with a vector that is re-sent as
    /// generated loses the vector, and gets one again when it is re-sent
    /// unmarked.
    /// Control: drop `input.generated ||` from `compute`; the generated
    /// re-send leaves the old vector in place.
    #[test]
    fn a_node_that_turns_generated_loses_its_vector_and_gets_one_back_when_it_stops() {
        g_mesh_index::storage::vectors::register_extension();
        let scratch = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&scratch.path().join("model"), "weights v1");
        let pipeline = fake_pipeline(&model_dir, None, &Counters::default());
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        g_mesh_index::storage::schema::ensure_current(&conn, "test").unwrap();
        insert_node(&conn, "stub", "Gets the stub.", "fn stub()");
        vectors::insert(&conn, "stub", &[1.0, 0.0, 0.0], "v1").unwrap();

        mark_generated(&conn, "stub", true);
        let turned =
            Diff { upsert_nodes: vec![generated_record("stub", "Gets the stub.")], ..Default::default() };
        pipeline.store(&conn, &pipeline.compute(&turned, &mut EmbedStats::default()));
        assert_eq!(vector_ids(&conn), Vec::<String>::new(), "a node that turned generated keeps no vector");

        mark_generated(&conn, "stub", false);
        let stopped = Diff { upsert_nodes: vec![documented("stub", "Gets the stub.")], ..Default::default() };
        pipeline.store(&conn, &pipeline.compute(&stopped, &mut EmbedStats::default()));
        assert_eq!(vector_ids(&conn), vec!["stub"], "a node that stopped being generated is embedded again");
    }

    /// `store`'s staleness check: a vector computed while the node was
    /// hand-written is not stored once its row says generated.
    /// Control: `current_embeddable_text` passing `generated: false` to
    /// `node_text` instead of the row's value stores it.
    #[test]
    fn store_skips_a_vector_for_a_node_that_turned_generated() {
        g_mesh_index::storage::vectors::register_extension();
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        g_mesh_index::storage::schema::ensure_current(&conn, "test").unwrap();
        insert_node(&conn, "stub", "Gets the stub.", "fn stub()");
        mark_generated(&conn, "stub", true);

        let computed = ComputedBatch {
            embeddings: vec![ComputedEmbedding {
                node_id: "stub".to_string(),
                embedding: vec![1.0, 0.0, 0.0],
                text: "Gets the stub.\n\nfn stub()".to_string(),
            }],
            dropped: Vec::new(),
        };
        EmbeddingPipeline::disabled().store(&conn, &computed);

        assert_eq!(vector_count(&conn), 0, "a node that is generated now must get no vector");
    }

    /// `vector_write` is `store` on the connection it is handed, with no
    /// transaction of its own: inside an outer transaction that rolls back,
    /// its vector goes too, and inside one that commits, it stays. Its text
    /// rule carries the pipeline's embedding version.
    /// Control: have `vector_write` commit the connection's transaction after
    /// `store` (`conn.execute_batch("COMMIT")`) - the vector survives the
    /// rollback.
    #[test]
    fn vector_write_writes_inside_the_callers_transaction() {
        use g_mesh_index::storage::embed_row::NodeText;

        g_mesh_index::storage::vectors::register_extension();
        let scratch = tempfile::tempdir().unwrap();
        let model_dir = fake_model_dir(&scratch.path().join("model"), "weights v1");
        let pipeline = fake_pipeline(&model_dir, None, &Counters::default());
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        g_mesh_index::storage::schema::ensure_current(&conn, "test").unwrap();
        insert_node(&conn, "hand", "Written by hand.", "fn hand()");
        let diff = Diff { upsert_nodes: vec![documented("hand", "Written by hand.")], ..Default::default() };
        let computed = pipeline.compute(&diff, &mut EmbedStats::default());
        let write = pipeline.vector_write(&computed);

        let tx = conn.transaction().unwrap();
        write.write(&tx);
        assert_eq!(vector_ids(&tx), vec!["hand"], "the write lands on the transaction");
        tx.rollback().unwrap();
        assert_eq!(vector_ids(&conn), Vec::<String>::new(), "and rolls back with it");

        let tx = conn.transaction().unwrap();
        write.write(&tx);
        tx.commit().unwrap();
        assert_eq!(vector_ids(&conn), vec!["hand"]);
        assert_eq!(pipeline.text_rule().embedding_version(), pipeline.embedding_version());
    }

    // -----------------------------------------------------------------
    // Embedding variants: encoder spec, query prefix, selection.
    // -----------------------------------------------------------------

    use super::test_support::fake_pipeline_of;
    use crate::variant::pretend_published;

    const CRE_PREFIX: &str = "Represent this query for searching relevant code: ";

    /// A `cre` pipeline loads its model with CRE's encoder spec (CLS
    /// pooling); a jina one with the production spec (mean pooling).
    ///
    /// *Control:* `let spec = EncoderSpec::production();` in `build` -> the
    /// `cre` load gets mean pooling.
    #[test]
    fn each_variant_loads_with_its_own_encoder_spec() {
        let dir = tempfile::tempdir().unwrap();
        let model = fake_model_dir(&dir.path().join("model"), "weights");
        for variant in EmbedVariant::ALL {
            let counters = Counters::default();
            fake_pipeline_of(&model, variant, None, &counters).embed_query("q").expect("a query vector");
            assert_eq!(counters.specs(), vec![variant.encoder_spec()], "{variant}");
        }
        assert_eq!(EmbedVariant::Cre.encoder_spec().pooling, Pooling::Cls);
        assert_eq!(EmbedVariant::Jina.encoder_spec(), EncoderSpec::production());
    }

    /// A `cre` query is embedded behind CRE's query prefix and a jina one
    /// as typed; documents take no prefix under either, so both variants
    /// embed the same document texts.
    ///
    /// *Control:* embed `text` unprefixed in `embed_query` -> the `cre`
    /// query arrives bare.
    #[test]
    fn a_cre_query_takes_its_prefix_and_documents_take_none() {
        let dir = tempfile::tempdir().unwrap();
        let model = fake_model_dir(&dir.path().join("model"), "weights");
        let diff = diff_of(3);
        let mut documents = Vec::new();
        for (variant, query) in [
            (EmbedVariant::Cre, format!("{CRE_PREFIX}parse the config")),
            (EmbedVariant::Jina, "parse the config".to_string()),
        ] {
            let counters = Counters::default();
            let pipeline = fake_pipeline_of(&model, variant, None, &counters);
            pipeline.embed_query("parse the config").expect("a query vector");
            assert_eq!(counters.received(), vec![query], "{variant}");
            pipeline.compute(&diff, &mut EmbedStats::default());
            let mut texts = counters.received()[1..].to_vec();
            texts.sort();
            assert_eq!(texts.len(), 3, "{variant}: {texts:?}");
            assert!(texts.iter().all(|text| !text.starts_with(CRE_PREFIX)), "{variant}: {texts:?}");
            documents.push(texts);
        }
        assert_eq!(documents[0], documents[1]);
    }

    /// CLS and mean pooling over the same model files make different
    /// vectors: a `cre` pipeline sharing a jina pipeline's cache embeds
    /// every text again, while a second jina pipeline is served from it.
    ///
    /// *Control:* pass `Pooling::Mean` to `identify` in `open_cache` -> the
    /// `cre` pipeline is served the jina vectors.
    #[test]
    fn a_cls_pipeline_never_reuses_a_mean_pipelines_cached_vectors() {
        let dir = tempfile::tempdir().unwrap();
        let model = fake_model_dir(&dir.path().join("model"), "weights");
        let diff = diff_of(3);
        let counters = Counters::default();
        let pipeline = |variant| fake_pipeline_of(&model, variant, Some(cache_at(dir.path())), &counters);

        pipeline(EmbedVariant::Jina).compute(&diff, &mut EmbedStats::default());
        assert_eq!(counters.embeds(), 3);
        let mut stats = EmbedStats::default();
        pipeline(EmbedVariant::Jina).compute(&diff, &mut stats);
        assert_eq!((counters.embeds(), stats.hits), (3, 3), "the same pooling is served from the cache");

        let mut stats = EmbedStats::default();
        pipeline(EmbedVariant::Cre).compute(&diff, &mut stats);
        assert_eq!((counters.embeds(), stats.hits), (6, 0), "CLS pooling must not reuse mean-pooled vectors");
    }

    /// [`resolve_model`] of `settings`, with the lines it logged.
    fn resolved(settings: &ModelSettings) -> (ResolvedModel, Vec<String>) {
        let mut lines = Vec::new();
        let model = resolve_model(settings, |line| lines.push(line.to_string()));
        (model, lines)
    }

    /// `cre` is not published: selected by a setting or not, and with no
    /// model directory set, jina stands in, with jina's `embeddingVersion`
    /// and calibrations, and one line saying so.
    ///
    /// *Control:* drop the `!selected.published()` branch of
    /// `resolve_model` -> `cre` loads as selected.
    #[test]
    fn an_unpublished_cre_stands_in_with_jina_and_logs_one_line() {
        for explicit in [false, true] {
            let (model, lines) = resolved(&ModelSettings { explicit, ..ModelSettings::new("cre") });
            assert_eq!(
                model,
                ResolvedModel {
                    name: EmbedVariant::Jina.name().to_string(),
                    variant: Some(EmbedVariant::Jina),
                    dir_override: None,
                    stand_in: Some(StandIn::Unpublished(EmbedVariant::Cre)),
                },
                "explicit {explicit}"
            );
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(
                lines[0].contains(
                    "embedding model g-mesh-coderankembed-ft is not published yet - using \
                     jina-embeddings-v2-base-code"
                ),
                "{lines:?}"
            );
        }

        let pipeline =
            EmbeddingPipeline::build_from(ModelSettings::new("cre"), CacheSlot::Off, Reranker::off());
        assert_eq!(
            pipeline.loaded_variant(),
            (Some(EmbedVariant::Jina), Some(StandIn::Unpublished(EmbedVariant::Cre)))
        );
        assert_eq!(pipeline.variant(), EmbedVariant::Jina);
        assert_eq!(pipeline.embedding_version(), EmbedVariant::Jina.embedding_version());
    }

    /// The measurement path: `G_MESH_MODEL_DIR` set for an unpublished
    /// `cre` loads `cre` from it, with no line.
    #[test]
    fn a_model_directory_set_for_an_unpublished_cre_loads_cre_from_it() {
        let dir = PathBuf::from("/models/cre");
        let (model, lines) =
            resolved(&ModelSettings { dir_override: Some(dir.clone()), ..ModelSettings::new("CRE") });
        assert_eq!(
            model,
            ResolvedModel {
                name: EmbedVariant::Cre.name().to_string(),
                variant: Some(EmbedVariant::Cre),
                dir_override: Some(dir),
                stand_in: None,
            }
        );
        assert!(lines.is_empty(), "{lines:?}");
    }

    /// A name that is no variant is a custom model: its name and directory
    /// kept, no pins, jina's calibrations.
    #[test]
    fn a_custom_model_keeps_its_name_and_directory() {
        let dir = PathBuf::from("/models/mine");
        let settings = ModelSettings {
            dir_override: Some(dir.clone()),
            explicit: true,
            ..ModelSettings::new("my-model")
        };
        let (model, lines) = resolved(&settings);
        assert_eq!(
            model,
            ResolvedModel {
                name: "my-model".to_string(),
                variant: None,
                dir_override: Some(dir),
                stand_in: None
            }
        );
        assert!(lines.is_empty(), "{lines:?}");
        let pipeline = EmbeddingPipeline::build_from(settings, CacheSlot::Off, Reranker::off());
        assert_eq!(pipeline.loaded_variant(), (None, None));
        assert_eq!(pipeline.variant(), EmbedVariant::Jina);
        assert_eq!(pipeline.embedding_version(), "my-model+structured");
    }

    /// A published `cre` chosen by a setting loads as chosen, whatever its
    /// directory holds: an explicit choice never falls back.
    #[test]
    fn an_explicit_published_cre_never_falls_back() {
        pretend_published(|| {
            let (model, lines) = resolved(&ModelSettings { explicit: true, ..ModelSettings::new("cre") });
            assert_eq!((model.variant, model.stand_in), (Some(EmbedVariant::Cre), None));
            assert!(lines.is_empty(), "{lines:?}");
        });
    }

    /// M9: a directory holding jina's `model.onnx` under a `cre` pipeline is
    /// not available, and its load is refused naming both models, so jina
    /// vectors are never stored under CRE's `embeddingVersion`.
    #[test]
    fn a_cre_pipeline_refuses_a_directory_holding_jina() {
        let jina = sized_model_dir(crate::model::DEFAULT_ONNX_SIZE);
        let pipeline =
            EmbeddingPipeline::build_from(model_at("cre", jina.path()), CacheSlot::Off, Reranker::off());
        assert_eq!(pipeline.loaded_variant(), (Some(EmbedVariant::Cre), None));
        assert!(!pipeline.is_available(), "jina's weights must not count as cre's");
        let err = match (pipeline.loader)(jina.path(), pipeline.spec) {
            Ok(_) => panic!("jina's weights must not load as cre"),
            Err(err) => format!("{err:#}"),
        };
        assert!(
            err.contains(
                "holds the jina-embeddings-v2-base-code embedding model's weights, not the \
                 g-mesh-coderankembed-ft model's"
            ),
            "{err}"
        );
    }

    /// Names the home directory [`not_fetched_child`] runs in; unset, the
    /// child does nothing.
    const NOT_FETCHED_HOME_ENV: &str = "G_MESH_TEST_NOT_FETCHED_HOME";

    /// A default `cre` chosen by no setting, with no file in its directory,
    /// falls back to jina while jina's directory holds both files at their
    /// pinned sizes, and only then. Run in a child process whose `HOME` is a
    /// temp directory: the default directories are under the real home, and
    /// no test sets an environment variable in this process.
    ///
    /// *Control:* drop the not-fetched branch of `resolve_model` -> `cre`
    /// loads with jina's files present.
    // unix only: dirs::home_dir ignores HOME on Windows.
    #[cfg(unix)]
    #[test]
    fn a_default_cre_not_fetched_falls_back_to_a_fetched_jina() {
        let home = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "pipeline::tests::not_fetched_child", "--nocapture"])
            .env(NOT_FETCHED_HOME_ENV, home.path())
            .env("HOME", home.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "the child failed:\n{stdout}\n{stderr}");
        assert!(stdout.contains("running 1 test"), "the child ran no test:\n{stdout}\n{stderr}");
    }

    /// The child half of [`a_default_cre_not_fetched_falls_back_to_a_fetched_jina`].
    // unix only: dirs::home_dir ignores HOME on Windows.
    #[cfg(unix)]
    #[test]
    fn not_fetched_child() {
        let Some(home) = std::env::var_os(NOT_FETCHED_HOME_ENV).map(PathBuf::from) else { return };
        assert_eq!(dirs::home_dir(), Some(home.clone()), "HOME must name the home directory");
        let models = home.join(".g-mesh").join("models");
        let (jina_dir, cre_dir) =
            (models.join(EmbedVariant::Jina.name()), models.join(EmbedVariant::Cre.name()));
        let place = |dir: &Path, variant: EmbedVariant, onnx_size: u64| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::File::create(dir.join(ONNX_FILE_NAME)).unwrap().set_len(onnx_size).unwrap();
            std::fs::File::create(dir.join(TOKENIZER_FILE_NAME))
                .unwrap()
                .set_len(variant.spec().tokenizer_size)
                .unwrap();
        };
        let default_cre = ModelSettings::new("cre");
        let plain_cre =
            |model: &ResolvedModel| (model.variant, model.stand_in) == (Some(EmbedVariant::Cre), None);
        pretend_published(|| {
            let (model, lines) = resolved(&default_cre);
            assert!(plain_cre(&model), "no jina to fall back to: {model:?}");
            assert!(lines.is_empty(), "{lines:?}");

            place(&jina_dir, EmbedVariant::Jina, 1);
            assert!(plain_cre(&resolved(&default_cre).0), "jina at another size is not a fallback");

            place(&jina_dir, EmbedVariant::Jina, EmbedVariant::Jina.spec().onnx_size);
            let (model, lines) = resolved(&default_cre);
            assert_eq!(
                model,
                ResolvedModel {
                    name: EmbedVariant::Jina.name().to_string(),
                    variant: Some(EmbedVariant::Jina),
                    dir_override: None,
                    stand_in: Some(StandIn::NotFetched(EmbedVariant::Cre)),
                }
            );
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(
                lines[0].contains(&format!(
                    "embedding model g-mesh-coderankembed-ft is not fetched - using \
                     jina-embeddings-v2-base-code from {}",
                    jina_dir.display()
                )),
                "{lines:?}"
            );
            let pipeline =
                EmbeddingPipeline::build_from(default_cre.clone(), CacheSlot::Off, Reranker::off());
            assert_eq!(
                pipeline.loaded_variant(),
                (Some(EmbedVariant::Jina), Some(StandIn::NotFetched(EmbedVariant::Cre)))
            );
            assert_eq!(pipeline.embedding_version(), EmbedVariant::Jina.embedding_version());

            assert!(plain_cre(&resolved(&ModelSettings { explicit: true, ..default_cre.clone() }).0));
            let in_dir = ModelSettings { dir_override: Some(cre_dir.clone()), ..default_cre.clone() };
            assert!(plain_cre(&resolved(&in_dir).0), "a set directory never falls back");

            place(&cre_dir, EmbedVariant::Cre, EmbedVariant::Cre.spec().onnx_size);
            assert!(plain_cre(&resolved(&default_cre).0), "a fetched cre loads itself");
        });
    }
}
