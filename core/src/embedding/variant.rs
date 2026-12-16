//! The pinned embedding models g-mesh knows: each [`EmbedVariant`] carries
//! its download pins, how its encoder runs, the prefix its queries take, the
//! `embeddingVersion` its vectors are tagged with, and its calibrations
//! (similarity floors in `mcp::similarity`, rerank blend betas in
//! `embedding::rerank`). A configured model name that is no variant is a
//! custom model: the production encoder spec, no pins, no prefix, and jina's
//! calibrations.
//!
//! Selection is `G_MESH_EMBED_MODEL`, else the project's `[embedding] model`,
//! else [`EmbedVariant::DEFAULT`]. An unpublished variant stands in with its
//! [`EmbedVariant::fallback`] unless `G_MESH_MODEL_DIR` names its directory,
//! and a default chosen by no setting falls back the same way while its
//! directory lacks a file and the fallback's holds both at their pinned sizes
//! (`EmbeddingPipeline::resolve_model`).

use std::path::Path;

use anyhow::{bail, Result};

use super::model::{
    EncoderSpec, Pooling, DEFAULT_MAX_SEQUENCE_LENGTH, DEFAULT_ONNX_REMOTE_PATH, DEFAULT_ONNX_SHA256,
    DEFAULT_ONNX_SIZE, EMBEDDING_DIM, ONNX_FILE_NAME, TEXT_FORM_TAG, TOKENIZER_FILE_NAME,
};

/// One pinned embedding model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EmbedVariant {
    /// `jinaai/jina-embeddings-v2-base-code`, the int8 export (ADR 0011).
    Jina,
    /// `nomic-ai/CodeRankEmbed` fine-tuned on code search pairs, int8 with
    /// smoothing (GM-737).
    Cre,
}

/// Everything pinned for one [`EmbedVariant`].
#[derive(Debug)]
pub(crate) struct EmbedVariantSpec {
    /// The value `G_MESH_EMBED_MODEL` and `[embedding] model` take, the
    /// directory name under `~/.g-mesh/models/`, and the first part of the
    /// variant's `embeddingVersion`.
    pub(crate) name: &'static str,
    /// A short name `G_MESH_EMBED_MODEL` and `[embedding] model` also accept.
    pub(crate) alias: &'static str,
    pub(crate) repo: &'static str,
    /// A commit hash, never a branch: the shas below are its files.
    pub(crate) revision: &'static str,
    /// Written to [`ONNX_FILE_NAME`] in the model directory.
    pub(crate) onnx_remote_path: &'static str,
    pub(crate) onnx_size: u64,
    pub(crate) onnx_sha256: &'static str,
    pub(crate) tokenizer_size: u64,
    pub(crate) tokenizer_sha256: &'static str,
    /// Which weights of the model the vectors are tagged with, as part of
    /// [`EmbedVariant::embedding_version`]. Changed whenever the pinned
    /// weights change, so every vector the old weights made is owed a
    /// re-embed.
    pub(crate) weights_tag: &'static str,
    pub(crate) encoder: EncoderSpec,
    /// Prepended to every query before it is embedded; documents get none.
    pub(crate) query_prefix: &'static str,
    /// The flat mirror's prefix for this variant's files: empty for jina,
    /// whose files sit at the mirror's root.
    pub(crate) flat_prefix: &'static str,
}

/// Marks a pin that does not exist until the model is uploaded:
/// [`EmbedVariantSpec::check_published`] refuses to download from it.
pub(crate) const UNPUBLISHED: &str = "UNPUBLISHED";

/// `jina-embeddings-v2-base-code` at the pinned commit. Its name, weights
/// tag and encoder spec make its `embeddingVersion`
/// `jina-embeddings-v2-base-code+int8+structured`; changing any of them
/// re-embeds every jina index.
pub(crate) const JINA: EmbedVariantSpec = EmbedVariantSpec {
    name: "jina-embeddings-v2-base-code",
    alias: "jina",
    repo: "jinaai/jina-embeddings-v2-base-code",
    revision: "516f4baf13dec4ddddda8631e019b5737c8bc250",
    onnx_remote_path: DEFAULT_ONNX_REMOTE_PATH,
    onnx_size: DEFAULT_ONNX_SIZE,
    onnx_sha256: DEFAULT_ONNX_SHA256,
    tokenizer_size: 2_561_316,
    tokenizer_sha256: "b01c78a902aa4facb2f47f95449f48e2f7bbfea5d2472ee2f6ce92323c6f86e5",
    weights_tag: "int8",
    encoder: EncoderSpec::production(),
    query_prefix: "",
    flat_prefix: "",
};

/// The fine-tuned CodeRankEmbed: a full fine-tune with name rows in the
/// training data (epoch 1), quantized to int8 with SmoothQuant alpha 0.8. CLS
/// pooling and the query prefix are the base model's; documents take no
/// prefix.
pub(crate) const CRE: EmbedVariantSpec = EmbedVariantSpec {
    name: "g-mesh-coderankembed-ft",
    alias: "cre",
    repo: "UNPUBLISHED-hf-org/g-mesh-coderankembed-ft",
    revision: UNPUBLISHED,
    onnx_remote_path: "onnx/model_int8.onnx",
    onnx_size: 139_242_905,
    onnx_sha256: "f9ca7aee9eb64da32ee8a10d475d348c4622e3722de4a76e0ab107b1a8490329",
    tokenizer_size: 711_649,
    tokenizer_sha256: "91f1def9b9391fdabe028cd3f3fcc4efd34e5d1f08c3bf2de513ebb5911a1854",
    weights_tag: "int8sq",
    encoder: EncoderSpec {
        pooling: Pooling::Cls,
        dimension: EMBEDDING_DIM,
        max_sequence_length: DEFAULT_MAX_SEQUENCE_LENGTH,
        token_type_ids: false,
    },
    query_prefix: "Represent this query for searching relevant code: ",
    flat_prefix: "g-mesh-coderankembed-ft/",
};

/// Similarity floors of one embedder, per language: `search_code`'s
/// no-match verdict and `find_definition`'s semantic rung refuse a row
/// scoring below its language's floor. `default` is for a language nothing
/// calibrated, and is the lowest of the measured four.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Floors {
    pub(crate) go: f64,
    pub(crate) python: f64,
    pub(crate) rust: f64,
    pub(crate) typescript: f64,
    pub(crate) default: f64,
}

impl Floors {
    /// The floor for `language`, matched on the manifest's own `language` id.
    pub(crate) fn of(&self, language: &str) -> f64 {
        match language {
            "go" => self.go,
            "python" => self.python,
            "rust" => self.rust,
            "typescript" => self.typescript,
            _ => self.default,
        }
    }
}

/// CRE's name-query similarity floors on the structured text. CRE's cosines
/// run lower than jina's, so these sit below jina's table.
pub(crate) const CRE_FLOORS: Floors =
    Floors { go: 0.42, python: 0.51, rust: 0.45, typescript: 0.45, default: 0.42 };

/// The cosine's weight in the rerank blend `logit + beta * cosine` for `l6`
/// over CRE's cosines.
pub(crate) const CRE_L6_BETA: f64 = 80.0;

/// The same weight for `qat` over CRE's cosines.
pub(crate) const CRE_QAT_BETA: f64 = 10.0;

impl EmbedVariant {
    /// The variant a project uses when no setting names one. `jina` while
    /// `cre` is unpublished.
    pub const DEFAULT: Self = Self::Jina;
    pub const ALL: [Self; 2] = [Self::Jina, Self::Cre];

    pub(crate) const fn spec(self) -> &'static EmbedVariantSpec {
        match self {
            Self::Jina => &JINA,
            Self::Cre => &CRE,
        }
    }

    pub const fn name(self) -> &'static str {
        self.spec().name
    }

    /// The variant `value` names by name or alias, ignoring case and
    /// surrounding blanks.
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        Self::ALL.into_iter().find(|variant| {
            let spec = variant.spec();
            spec.name.eq_ignore_ascii_case(value) || spec.alias.eq_ignore_ascii_case(value)
        })
    }

    /// The variant that stands in for this one when it is not published, or
    /// when it is the default and not fetched; `None` for one that has none.
    pub fn fallback(self) -> Option<Self> {
        match self {
            Self::Cre => Some(Self::Jina),
            Self::Jina => None,
        }
    }

    /// Whether the variant's repo and commit are real pins, not
    /// [`UNPUBLISHED`].
    pub fn published(self) -> bool {
        #[cfg(test)]
        if PRETEND_PUBLISHED.with(std::cell::Cell::get) {
            return true;
        }
        self.spec().check_published().is_ok()
    }

    /// The `embeddingVersion` this variant's vectors are stored under:
    /// `<name>+<weights tag>+<text form tag>`.
    pub fn embedding_version(self) -> String {
        let spec = self.spec();
        format!("{}+{}+{TEXT_FORM_TAG}", spec.name, spec.weights_tag)
    }

    pub fn encoder_spec(self) -> EncoderSpec {
        self.spec().encoder
    }

    pub fn query_prefix(self) -> &'static str {
        self.spec().query_prefix
    }

    /// Whether `model_dir`'s `model.onnx` is this variant's pinned weights,
    /// by size. A stat, not a digest; a missing file is not this check's
    /// business (the load reports it). A file at another variant's pinned
    /// size is named as that variant's: loading it would tag its vectors
    /// with this variant's `embeddingVersion`, and nothing would ever
    /// re-embed them.
    pub(crate) fn check_weights(self, model_dir: &Path) -> Result<()> {
        let path = model_dir.join(ONNX_FILE_NAME);
        let Ok(meta) = std::fs::metadata(&path) else { return Ok(()) };
        let expected = self.spec().onnx_size;
        if meta.len() == expected {
            return Ok(());
        }
        if let Some(other) = self.other_in(model_dir) {
            bail!(
                "{} holds the {other} embedding model's weights, not the {self} model's ({expected} bytes).\n\
                 Point {} at a directory holding {self}, or select {other} with {}={other}",
                model_dir.display(),
                crate::knobs::MODEL_DIR.name,
                crate::knobs::EMBED_MODEL.name,
            );
        }
        if self == Self::Jina {
            bail!(
                "{} is {} bytes, not the {expected} bytes of the pinned weights (g-mesh switched \
                 to the int8 model; this is likely the fp32 file it replaced).\n\
                 Replace it: g-mesh model fetch --dir {}",
                path.display(),
                meta.len(),
                model_dir.display()
            );
        }
        bail!(
            "{} is {} bytes, not the {expected} bytes of the {self} model's pinned weights.\n\
             Replace it: g-mesh model fetch --dir {}",
            path.display(),
            meta.len(),
            model_dir.display()
        );
    }

    /// The variant other than this one whose `model.onnx` is in `dir` at its
    /// pinned size.
    pub(crate) fn other_in(self, dir: &Path) -> Option<Self> {
        let size = std::fs::metadata(dir.join(ONNX_FILE_NAME)).ok()?.len();
        Self::ALL.into_iter().find(|other| *other != self && other.spec().onnx_size == size)
    }
}

impl EmbedVariantSpec {
    /// Refuses a variant whose repo or commit is still [`UNPUBLISHED`].
    pub(crate) fn check_published(&self) -> Result<()> {
        if self.revision.starts_with(UNPUBLISHED) || self.repo.starts_with(UNPUBLISHED) {
            bail!(
                "the {} embedding model is not published yet, so it cannot be downloaded; put its files \
                 in a directory named by {} or set {}={}",
                self.name,
                crate::knobs::MODEL_DIR.name,
                crate::knobs::EMBED_MODEL.name,
                JINA.name
            );
        }
        Ok(())
    }

    /// Whether `dir` holds both files at their pinned sizes; no sha256.
    pub(crate) fn sizes_match(&self, dir: &Path) -> bool {
        [(ONNX_FILE_NAME, self.onnx_size), (TOKENIZER_FILE_NAME, self.tokenizer_size)]
            .iter()
            .all(|(name, size)| std::fs::metadata(dir.join(name)).is_ok_and(|meta| meta.len() == *size))
    }
}

impl std::fmt::Display for EmbedVariant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
thread_local! {
    /// Set by [`pretend_published`]: every variant reads as published on
    /// this thread.
    static PRETEND_PUBLISHED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `body` with every embedding variant reading as published on this
/// thread, as publishing `cre` will leave it.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn pretend_published<R>(body: impl FnOnce() -> R) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            PRETEND_PUBLISHED.with(|flag| flag.set(false));
        }
    }
    PRETEND_PUBLISHED.with(|flag| flag.set(true));
    let _reset = Reset;
    body()
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::*;
    use crate::embedding::model;

    /// A directory whose `model.onnx` is a sparse file of `size` bytes.
    fn onnx_of_size(size: u64) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        File::create(dir.path().join(ONNX_FILE_NAME)).unwrap().set_len(size).unwrap();
        dir
    }

    /// Each variant tags its vectors with its own name and weights: jina's
    /// tag is the one every existing index carries, so a jina index is not
    /// re-embedded, and CRE's differs, so a jina vector is owed a re-embed
    /// under CRE. A name or alias in any case gives the variant's tag; any
    /// other name keeps the custom form.
    ///
    /// *Control:* make `EmbedVariant::embedding_version` format `JINA`'s
    /// fields whatever the variant -> CRE's tag equals jina's.
    #[test]
    fn each_variant_tags_its_vectors_with_its_own_weights() {
        assert_eq!(EmbedVariant::Jina.embedding_version(), "jina-embeddings-v2-base-code+int8+structured");
        assert_eq!(EmbedVariant::Cre.embedding_version(), "g-mesh-coderankembed-ft+int8sq+structured");
        for name in ["jina", "JINA", " jina-embeddings-v2-base-code "] {
            assert_eq!(model::embedding_version(name), EmbedVariant::Jina.embedding_version(), "{name}");
        }
        for name in ["cre", "Cre", "g-mesh-coderankembed-ft"] {
            assert_eq!(model::embedding_version(name), EmbedVariant::Cre.embedding_version(), "{name}");
        }
        assert_eq!(model::embedding_version("some-other-model"), "some-other-model+structured");
    }

    /// A name or alias, in any case and with surrounding blanks, names the
    /// variant; anything else names none.
    #[test]
    fn a_variant_is_named_by_its_name_or_alias_in_any_case() {
        assert_eq!(EmbedVariant::parse("jina"), Some(EmbedVariant::Jina));
        assert_eq!(EmbedVariant::parse(" CRE "), Some(EmbedVariant::Cre));
        assert_eq!(EmbedVariant::parse("G-MESH-CODERANKEMBED-FT"), Some(EmbedVariant::Cre));
        assert_eq!(EmbedVariant::parse("jina-embeddings-v2-base-code"), Some(EmbedVariant::Jina));
        for other in ["", "coderankembed", "jina-v2", "some-other-model"] {
            assert_eq!(EmbedVariant::parse(other), None, "{other:?}");
        }
    }

    /// CRE runs as its base model does: CLS pooling, 768 wide, 1024 tokens,
    /// no `token_type_ids`, and a query prefix documents never take; jina
    /// keeps the production spec and no prefix.
    #[test]
    fn each_variant_runs_its_own_encoder_spec_and_query_prefix() {
        assert_eq!(EmbedVariant::Jina.encoder_spec(), EncoderSpec::production());
        assert_eq!(EncoderSpec::production().pooling, Pooling::Mean);
        assert_eq!(
            EmbedVariant::Cre.encoder_spec(),
            EncoderSpec {
                pooling: Pooling::Cls,
                dimension: 768,
                max_sequence_length: 1024,
                token_type_ids: false
            }
        );
        assert_eq!(EmbedVariant::Jina.query_prefix(), "");
        assert_eq!(EmbedVariant::Cre.query_prefix(), "Represent this query for searching relevant code: ");
    }

    /// A directory holding the other variant's `model.onnx` is refused,
    /// naming both models, so a `G_MESH_MODEL_DIR` still holding jina under
    /// a CRE selection is not loaded and tagged as CRE. The variant's own
    /// size, and a missing file, pass this check.
    #[test]
    fn a_directory_holding_the_other_variants_weights_is_refused_naming_both() {
        let jina = onnx_of_size(JINA.onnx_size);
        let cre = onnx_of_size(CRE.onnx_size);

        let err = format!("{:#}", EmbedVariant::Cre.check_weights(jina.path()).unwrap_err());
        assert!(
            err.contains(
                "holds the jina-embeddings-v2-base-code embedding model's weights, not the \
                 g-mesh-coderankembed-ft model's"
            ),
            "{err}"
        );
        let err = format!("{:#}", EmbedVariant::Jina.check_weights(cre.path()).unwrap_err());
        assert!(
            err.contains(
                "holds the g-mesh-coderankembed-ft embedding model's weights, not the \
                 jina-embeddings-v2-base-code model's"
            ),
            "{err}"
        );
        assert_eq!(EmbedVariant::Cre.other_in(jina.path()), Some(EmbedVariant::Jina));
        assert_eq!(EmbedVariant::Jina.other_in(jina.path()), None);

        EmbedVariant::Jina.check_weights(jina.path()).unwrap();
        EmbedVariant::Cre.check_weights(cre.path()).unwrap();
        EmbedVariant::Cre.check_weights(tempfile::tempdir().unwrap().path()).unwrap();
    }

    /// Jina keeps its fp32 wording for a file of neither size; CRE names its
    /// own pinned size.
    #[test]
    fn a_file_of_neither_size_names_the_variants_pinned_size() {
        let fp32 = onnx_of_size(641_517_466);
        let err = format!("{:#}", EmbedVariant::Jina.check_weights(fp32.path()).unwrap_err());
        assert!(err.contains("likely the fp32 file it replaced"), "{err}");
        let err = format!("{:#}", EmbedVariant::Cre.check_weights(fp32.path()).unwrap_err());
        assert!(
            err.contains(&format!("not the {} bytes of the g-mesh-coderankembed-ft model's", CRE.onnx_size)),
            "{err}"
        );
    }

    /// The shipped CRE values, spelled out: the weights' size and sha256
    /// (eval/embedding/variants.toml pins the same sha), the tokenizer's, the
    /// per-language floors with a default that is the lowest of the four, and
    /// the rerank betas over CRE's cosines.
    #[test]
    fn the_cre_pins_are_the_shipped_values() {
        assert_eq!(CRE.onnx_size, 139_242_905);
        assert_eq!(CRE.onnx_sha256, "f9ca7aee9eb64da32ee8a10d475d348c4622e3722de4a76e0ab107b1a8490329");
        assert_eq!(CRE.tokenizer_size, 711_649);
        assert_eq!(CRE.tokenizer_sha256, "91f1def9b9391fdabe028cd3f3fcc4efd34e5d1f08c3bf2de513ebb5911a1854");
        assert_eq!(
            (CRE_FLOORS.go, CRE_FLOORS.python, CRE_FLOORS.rust, CRE_FLOORS.typescript, CRE_FLOORS.default),
            (0.42, 0.51, 0.45, 0.45, 0.42)
        );
        let lowest = [CRE_FLOORS.go, CRE_FLOORS.python, CRE_FLOORS.rust, CRE_FLOORS.typescript]
            .into_iter()
            .fold(f64::INFINITY, f64::min);
        assert_eq!(CRE_FLOORS.default, lowest);
        assert_eq!((CRE_L6_BETA, CRE_QAT_BETA), (80.0, 10.0));
    }

    /// CRE is unpublished until its pins are real, and stands in with jina;
    /// jina has no fallback.
    #[test]
    fn cre_is_unpublished_and_falls_back_to_jina() {
        assert!(EmbedVariant::Jina.published());
        assert!(!EmbedVariant::Cre.published());
        assert!(pretend_published(|| EmbedVariant::Cre.published()));
        assert!(!EmbedVariant::Cre.published(), "the pretence ends with its body");
        assert_eq!(EmbedVariant::Cre.fallback(), Some(EmbedVariant::Jina));
        assert_eq!(EmbedVariant::Jina.fallback(), None);
    }
}
