//! The learned "low similarity" verdict for a prose query's first page: a
//! logistic model over the reranked window, fitted offline and shipped as
//! constants in [`super::nl_verdict_model`]. Decision:
//! `docs/adr/0048-learned-prose-verdict.md`.
//!
//! The model is valid only for the stack it was fitted on ([`stack_fits`]):
//! the embedding, the rerank variant, its pinned blend weight, the window
//! size and the cross-encoder's weights. On any other stack, and for a
//! window this module cannot score ([`features`] is `None`), the page keeps
//! the per-language floor (`super::similarity::low_similarity`).
//!
//! The shipped verdict ([`shipped_refuses`]) also keeps the floor for a
//! shown row in a language of [`FLOOR_LANGUAGES`], whatever the model says;
//! [`refuses`] stays the model's own verdict for every measured language.
//!
//! The formula is the export script's line by line: standardise each
//! feature by the fit's mean and SD, take the weighted sum plus the
//! intercept, and refuse when that is below the shown row's language
//! threshold.

use crate::embedding::rerank::{self, RerankVariant};
use crate::embedding::EmbedVariant;

use super::nl_verdict_model as model;

/// A reranked first-page window, read where the rerank ran. Every vector is
/// in the window's embedding order (row 0 is the embedding ranking's first
/// row); `order` is the reranked order as indices into it.
#[derive(Debug, Clone)]
pub(super) struct NlWindow {
    pub(super) cosines: Vec<f64>,
    pub(super) logits: Vec<f64>,
    pub(super) order: Vec<usize>,
    /// The row's doc comment keeps text once trimmed
    /// ([`crate::embedding::ce_text::has_doc`]).
    pub(super) has_doc: Vec<bool>,
    pub(super) languages: Vec<String>,
}

/// Whether the loaded stack is the one the model was fitted on: embedding
/// `embed`, rerank `rerank` at `beta` (not `$G_MESH_RERANK_BETA`'s override,
/// even an equal one), the rerank window, and the cross-encoder weights.
pub(super) fn stack_fits(
    embed: EmbedVariant,
    rerank: RerankVariant,
    beta: f64,
    beta_overridden: bool,
) -> bool {
    EmbedVariant::parse(model::STACK_EMBEDDING) == Some(embed)
        && rerank.name() == model::STACK_RERANK
        && beta == model::STACK_BETA
        && !beta_overridden
        && rerank::WINDOW == model::STACK_WINDOW
        && rerank.spec().onnx_sha256 == model::STACK_CE_SHA256
}

/// The threshold for a shown row in `language`; `None` for a language the
/// model was not measured on.
fn threshold(language: &str) -> Option<f64> {
    model::THRESHOLD_BY_LANGUAGE.iter().find(|(lang, _)| *lang == language).map(|&(_, t)| t)
}

/// The model's features in [`model::COLUMNS`] order, or `None` when the
/// window cannot be scored: fewer than two rows, inconsistent lengths, an
/// order that does not index the window, a shown row in a language without
/// a threshold, or a column this code does not know.
pub(super) fn features(nl: &NlWindow) -> Option<[f64; 9]> {
    let n = nl.cosines.len();
    if n < 2
        || nl.logits.len() != n
        || nl.order.len() != n
        || nl.has_doc.len() != n
        || nl.languages.len() != n
        || nl.order.iter().any(|&i| i >= n)
    {
        return None;
    }
    let (t, second) = (nl.order[0], nl.order[1]);
    let language = nl.languages[t].as_str();
    threshold(language)?;
    let mut x = [0.0; 9];
    for (slot, column) in x.iter_mut().zip(model::COLUMNS) {
        *slot = match column {
            "cos1" => nl.cosines[0],
            "cos_t" => nl.cosines[t],
            "logit_t" => nl.logits[t],
            "gap_cos" => nl.cosines[0] - nl.cosines[1],
            "gap_logit" => nl.logits[t] - nl.logits[second],
            "has_doc" => f64::from(u8::from(nl.has_doc[t])),
            _ => f64::from(u8::from(column.strip_prefix("lang:")? == language)),
        };
    }
    Some(x)
}

/// The model's score: `INTERCEPT + sum((x - MEAN) / SD * WEIGHTS)`.
pub(super) fn z(x: &[f64; 9]) -> f64 {
    let dot: f64 = (0..9).map(|i| (x[i] - model::MEAN[i]) / model::SD[i] * model::WEIGHTS[i]).sum();
    dot + model::INTERCEPT
}

/// Whether the page is told "low similarity": `z` below the shown row's
/// language threshold. `None` when [`features`] cannot score the window, so
/// the caller keeps the floor.
pub(super) fn refuses(nl: &NlWindow) -> Option<bool> {
    let x = features(nl)?;
    let threshold = threshold(&nl.languages[nl.order[0]])?;
    Some(z(&x) < threshold)
}

/// Languages whose shown row keeps the per-language floor on the fitted
/// stack even though the model has a threshold for them. Hand-written, not
/// generated: the model file keeps every measured language's threshold.
pub(super) const FLOOR_LANGUAGES: &[&str] = &["typescript"];

/// The verdict production uses: [`refuses`], except `None` (keep the floor)
/// when the shown row's language is in [`FLOOR_LANGUAGES`].
pub(super) fn shipped_refuses(nl: &NlWindow) -> Option<bool> {
    let shown = nl.order.first().and_then(|&i| nl.languages.get(i))?;
    if FLOOR_LANGUAGES.contains(&shown.as_str()) {
        return None;
    }
    refuses(nl)
}
