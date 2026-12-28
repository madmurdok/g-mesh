use std::path::PathBuf;

use super::*;
use crate::plugin_manifest::discover;
use crate::test_plugin;

/// A router over `languages`, each installed as a fake plugin claiming one
/// extension named after it (`python` -> `.python-src`). Returns the project
/// root and the plugin root with it: dropping them deletes the fixtures.
fn router_over(languages: &[&str]) -> (tempfile::TempDir, tempfile::TempDir, LanguageRouter) {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let plugins = tempfile::tempdir().expect("failed to create a plugin root");
    for language in languages {
        let extension = format!(".{language}-src");
        test_plugin::install(plugins.path(), language, &[extension.as_str()]);
    }
    let discovered = discover(&[plugins.path().to_path_buf()]).expect("the fixtures must discover cleanly");
    let router = LanguageRouter::new(project.path(), discovered);
    (project, plugins, router)
}

/// A router over one fake language installed with `[plugin.workspace]
/// watch_files`/`exclude_dirs` ([`test_plugin::install_with_workspace`]).
fn router_over_workspace(
    language: &str,
    extension: &str,
    watch_files: &[&str],
    exclude_dirs: &[&str],
) -> (tempfile::TempDir, tempfile::TempDir, PathBuf, LanguageRouter) {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let plugins = tempfile::tempdir().expect("failed to create a plugin root");
    let dir = test_plugin::install_with_workspace(
        plugins.path(),
        language,
        &[extension],
        watch_files,
        exclude_dirs,
    );
    let discovered = discover(&[plugins.path().to_path_buf()]).expect("the fixture must discover cleanly");
    let router = LanguageRouter::new(project.path(), discovered);
    (project, plugins, dir, router)
}

#[test]
fn routing_resolves_an_extension_to_its_language_and_ignores_case() {
    let (_project, _plugins, router) = router_over(&["python"]);

    assert_eq!(router.language_for("src/app.python-src"), Some("python"));
    assert_eq!(router.language_for("src/App.PYTHON-SRC"), Some("python"));
    assert_eq!(router.language_for("README.md"), None);
    assert_eq!(router.language_for("Makefile"), None);
}

/// Built from `PluginManifest` literals: the stub manifests of
/// [`router_over`] never set `[plugin.workspace] entry_points`, the field
/// this method surfaces.
#[test]
fn entry_points_unions_every_discovered_manifests_own_list_deduplicated() {
    use crate::plugin_manifest::{Capabilities, PluginManifest, WorkspaceConfig};

    let manifest = |language: &str, entry_points: &[&str]| PluginManifest {
        language: language.to_string(),
        protocol_version: 1,
        plugin_version: "0.0.0".to_string(),
        command: PathBuf::from("true"),
        args: Vec::new(),
        extensions: Vec::new(),
        fingerprint_ignore: Vec::new(),
        manifest_dir: PathBuf::from("/dev/null"),
        capabilities: Capabilities::default(),
        workspace: WorkspaceConfig {
            entry_points: entry_points.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        },
        non_symbol_queries: Default::default(),
        symbol_query_prefixes: Default::default(),
        reexports: Default::default(),
    };

    let mut discovered = DiscoveredPlugins::default();
    discovered.manifests.insert("typescript".to_string(), manifest("typescript", &["index"]));
    // Declares the same literal as "typescript" above, on purpose - the
    // half of this test that proves dedup, not just union.
    discovered.manifests.insert("also_index".to_string(), manifest("also_index", &["index"]));
    discovered.manifests.insert("rust".to_string(), manifest("rust", &["mod.rs", "main.rs", "lib.rs"]));

    let project = tempfile::tempdir().expect("failed to create a project root");
    let router = LanguageRouter::new(project.path(), discovered);

    assert_eq!(
        router.entry_points(),
        vec!["index".to_string(), "lib.rs".to_string(), "main.rs".to_string(), "mod.rs".to_string()],
        "sorted, deduplicated union of every discovered manifest's own entry_points"
    );
}

#[test]
fn file_name_of_returns_the_final_path_segment() {
    assert_eq!(file_name_of("go.mod"), "go.mod");
    assert_eq!(file_name_of("a/b/go.mod"), "go.mod");
    assert_eq!(file_name_of(""), "");
}

#[test]
fn under_excluded_dir_matches_a_whole_segment_at_any_depth_never_a_prefix() {
    let excluded = vec!["vendor".to_string()];

    assert!(under_excluded_dir("vendor/build.alpha", &excluded), "a leading segment must match");
    assert!(
        under_excluded_dir("pkg/vendor/deep/build.alpha", &excluded),
        "a segment at any depth must match, not only a leading one"
    );
    assert!(
        !under_excluded_dir("vendored-tools/build.alpha", &excluded),
        "a segment that merely starts with the excluded name is not a match - \
         no prefix matching"
    );
    assert!(
        !under_excluded_dir("build.alpha", &excluded),
        "the file name itself is never checked as a directory segment"
    );
    assert!(
        !under_excluded_dir("src/vendor.go", &excluded),
        "the excluded name appearing only in the file name, not as a directory, is not a match"
    );
}

#[test]
fn under_excluded_dir_is_false_with_no_exclude_dirs_configured() {
    assert!(!under_excluded_dir("vendor/build.alpha", &[]));
}

#[test]
fn workspace_language_matches_an_exact_watched_file_name_in_any_directory() {
    let (_project, _plugins, _dir, router) = router_over_workspace("alpha", ".alpha-src", &["go.mod"], &[]);

    assert_eq!(router.workspace_language_matches("go.mod"), vec!["alpha".to_string()]);
    assert_eq!(
        router.workspace_language_matches("nested/dir/go.mod"),
        vec!["alpha".to_string()],
        "watch_files matches by file name alone, any directory"
    );
    assert!(router.workspace_language_matches("go.sum").is_empty(), "a different file name must not match");
}

/// This task's own glob-matching acceptance criterion (e.g. `*.csproj`
/// from the architecture doc's paper stress test), reproduced with a
/// fixture extension so it exercises the exact same `Glob` compilation
/// path a real `*.csproj` pattern would.
#[test]
fn workspace_language_matches_a_glob_pattern() {
    let (_project, _plugins, _dir, router) = router_over_workspace("csharp", ".cs-src", &["*.csproj"], &[]);

    assert_eq!(router.workspace_language_matches("MyProject.csproj"), vec!["csharp".to_string()]);
    assert_eq!(router.workspace_language_matches("src/nested/Other.csproj"), vec!["csharp".to_string()]);
    assert!(
        router.workspace_language_matches("MyProject.sln").is_empty(),
        "a name the glob does not match must not match"
    );
}

#[test]
fn workspace_language_matches_excludes_a_path_under_the_manifests_own_exclude_dirs() {
    let (_project, _plugins, _dir, router) =
        router_over_workspace("alpha", ".alpha-src", &["go.mod"], &["vendor"]);

    assert_eq!(
        router.workspace_language_matches("go.mod"),
        vec!["alpha".to_string()],
        "an ordinary path is still routed"
    );
    assert!(
        router.workspace_language_matches("vendor/go.mod").is_empty(),
        "a go.mod-like file under an excluded directory must not be routed at all"
    );
}

/// A manifest whose `watch_files` is empty (the bundled TS plugin's, for
/// one) never matches anything, so such a plugin never reaches the
/// workspace-routing path.
#[test]
fn a_manifest_with_no_watch_files_never_matches_the_workspace_routing() {
    let (_project, _plugins, router) = router_over(&["python"]);

    assert!(router.workspace_language_matches("go.mod").is_empty());
    assert!(router.workspace_language_matches("anything").is_empty());
}

// ---------------------------------------------------------------------
// The router answers from discovery alone: no registry, index or plugin
// process.
// ---------------------------------------------------------------------

/// `(language, extensions, watch_files, exclude_dirs)`.
type Claim<'a> = (&'a str, &'a [&'a str], &'a [&'a str], &'a [&'a str]);

/// A router over plugins given as [`Claim`]s. The project root is canonicalized, as the registry
/// passes it.
fn router_claiming(plugins: &[Claim]) -> (tempfile::TempDir, tempfile::TempDir, LanguageRouter) {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let root = tempfile::tempdir().expect("failed to create a plugin root");
    for (language, extensions, watch_files, exclude_dirs) in plugins {
        test_plugin::install_with_workspace(root.path(), language, extensions, watch_files, exclude_dirs);
    }
    let discovered = discover(&[root.path().to_path_buf()]).expect("the fixtures must discover cleanly");
    let canonical = std::fs::canonicalize(project.path()).expect("failed to canonicalize the project root");
    let router = LanguageRouter::new(&canonical, discovered);
    (project, root, router)
}

fn stored(languages: &[&str]) -> Vec<String> {
    languages.iter().map(|language| language.to_string()).collect()
}

/// Two languages: `alpha` watches `go.mod` and excludes `vendor`; `beta`
/// watches nothing.
fn alpha_and_beta() -> (tempfile::TempDir, tempfile::TempDir, LanguageRouter) {
    router_claiming(&[
        ("alpha", &[".alpha-src"], &["go.mod"], &["vendor"]),
        ("beta", &[".beta-src"], &[], &["third_party"]),
    ])
}

/// A stored language is dropped for a path under that manifest's own
/// `exclude_dirs`, and kept for the same language elsewhere.
///
/// Control: drop the `under_excluded_dir` test in `watch_languages`.
#[test]
fn watch_languages_drops_a_stored_language_under_its_own_exclude_dirs() {
    let (_project, _plugins, router) = alpha_and_beta();

    assert!(router.watch_languages("third_party/notes.txt", stored(&["beta"]), |_| false).is_empty());
    assert_eq!(router.watch_languages("docs/notes.txt", stored(&["beta"]), |_| false), stored(&["beta"]));
}

/// A stored language is dropped when the path is a file of its own
/// extension; another language's stored row for that path stays.
///
/// Control: drop the `language_for(..) == Some(language)` test in
/// `watch_languages`.
#[test]
fn watch_languages_drops_a_stored_language_for_a_file_of_its_own_extension() {
    let (_project, _plugins, router) = alpha_and_beta();

    assert_eq!(router.watch_languages("src/a.beta-src", stored(&["beta"]), |_| false), Vec::<String>::new());
    assert_eq!(router.watch_languages("src/a.beta-src", stored(&["alpha"]), |_| false), stored(&["alpha"]));
}

/// A stored language with no discovered manifest is dropped.
///
/// Control: replace the manifest lookup's `continue` with a push of
/// `language`.
#[test]
fn watch_languages_drops_a_stored_language_with_no_manifest() {
    let (_project, _plugins, router) = alpha_and_beta();

    assert_eq!(
        router.watch_languages("docs/a.txt", stored(&["ghost", "beta"]), |_| false),
        stored(&["beta"])
    );
}

/// A stored language the closure reports failed is dropped; the closure
/// sees the language name.
///
/// Control: drop `is_failed(&language)` from the filter in `watch_languages`.
#[test]
fn watch_languages_drops_a_stored_language_the_closure_calls_failed() {
    let (_project, _plugins, router) = alpha_and_beta();

    let result =
        router.watch_languages("docs/a.txt", stored(&["alpha", "beta"]), |language| language == "beta");
    assert_eq!(result, stored(&["alpha"]));
    assert!(router.watch_languages("docs/a.txt", stored(&["beta"]), |_| true).is_empty());
}

/// Static (`watch_files`) and stored languages merge sorted, and a language
/// present in both appears once.
///
/// Control: drop `languages.dedup()` (alpha repeats) or
/// `languages.sort()` (the stored `beta` precedes alpha) in `watch_languages`.
#[test]
fn watch_languages_merges_static_and_stored_sorted_without_repeats() {
    let (_project, _plugins, router) = alpha_and_beta();

    let result = router.watch_languages("go.mod", stored(&["beta", "alpha"]), |_| false);
    assert_eq!(result, stored(&["alpha", "beta"]));
}

/// With no claiming manifest, a catalogued language's file is `Absent`;
/// an unknown or extensionless path has no reason.
///
/// Control: return `None` from `coverage`'s catalogue arm.
#[test]
fn coverage_reports_a_catalogued_language_without_a_plugin_as_absent() {
    let (_project, _plugins, router) = router_claiming(&[("rust", &[".rs"], &[], &[])]);

    match router.coverage("tools/gen.py", |_| false) {
        Some(PathCoverage::Absent(entry)) => assert_eq!(entry.language, "python"),
        other => panic!("expected Absent(python), got {other:?}"),
    }
    assert_eq!(router.coverage("Makefile", |_| false), None);
    assert_eq!(router.coverage("src/lib.zig", |_| false), None);
}

/// A claimed path is `Failed` only while the closure says its language is
/// failed.
///
/// Control: make `coverage` ignore `is_failed` (always `None`, or always
/// `Failed`).
#[test]
fn coverage_reports_a_claimed_path_failed_only_by_the_closure() {
    let (_project, _plugins, router) = router_claiming(&[("rust", &[".rs"], &[], &[])]);

    assert_eq!(
        router.coverage("src/lib.rs", |language| language == "rust"),
        Some(PathCoverage::Failed("rust".to_string()))
    );
    assert_eq!(router.coverage("src/lib.rs", |_| false), None);
    assert_eq!(router.coverage("src/lib.rs", |language| language == "python"), None);
}

/// A claimed path under its language's `exclude_dirs` has no reason even
/// when the language is failed.
///
/// Control: in `coverage`, use `language_for` instead of `indexing_language`.
#[test]
fn coverage_gives_nothing_for_a_failed_languages_path_under_its_exclude_dirs() {
    let (_project, _plugins, router) = router_claiming(&[("rust", &[".rs"], &[], &["gen"])]);

    assert_eq!(router.coverage("gen/out.rs", |_| true), None);
    assert_eq!(router.coverage("src/out.rs", |_| true), Some(PathCoverage::Failed("rust".to_string())));
}

/// A path that reaches an excluded directory through a symlink is judged
/// by where it lands.
///
/// Control: in `indexing_language`, pass `None` instead of `real`.
#[cfg(unix)]
#[test]
fn indexing_language_resolves_a_symlink_to_its_real_path() {
    let (project, _plugins, router) = router_claiming(&[("alpha", &[".alpha-src"], &[], &["build"])]);
    let root = std::fs::canonicalize(project.path()).unwrap();
    std::fs::create_dir_all(root.join("build")).unwrap();
    std::fs::create_dir_all(root.join("lib")).unwrap();
    std::fs::write(root.join("build/gen.alpha-src"), "").unwrap();
    std::fs::write(root.join("lib/real.alpha-src"), "").unwrap();
    std::os::unix::fs::symlink(root.join("build"), root.join("linked")).unwrap();

    assert_eq!(router.indexing_language("linked/gen.alpha-src"), None, "the link lands in `build`");
    assert_eq!(router.indexing_language("lib/real.alpha-src"), Some("alpha"));
    assert_eq!(
        router.indexing_language("missing/gone.alpha-src"),
        Some("alpha"),
        "a deleted file keeps its own spelling"
    );
}

/// The error text of a spawn lists the discovered languages sorted, and
/// says `none` for an empty discovery.
///
/// Control: drop the `is_empty` arm in `discovered_languages` (empty string)
/// or the `sort_unstable` (order follows the map).
#[test]
fn discovered_languages_is_sorted_and_none_when_empty() {
    let (_project, _plugins, router) = router_over(&[]);
    assert_eq!(router.discovered_languages(), "none");

    let (_project, _plugins, router) = router_over(&["python", "go", "rust"]);
    assert_eq!(router.discovered_languages(), "go, python, rust");
}
