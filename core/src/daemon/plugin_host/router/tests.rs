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
