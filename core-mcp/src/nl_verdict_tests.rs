//! The learned prose verdict (`super::nl_verdict`): parity with the export
//! script over its fixture, the generated constants, the stack gate, and
//! where the verdict is used (prose first pages only).
//!
//! The fixture (`testdata/nl_verdict_parity_l6.json`) is written by
//! `eval/embedding/gm735_nl_verdict_export.py`: the `model` block, every v2
//! prose row's window with Python's order, features, `z` and verdict, and
//! every v2 name row with F4's verdict.

use std::sync::Arc;

use serde::Deserialize;

use super::nl_verdict::{features, fitted_model, refuses, shipped_refuses, z, NlWindow};
use super::nl_verdict_model_l6::MODEL;
use super::query_shapes::QueryShapes;
use super::search_code::SearchResult;
use super::search_code_rerank_tests::{body, call, store_for, Row};
use super::similarity::{low_similarity, prose_low_similarity, verdict, NoMatchReason};
use g_mesh_embed::ce_text::has_doc;
use g_mesh_embed::pipeline::test_support::{fake_model_dir, fake_pipeline, Counters};
use g_mesh_embed::rerank::{self, RerankSettings, RerankVariant, Reranker, Scorer};
use g_mesh_embed::{EmbedVariant, EmbeddingPipeline};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/testdata/nl_verdict_parity_l6.json");

/// Python's features agree with Rust's up to summation order.
const FEATURE_TOLERANCE: f64 = 1e-12;
const Z_TOLERANCE: f64 = 1e-9;

#[derive(Deserialize)]
struct Fixture {
    nl: Vec<NlRow>,
    name: Vec<NameRow>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NlRow {
    id: String,
    cos: Vec<f64>,
    logit: Vec<f64>,
    has_doc: Vec<bool>,
    lang: Vec<String>,
    order: Vec<usize>,
    features: Vec<f64>,
    z: f64,
    refuse: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NameRow {
    id: String,
    query: String,
    cos1: f64,
    lang0: String,
    refuse: bool,
}

fn fixture_text() -> String {
    std::fs::read_to_string(FIXTURE).unwrap()
}

fn fixture() -> Fixture {
    serde_json::from_str(&fixture_text()).unwrap()
}

fn shipped() -> &'static QueryShapes {
    QueryShapes::shipped()
}

/// Every window row in `language`, cosines from 0.70 down by 0.001, every
/// logit `logit`, every row documented. With all logits equal the shown
/// row is row 0.
fn window(rows: usize, logit: f64, language: &str) -> NlWindow {
    NlWindow {
        model: &MODEL,
        cosines: (0..rows).map(|i| 0.70 - 0.001 * i as f64).collect(),
        logits: vec![logit; rows],
        order: (0..rows).collect(),
        has_doc: vec![true; rows],
        languages: vec![language.to_string(); rows],
    }
}

/// The measured languages whose prose pages ship the model's verdict.
const MODEL_LANGUAGES: [&str; 3] = ["go", "python", "rust"];

/// A window the model refuses: the shown row's logit is far below any the
/// fit saw.
fn refusing() -> NlWindow {
    refusing_in("typescript")
}

/// A window the model keeps.
fn keeping() -> NlWindow {
    keeping_in("typescript")
}

fn refusing_in(language: &str) -> NlWindow {
    let nl = window(3, -50.0, language);
    assert_eq!(refuses(&nl), Some(true), "fixture: the model must refuse this {language} window");
    nl
}

fn keeping_in(language: &str) -> NlWindow {
    let nl = window(3, 50.0, language);
    assert_eq!(refuses(&nl), Some(false), "fixture: the model must keep this {language} window");
    nl
}

/// For every prose row of the fixture: the production blend gives Python's
/// order, and the production features, `z` and verdict equal Python's.
///
/// *Controls:* skip the standardisation in `z`; read `cos_t` at row 0; take
/// `gap_logit` in embedding order.
#[test]
fn nl_verdict_parity_with_the_export_on_every_prose_row() {
    let fixture = fixture();
    assert_eq!(fixture.nl.len(), 1652, "every v2 prose row with a window");
    let mut refused = 0;
    for row in &fixture.nl {
        let logits32: Vec<f32> = row.logit.iter().map(|&l| l as f32).collect();
        let order = rerank::blended_order(&logits32, &row.cos, MODEL.stack.beta).unwrap();
        assert_eq!(order, row.order, "{}: order", row.id);

        let nl = NlWindow {
            model: &MODEL,
            cosines: row.cos.clone(),
            logits: logits32.iter().copied().map(f64::from).collect(),
            order,
            has_doc: row.has_doc.clone(),
            languages: row.lang.clone(),
        };
        let x = features(&nl).unwrap_or_else(|| panic!("{}: the window must be scorable", row.id));
        assert_eq!(row.features.len(), x.len(), "{}", row.id);
        for (i, (rust, python)) in x.iter().zip(&row.features).enumerate() {
            assert!(
                (rust - python).abs() <= FEATURE_TOLERANCE,
                "{}: feature {} is {rust}, Python's {python}",
                row.id,
                MODEL.columns[i]
            );
        }
        let z = z(&MODEL, &x);
        assert!((z - row.z).abs() <= Z_TOLERANCE, "{}: z is {z}, Python's {}", row.id, row.z);
        assert_eq!(refuses(&nl), Some(row.refuse), "{}: verdict", row.id);
        refused += usize::from(row.refuse);
    }
    assert!(
        refused > 0 && refused < fixture.nl.len(),
        "the fixture must hold both verdicts, refused {refused}"
    );
}

/// For every name row: the floor's verdict, never the model's, even with a
/// window the model refuses at hand.
///
/// *Control:* drop `!is_prose_query(query)` from `prose_low_similarity`.
#[test]
fn nl_verdict_name_queries_keep_the_floor() {
    let fixture = fixture();
    assert_eq!(fixture.name.len(), 1779, "every v2 name row");
    let (refusing, keeping) = (refusing(), keeping());
    for row in &fixture.name {
        let page = [SearchResult::for_test(row.cos1, &row.lang0)];
        let no_match = verdict(EmbedVariant::Jina, shipped(), &row.query, None, &page);
        assert_eq!(
            no_match.map(|m| m.reason),
            row.refuse.then_some(NoMatchReason::BelowSimilarityFloor),
            "{}: F4's verdict",
            row.id
        );
        for nl in [&refusing, &keeping] {
            assert_eq!(
                prose_low_similarity(EmbedVariant::Jina, shipped(), &row.query, None, &page, Some(nl)),
                None,
                "{}: a name is never told 'low'",
                row.id
            );
        }
    }
}

/// Reads the numbers of `key`'s value in the fixture's `model` block from
/// the file's text, each with `str::parse::<f64>` (correctly rounded).
/// `serde_json` without its `float_roundtrip` feature can read a float one
/// ulp off, which would make a bit-for-bit comparison fail on a correct
/// constant.
fn model_numbers(text: &str, key: &str) -> Vec<f64> {
    let model = &text[text.find("\"model\":").unwrap()..text.find("\"nl\":").unwrap()];
    let start = model.find(&format!("\"{key}\":")).unwrap_or_else(|| panic!("no {key}")) + key.len() + 3;
    let value = &model[start..];
    let end = if value.starts_with('[') {
        let mut depth = 0;
        value
            .char_indices()
            .find(|&(_, c)| {
                depth += match c {
                    '[' => 1,
                    ']' => -1,
                    _ => 0,
                };
                depth == 0
            })
            .unwrap()
            .0
            + 1
    } else {
        value.find([',', '}']).unwrap()
    };
    value[..end]
        .split(['[', ']', ','])
        .map(str::trim)
        .filter(|token| !token.is_empty() && !token.starts_with('"'))
        .map(|token| token.parse::<f64>().unwrap_or_else(|_| panic!("{key}: not a number {token:?}")))
        .collect()
}

fn same_bits(key: &str, constants: &[f64], fixture: &[f64]) {
    assert_eq!(constants.len(), fixture.len(), "{key}");
    for (i, (c, f)) in constants.iter().zip(fixture).enumerate() {
        assert_eq!(c.to_bits(), f.to_bits(), "{key}[{i}]: constant {c}, fixture {f}");
    }
}

/// The generated constants equal the fixture's `model` block bit for bit,
/// so the parity test checks the model that ships.
#[test]
fn nl_verdict_constants_equal_the_fixture_model_block() {
    let text = fixture_text();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    let block = &json["model"];

    let columns: Vec<&str> =
        block["columns"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
    assert_eq!(columns, MODEL.columns);
    same_bits("mean", &MODEL.mean, &model_numbers(&text, "mean"));
    same_bits("sd", &MODEL.sd, &model_numbers(&text, "sd"));
    same_bits("weights", &MODEL.weights, &model_numbers(&text, "weights"));
    same_bits("intercept", &[MODEL.intercept], &model_numbers(&text, "intercept"));

    let languages: Vec<&str> = block["thresholdByLanguage"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pair| pair[0].as_str().unwrap())
        .collect();
    let constant_languages: Vec<&str> = MODEL.threshold_by_language.iter().map(|&(l, _)| l).collect();
    assert_eq!(languages, constant_languages);
    let thresholds: Vec<f64> = MODEL.threshold_by_language.iter().map(|&(_, t)| t).collect();
    same_bits("thresholdByLanguage", &thresholds, &model_numbers(&text, "thresholdByLanguage"));

    let stack = &block["stack"];
    assert_eq!(stack["embedding"], MODEL.stack.embedding);
    assert_eq!(stack["rerank"], MODEL.stack.rerank);
    same_bits("beta", &[MODEL.stack.beta], &model_numbers(&text, "beta"));
    assert_eq!(stack["window"].as_u64(), Some(MODEL.stack.window as u64));
    assert_eq!(stack["ceSha256"], MODEL.stack.ce_sha256);
}

/// The constants name the stack the model was fitted on: `l6`'s weights
/// and pinned beta over jina, and the rerank window. Every column is one `features`
/// reads, so the model cannot silently never fire.
#[test]
fn nl_verdict_constants_name_the_fitted_stack() {
    assert_eq!(EmbedVariant::parse(MODEL.stack.embedding), Some(EmbedVariant::Jina));
    assert_eq!(RerankVariant::parse(MODEL.stack.rerank), Some(RerankVariant::L6));
    assert_eq!(MODEL.stack.ce_sha256, rerank::L6.onnx_sha256);
    assert_eq!(MODEL.stack.beta.to_bits(), rerank::L6.betas.jina.to_bits());
    assert_eq!(MODEL.stack.window, rerank::WINDOW);
    for column in MODEL.columns {
        let known = ["cos1", "cos_t", "logit_t", "gap_cos", "gap_logit", "has_doc"].contains(&column)
            || column
                .strip_prefix("lang:")
                .is_some_and(|l| MODEL.threshold_by_language.iter().any(|&(t, _)| t == l));
        assert!(known, "a column features does not read: {column}");
    }
    for (language, _) in MODEL.threshold_by_language {
        assert!(features(&window(2, 0.0, language)).is_some(), "{language}");
    }
}

/// The gate passes only on the fitted stack, and each single change closes
/// it.
///
/// *Controls:* compare the embedding by its name string (the jina name is
/// not the alias the model records); drop `!beta_overridden`.
#[test]
fn nl_verdict_stack_gate_passes_only_the_fitted_stack() {
    let fits = |embed, rerank, beta, overridden| {
        fitted_model(embed, rerank, beta, overridden)
            .is_some_and(|model| model.stack.rerank == MODEL.stack.rerank)
    };
    assert!(fits(EmbedVariant::Jina, RerankVariant::L6, 20.0, false), "the fitted stack");
    assert!(!fits(EmbedVariant::Cre, RerankVariant::L6, 20.0, false), "another embedding");
    assert!(!fits(EmbedVariant::Jina, RerankVariant::Qat, 20.0, false), "another rerank model");
    assert!(!fits(EmbedVariant::Jina, RerankVariant::L6, 40.0, false), "another beta");
    assert!(!fits(EmbedVariant::Jina, RerankVariant::L6, 20.0, true), "an override, even an equal one");
}

/// Each feature, on a window whose shown row is not row 0 and whose values
/// tell every feature apart.
#[test]
fn nl_verdict_features_read_the_shown_row() {
    let nl = NlWindow {
        model: &MODEL,
        cosines: vec![0.9, 0.6, 0.5],
        logits: vec![1.0, 5.0, 2.0],
        order: vec![1, 2, 0],
        has_doc: vec![true, false, true],
        languages: vec!["typescript".into(), "rust".into(), "python".into()],
    };
    let x = features(&nl).unwrap();
    let by_column: Vec<(&str, f64)> = MODEL.columns.iter().copied().zip(x).collect();
    let expected = [
        ("cos1", 0.9),
        ("cos_t", 0.6),
        ("logit_t", 5.0),
        ("gap_cos", 0.9 - 0.6),
        ("gap_logit", 5.0 - 2.0),
        ("has_doc", 0.0),
        ("lang:python", 0.0),
        ("lang:rust", 1.0),
        ("lang:typescript", 0.0),
    ];
    assert_eq!(by_column, expected);

    let go = features(&window(2, 0.0, "go")).unwrap();
    assert!(
        MODEL.columns.iter().zip(go).all(|(c, v)| !c.starts_with("lang:") || v == 0.0),
        "go is the one-hot's base: {go:?}"
    );
}

/// A window `features` cannot score has no verdict, so the page keeps the
/// floor.
#[test]
fn nl_verdict_unscorable_windows_have_no_verdict() {
    let one_row = window(1, -50.0, "typescript");
    let mut short_logits = refusing();
    short_logits.logits.pop();
    let mut short_has_doc = refusing();
    short_has_doc.has_doc.pop();
    let mut out_of_range = refusing();
    out_of_range.order[0] = 3;
    let mut unknown_shown = refusing();
    unknown_shown.languages[0] = "java".into();
    let mut unknown_unshown = refusing();
    unknown_unshown.languages[2] = "java".into();

    for (label, nl) in [
        ("one row", &one_row),
        ("mismatched logits", &short_logits),
        ("mismatched has_doc", &short_has_doc),
        ("order outside the window", &out_of_range),
        ("unknown shown language", &unknown_shown),
    ] {
        assert_eq!(features(nl), None, "{label}");
        assert_eq!(refuses(nl), None, "{label}");
    }
    assert_eq!(refuses(&unknown_unshown), Some(true), "only the shown row's language counts");
}

/// On a go, python or rust prose first page the model's verdict replaces
/// the floor's in both directions; without a scorable window, and on a
/// continuation, the page gets exactly what the floor gives.
#[test]
fn nl_verdict_prose_pages_take_the_model_verdict() {
    let query = "parses the config file";
    for language in MODEL_LANGUAGES {
        let above = [SearchResult::for_test(0.70, language), SearchResult::for_test(0.69, language)];
        let below = [SearchResult::for_test(0.40, language), SearchResult::for_test(0.39, language)];
        let low = |page: &[SearchResult], cursor: Option<&str>, nl: Option<&NlWindow>| {
            prose_low_similarity(EmbedVariant::Jina, shipped(), query, cursor, page, nl)
        };
        let floor = |page: &[SearchResult]| low_similarity(EmbedVariant::Jina, shipped(), query, None, page);
        assert!(
            floor(&below).is_some() && floor(&above).is_none(),
            "fixture: the {language} floor's verdicts"
        );

        assert!(
            low(&above, None, Some(&refusing_in(language))).is_some(),
            "{language}: the model refuses above the floor"
        );
        assert_eq!(
            low(&below, None, Some(&keeping_in(language))),
            None,
            "{language}: the model keeps below the floor"
        );

        let unscorable = window(1, -50.0, language);
        for page in [&above[..], &below[..]] {
            assert_eq!(low(page, None, None), floor(page), "{language}: no window");
            assert_eq!(low(page, None, Some(&unscorable)), floor(page), "{language}: an unscorable window");
            assert_eq!(
                low(page, Some("c"), Some(&refusing_in(language))),
                None,
                "{language}: a continuation is not judged"
            );
        }
    }
}

/// A typescript prose first page keeps the floor's verdict in both
/// directions, whatever the model says.
///
/// *Controls:* `prose_low_similarity` calls `refuses` instead of
/// `shipped_refuses`; `FLOOR_LANGUAGES` is empty.
#[test]
fn nl_verdict_typescript_prose_pages_keep_the_floor() {
    let query = "parses the config file";
    let above = [SearchResult::for_test(0.70, "typescript"), SearchResult::for_test(0.69, "typescript")];
    let below = [SearchResult::for_test(0.40, "typescript"), SearchResult::for_test(0.39, "typescript")];
    let low = |page: &[SearchResult], nl: &NlWindow| {
        prose_low_similarity(EmbedVariant::Jina, shipped(), query, None, page, Some(nl))
    };
    let floor = |page: &[SearchResult]| low_similarity(EmbedVariant::Jina, shipped(), query, None, page);
    assert!(floor(&below).is_some() && floor(&above).is_none(), "fixture: the floor's verdicts");

    assert_eq!(low(&above, &refusing()), None, "the model would refuse above the floor");
    assert_eq!(low(&below, &keeping()), floor(&below), "the model would keep below the floor");
}

/// The shipped verdict is the model's own for a go, python or rust shown
/// row and `None` (the floor) for a typescript shown row; only the shown
/// row's language counts. `refuses` itself still judges typescript.
///
/// *Control:* `shipped_refuses` checks every row's language instead of the
/// shown row's.
#[test]
fn nl_verdict_shipped_verdict_keeps_the_floor_for_a_typescript_shown_row() {
    for language in MODEL_LANGUAGES {
        assert_eq!(shipped_refuses(&refusing_in(language)), Some(true), "{language} refusing");
        assert_eq!(shipped_refuses(&keeping_in(language)), Some(false), "{language} keeping");

        let mut unshown_typescript = refusing_in(language);
        unshown_typescript.languages[2] = "typescript".into();
        assert_eq!(refuses(&unshown_typescript), Some(true), "fixture: {language} shown row refuses");
        assert_eq!(shipped_refuses(&unshown_typescript), Some(true), "{language} shown, typescript unshown");

        let mut shown_typescript = refusing_in(language);
        shown_typescript.languages[1] = "typescript".into();
        shown_typescript.order = vec![1, 0, 2];
        assert!(refuses(&shown_typescript).is_some(), "fixture: the model judges a typescript shown row");
        assert_eq!(shipped_refuses(&shown_typescript), None, "typescript shown under {language} rows");
    }
    for nl in [refusing(), keeping()] {
        assert!(refuses(&nl).is_some(), "the model still judges typescript");
        assert_eq!(shipped_refuses(&nl), None, "a typescript shown row keeps the floor");
    }
}

/// `has_doc` is Python's `bool(doc and structured_doc(doc).strip())`.
///
/// *Control:* read the raw doc comment instead of `structured_doc`'s.
#[test]
fn nl_verdict_has_doc_counts_the_trimmed_doc() {
    assert!(has_doc(Some("Parses the config file.")));
    assert!(!has_doc(None));
    assert!(!has_doc(Some("  \n\t ")));
    assert!(!has_doc(Some("Args:\n    path: the file to read")), "only dropped sections");
}

/// Scores every row with one logit.
struct Constant(f32);

impl Scorer for Constant {
    fn score(&self, _query: &str, texts: &[String]) -> anyhow::Result<Vec<f32>> {
        Ok(vec![self.0; texts.len()])
    }

    fn count_tokens(&self, text: &str) -> usize {
        text.split_whitespace().count()
    }
}

/// Scores the window with one logit fewer than it has rows.
struct Short;

impl Scorer for Short {
    fn score(&self, _query: &str, texts: &[String]) -> anyhow::Result<Vec<f32>> {
        Ok(vec![0.0; texts.len() - 1])
    }

    fn count_tokens(&self, text: &str) -> usize {
        text.split_whitespace().count()
    }
}

/// A switched-on rerank asking for `variant` with `beta_override`, every
/// row scored `logit`.
fn reranker_of(variant: RerankVariant, beta_override: Option<f64>, logit: f32) -> Reranker {
    Reranker::with_parts(
        move || RerankSettings { variant, beta_override, ..RerankSettings::l6(true, Ok("/stub".into())) },
        move |_| Ok(Box::new(Constant(logit)) as Box<dyn Scorer>),
        |_| {},
    )
}

/// A rerank switched off.
fn off() -> Reranker {
    Reranker::with_parts(
        || RerankSettings::l6(false, Ok("/stub".into())),
        |_| Ok(Box::new(Constant(0.0)) as Box<dyn Scorer>),
        |_| {},
    )
}

fn reranker(beta_override: Option<f64>, logit: f32) -> Reranker {
    reranker_of(RerankVariant::L6, beta_override, logit)
}

/// `fitted_stack` names the variant actually loaded, its beta, and whether
/// `$G_MESH_RERANK_BETA` set that beta; nothing when no model is loaded.
#[test]
fn nl_verdict_fitted_stack_reports_the_loaded_rerank() {
    assert_eq!(reranker(None, 0.0).fitted_stack(), Some((RerankVariant::L6, 20.0, false)));
    assert_eq!(reranker(Some(20.0), 0.0).fitted_stack(), Some((RerankVariant::L6, 20.0, true)));
    assert_eq!(reranker(Some(40.0), 0.0).fitted_stack(), Some((RerankVariant::L6, 40.0, true)));

    assert_eq!(
        reranker_of(RerankVariant::Qat, None, 0.0).fitted_stack(),
        Some((RerankVariant::Qat, 5.0, false)),
        "qat ranks itself at its fitted jina beta"
    );
    assert_eq!(
        reranker_of(RerankVariant::Qat, Some(20.0), 0.0).fitted_stack(),
        Some((RerankVariant::Qat, 20.0, true))
    );

    assert_eq!(off().fitted_stack(), None, "off");
    let failing = Reranker::with_parts(
        || RerankSettings::l6(true, Ok("/stub".into())),
        |_| Err(anyhow::anyhow!("no model")),
        |_| {},
    );
    assert_eq!(failing.fitted_stack(), None, "not loaded");
}

/// `scored` is `order` plus the logits, one per row in the window's
/// embedding order; `None` where `order` is.
#[test]
fn nl_verdict_scored_returns_the_order_and_the_logits() {
    struct ByRow;
    impl Scorer for ByRow {
        fn score(&self, _query: &str, texts: &[String]) -> anyhow::Result<Vec<f32>> {
            Ok(texts.iter().map(|t| t.len() as f32).collect())
        }
        fn count_tokens(&self, _text: &str) -> usize {
            1
        }
    }
    let reranker = reranker(None, 0.0);
    let texts: Vec<String> = ["a", "bbbbb", "ccc"].iter().map(|s| s.to_string()).collect();
    let cosines = [0.6, 0.5, 0.4];
    let scored = reranker.scored(&ByRow, "q", &texts, &cosines).unwrap();
    assert_eq!(scored.logits, [1.0, 5.0, 3.0]);
    assert_eq!(Some(scored.order.clone()), reranker.order(&ByRow, "q", &texts, &cosines));
    assert_eq!(Some(scored.order), rerank::blended_order(&[1.0, 5.0, 3.0], &cosines, 20.0));

    assert!(reranker.scored(&Short, "q", &texts, &cosines).is_none(), "a logit missing");
    assert!(off().scored(&Constant(0.0), "q", &texts, &cosines).is_none(), "rerank off");
}

fn pipeline(dir: &std::path::Path, reranker: Option<Reranker>) -> Arc<EmbeddingPipeline> {
    let plain = fake_pipeline(&fake_model_dir(dir, "weights"), None, &Counters::default());
    Arc::new(match reranker {
        Some(reranker) => plain.with_reranker(reranker),
        None => plain,
    })
}

/// 30 rows in `language` from `top` down by 0.001.
fn rows(top: f64, language: &'static str) -> Vec<Row> {
    (0..30).map(|i| Row { id: format!("n{i:02}"), language, cosine: top - 0.001 * i as f64 }).collect()
}

fn says_low(page: &serde_json::Value) -> bool {
    page.get("lowSimilarity").is_some_and(|v| !v.is_null())
}

fn says_no(page: &serde_json::Value) -> bool {
    page.get("noMatch").is_some_and(|v| !v.is_null())
}

/// Through the real handler: on the fitted stack a go, python or rust
/// prose first page is told *low* by the model (rows above the floor) and
/// not by the floor (rows below it); a name page and a page off the fitted
/// stack (beta override, rerank off) keep the floor.
///
/// *Controls:* `handle` passes `None` instead of the page's window to
/// `prose_low_similarity`; `first_page_reranked` drops the
/// `fitted_model` gate.
#[test]
fn nl_verdict_handle_uses_the_model_only_on_the_fitted_stack() {
    let dir = tempfile::tempdir().unwrap();
    let prose = "parses the config file";
    let name = "parseConfigFile";
    let fitted_refusing = pipeline(dir.path(), Some(reranker(None, -50.0)));
    let fitted_keeping = pipeline(dir.path(), Some(reranker(None, 50.0)));
    let overridden_refusing = pipeline(dir.path(), Some(reranker(Some(20.0), -50.0)));
    let overridden_keeping = pipeline(dir.path(), Some(reranker(Some(20.0), 50.0)));
    let plain = pipeline(dir.path(), None);

    for language in MODEL_LANGUAGES {
        let page = |embedding: &Arc<EmbeddingPipeline>, query: &str, top: f64| {
            body(&call(&store_for(query, &rows(top, language)), embedding, query, Some(10), None))
        };

        // Above the floor (go/rust 0.57, python 0.59): the floor says nothing.
        assert!(says_low(&page(&fitted_refusing, prose, 0.70)), "{language}: the model refuses");
        assert!(
            !says_low(&page(&overridden_refusing, prose, 0.70)),
            "{language}: an override keeps the floor"
        );
        assert!(!says_low(&page(&plain, prose, 0.70)), "{language}: the floor");
        // Below the floor: the floor says low.
        assert!(!says_low(&page(&fitted_keeping, prose, 0.45)), "{language}: the model keeps");
        assert!(says_low(&page(&overridden_keeping, prose, 0.45)), "{language}: an override keeps the floor");
        assert!(says_low(&page(&plain, prose, 0.45)), "{language}: the floor");

        for embedding in [&fitted_refusing, &fitted_keeping, &plain] {
            let above = page(embedding, name, 0.70);
            assert!(!says_low(&above) && !says_no(&above), "{language}: a name above the floor: {above}");
            let below = page(embedding, name, 0.45);
            assert!(!says_low(&below) && says_no(&below), "{language}: a name below the floor: {below}");
        }
    }
}

/// Through the real handler on the fitted stack, a typescript prose first
/// page keeps the floor (0.53) in both directions.
///
/// *Control:* `prose_low_similarity` calls `refuses` instead of
/// `shipped_refuses`.
#[test]
fn nl_verdict_handle_keeps_the_floor_for_typescript_prose() {
    let dir = tempfile::tempdir().unwrap();
    let prose = "parses the config file";
    let fitted_refusing = pipeline(dir.path(), Some(reranker(None, -50.0)));
    let fitted_keeping = pipeline(dir.path(), Some(reranker(None, 50.0)));
    let page = |embedding: &Arc<EmbeddingPipeline>, top: f64| {
        body(&call(&store_for(prose, &rows(top, "typescript")), embedding, prose, Some(10), None))
    };

    assert!(!says_low(&page(&fitted_refusing, 0.70)), "the model would refuse above the floor");
    assert!(says_low(&page(&fitted_keeping, 0.45)), "the model would keep below the floor");
}
