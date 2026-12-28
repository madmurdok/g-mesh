//! The Rust plugin's own acceptance test: run through the real `g-mesh
//! plugins check`, the same way `plugins/sdk`'s own toy plugin proves the
//! SDK and `plugins/typescript` proves itself in core's CI.
//!
//! # Three configurations, because a semantic tier has three things to say
//!
//! Since GM-290 this plugin has a rust-analyzer tier, and the kit is run
//! against the same fixture and the same `conformance/expect.toml` in three
//! shapes:
//!
//! - [`semantic`] - the manifest this plugin ships, read from
//!   `plugins/rust/plugin.toml` rather than copied, so a run checks the
//!   configuration a user actually gets. All thirty-one expectations run and
//!   pass.
//! - [`structural_3_2_0`] - the manifest as 3.2.0 declared it:
//!   `semantic_pass = false`, no `[plugin.semantic]` at all. Core never sends
//!   a `semanticPass`, so this is the same plugin binary answering with its
//!   structural tier alone. Run two ways - with
//!   `--skip-semantic-expectations`, where every structural entry must pass
//!   ([`without_a_semantic_tier_the_structural_expectations_still_hold`]),
//!   and without it, where every semantic entry must **fail**
//!   ([`the_semantic_tier_is_what_closes_the_receiver_call_gap`]).
//! - [`missing_toolchain`] - `semantic_pass = true` with the server command
//!   pointed at a path that does not exist. Nothing is mocked: the plugin
//!   really does fail to resolve a server, and what is asserted is the
//!   degradation's exact shape.
//!
//! # Why the degradation arm does not assert expectations
//!
//! It cannot, and that is the kit's rule rather than a gap here. A plugin
//! with no engine reports its whole-project `semanticPass` **incomplete** -
//! deliberately, since that is what leaves `language_state.semanticPassAt`
//! unset and Rust's receiver gap listed - and the kit fails the session on
//! an incomplete *whole-project* pass: `watcher::apply` itself when the pass
//! names no unfinished files, and the kit's own session driver when it names
//! them and is recorded residual (GM-550; a daemon would ask those files
//! again on its next start, a kit session has none). Either way the kit then
//! skips the entire expectations section ("expectations need the fully
//! linked index a completed session leaves behind"). So the missing-toolchain
//! arm asserts the log line, the diff and the report; the *structural
//! results* are asserted by [`structural_3_2_0`], which is a stronger
//! statement anyway - it is the 3.2.0 manifest, unchanged, answering the
//! 3.2.0 expectations.
//!
//! One consequence worth stating plainly, because it is a real cost: with
//! `semantic_pass = true` and no rust-analyzer installed, `g-mesh plugins
//! check plugins/rust` reports FAIL on `session`. That is the kit telling the
//! truth about the environment rather than about the plugin, and
//! [`a_missing_rust_analyzer_is_reported_once_and_degrades_to_structural`]
//! pins it to exactly that one check so a second failure could never hide
//! behind it.
//!
//! # rust-analyzer is a test dependency of this crate
//!
//! [`semantic`]'s arm needs one, and when there is none these tests fail
//! naming `rustup component add rust-analyzer` rather than skipping. The
//! repository already treats Node and Go that way - `plugins/typescript` and
//! `plugins/go` are built and driven for real by `cargo test` - and the
//! kit's own doctrine is that a conformance check which passes because it did
//! not run is the failure this whole thing exists to remove. CI installs the
//! component for the same reason it installs those toolchains.

use std::path::{Path, PathBuf};

use g_mesh_plugin_sdk::testing::{CheckOutcome, PluginCheck, Verdict};

/// Every check `g-mesh plugins check` reports, in no particular order -
/// asserted as a set so a check dropping out of the report (this crate's
/// own regression, not a plugin defect) fails loudly rather than shrinking
/// the loop below silently.
const ALL_CHECKS: [&str; 17] = [
    "session",
    "shape",
    "stream-order",
    "same-file-rule",
    "id-stability.bulk-repeat",
    "id-stability.whitespace-edit",
    "id-stability.deletes-known",
    "id-stability.incremental-matches-bulk",
    "id-stability.declaration-edit-applies",
    "ownership.defines-exports-from-file",
    "ownership.language",
    "ownership.no-container",
    "ownership.diff-stays-in-file",
    "capabilities.semantic-pass-undeclared",
    "capabilities.semantic-engine-lazy",
    "capabilities.files-created-resolves",
    RESOLUTION_DELTA,
];

/// GM-509's check: run only for a manifest declaring `resolution_delta`,
/// which the kit's generated manifest never does, so it reports `SKIP` here.
const RESOLUTION_DELTA: &str = "capabilities.resolution-delta-version-bump";

/// The two capability checks are each other's alternative: exactly one
/// applies to a given manifest, and the other reports `Skip`. Which one runs
/// is the most compressed statement of what GM-290 changed - through 3.2.0
/// this plugin ran `semantic-pass-undeclared`, and it now runs
/// `semantic-engine-lazy`.
const CAPABILITY_CHECKS: [&str; 2] =
    ["capabilities.semantic-pass-undeclared", "capabilities.semantic-engine-lazy"];

/// Every check that must pass whatever the manifest declares.
/// GM-516's check: `PASS` only for a manifest declaring `files_created`
/// run with an `--expect` file naming a `[files_created]` pair, `SKIP`
/// otherwise.
const FILES_CREATED: &str = "capabilities.files-created-resolves";

fn always_pass() -> Vec<&'static str> {
    ALL_CHECKS
        .iter()
        .copied()
        .filter(|id| !CAPABILITY_CHECKS.contains(id) && *id != FILES_CREATED && *id != RESOLUTION_DELTA)
        .collect()
}

const EXPECT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/conformance/expect.toml");

/// How many entries `conformance/expect.toml` carries, and how many of them
/// are tagged `tier = "semantic"`. Asserted rather than assumed, so an entry
/// added without a decision about its tier fails here first.
// 22 since GM-385, which added `[[callers]] shapes::<Circle as Shape>::area` -
// the empty page an agent gets when it asks who calls an override whose call
// sites were all attributed to the trait. It is deliberately NOT semantic: the
// page is empty in both arms, which is the hazard that entry exists to record.
// Includes the struct-field and `Type::method` entries at the end of the
// file: four `[[definition]]`s (two of them partial paths the
// qualifiedName-suffix rung resolves), one `[[refusal]]` and two
// `[[references]]`, both structural, plus the getter-named-like-its-field pair: one `[[callers]]` for
// the method and one `[[references]]` for the field.
// 32 with GM-537's `[[implementations]] shapes::Loud::speak` (structural).
// 33 with `[[implementations]] sirens::Wail` (semantic).
// 38 with GM-630's five `shapes::Tone` variant entries (structural).
// 40 with GM-637's two `capitals::Keys` module-path caller entries (structural).
// 42 with the glob-reached `store::schema::set_facts` callers (semantic) and the
// fn-local `locals::Extractor` implementations (structural).
const EXPECTATIONS: usize = 42;
// 6 since GM-386: `[[references]] shapes::Shape` joined the five receiver/
// implementation entries, not because its rows need rust-analyzer - they do
// not - but because the `files` tally it now asserts counts edges, and two of
// the usages in shapes.rs are the semantic tier's. That fixture entry's own
// comment has the measurement and what arm 2 gives up for it.
// 7 with `[[references]] gaps::Ledger.all_unresolved`, whose
// `internals::peek` row is a field read only rust-analyzer resolves.
// 6 once `[[callers]] shapes::Square::perimeter` became structural: its
// receiver is a parameter of a written type.
// 5 once the `internals::peek` row of `[[references]]
// gaps::Ledger.all_unresolved` became structural for the same reason: the
// field is read through a parameter of a written type.
// 4 once `[[implementations]] shapes::Loud` became structural (GM-537): a
// trait clause reached through a glob is addressed through the module.
// 5 with `[[implementations]] sirens::Wail`: an impl a `macro_rules!` of
// `alpha` writes in `beta`, which only rust-analyzer's sweep finds.
// 4 once `[[references]] shapes::Shape` lost its tag (GM-596): the semantic
// tier no longer records an implementor a structural `SUPERTYPE_OF` already
// states, so its `files` tally is the same in both arms.
// 5 with `[[callers]] store::schema::set_facts`: two of its callers reach it
// through a glob import, which only rust-analyzer resolves.
const SEMANTIC_EXPECTATIONS: usize = 5;

/// GM-380: the tripwire above only works if tripping it says what to do.
///
/// [`EXPECTATIONS`] is deliberately hand-written - the doc above says why: an
/// entry added without a decision about its tier has to fail somewhere, and
/// this is where. What it did not do is *explain itself*. GM-371 added the
/// `[[refusal]]` entry to `expect.toml` without bumping it, and the three
/// tests that read it failed with `left: 22`, `right: 21`: a number
/// naming neither the file, nor the constant, nor the decision its author was
/// supposed to make. The suite then sat red on `release-3.9.0` for
/// a day, and the reason is worth naming exactly, because the obvious version
/// of it is wrong: CI *does* cover this crate - `.github/workflows/ci.yml`
/// runs `cargo nextest run --workspace` - but the batch was never pushed, so
/// CI never saw it. What ran instead was the local routine
/// (`scripts/check.sh`, `cargo test -p g-mesh --lib`, `--test plugin_check`,
/// `g-mesh plugins check`), and every one of those is scoped to core or to
/// the kit. The missing local command is `cargo nextest run --workspace`, or
/// `cargo test --workspace` without nextest installed.
///
/// So this test makes the same comparison first and states the whole of it.
/// Both constants stay hand-written; only the diagnosis is derived.
#[test]
fn the_expectation_constants_describe_the_file_they_count() {
    let (entries, semantic) = count_expectations();
    assert_eq!(
        entries, EXPECTATIONS,
        "conformance/expect.toml carries {entries} entries but EXPECTATIONS says \
         {EXPECTATIONS}. Adding an entry is meant to land here: decide whether it needs the \
         semantic tier (`tier = \"semantic\"`), then set EXPECTATIONS = {entries} and \
         SEMANTIC_EXPECTATIONS to match. Until they agree, the run tests below compare \
         `judged.len()` against EXPECTATIONS + 1 and fail with a bare pair of numbers."
    );
    assert_eq!(
        semantic, SEMANTIC_EXPECTATIONS,
        "conformance/expect.toml tags {semantic} entries `tier = \"semantic\"` but \
         SEMANTIC_EXPECTATIONS says {SEMANTIC_EXPECTATIONS} - set it to {semantic}."
    );
}

/// `(entries, entries tagged `tier = "semantic"`)` in [`EXPECT`], by parsing
/// rather than by grepping. The distinction is not pedantry: `tier =
/// "semantic"` appears in that file's *comments* too, so counting lines
/// answers more than the file declares.
fn count_expectations() -> (usize, usize) {
    let text = std::fs::read_to_string(EXPECT).expect("conformance/expect.toml is readable");
    let parsed: toml::Value = toml::from_str(&text).expect("conformance/expect.toml parses");
    let mut total = 0;
    let mut semantic = 0;
    for value in parsed.as_table().expect("expect.toml is a table").values() {
        let Some(entries) = value.as_array() else { continue };
        for entry in entries {
            total += 1;
            if entry.get("tier").and_then(toml::Value::as_str) == Some("semantic") {
                semantic += 1;
            }
        }
    }
    (total, semantic)
}

/// The manifest this plugin ships, read rather than restated, so these tests
/// check the configuration a user gets - the server command, the
/// `implementation_kinds` the sweep depends on, the `initializationOptions`
/// that keep rust-analyzer from writing a `target/` into the fixture.
fn base() -> PluginCheck {
    PluginCheck::from_manifest(
        concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml"),
        env!("CARGO_BIN_EXE_g-mesh-plugin-rust"),
        concat!(env!("CARGO_MANIFEST_DIR"), "/conformance/project"),
    )
}

/// The shipped configuration, with a real rust-analyzer.
fn semantic() -> PluginCheck {
    base().semantic_command(rust_analyzer())
}

/// The manifest as 3.2.0 declared it: no semantic tier, so core never asks
/// for one and the structural tier answers alone.
fn structural_3_2_0() -> PluginCheck {
    base().semantic_pass(false).receiver_calls("unresolved", "unresolved").without_semantic_section()
}

/// The shipped configuration on a machine with no rust-analyzer.
fn missing_toolchain() -> PluginCheck {
    let nowhere = Path::new(env!("CARGO_MANIFEST_DIR")).join("conformance/there-is-no-rust-analyzer-here");
    base().semantic_command(nowhere)
}

/// The rust-analyzer these tests need, resolved the way the plugin itself
/// resolves it - `PATH` first, then `rustup which`, each proved by
/// `--version` rather than by existing.
///
/// Deliberately not a `None` that turns into a skip: see this file's module
/// doc.
fn rust_analyzer() -> PathBuf {
    let probe = |command: &str| -> Option<PathBuf> {
        std::process::Command::new(command)
            .arg("--version")
            .output()
            .is_ok_and(|output| output.status.success())
            .then(|| PathBuf::from(command))
    };
    if let Some(found) = probe("rust-analyzer") {
        return found;
    }
    let from_rustup = std::process::Command::new("rustup")
        .args(["which", "rust-analyzer"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|path| !path.is_empty());
    if let Some(path) = from_rustup.as_deref().and_then(probe) {
        return path;
    }
    panic!(
        "these tests drive a real rust-analyzer and there is none that works: `rust-analyzer \
         --version` failed and `rustup which rust-analyzer` gave {from_rustup:?}. Install it with \
         `rustup component add rust-analyzer`. Note that ~/.cargo/bin/rust-analyzer may exist and \
         still not be a server - it is a rustup proxy for a component that may not be installed."
    )
}

/// Every `expectations.*` verdict the report carries, by check id.
fn expectation_verdicts(outcome: &CheckOutcome) -> Vec<(&str, Verdict)> {
    outcome
        .outcomes
        .iter()
        .filter(|(id, _)| id.starts_with("expectations."))
        .map(|(id, verdict)| (id.as_str(), *verdict))
        .collect()
}

fn verdicts_of(judged: &[(&str, Verdict)], want: Verdict) -> usize {
    judged.iter().filter(|(_, verdict)| *verdict == want).count()
}

/// The whole report, for every configuration: the same fifteen checks, with
/// exactly one capability check skipping, and it must be the one that matches
/// the manifest.
fn assert_report_shape(
    outcome: &CheckOutcome,
    applicable: &str,
    not_applicable: &str,
    files_created: Verdict,
) {
    let mut reported: Vec<&str> = outcome.outcomes.keys().map(String::as_str).collect();
    reported.retain(|id| !id.starts_with("expectations."));
    reported.sort_unstable();
    let mut expected = ALL_CHECKS.to_vec();
    expected.sort_unstable();
    assert_eq!(reported, expected, "the report must carry every check exactly once:\n{}", outcome.stdout);

    for id in always_pass() {
        assert_eq!(outcome.verdict(id), Some(Verdict::Pass), "{id} did not pass:\n{}", outcome.stdout);
    }
    assert_eq!(
        outcome.verdict(applicable),
        Some(Verdict::Pass),
        "{applicable} applies to this manifest and must pass:\n{}",
        outcome.stdout
    );
    assert_eq!(
        outcome.verdict(not_applicable),
        Some(Verdict::Skip),
        "{not_applicable} does not apply to this manifest:\n{}",
        outcome.stdout
    );
    assert_eq!(
        outcome.verdict(FILES_CREATED),
        Some(files_created),
        "{FILES_CREATED} must be {files_created:?} for this configuration:\n{}",
        outcome.stdout
    );
}

/// The acceptance criteria, as assertions against the linked index: see
/// `conformance/expect.toml`, which says what each one proves.
#[test]
fn the_linked_index_answers_the_acceptance_criteria() {
    let outcome = semantic().expect(EXPECT).run().expect("the conformance kit could not be run");
    outcome.assert_conformant();
    assert_report_shape(
        &outcome,
        "capabilities.semantic-engine-lazy",
        "capabilities.semantic-pass-undeclared",
        Verdict::Skip,
    );

    // `assert_conformant` fails on a FAIL and says nothing about a SKIP, and
    // the whole expectations section is skipped when the session did not
    // reach a state worth judging. So each entry is asserted to have been
    // *judged*: `expectations.file` (the file parsed at all) plus every entry
    // `conformance/expect.toml` carries, each reported under its own
    // `expectations.<kind>[<index>]` id.
    let judged = expectation_verdicts(&outcome);
    assert_eq!(judged.len(), EXPECTATIONS + 1, "every expectation must be reported:\n{}", outcome.stdout);
    for (id, verdict) in judged {
        assert_eq!(verdict, Verdict::Pass, "{id} was not judged and passed:\n{}", outcome.stdout);
    }
}

/// Each case of `conformance/cases/` (its own `project/` and `expect.toml`)
/// answers every entry of its file under [`structural_3_2_0`]: no semantic
/// pass runs, so every resolved row is the structural tier's and core's
/// linker's, which rust-analyzer could not repair. A case is a small
/// project of its own where its shape would clash with the main fixture's
/// names.
#[test]
fn every_case_answers_its_own_expectations_structurally() {
    structural_3_2_0()
        .manifest_extra(query_tables())
        .assert_cases_pass(concat!(env!("CARGO_MANIFEST_DIR"), "/conformance/cases"));
}

/// `plugin.toml`'s query and linking tables, which [`PluginCheck::from_manifest`]
/// does not write (`reexports` changes what the linker binds), re-serialized
/// from the shipped file.
fn query_tables() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml");
    let text = std::fs::read_to_string(path).expect("plugin.toml is readable");
    let shipped =
        g_mesh_manifest::parse(&text).expect("plugin.toml parses").plugin.expect("plugin.toml has [plugin]");
    let mut plugin = toml::map::Map::new();
    for (table, value) in [
        ("non_symbol_queries", shipped.non_symbol_queries),
        ("symbol_query_prefixes", shipped.symbol_query_prefixes),
        ("reexports", shipped.reexports),
    ] {
        if let Some(value) = value {
            plugin.insert(table.to_string(), value);
        }
    }
    assert!(plugin.contains_key("reexports"), "plugin.toml has no [plugin.reexports]");
    let mut root = toml::map::Map::new();
    root.insert("plugin".to_string(), toml::Value::Table(plugin));
    toml::to_string(&toml::Value::Table(root)).expect("the tables re-serialize")
}

/// Without a semantic tier the structural results are the 3.2.0 results:
/// every entry `expect.toml` leaves untagged still passes, and the four
/// semantic ones report `Skip` rather than being quietly dropped.
///
/// The manifest here is 3.2.0's own - `semantic_pass = false`, no
/// `[plugin.semantic]` - so this is the plugin binary at this commit
/// answering the release before it, with its structural tier alone. It needs
/// no toolchain and cannot be affected by one being present.
#[test]
fn without_a_semantic_tier_the_structural_expectations_still_hold() {
    let outcome = structural_3_2_0()
        .expect(EXPECT)
        .skip_semantic_expectations(true)
        .run()
        .expect("the conformance kit could not be run");
    outcome.assert_conformant();
    assert_report_shape(
        &outcome,
        "capabilities.semantic-pass-undeclared",
        "capabilities.semantic-engine-lazy",
        Verdict::Skip,
    );

    let judged = expectation_verdicts(&outcome);
    assert_eq!(
        judged.len(),
        EXPECTATIONS + 1,
        "every expectation must still be reported:\n{}",
        outcome.stdout
    );
    assert_eq!(
        verdicts_of(&judged, Verdict::Skip),
        SEMANTIC_EXPECTATIONS,
        "exactly the semantic entries skip:\n{}",
        outcome.stdout
    );
    assert_eq!(
        verdicts_of(&judged, Verdict::Pass),
        EXPECTATIONS + 1 - SEMANTIC_EXPECTATIONS,
        "the file plus every structural entry passes:\n{}",
        outcome.stdout
    );
    assert_eq!(verdicts_of(&judged, Verdict::Fail), 0, "nothing may fail:\n{}", outcome.stdout);
}

/// The discrimination: the entries this file calls semantic really do need
/// the semantic tier.
///
/// Same expectation file, same fixture, same structural-only manifest - and
/// no `--skip-semantic-expectations`, so every `tier = "semantic"` entry is
/// evaluated against a purely structural index and must **fail**. A suite
/// where this passed would be one whose semantic expectations were being
/// answered by something else, and the whole of GM-290 would be unmeasured.
#[test]
fn the_semantic_tier_is_what_closes_the_receiver_call_gap() {
    let outcome = structural_3_2_0().expect(EXPECT).run().expect("the conformance kit could not be run");

    let judged = expectation_verdicts(&outcome);
    assert_eq!(judged.len(), EXPECTATIONS + 1, "every expectation must be judged:\n{}", outcome.stdout);
    assert_eq!(
        verdicts_of(&judged, Verdict::Fail),
        SEMANTIC_EXPECTATIONS,
        "every semantic entry must fail without the tier, and only those:\n{}",
        outcome.stdout
    );
    assert!(!outcome.success, "and the run as a whole must fail:\n{}", outcome.stdout);

    // Named, not only counted - and named by the row each entry is *missing*
    // rather than by the entry's own index, which is what the report prints
    // and what a later edit to the file would renumber. Each of these rows is
    // exactly what the semantic tier contributes to its entry:
    //
    //   - the receiver call on a variable whose method is a trait impl's
    //     (`square.area()` in `total`), which the structural tier addresses
    //     as `Square::area` and so cannot find;
    //   - the implementation in another crate that only the sweep finds
    //     (`Siren`, whose `impl Wail` a macro of `alpha` writes in `beta`).
    for row in [
        "missing (expected, not found): crates/alpha/src/shapes.rs:shapes::total",
        "missing (expected, not found): crates/beta/src/alarm.rs:alarm::Siren",
    ] {
        assert!(outcome.stdout.contains(row), "the report must say `{row}`:\n{}", outcome.stdout);
    }
}

/// A missing server degrades to structural and says so **once**, with an
/// empty diff and no hang.
///
/// Each half of that promise, checked against the plugin's own stderr as the
/// kit passed it through: one report, an actionable one, and no second report
/// however many passes the session drives (it sends a whole-project
/// `semanticPass` and then a `fileChanged` through the semantic gate). The
/// absence of a hang is checked by the run finishing at all - the kit's own
/// timeouts are what would otherwise have caught it.
///
/// One check fails, and only one: see this file's module doc on why an
/// incomplete whole-project pass is a session failure and why that is the
/// honest report.
#[test]
fn a_missing_rust_analyzer_is_reported_once_and_degrades_to_structural() {
    let outcome = missing_toolchain().run().expect("the conformance kit could not be run");

    assert_eq!(
        outcome.failures(),
        vec!["session"],
        "exactly one check may fail, and only because the pass could not complete:\n{}",
        outcome.stdout
    );
    for id in always_pass().into_iter().filter(|id| *id != "session") {
        assert_eq!(outcome.verdict(id), Some(Verdict::Pass), "{id} did not pass:\n{}", outcome.stdout);
    }
    // The engine was never started, so the lazy check still has its evidence:
    // a degraded plugin must still be a well-behaved one.
    assert_eq!(
        outcome.verdict("capabilities.semantic-engine-lazy"),
        Some(Verdict::Pass),
        "{}",
        outcome.stdout
    );

    let reports: Vec<&str> = outcome
        .stderr
        .lines()
        .filter(|line| line.contains("the semantic engine could not be started"))
        .collect();
    assert_eq!(reports.len(), 1, "exactly one report, not one per pass:\n{}", outcome.stderr);
    let report = reports[0];
    assert!(report.contains("no usable rust-analyzer"), "{report}");
    assert!(report.contains("rustup component add rust-analyzer"), "the remedy is named: {report}");
    assert!(
        report.contains("structurally until a language server is installed"),
        "and the consequence: {report}"
    );

    // An empty diff, not a partial one: the pass upserted nothing at all.
    assert!(
        outcome.stdout.contains("semanticPass: +0 / -0 node(s), +0 / -0 edge(s)"),
        "the pass answered an empty diff:\n{}",
        outcome.stdout
    );
}
