//! The GDScript plugin's own acceptance test: the real plugin binary, run
//! through `g-mesh plugins check` against `conformance/project`, with the
//! post-linking assertions of `conformance/expect.toml` (the four acceptance
//! criteria: definitions, callers and references across files, and what a
//! script depends on).
//!
//! The plugin has no semantic tier and spawns no external tool, so there is
//! one configuration: the manifest the plugin ships, read from
//! `plugins/gdscript/plugin.toml`.

use std::collections::BTreeSet;

use g_mesh_plugin_sdk::testing::{PluginCheck, Verdict};

const EXPECT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/conformance/expect.toml");

fn check() -> PluginCheck {
    PluginCheck::from_manifest(
        concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml"),
        env!("CARGO_BIN_EXE_g-mesh-plugin-gdscript"),
        concat!(env!("CARGO_MANIFEST_DIR"), "/conformance/project"),
    )
    .expect(EXPECT)
}

/// The entries of `expect.toml`, by category.
fn entries() -> Vec<(String, usize)> {
    let text = std::fs::read_to_string(EXPECT).expect("conformance/expect.toml is readable");
    let parsed: toml::Value = toml::from_str(&text).expect("conformance/expect.toml parses");
    parsed
        .as_table()
        .expect("expect.toml is a table")
        .iter()
        .filter_map(|(name, value)| value.as_array().map(|entries| (name.clone(), entries.len())))
        .collect()
}

#[test]
fn the_expectation_file_covers_every_query_the_acceptance_criteria_name() {
    let categories: BTreeSet<String> = entries().into_iter().map(|(name, _)| name).collect();
    for needed in ["callers", "references", "definition", "imports", "importers", "implementations"] {
        assert!(categories.contains(needed), "expect.toml has no [[{needed}]] entry: {categories:?}");
    }
}

#[test]
fn the_plugin_passes_the_conformance_kit_and_every_expectation() {
    let outcome = check().run().expect("the conformance kit could not be run");
    assert!(outcome.success, "{}", outcome.stdout);
    let failures = outcome.failures();
    assert!(failures.is_empty(), "{failures:?}\n{}", outcome.stdout);

    let judged: Vec<(&str, Verdict)> = outcome
        .outcomes
        .iter()
        .filter(|(id, _)| id.starts_with("expectations."))
        .map(|(id, verdict)| (id.as_str(), *verdict))
        .collect();
    // Every entry, and `expectations.file`, the parse of the file itself.
    let wanted: usize = entries().iter().map(|(_, count)| count).sum::<usize>() + 1;
    assert_eq!(judged.len(), wanted, "every entry is judged: {judged:?}");
    assert!(judged.iter().all(|(_, verdict)| *verdict == Verdict::Pass), "{judged:?}\n{}", outcome.stdout);
}
