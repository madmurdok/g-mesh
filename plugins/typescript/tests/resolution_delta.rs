//! What a TypeScript config save changes for resolution: the plugin's
//! `resolution_facts`/`resolution_delta` over a project before and after an
//! edit, the importers that delta selects, and the `specifier` every
//! `IMPORTS` edge carries for core to match it against.
//!
//! Design: `docs/architecture/gm-509-selective-config-reindex.md`,
//! sections 3.3 and 3.6. Selection is evaluated here with the wire's own
//! `PathScope::contains` and `Matcher::matches`, the predicates core applies.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use g_mesh_plugin_sdk::wire::{
    EdgeKind, ImportMatch, ImportSelector, Matcher, PathScope, ResolutionDelta, TargetScopeKind,
};
use g_mesh_plugin_sdk::{Extractor, RelPath};
use g_mesh_plugin_typescript::extractor::TypeScriptExtractor;
use g_mesh_plugin_typescript::project::facts::TsFacts;
use g_mesh_plugin_typescript::project::resolve::{
    addresses_resolving_to, candidates_shadowed_by, climbing_target_prefixes, fallbacks_shadowed_by, resolve,
};
use g_mesh_plugin_typescript::project::TsProject;

static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(files: &[(&str, &str)]) -> Self {
        let id = NEXT_FIXTURE.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("g-mesh-ts-resolution-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let fixture = Self { root };
        for (path, contents) in files {
            fixture.write(path, contents.as_bytes());
        }
        fixture
    }

    fn write(&self, path: &str, contents: &[u8]) {
        let full = self.root.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, contents).unwrap();
    }

    fn remove(&self, path: &str) {
        fs::remove_file(self.root.join(path)).unwrap();
    }

    fn load(&self) -> TsProject {
        TypeScriptExtractor.load_project(&self.root).expect("load never fails on a project tree")
    }

    /// The facts of the project as it is on disk now.
    fn facts(&self) -> String {
        TypeScriptExtractor.resolution_facts(&self.load()).expect("the TS plugin always has facts")
    }

    /// The delta from `previous` to the project as it is on disk now.
    fn delta(&self, previous: &str) -> ResolutionDelta {
        TypeScriptExtractor.resolution_delta(previous, &self.load())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Whether `delta` selects the importer `importer` of `specifier`, by its
/// specifier selectors and file scopes.
fn selects(delta: &ResolutionDelta, importer: &str, specifier: &str) -> bool {
    match delta {
        ResolutionDelta::Unchanged | ResolutionDelta::Unknown { .. } => false,
        ResolutionDelta::Affected { files, imports } => {
            files.iter().any(|scope| scope.contains(importer)) || imports.iter().any(|selector| {
                selector.importers.contains(importer)
                    && matches!(&selector.by, ImportMatch::Specifier(matcher) if matcher.matches(specifier))
            })
        }
    }
}

/// The `(importer, specifier)` pairs of `importers` that `delta` selects.
fn selected<'a>(delta: &ResolutionDelta, importers: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    importers.iter().copied().filter(|(importer, specifier)| selects(delta, importer, specifier)).collect()
}

fn specifier_matchers(delta: &ResolutionDelta) -> Vec<(PathScope, Matcher)> {
    let ResolutionDelta::Affected { imports, .. } = delta else { return Vec::new() };
    imports
        .iter()
        .filter_map(|selector| match &selector.by {
            ImportMatch::Specifier(matcher) => Some((selector.importers.clone(), matcher.clone())),
            ImportMatch::Target { .. } => None,
        })
        .collect()
}

const WORKSPACE: &[(&str, &str)] = &[
    ("package.json", r#"{"name":"root","version":"1.0.0","workspaces":["packages/*"]}"#),
    (
        "packages/math/package.json",
        r#"{"name":"@acme/math","version":"1.0.0","main":"src/index.ts","dependencies":{"left-pad":"1.0.0"}}"#,
    ),
    ("packages/math/src/index.ts", "export const add = 1;\n"),
    ("packages/strings/package.json", r#"{"name":"@acme/strings","version":"1.0.0","main":"src/index.ts"}"#),
    ("packages/strings/src/index.ts", "export const pad = 1;\n"),
    ("src/main.ts", "import { add } from \"@acme/math\";\n"),
];

/// Importers of the workspace fixture, as `(path, specifier)`.
const WORKSPACE_IMPORTERS: &[(&str, &str)] = &[
    ("src/main.ts", "@acme/math"),
    ("src/deep.ts", "@acme/math/sub"),
    ("src/strings.ts", "@acme/strings"),
    ("src/mathematics.ts", "@acme/mathematics"),
    ("packages/math/src/rel.ts", "./index"),
    ("src/util.ts", "@acme/util"),
];

/// Behaviour 1: a `version` or `dependencies` edit, of the root or of a
/// member, answers `Unchanged`.
///
/// Control: project the whole manifest (every field) in `package_facts`.
#[test]
fn a_version_or_dependencies_edit_is_unchanged() {
    let fixture = Fixture::new(WORKSPACE);
    let edits: [(&str, &str); 4] = [
        ("package.json", r#"{"name":"root","version":"2.0.0","workspaces":["packages/*"]}"#),
        (
            "packages/math/package.json",
            r#"{"name":"@acme/math","version":"1.0.1","main":"src/index.ts","dependencies":{"left-pad":"1.0.0"}}"#,
        ),
        (
            "packages/math/package.json",
            r#"{"name":"@acme/math","version":"1.0.0","main":"src/index.ts","dependencies":{"left-pad":"2.0.0","x":"1"}}"#,
        ),
        (
            "packages/strings/package.json",
            r#"{"name":"@acme/strings","version":"9.9.9","main":"src/index.ts","devDependencies":{"y":"1"}}"#,
        ),
    ];
    for (path, edited) in edits {
        let previous = fixture.facts();
        fixture.write(path, edited.as_bytes());
        assert_eq!(fixture.delta(&previous), ResolutionDelta::Unchanged, "{path}: {edited}");
    }
}

/// Behaviour 4: a member package's entry change selects importers anywhere
/// whose specifier names that package (or is under it), and no other.
///
/// Control: drop `main` from `ENTRY_FIELDS`.
#[test]
fn a_members_entry_edit_selects_the_importers_of_that_package() {
    let fixture = Fixture::new(WORKSPACE);
    let previous = fixture.facts();
    fixture.write(
        "packages/math/package.json",
        br#"{"name":"@acme/math","version":"1.0.0","main":"src/other.ts","dependencies":{"left-pad":"1.0.0"}}"#,
    );
    let delta = fixture.delta(&previous);
    assert_eq!(
        selected(&delta, WORKSPACE_IMPORTERS),
        vec![("src/main.ts", "@acme/math"), ("src/deep.ts", "@acme/math/sub")],
        "{delta:?}"
    );
}

/// Behaviour 4: adding or removing a workspace member selects the importers
/// of that member's name, anywhere, and no others.
///
/// Control: compare only the packages present on both sides in `delta`'s
/// package loop (`intersection` for `union`).
#[test]
fn adding_or_removing_a_workspace_member_selects_its_importers() {
    let fixture = Fixture::new(WORKSPACE);
    let previous = fixture.facts();
    fixture.write("packages/util/package.json", br#"{"name":"@acme/util","main":"src/index.ts"}"#);
    fixture.write("packages/util/src/index.ts", b"export const u = 1;\n");
    let added = fixture.delta(&previous);
    assert_eq!(selected(&added, WORKSPACE_IMPORTERS), vec![("src/util.ts", "@acme/util")], "{added:?}");

    let previous = fixture.facts();
    fixture.remove("packages/strings/package.json");
    let removed = fixture.delta(&previous);
    assert_eq!(
        selected(&removed, WORKSPACE_IMPORTERS),
        vec![("src/strings.ts", "@acme/strings")],
        "{removed:?}"
    );
}

const ROOT_TSCONFIG: &str =
    r#"{"compilerOptions":{"baseUrl":".","paths":{"@app/*":["src/app/*"],"@lib":["src/lib/index.ts"]}}}"#;
const EDITED_ROOT_TSCONFIG: &str =
    r#"{"compilerOptions":{"baseUrl":".","paths":{"@app/*":["src/app2/*"],"@lib":["src/lib/index.ts"]}}}"#;

fn paths_fixture() -> Fixture {
    Fixture::new(&[
        ("package.json", r#"{"name":"root"}"#),
        ("tsconfig.json", ROOT_TSCONFIG),
        ("deep/tsconfig.json", r#"{"compilerOptions":{"baseUrl":".","paths":{"@deep/*":["x/*"]}}}"#),
        ("src/app/x.ts", "export const x = 1;\n"),
        ("src/app2/x.ts", "export const x = 2;\n"),
        // The model reads configs only in directories that hold a source file.
        ("deep/f.ts", "export {};\n"),
    ])
}

/// Importers of [`paths_fixture`], as `(path, specifier)`.
const PATHS_IMPORTERS: &[(&str, &str)] = &[
    ("src/a.ts", "@app/x"),
    ("src/b.ts", "@lib"),
    ("src/c.ts", "./app/x"),
    ("src/d.ts", "react"),
    ("src/e.ts", "@application"),
    ("deep/f.ts", "@app/x"),
    ("deep/inner/g.ts", "@app/x"),
    ("src/h.ts", "#internal"),
];

/// Behaviour 2: a `paths` edit at the root selects the importers under the
/// root, outside the deeper config's directory, whose specifier matches a
/// pattern of the edited config; relative, bare and look-alike specifiers
/// are not selected.
///
/// Controls: return `PathScope { under: dir, not_under: [] }` from
/// `shadowed_scope` (the shadowed `deep/` importers are selected); answer
/// `NonRelative` for every pattern in `pattern_matchers` (`react` and
/// `@application` are selected).
#[test]
fn a_paths_edit_selects_only_the_matching_unshadowed_importers() {
    let fixture = paths_fixture();
    let previous = fixture.facts();
    fixture.write("tsconfig.json", EDITED_ROOT_TSCONFIG.as_bytes());
    let delta = fixture.delta(&previous);
    assert_eq!(
        selected(&delta, PATHS_IMPORTERS),
        vec![("src/a.ts", "@app/x"), ("src/b.ts", "@lib")],
        "{delta:?}"
    );
    let ResolutionDelta::Affected { files, .. } = &delta else { unreachable!() };
    assert!(files.is_empty(), "a paths edit names importers, not file scopes: {files:?}");
    for (scope, _) in specifier_matchers(&delta) {
        assert_eq!(scope, PathScope { under: String::new(), not_under: vec!["deep".to_string()] });
    }
}

/// Behaviour 3: removing a deeper config hands its directory back to the
/// root's patterns, so the importers there matching either config's patterns
/// are selected, and nothing outside it.
///
/// Control: drop the two `inherited` calls in `delta`.
#[test]
fn removing_a_deeper_config_selects_its_importers_by_the_inherited_patterns() {
    let fixture = paths_fixture();
    let previous = fixture.facts();
    fixture.remove("deep/tsconfig.json");
    let delta = fixture.delta(&previous);
    let mut importers = PATHS_IMPORTERS.to_vec();
    importers.push(("deep/k.ts", "@deep/k"));
    assert_eq!(
        selected(&delta, &importers),
        vec![("deep/f.ts", "@app/x"), ("deep/inner/g.ts", "@app/x"), ("deep/k.ts", "@deep/k")],
        "{delta:?}"
    );
}

/// Behaviour 6: a config that cannot be read from disk (here: not UTF-8)
/// answers `Unknown`, as does a previous blob that does not decode.
///
/// Control: drop the `UNREADABLE_NOTE` check in `facts::resolution_delta`.
#[test]
fn an_unreadable_config_or_blob_answers_unknown() {
    for config in ["tsconfig.json", "package.json"] {
        let fixture = paths_fixture();
        let previous = fixture.facts();
        fixture.write(config, b"{\"compilerOptions\": \xff\xfe}");
        let delta = fixture.delta(&previous);
        assert!(matches!(delta, ResolutionDelta::Unknown { .. }), "{config}: {delta:?}");
    }

    let fixture = paths_fixture();
    for blob in ["", "not json", r#"{"format":999}"#] {
        let delta = fixture.delta(blob);
        assert!(matches!(delta, ResolutionDelta::Unknown { .. }), "{blob:?}: {delta:?}");
    }
}

/// Behaviour 6's counterpart: a config that reads but does not parse is a
/// config with no `paths`, so it answers an ordinary delta naming the old
/// patterns, not `Unknown`.
#[test]
fn a_malformed_config_answers_an_ordinary_delta() {
    let fixture = paths_fixture();
    let previous = fixture.facts();
    fixture.write("tsconfig.json", b"{ \"compilerOptions\": ");
    let delta = fixture.delta(&previous);
    assert!(matches!(delta, ResolutionDelta::Affected { .. }), "{delta:?}");
    assert_eq!(
        selected(&delta, PATHS_IMPORTERS),
        vec![("src/a.ts", "@app/x"), ("src/b.ts", "@lib")],
        "{delta:?}"
    );
}

/// An `imports` map edit at a directory selects that directory's `#`
/// importers only.
#[test]
fn an_imports_map_edit_selects_the_hash_importers_under_it() {
    let fixture = paths_fixture();
    let previous = fixture.facts();
    fixture.write("package.json", br##"{"name":"root","imports":{"#internal":"./src/app/x.ts"}}"##);
    let delta = fixture.delta(&previous);
    assert_eq!(selected(&delta, PATHS_IMPORTERS), vec![("src/h.ts", "#internal")], "{delta:?}");
}

fn import_specifiers(fixture: &Fixture, project: &TsProject, path: &str) -> Vec<Option<String>> {
    let source = fs::read_to_string(fixture.root.join(path)).unwrap();
    TypeScriptExtractor
        .extract(project, &RelPath::new(path), &source)
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Imports)
        .map(|edge| edge.specifier.clone())
        .collect()
}

/// Behaviour 10: every `IMPORTS` edge carries the specifier as written; one
/// edge shared by a relative and an alias specifier of the same file keeps
/// the non-relative one, whichever comes first; no other edge carries one.
///
/// Controls: pass `EdgeKind::Imports` through `add_edge` without a
/// specifier in `record_specifier`; keep the first specifier always in
/// `add_import_edge`.
#[test]
fn imports_edges_carry_their_specifier() {
    let fixture = paths_fixture();
    fixture.write("src/one.ts", b"import { x } from \"@app/x\";\nimport React from \"react\";\n");
    fixture.write("src/two.ts", b"import { x } from \"./app/x\";\nimport { x as y } from \"@app/x\";\n");
    fixture.write("src/three.ts", b"import { x as y } from \"@app/x\";\nimport { x } from \"./app/x\";\n");
    let project = fixture.load();

    let mut one = import_specifiers(&fixture, &project, "src/one.ts");
    one.sort();
    assert_eq!(one, vec![Some("@app/x".to_string()), Some("react".to_string())]);
    for shared in ["src/two.ts", "src/three.ts"] {
        assert_eq!(
            import_specifiers(&fixture, &project, shared),
            vec![Some("@app/x".to_string())],
            "{shared}: one edge to src/app/x.ts, keeping the alias"
        );
    }

    let source = fs::read_to_string(fixture.root.join("src/one.ts")).unwrap();
    let graph = TypeScriptExtractor.extract(&project, &RelPath::new("src/one.ts"), &source);
    assert!(
        graph.edges.iter().filter(|edge| edge.kind != EdgeKind::Imports).all(|edge| edge.specifier.is_none()),
        "{:?}",
        graph.edges
    );
}

/// The bulk walk ends with the facts of the model it walked, as its last
/// line, and the stream before it is the walk's nodes and edges.
///
/// Control: drop the trailer write in `run::bulk_index`.
#[test]
fn the_bulk_walk_ends_with_the_resolution_facts() {
    let fixture = paths_fixture();
    fixture.write("src/a.ts", b"import { x } from \"@app/x\";\n");
    let output = Command::new(env!("CARGO_BIN_EXE_g-mesh-plugin-typescript"))
        .arg("--bulk-index")
        .arg(&fixture.root)
        .output()
        .expect("the plugin binary runs");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<serde_json::Value> =
        stdout.lines().map(|line| serde_json::from_str(line).expect("every line is JSON")).collect();
    let (last, rest) = lines.split_last().expect("the walk wrote lines");
    assert!(rest.iter().all(|line| line.get("resolutionFacts").is_none()), "the trailer is written once");
    let blob =
        last["resolutionFacts"].as_str().unwrap_or_else(|| panic!("the last line is the trailer: {last}"));
    assert_eq!(TsFacts::decode(blob), Some(TsFacts::of(&fixture.load())), "the facts of the walked model");
    assert!(
        rest.iter().any(|line| line.get("kind").and_then(|kind| kind.as_str()) == Some("IMPORTS")
            && line.get("specifier").and_then(|s| s.as_str()) == Some("@app/x")),
        "the walk's IMPORTS edge carries its specifier"
    );
}

fn bulk_trailer(fixture: &Fixture) -> serde_json::Value {
    let output = Command::new(env!("CARGO_BIN_EXE_g-mesh-plugin-typescript"))
        .arg("--bulk-index")
        .arg(&fixture.root)
        .output()
        .expect("the plugin binary runs");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let last = stdout.lines().last().expect("the walk wrote lines");
    serde_json::from_str(last).expect("every line is JSON")
}

/// The bulk trailer carries the extends chain's files, found or not, beside
/// the facts; a project with no `extends` writes no `watchPaths` key, and the
/// extractor's declaration is the model's own set.
#[test]
fn the_bulk_trailer_declares_the_extends_chain_and_only_that() {
    let fixture = Fixture::new(&[
        ("tsconfig.json", r#"{"extends":"./base.json"}"#),
        ("base.json", r#"{"extends":"./missing"}"#),
        ("src/a.ts", "export const a = 1;\n"),
    ]);
    let trailer = bulk_trailer(&fixture);
    assert!(trailer["resolutionFacts"].is_string(), "{trailer}");
    assert_eq!(
        trailer["watchPaths"],
        serde_json::json!(["base.json", "missing", "missing.json"]),
        "{trailer}"
    );
    let project = fixture.load();
    assert_eq!(
        TypeScriptExtractor.watch_paths(&project),
        project.watch_paths.iter().cloned().collect::<Vec<_>>()
    );

    let plain = paths_fixture();
    assert!(bulk_trailer(&plain).get("watchPaths").is_none(), "no chain, no key");
}

// -------------------------------------------------------------------------
// A config save over a project with importers of every kind, and the files
// of an `extends` chain
// -------------------------------------------------------------------------

/// `(importer, specifier)` of [`config_fixture`]: an alias importer under the
/// root, a relative and a bare one, and an alias importer under `deep/`,
/// whose own tsconfig shadows the root's.
const CONFIG_IMPORTERS: &[(&str, &str)] =
    &[("src/a.ts", "@app/x"), ("src/c.ts", "./app/x"), ("src/d.ts", "react"), ("deep/f.ts", "@app/x")];

/// A root config mapping `@app/*` to `src/<dir>/*`, `baseUrl` at the root.
fn alias_to(dir: &str) -> String {
    alias_tsconfig(&format!(r#"{{"@app/*":["src/{dir}/*"]}}"#))
}

/// A tsconfig whose `extends` is `entry`, JSON-escaped (a Windows path's
/// backslashes included).
fn extends(entry: &str) -> String {
    serde_json::json!({ "extends": entry }).to_string()
}

/// [`CONFIG_IMPORTERS`], both alias targets, a root `package.json`, the
/// shadowing `deep/tsconfig.json`, then `configs` and `extra`.
fn config_fixture(configs: &[(&str, &str)], extra: &[(&str, &str)]) -> Fixture {
    let fixture = Fixture::new(&[
        ("package.json", r#"{"name":"root","version":"1.0.0","dependencies":{"react":"18.0.0"}}"#),
        ("deep/tsconfig.json", r#"{"compilerOptions":{"baseUrl":".","paths":{"@deep/*":["x/*"]}}}"#),
        ("src/app/x.ts", "export const thing = 1;\n"),
        ("src/app2/x.ts", "export const thing = 2;\n"),
    ]);
    for (importer, specifier) in CONFIG_IMPORTERS {
        fixture.write(importer, format!("import {{ thing }} from \"{specifier}\";\n").as_bytes());
    }
    for (path, contents) in configs.iter().chain(extra) {
        fixture.write(path, contents.as_bytes());
    }
    fixture
}

/// Writes `contents` to `path` and answers what the save changed against
/// the facts of the model before it, with the reloaded model.
fn save(fixture: &Fixture, path: &str, contents: &str) -> (ResolutionDelta, TsProject) {
    let previous = fixture.facts();
    fixture.write(path, contents.as_bytes());
    let project = fixture.load();
    let delta = TypeScriptExtractor.resolution_delta(&previous, &project);
    (delta, project)
}

/// The file `importer`'s import of `specifier` names in `project`.
fn resolved_from(project: &TsProject, importer: &str, specifier: &str) -> Option<String> {
    resolve(project, specifier, &RelPath::new(importer)).map(|path| path.as_str().to_string())
}

/// The importers among [`CONFIG_IMPORTERS`] that `delta` selects.
fn selected_importers(delta: &ResolutionDelta) -> Vec<&'static str> {
    selected(delta, CONFIG_IMPORTERS).into_iter().map(|(importer, _)| importer).collect()
}

/// A root `paths` edit selects only the alias importer under the root (not
/// the relative or bare importers, nor the one under `deep/`), which then
/// resolves through the new target; a `package.json` version and dependency
/// bump selects nothing.
#[test]
fn a_root_paths_edit_selects_only_its_alias_importer_and_a_version_bump_nothing() {
    let fixture = config_fixture(&[("tsconfig.json", &alias_to("app"))], &[]);
    assert_eq!(resolved_from(&fixture.load(), "src/a.ts", "@app/x").as_deref(), Some("src/app/x.ts"));

    let (delta, project) = save(&fixture, "tsconfig.json", &alias_to("app2"));
    assert_eq!(selected_importers(&delta), ["src/a.ts"], "{delta:?}");
    assert_eq!(resolved_from(&project, "src/a.ts", "@app/x").as_deref(), Some("src/app2/x.ts"));

    let (delta, _) = save(
        &fixture,
        "package.json",
        r#"{"name":"root","version":"1.0.1","dependencies":{"react":"18.2.0"}}"#,
    );
    assert_eq!(delta, ResolutionDelta::Unchanged);
}

/// An edit of the base a config extends re-points the alias importer, and
/// the base is one of the model's watch paths.
#[test]
fn a_base_config_edit_re_points_the_alias_importer() {
    let fixture =
        config_fixture(&[("tsconfig.json", &extends("./base.json")), ("base.json", &alias_to("app"))], &[]);
    let project = fixture.load();
    assert_eq!(resolved_from(&project, "src/a.ts", "@app/x").as_deref(), Some("src/app/x.ts"));
    assert!(TypeScriptExtractor.watch_paths(&project).contains(&"base.json".to_string()));

    let (delta, project) = save(&fixture, "base.json", &alias_to("app2"));
    assert_eq!(selected_importers(&delta), ["src/a.ts"], "{delta:?}");
    assert_eq!(resolved_from(&project, "src/a.ts", "@app/x").as_deref(), Some("src/app2/x.ts"));
}

/// A chain grown by an edit (`a.json` now extends `b.json`) selects nothing,
/// since the effective `paths` did not move, and makes `b.json` a watch path;
/// a later edit of `b.json` re-points the alias importer.
#[test]
fn a_chain_grown_by_an_edit_is_watched_to_its_end() {
    let fixture = config_fixture(
        &[
            ("tsconfig.json", &extends("./a.json")),
            ("a.json", &alias_to("app")),
            ("b.json", &alias_to("app")),
        ],
        &[],
    );
    let (delta, project) = save(&fixture, "a.json", &extends("./b.json"));
    assert!(selected_importers(&delta).is_empty(), "{delta:?}");
    assert!(TypeScriptExtractor.watch_paths(&project).contains(&"b.json".to_string()));

    let (delta, project) = save(&fixture, "b.json", &alias_to("app2"));
    assert_eq!(selected_importers(&delta), ["src/a.ts"], "{delta:?}");
    assert_eq!(resolved_from(&project, "src/a.ts", "@app/x").as_deref(), Some("src/app2/x.ts"));
}

/// A base missing when the model loads is a watch path all the same; once
/// created, the config inherits it and the alias importer is selected.
#[test]
fn a_missing_base_config_that_is_created_later_is_inherited() {
    let fixture = config_fixture(&[("tsconfig.json", &extends("./base.json"))], &[]);
    let project = fixture.load();
    assert!(TypeScriptExtractor.watch_paths(&project).contains(&"base.json".to_string()));
    assert_eq!(resolved_from(&project, "src/a.ts", "@app/x"), None, "no alias yet");

    let (delta, project) = save(&fixture, "base.json", &alias_to("app"));
    assert_eq!(selected_importers(&delta), ["src/a.ts"], "{delta:?}");
    assert_eq!(resolved_from(&project, "src/a.ts", "@app/x").as_deref(), Some("src/app/x.ts"));
}

/// Switching `extends` from `a.json` to `b.json` inherits `b.json` at once
/// and leaves `a.json` out of the watch paths; an edit of `a.json` then moves
/// nothing.
#[test]
fn a_chain_file_that_left_the_chain_is_no_longer_watched() {
    let fixture = config_fixture(
        &[
            ("tsconfig.json", &extends("./a.json")),
            ("a.json", &alias_to("app")),
            ("b.json", &alias_to("app2")),
        ],
        &[],
    );
    assert_eq!(TypeScriptExtractor.watch_paths(&fixture.load()), ["a.json"]);

    let (delta, project) = save(&fixture, "tsconfig.json", &extends("./b.json"));
    assert_eq!(selected_importers(&delta), ["src/a.ts"], "{delta:?}");
    assert_eq!(resolved_from(&project, "src/a.ts", "@app/x").as_deref(), Some("src/app2/x.ts"));
    assert_eq!(TypeScriptExtractor.watch_paths(&project), ["b.json"], "a.json left the chain");

    let (delta, project) = save(&fixture, "a.json", &alias_to("n1"));
    assert!(selected_importers(&delta).is_empty(), "{delta:?}");
    assert_eq!(TypeScriptExtractor.watch_paths(&project), ["b.json"]);
}

/// `extends: "./base"` names an exact file with no `.json`, watched by that
/// path; editing it re-points the alias importer.
#[test]
fn an_exact_non_json_base_is_watched_by_its_exact_path() {
    let fixture = config_fixture(&[("tsconfig.json", &extends("./base")), ("base", &alias_to("app"))], &[]);
    let project = fixture.load();
    assert_eq!(resolved_from(&project, "src/a.ts", "@app/x").as_deref(), Some("src/app/x.ts"));
    assert!(TypeScriptExtractor.watch_paths(&project).contains(&"base".to_string()));

    let (delta, project) = save(&fixture, "base", &alias_to("app2"));
    assert_eq!(selected_importers(&delta), ["src/a.ts"], "{delta:?}");
    assert_eq!(resolved_from(&project, "src/a.ts", "@app/x").as_deref(), Some("src/app2/x.ts"));
}

/// An absolute `extends` inside the project root is followed and watched by
/// its project-relative path; editing its target re-points the importer.
#[test]
fn an_absolute_extends_inside_the_root_is_followed_and_watched() {
    let base = |dir: &str| {
        format!(r#"{{"compilerOptions":{{"baseUrl":"..","paths":{{"@app/*":["src/{dir}/*"]}}}}}}"#)
    };
    let fixture = config_fixture(&[("cfg/base.json", &base("app"))], &[]);
    let absolute = format!("{}/cfg/base.json", fixture.root.display());
    fixture.write("tsconfig.json", extends(&absolute).as_bytes());
    let project = fixture.load();
    assert_eq!(resolved_from(&project, "src/a.ts", "@app/x").as_deref(), Some("src/app/x.ts"));
    assert!(TypeScriptExtractor.watch_paths(&project).contains(&"cfg/base.json".to_string()));

    let (delta, project) = save(&fixture, "cfg/base.json", &base("app2"));
    assert_eq!(selected_importers(&delta), ["src/a.ts"], "{delta:?}");
    assert_eq!(resolved_from(&project, "src/a.ts", "@app/x").as_deref(), Some("src/app2/x.ts"));
}

/// `@/x` resolves to nothing while its alias names a directory with no `x`;
/// a base edit mapping `@/*` to `lib/*`, where `lib/x.ts` exists, selects
/// that importer alone, which then resolves.
#[test]
fn a_base_edit_selects_and_links_a_waiting_alias_import() {
    let alias = |dir: &str| alias_tsconfig(&format!(r#"{{"@/*":["{dir}/*"]}}"#));
    let fixture = config_fixture(
        &[("tsconfig.json", &extends("./base.json")), ("base.json", &alias("missing"))],
        &[("lib/x.ts", "export const thing = 3;\n"), ("src/w.ts", "import { thing } from \"@/x\";\n")],
    );
    assert_eq!(resolved_from(&fixture.load(), "src/w.ts", "@/x"), None, "@/x waits");

    let (delta, project) = save(&fixture, "base.json", &alias("lib"));
    let mut importers = CONFIG_IMPORTERS.to_vec();
    importers.push(("src/w.ts", "@/x"));
    assert_eq!(selected(&delta, &importers), [("src/w.ts", "@/x")], "{delta:?}");
    assert_eq!(resolved_from(&project, "src/w.ts", "@/x").as_deref(), Some("lib/x.ts"));
}

// -------------------------------------------------------------------------
// source_changed: a created file offers the addresses waiting on it
// -------------------------------------------------------------------------

/// The delta naming, everywhere, the importers waiting at each of `addresses`.
fn waiting_at(addresses: &[&str]) -> ResolutionDelta {
    ResolutionDelta::Affected {
        files: Vec::new(),
        imports: addresses
            .iter()
            .map(|address| ImportSelector {
                importers: PathScope { under: String::new(), not_under: Vec::new() },
                by: ImportMatch::Target {
                    scope_kind: TargetScopeKind::File,
                    matcher: Matcher::Exact((*address).to_string()),
                },
            })
            .collect(),
    }
}

fn source_changed(project: &mut TsProject, path: &str, source: Option<&str>) -> Option<ResolutionDelta> {
    TypeScriptExtractor.source_changed(project, &RelPath::new(path), source)
}

/// After a fresh load (a plugin restart, the file created while nothing
/// watched), a file's first `fileChanged` offers every address it answers,
/// whatever the importers' text: a plain `./missing`, a split literal the
/// extractor folds to it, or no importer at all.
///
/// Control: `TsProject::source_changed` returns `None` on a first sighting.
#[test]
fn a_first_sighting_after_a_load_offers_every_address_whatever_the_importers() {
    for (case, importer) in [
        ("plain", Some("import { m } from \"./missing\";\n")),
        ("split literal", Some("export const m = import(`./${'mis'}sing`);\n")),
        ("no importer", None),
    ] {
        let mut files = vec![("src/missing.ts", "export const m = 1;\n")];
        if let Some(importer) = importer {
            files.push(("src/a.ts", importer));
        }
        let fixture = Fixture::new(&files);
        let mut project = fixture.load();
        assert_eq!(
            source_changed(&mut project, "src/missing.ts", Some("export const m = 1;\n")),
            Some(waiting_at(&["src/missing", "src/missing.js"])),
            "{case}"
        );
    }
}

/// Only the first `fileChanged` of a path per model offers; a later edit
/// offers nothing. Deletion (no source, or presence gone) forgets the path,
/// so a re-creation offers again.
///
/// Controls: drop the `announced.insert` early return (the second call
/// offers); drop `announced.remove` in the `None` branch (re-creation after a
/// delete offers nothing).
#[test]
fn a_path_is_offered_once_per_model_until_it_is_deleted() {
    let fixture = Fixture::new(&[("src/a.ts", "import { m } from \"./missing\";\n")]);
    let mut project = fixture.load();
    let offer = Some(waiting_at(&["src/missing", "src/missing.js"]));
    let text = Some("export const m = 1;\n");

    assert_eq!(source_changed(&mut project, "src/missing.ts", text), offer, "first sighting");
    assert_eq!(source_changed(&mut project, "src/missing.ts", text), None, "an edit offers nothing");

    assert_eq!(source_changed(&mut project, "src/missing.ts", None), None, "a deletion offers nothing");
    assert_eq!(source_changed(&mut project, "src/missing.ts", text), offer, "re-created after a delete");

    TypeScriptExtractor.file_presence_changed(&mut project, &RelPath::new("src/missing.ts"), false);
    assert_eq!(source_changed(&mut project, "src/missing.ts", text), offer, "re-created after presence gone");
}

/// `src/missing/index.ts` answers `./missing` too, and a file no address can
/// name besides its own path offers nothing.
///
/// Control: drop the `strip_suffix("/index")` insert in
/// `addresses_resolving_to` (`src/missing` is not offered).
#[test]
fn a_directory_index_offers_its_directory() {
    let fixture = Fixture::new(&[("src/a.ts", "import { m } from \"./missing\";\n")]);
    let mut project = fixture.load();
    assert_eq!(
        source_changed(&mut project, "src/missing/index.ts", Some("export const m = 1;\n")),
        Some(waiting_at(&["src/missing", "src/missing/index", "src/missing/index.js"]))
    );
}

/// The addresses a file answers are only those whose resolver candidates
/// include it, sorted: `./m.js` names `src/m.ts` (TS's ESM rule) but never
/// `src/m.js.ts`, though stripping `.ts` from that path yields `src/m.js`.
///
/// Control: drop the `candidate_paths` filter in `addresses_resolving_to`'s
/// `retain` (`src/m.js` is offered for `src/m.js.ts`).
#[test]
fn addresses_resolving_to_names_only_bases_whose_candidates_include_the_file() {
    assert_eq!(addresses_resolving_to("src/m.ts"), vec!["src/m", "src/m.js"]);
    assert_eq!(
        addresses_resolving_to("src/m/index.tsx"),
        vec!["src/m", "src/m/index", "src/m/index.js", "src/m/index.jsx"]
    );
    assert_eq!(addresses_resolving_to("src/m.js"), vec!["src/m"]);
    assert!(addresses_resolving_to("src/m.d.ts").contains(&"src/m".to_string()));
    assert_eq!(addresses_resolving_to("src/m.js.ts"), vec!["src/m.js.js"]);
    assert!(addresses_resolving_to("README.md").is_empty());
}

/// A root index file also answers the root's own address `.` (`..` in
/// `src/a.ts`, `.` in `main.ts`), whichever index extension it carries; a
/// directory index never does.
///
/// Control: drop the `stem == "index"` insert in `addresses_resolving_to`.
#[test]
fn a_root_index_offers_the_root_address() {
    assert_eq!(addresses_resolving_to("index.ts"), vec![".", "index", "index.js"]);
    for path in ["index.tsx", "index.d.ts", "index.js", "index.mts"] {
        assert!(addresses_resolving_to(path).contains(&".".to_string()), "{path}");
    }
    assert!(!addresses_resolving_to("src/index.ts").contains(&".".to_string()));
    assert!(!addresses_resolving_to("main.ts").contains(&".".to_string()));
}

/// A created root `index.ts` offers `.`, where an unresolved `import '..'`
/// waits, and names the root `index.tsx` it shadows there.
///
/// Control: the `stem == "index"` revert above (`.` is not offered).
#[test]
fn a_first_sighting_of_a_root_index_offers_the_root_address() {
    let fixture = Fixture::new(&[
        ("src/a.ts", "import { m } from \"..\";\n"),
        ("index.tsx", "export const m = 1;\n"),
        ("index.ts", "export const m = 2;\n"),
    ]);
    let mut project = fixture.load();
    assert_eq!(
        source_changed(&mut project, "index.ts", Some("export const m = 2;\n")),
        Some(waiting_at(&[".", "index", "index.js", "index.tsx"]))
    );
    assert_eq!(candidates_shadowed_by("index.ts", &existing(&["index.ts", "index.tsx"])), vec!["index.tsx"]);
}

// -------------------------------------------------------------------------
// source_changed: a created file offers the candidate it shadows
// -------------------------------------------------------------------------

fn existing(paths: &[&str]) -> BTreeSet<RelPath> {
    paths.iter().map(RelPath::new).collect()
}

/// Per address of the created file, only the candidate that answered it
/// before: the first existing one after the file in the resolver's order.
/// `src/m.tsx` comes before `src/m/index.ts` for `./m`, so with both present
/// only `src/m.tsx` is named; with `src/m.tsx` absent, `src/m/index.ts` is.
///
/// Control: collect every existing candidate after the file (`.filter`
/// instead of `.find` in `candidates_shadowed_by`): `src/m/index.ts` is
/// named beside `src/m.tsx`.
#[test]
fn only_the_previous_winner_of_an_address_is_named() {
    assert_eq!(
        candidates_shadowed_by("src/m.ts", &existing(&["src/m.ts", "src/m.tsx", "src/m/index.ts"])),
        vec!["src/m.tsx"]
    );
    assert_eq!(
        candidates_shadowed_by("src/m.ts", &existing(&["src/m.ts", "src/m/index.ts"])),
        vec!["src/m/index.ts"]
    );
    assert_eq!(candidates_shadowed_by("src/m.ts", &existing(&["src/m.ts", "src/m.js"])), vec!["src/m.js"]);
    assert!(candidates_shadowed_by("src/m.ts", &existing(&["src/m.ts", "src/other.ts"])).is_empty());
}

/// The created file is in the existence set it is asked against (the
/// plugin applies presence first) and is never named as its own previous
/// winner, nor is a candidate before it: `src/m.tsx` still wins `./m` over a
/// created `src/m/index.ts`, so nothing moved.
///
/// Controls: start the search at the file (`candidates[at..]`): `src/m.ts`
/// names itself; search the whole list (`candidates.iter()`): `src/m.tsx`
/// is named for `src/m/index.ts`.
#[test]
fn neither_the_file_itself_nor_an_earlier_candidate_is_named() {
    assert!(candidates_shadowed_by("src/m.ts", &existing(&["src/m.ts"])).is_empty());
    assert!(candidates_shadowed_by("src/m/index.ts", &existing(&["src/m/index.ts", "src/m.tsx"])).is_empty());
}

/// A directory index shadows the later index candidates of each of its
/// addresses (`./m`, `./m/index`, `./m/index.js`).
#[test]
fn a_directory_index_names_the_index_it_shadows() {
    assert_eq!(
        candidates_shadowed_by("src/m/index.ts", &existing(&["src/m/index.ts", "src/m/index.tsx"])),
        vec!["src/m/index.tsx"]
    );
}

/// A JS-extension address is walked in its substitution order: `./m.mjs`
/// tries `src/m.mts`, `src/m.d.mts`, `src/m.mjs`, so a created `src/m.mts`
/// shadows `src/m.d.mts` there, a file `./m` never tries, while `./m` moves
/// off `src/m/index.ts`. Both are named, sorted.
///
/// Control: skip the addresses carrying a JS extension in
/// `candidates_shadowed_by` (only `src/m/index.ts` is named).
#[test]
fn a_js_extension_address_names_its_substitution_winner() {
    assert_eq!(
        candidates_shadowed_by("src/m.mts", &existing(&["src/m.mts", "src/m.d.mts", "src/m/index.ts"])),
        vec!["src/m.d.mts", "src/m/index.ts"]
    );
}

/// A created file's first `fileChanged` offers its addresses plus the path
/// of the candidate it shadows, so core selects the importers linked there:
/// `src/m.ts` beside `src/m/index.ts` offers `src/m/index.ts`, `src/m.ts`
/// beside `src/m.tsx` offers `src/m.tsx`.
///
/// Control: drop the `keys.extend(resolve::candidates_shadowed_by(..))`
/// line in `TsProject::source_changed` (only the addresses are offered).
#[test]
fn a_first_sighting_offers_the_candidate_it_shadows() {
    for (lower, offered) in [
        ("src/m/index.ts", ["src/m", "src/m.js", "src/m/index.ts"]),
        ("src/m.tsx", ["src/m", "src/m.js", "src/m.tsx"]),
    ] {
        let fixture = Fixture::new(&[
            (lower, "export const m = 1;\n"),
            ("src/m.ts", "export const m = 2;\n"),
            ("src/a.ts", "import { m } from \"./m\";\n"),
        ]);
        let mut project = fixture.load();
        assert_eq!(
            source_changed(&mut project, "src/m.ts", Some("export const m = 2;\n")),
            Some(waiting_at(&offered)),
            "{lower}"
        );
    }
}

/// Two candidates created in one batch (the existence set already holds
/// both): the higher one names the lower new one, the lower new one names
/// the old winner, so between them the importers linked to the old winner
/// are selected whichever is announced first.
///
/// Control: the `keys.extend` revert above (neither offer names
/// `src/m/index.ts`).
#[test]
fn a_batch_of_two_candidates_offers_the_old_winner() {
    let fixture = Fixture::new(&[
        ("src/m/index.ts", "export const m = 1;\n"),
        ("src/m.ts", "export const m = 2;\n"),
        ("src/m.tsx", "export const m = 3;\n"),
    ]);
    let mut project = fixture.load();
    assert_eq!(
        source_changed(&mut project, "src/m.ts", Some("export const m = 2;\n")),
        Some(waiting_at(&["src/m", "src/m.js", "src/m.tsx"]))
    );
    assert_eq!(
        source_changed(&mut project, "src/m.tsx", Some("export const m = 3;\n")),
        Some(waiting_at(&["src/m", "src/m.js", "src/m.jsx", "src/m/index.ts"]))
    );
}

// -------------------------------------------------------------------------
// source_changed: a created file offers the alias, package or `#` fallback
// it shadows
// -------------------------------------------------------------------------

/// The importer every fallback fixture adds, and the file it resolves from.
const MAIN: &str = "src/main.ts";

/// A root tsconfig whose `paths` are `paths` (a JSON object), with `baseUrl`
/// at the root.
fn alias_tsconfig(paths: &str) -> String {
    format!(r#"{{"compilerOptions":{{"baseUrl":".","paths":{paths}}}}}"#)
}

/// The file `specifier`, written in [`MAIN`], names in `project`.
fn resolves_to(project: &TsProject, specifier: &str) -> Option<String> {
    resolve(project, specifier, &RelPath::new(MAIN)).map(|path| path.as_str().to_string())
}

/// `files` plus [`MAIN`] importing `specifier`: loaded without `created`,
/// `specifier` names `before`; with every path of `created` written (one
/// batch: the model holds them all), it names `after`. Returns that model,
/// so a test asks it what the creation shadows.
fn created_over(
    files: &[(&str, &str)],
    specifier: &str,
    before: &str,
    created: &[&str],
    after: &str,
) -> (Fixture, TsProject) {
    let importer = format!("import {{ v }} from \"{specifier}\";\n");
    let mut all: Vec<(&str, &str)> = files.to_vec();
    all.push((MAIN, &importer));
    let fixture = Fixture::new(&all);
    assert_eq!(resolves_to(&fixture.load(), specifier).as_deref(), Some(before), "{specifier} before");
    for path in created {
        fixture.write(path, b"export const v = 2;\n");
    }
    let project = fixture.load();
    assert_eq!(resolves_to(&project, specifier).as_deref(), Some(after), "{specifier} after");
    (fixture, project)
}

/// The exact targets `delta` offers, sorted.
fn offered(delta: Option<ResolutionDelta>) -> BTreeSet<String> {
    let Some(ResolutionDelta::Affected { imports, .. }) = delta else {
        return BTreeSet::new();
    };
    imports
        .into_iter()
        .filter_map(|selector| match selector.by {
            ImportMatch::Target { matcher: Matcher::Exact(target), .. } => Some(target),
            _ => None,
        })
        .collect()
}

const SRC_THEN_GENERATED: &str = r#"{"@/*":["src/*","generated/*"]}"#;

/// `@/*` tries `src/*` before `generated/*`: `@/x` linked to
/// `generated/x.ts` moves to a created `src/x.ts`, which names
/// `generated/x.ts`; a created directory index `src/x/index.ts` (address
/// `src/x`) does the same.
///
/// Control: skip the tsconfig loop of `fallbacks_shadowed_by`.
#[test]
fn a_created_file_of_an_earlier_alias_target_names_the_later_one() {
    let tsconfig = alias_tsconfig(SRC_THEN_GENERATED);
    for created in ["src/x.ts", "src/x/index.ts"] {
        let files = [("tsconfig.json", tsconfig.as_str()), ("generated/x.ts", "export const v = 1;\n")];
        let (_fixture, project) = created_over(&files, "@/x", "generated/x.ts", &[created], created);
        assert_eq!(fallbacks_shadowed_by(&project, created), vec!["generated/x.ts"], "{created}");
    }
}

/// The reverse: a created `generated/x.ts` comes after the existing
/// `src/x.ts`, which keeps `@/x`; nothing is named.
///
/// Control: search the whole candidate list in `displaced_by`, not only
/// after the file (`src/x.ts` is named).
#[test]
fn a_created_file_of_a_later_alias_target_names_nothing() {
    let tsconfig = alias_tsconfig(SRC_THEN_GENERATED);
    let files = [("tsconfig.json", tsconfig.as_str()), ("src/x.ts", "export const v = 1;\n")];
    let (_fixture, project) = created_over(&files, "@/x", "src/x.ts", &["generated/x.ts"], "src/x.ts");
    assert!(fallbacks_shadowed_by(&project, "generated/x.ts").is_empty());
}

const THREE_BASES: &str = r#"{"@/*":["a/*","b/*","c/*"]}"#;

/// With `b/x.ts` and `c/x.ts` existing, `@/x` was on `b/x.ts`; a created
/// `a/x.ts` names only that one, not `c/x.ts`, which no importer reached
/// through `@/x`.
///
/// Control: name the last existing candidate after the file in
/// `displaced_by` (`c/x.ts` is named).
#[test]
fn only_the_previous_winner_among_alias_targets_is_named() {
    let tsconfig = alias_tsconfig(THREE_BASES);
    let files = [
        ("tsconfig.json", tsconfig.as_str()),
        ("b/x.ts", "export const v = 1;\n"),
        ("c/x.ts", "export const v = 1;\n"),
    ];
    let (_fixture, project) = created_over(&files, "@/x", "b/x.ts", &["a/x.ts"], "a/x.ts");
    assert_eq!(fallbacks_shadowed_by(&project, "a/x.ts"), vec!["b/x.ts"]);
}

/// `a/x.ts` and `b/x.ts` created in one batch over an existing `c/x.ts`:
/// the model holds both before either is announced, and whichever is
/// announced first, the offers of the two together name `c/x.ts`, where
/// `@/x` was linked.
///
/// Control: let `displaced_by` answer `None` when an existing candidate
/// other than the file comes before it (`b/x.ts`'s event sees the new
/// `a/x.ts` and names nothing).
#[test]
fn a_batch_of_alias_targets_names_the_old_winner_in_either_order() {
    let tsconfig = alias_tsconfig(THREE_BASES);
    for order in [["a/x.ts", "b/x.ts"], ["b/x.ts", "a/x.ts"]] {
        let files = [("tsconfig.json", tsconfig.as_str()), ("c/x.ts", "export const v = 1;\n")];
        let (_fixture, mut project) = created_over(&files, "@/x", "c/x.ts", &["a/x.ts", "b/x.ts"], "a/x.ts");
        let mut keys = BTreeSet::new();
        for path in order {
            keys.extend(offered(source_changed(&mut project, path, Some("export const v = 2;\n"))));
        }
        assert!(keys.contains("c/x.ts"), "{order:?}: {keys:?}");
    }
}

/// An exact alias `"cfg": ["src/cfg", "gen/cfg"]`: a created `src/cfg.ts`
/// names `gen/cfg.ts`.
///
/// Control: the tsconfig-loop revert above.
#[test]
fn a_created_file_of_an_exact_alias_names_its_later_target() {
    let tsconfig = alias_tsconfig(r#"{"cfg":["src/cfg","gen/cfg"]}"#);
    let files = [("tsconfig.json", tsconfig.as_str()), ("gen/cfg.ts", "export const v = 1;\n")];
    let (_fixture, project) = created_over(&files, "cfg", "gen/cfg.ts", &["src/cfg.ts"], "src/cfg.ts");
    assert_eq!(fallbacks_shadowed_by(&project, "src/cfg.ts"), vec!["gen/cfg.ts"]);
}

/// A created file's first `fileChanged` offers the alias target it shadows
/// beside its own addresses, and `src/x.ts`, where an unresolved `@/x.ts`
/// waits.
///
/// Control: drop the `keys.extend(resolve::fallbacks_shadowed_by(..))` line
/// in `TsProject::source_changed`.
#[test]
fn a_first_sighting_offers_the_alias_target_it_shadows() {
    let tsconfig = alias_tsconfig(SRC_THEN_GENERATED);
    let files = [("tsconfig.json", tsconfig.as_str()), ("generated/x.ts", "export const v = 1;\n")];
    let (_fixture, mut project) = created_over(&files, "@/x", "generated/x.ts", &["src/x.ts"], "src/x.ts");
    assert_eq!(
        source_changed(&mut project, "src/x.ts", Some("export const v = 2;\n")),
        Some(waiting_at(&["generated/x.ts", "src/x", "src/x.js", "src/x.ts"]))
    );
}

const WORKSPACE_ROOT: (&str, &str) = ("package.json", r#"{"name":"root","workspaces":["packages/*"]}"#);

/// A package without entry fields tries `src/index` before `index` for its
/// root: `@s/p` linked to `packages/p/index.ts` moves to a created
/// `packages/p/src/index.ts`, which names it.
///
/// Control: skip the workspace loop of `fallbacks_shadowed_by`.
#[test]
fn a_created_package_source_index_names_the_root_index() {
    let files = [
        WORKSPACE_ROOT,
        ("packages/p/package.json", r#"{"name":"@s/p"}"#),
        ("packages/p/index.ts", "export const v = 1;\n"),
    ];
    let (_fixture, project) = created_over(
        &files,
        "@s/p",
        "packages/p/index.ts",
        &["packages/p/src/index.ts"],
        "packages/p/src/index.ts",
    );
    assert_eq!(fallbacks_shadowed_by(&project, "packages/p/src/index.ts"), vec!["packages/p/index.ts"]);
}

/// A package subpath tries the path under the package before the one under
/// `src/`: `@s/p/u` linked to `packages/p/src/u.ts` moves to a created
/// `packages/p/u.ts`, which names it.
///
/// Control: the workspace-loop revert above.
#[test]
fn a_created_package_subpath_file_names_the_src_one() {
    let files = [
        WORKSPACE_ROOT,
        ("packages/p/package.json", r#"{"name":"@s/p"}"#),
        ("packages/p/src/u.ts", "export const v = 1;\n"),
    ];
    let (_fixture, project) =
        created_over(&files, "@s/p/u", "packages/p/src/u.ts", &["packages/p/u.ts"], "packages/p/u.ts");
    assert_eq!(fallbacks_shadowed_by(&project, "packages/p/u.ts"), vec!["packages/p/src/u.ts"]);
}

/// An `exports` wildcard listing `./gen/*.ts` before `./lib/*.ts`, as an
/// array or as a condition object (`source` ranks before `default`):
/// `@s/p/u` linked to `packages/p/lib/u.ts` moves to a created
/// `packages/p/gen/u.ts`, which names it. Only the file's own path matches
/// the `.ts` pattern; no address of it or source convention yields `./u`.
///
/// Controls: the workspace-loop revert above; leave the file's own path out
/// of the address set in `fallbacks_shadowed_by` (nothing is named).
#[test]
fn a_created_file_of_an_earlier_exports_target_names_the_later_one() {
    for exports in [r#"["./gen/*.ts","./lib/*.ts"]"#, r#"{"source":"./gen/*.ts","default":"./lib/*.ts"}"#] {
        let manifest = format!(r#"{{"name":"@s/p","exports":{{"./*":{exports}}}}}"#);
        let files = [
            WORKSPACE_ROOT,
            ("packages/p/package.json", manifest.as_str()),
            ("packages/p/lib/u.ts", "export const v = 1;\n"),
        ];
        let (_fixture, project) = created_over(
            &files,
            "@s/p/u",
            "packages/p/lib/u.ts",
            &["packages/p/gen/u.ts"],
            "packages/p/gen/u.ts",
        );
        assert_eq!(
            fallbacks_shadowed_by(&project, "packages/p/gen/u.ts"),
            vec!["packages/p/lib/u.ts"],
            "{exports}"
        );
    }
}

/// A workspace package is tried before tsconfig `paths`: `@s/p`, whose
/// package has no existing entry, was answered by the alias `@s/*` ->
/// `gen/*`; a created `packages/p/index.ts` takes it and names `gen/p.ts`.
///
/// Control: drop the alias chain from the workspace loop of
/// `fallbacks_shadowed_by` (only the package entries are walked).
#[test]
fn a_created_package_entry_names_the_alias_target_it_takes_over() {
    let tsconfig = alias_tsconfig(r#"{"@s/*":["gen/*"]}"#);
    let files = [
        WORKSPACE_ROOT,
        ("tsconfig.json", tsconfig.as_str()),
        ("packages/p/package.json", r#"{"name":"@s/p"}"#),
        // The model reads a package.json only in a directory holding a file.
        ("packages/p/other.ts", "export const o = 1;\n"),
        ("gen/p.ts", "export const v = 1;\n"),
    ];
    let (_fixture, project) =
        created_over(&files, "@s/p", "gen/p.ts", &["packages/p/index.ts"], "packages/p/index.ts");
    assert_eq!(fallbacks_shadowed_by(&project, "packages/p/index.ts"), vec!["gen/p.ts"]);
}

/// A package entry may leave the package directory: `"main":
/// "../../shared/x.ts"` comes before the `index` convention, so a created
/// `shared/x.ts` takes `@s/p` from `packages/p/index.ts` and names it,
/// though it is outside the package. Another package, which cannot name it,
/// adds nothing.
///
/// Control: let `package_may_name` ignore `..` entries (the package is
/// skipped and nothing is named).
#[test]
fn a_created_file_named_by_an_entry_outside_its_package_names_the_old_entry() {
    let files = [
        WORKSPACE_ROOT,
        ("packages/p/package.json", r#"{"name":"@s/p","main":"../../shared/x.ts"}"#),
        ("packages/p/index.ts", "export const v = 1;\n"),
        ("packages/q/package.json", r#"{"name":"@s/q"}"#),
        ("packages/q/index.ts", "export const v = 1;\n"),
    ];
    let (_fixture, project) =
        created_over(&files, "@s/p", "packages/p/index.ts", &["shared/x.ts"], "shared/x.ts");
    assert_eq!(fallbacks_shadowed_by(&project, "shared/x.ts"), vec!["packages/p/index.ts"]);
}

/// An `imports` key listing `./src/x.ts` before `./gen/x.ts`: `#x` linked to
/// `gen/x.ts` moves to a created `src/x.ts`, which names it.
///
/// Control: skip the `imports` loop of `fallbacks_shadowed_by`.
#[test]
fn a_created_file_of_an_earlier_imports_target_names_the_later_one() {
    let files = [
        ("package.json", r##"{"name":"root","imports":{"#x":["./src/x.ts","./gen/x.ts"]}}"##),
        ("gen/x.ts", "export const v = 1;\n"),
    ];
    let (_fixture, project) = created_over(&files, "#x", "gen/x.ts", &["src/x.ts"], "src/x.ts");
    assert_eq!(fallbacks_shadowed_by(&project, "src/x.ts"), vec!["gen/x.ts"]);
}

/// `files` plus `importer` importing `specifier`, which names `before`; a
/// root `index.ts` is then created and `specifier` names `after`. Returns
/// that model, so a test asks it what the creation shadows.
fn root_index_created_over(
    files: &[(&str, &str)],
    importer: &str,
    specifier: &str,
    before: &str,
    after: &str,
) -> (Fixture, TsProject) {
    let resolves = |project: &TsProject| {
        resolve(project, specifier, &RelPath::new(importer)).map(|path| path.as_str().to_string())
    };
    let source = format!("import {{ v }} from \"{specifier}\";\n");
    let mut all: Vec<(&str, &str)> = files.to_vec();
    all.push((importer, &source));
    let fixture = Fixture::new(&all);
    assert_eq!(resolves(&fixture.load()).as_deref(), Some(before), "{specifier} before");
    fixture.write("index.ts", b"export const v = 2;\n");
    let project = fixture.load();
    assert_eq!(resolves(&project).as_deref(), Some(after), "{specifier} after");
    (fixture, project)
}

/// A tsconfig `paths` target `.` listed before a fallback, and a package
/// whose `main` is `../..` before its `index` convention: the import linked
/// to the fallback moves to a created root `index.ts`, which names it.
///
/// Controls: `expand_paths_candidates` or `package_entry_targets`' legacy
/// fields resolve with `paths::inside` (the import stays on the fallback);
/// `specifiers_targeting` inverts with `paths::inside` (nothing is named).
#[test]
fn a_created_root_index_names_the_fallback_of_a_paths_or_main_target_naming_the_root() {
    let tsconfig = alias_tsconfig(r#"{"~":[".","fallback/p"]}"#);
    let files = [("tsconfig.json", tsconfig.as_str()), ("fallback/p.ts", "export const v = 1;\n")];
    let (_fixture, project) = root_index_created_over(&files, MAIN, "~", "fallback/p.ts", "index.ts");
    assert_eq!(fallbacks_shadowed_by(&project, "index.ts"), vec!["fallback/p.ts"]);

    let files = [
        WORKSPACE_ROOT,
        ("packages/c/package.json", r#"{"name":"@s/c","main":"../.."}"#),
        ("packages/c/index.ts", "export const v = 1;\n"),
    ];
    let (_fixture, project) =
        root_index_created_over(&files, MAIN, "@s/c", "packages/c/index.ts", "index.ts");
    assert_eq!(fallbacks_shadowed_by(&project, "index.ts"), vec!["packages/c/index.ts"]);
}

/// An `imports` target spelled as a module name and naming the root (`.`
/// from the root package, `..\` from `sub`, `..\..` from `a/b`) listed
/// before a fallback: the import moves to a created root `index.ts`, which
/// names the fallback.
///
/// Controls: `imports_targets` resolves with `paths::inside`, or tests the
/// slash-normalised target (the import stays on the fallback);
/// `imports_specifiers_targeting` inverts with `paths::inside` (nothing is
/// named).
#[test]
fn a_created_root_index_names_the_fallback_of_an_imports_module_name_target() {
    for (manifest, json, importer, fallback) in [
        (
            "package.json",
            r##"{"name":"root","imports":{"#r":[".","./fallback/i.ts"]}}"##,
            MAIN,
            "fallback/i.ts",
        ),
        (
            "sub/package.json",
            r##"{"name":"sub","imports":{"#r":["..\\","./fc.ts"]}}"##,
            "sub/main.ts",
            "sub/fc.ts",
        ),
        (
            "a/b/package.json",
            r##"{"name":"ab","imports":{"#r":["..\\..","./ff.ts"]}}"##,
            "a/b/main.ts",
            "a/b/ff.ts",
        ),
    ] {
        let files = [(manifest, json), (fallback, "export const v = 1;\n")];
        let (_fixture, project) = root_index_created_over(&files, importer, "#r", fallback, "index.ts");
        assert_eq!(fallbacks_shadowed_by(&project, "index.ts"), vec![fallback], "{manifest}");
    }
}

/// An `imports` target spelled relatively and naming the root (`./` from
/// the root package, `../` from `sub`) names nothing, so the import stays on
/// its fallback when a root `index.ts` is created, and that is not named.
///
/// Controls: `paths::inside` keeps the root (`./` moves); the module-name
/// test ignores a leading `../` (`../` moves).
#[test]
fn a_created_root_index_leaves_a_relative_imports_target_naming_the_root_alone() {
    for (manifest, json, importer, fallback) in [
        (
            "package.json",
            r##"{"name":"root","imports":{"#r":["./","./fallback/s.ts"]}}"##,
            MAIN,
            "fallback/s.ts",
        ),
        (
            "sub/package.json",
            r##"{"name":"sub","imports":{"#r":["../","./fd.ts"]}}"##,
            "sub/main.ts",
            "sub/fd.ts",
        ),
    ] {
        let files = [(manifest, json), (fallback, "export const v = 1;\n")];
        let (_fixture, project) = root_index_created_over(&files, importer, "#r", fallback, fallback);
        assert!(!fallbacks_shadowed_by(&project, "index.ts").contains(&fallback.to_string()), "{manifest}");
    }
}

// -------------------------------------------------------------------------
// GM-666: an alias, workspace or `#` import that resolves to nothing waits at
// an address; a created file names the addresses waiting on it
// -------------------------------------------------------------------------

/// What `importer` (written in `fixture`) stores for its import of
/// `specifier` when it resolves to nothing: `(native kind, file the
/// placeholder targets)`, plus the native kinds of every node of the graph.
fn stored_placeholder(
    fixture: &Fixture,
    importer: &str,
    specifier: &str,
) -> (String, Option<String>, Vec<String>) {
    let source = fs::read_to_string(fixture.root.join(importer)).unwrap();
    let graph = TypeScriptExtractor.extract(&fixture.load(), &RelPath::new(importer), &source);
    let kinds: Vec<String> = graph.nodes.iter().filter_map(|node| node.native_kind.clone()).collect();
    let node = graph
        .nodes
        .iter()
        .find(|node| node.name == specifier && node.native_kind.is_some())
        .unwrap_or_else(|| panic!("no placeholder for {specifier}: {:?}", graph.nodes));
    let target = node.target.as_ref().map(|target| match &target.scope {
        g_mesh_plugin_sdk::wire::TargetScope::File(file) => file.clone(),
        other => panic!("not a file scope: {other:?}"),
    });
    (node.native_kind.clone().unwrap(), target, kinds)
}

/// `files` plus [`MAIN`] importing `specifier`; what [`stored_placeholder`]
/// answers for it.
fn waits(files: &[(&str, &str)], specifier: &str) -> (String, Option<String>, Vec<String>) {
    let importer = format!("import {{ v }} from \"{specifier}\";\n");
    let mut all: Vec<(&str, &str)> = files.to_vec();
    all.push((MAIN, &importer));
    stored_placeholder(&Fixture::new(&all), MAIN, specifier)
}

fn waits_at(files: &[(&str, &str)], specifier: &str) -> (String, Option<String>) {
    let (kind, target, kinds) = waits(files, specifier);
    assert!(
        !kinds.iter().any(|kind| kind == "pending_symbol"),
        "an unresolved import binds nothing: {kinds:?}"
    );
    (kind, target)
}

fn resolved(target: &str) -> (String, Option<String>) {
    ("resolved_module".to_string(), Some(target.to_string()))
}

fn external() -> (String, Option<String>) {
    ("external_module".to_string(), None)
}

/// An alias import that resolves to nothing is an unlinked `resolved_module`
/// targeted at the first base of the entry's list, with no bindings; a
/// specifier no alias, package or `#` key can name stays an
/// `external_module` with no target, also next to an unrelated alias.
///
/// Control: `record_specifier` ignores `miss_address`.
#[test]
fn an_unresolved_alias_import_waits_at_its_first_base() {
    let tsconfig = alias_tsconfig(SRC_THEN_GENERATED);
    let files = [("tsconfig.json", tsconfig.as_str())];
    assert_eq!(waits_at(&files, "@/x"), resolved("src/x"));
    assert_eq!(waits_at(&files, "react"), external());
    assert_eq!(waits_at(&files, "@other/x"), external());
    assert_eq!(waits_at(&[], "react"), external());
}

/// A bare specifier that only the catch-all `"*"` entry matches stays an
/// `external_module`: it names an npm package, not a project module.
///
/// Control: do not exclude the catch-all pattern in `waiting_address`.
#[test]
fn a_catch_all_paths_entry_leaves_a_bare_import_external() {
    let tsconfig = alias_tsconfig(r#"{"*":["src/types/*"]}"#);
    assert_eq!(waits_at(&[("tsconfig.json", tsconfig.as_str())], "react"), external());
}

/// An unresolved workspace package import waits at the first base its
/// package lists, a subpath at the first base of that subpath, and a package
/// wins over an alias of the same name.
///
/// Control: `waiting_address` skips the workspace branch.
#[test]
fn an_unresolved_workspace_package_import_waits_at_its_first_entry() {
    let manifest = r#"{"name":"@s/p","main":"lib/entry.ts"}"#;
    let files = [WORKSPACE_ROOT, ("packages/p/package.json", manifest), ("packages/p/other.ts", SRC_X)];
    assert_eq!(waits_at(&files, "@s/p"), resolved("packages/p/lib/entry.ts"));

    let tsconfig = alias_tsconfig(r#"{"@s/*":["gen/*"]}"#);
    let with_alias = [files[0], files[1], files[2], ("tsconfig.json", tsconfig.as_str())];
    assert_eq!(waits_at(&with_alias, "@s/p"), resolved("packages/p/lib/entry.ts"), "the package first");
    assert_eq!(waits_at(&with_alias, "@s/q"), resolved("gen/q"), "another name falls to the alias");
}

const SRC_X: &str = "export const o = 1;\n";

/// An unresolved `#` import waits at the first target of its `imports` key.
///
/// Control: `waiting_address` returns `None` for `#` specifiers.
#[test]
fn an_unresolved_hash_import_waits_at_its_first_target() {
    let single = [("package.json", r##"{"name":"root","imports":{"#x":"./src/x.ts"}}"##)];
    assert_eq!(waits_at(&single, "#x"), resolved("src/x.ts"));
    let list = [("package.json", r##"{"name":"root","imports":{"#x":["./src/x.ts","./gen/x.ts"]}}"##)];
    assert_eq!(waits_at(&list, "#x"), resolved("src/x.ts"));
    assert_eq!(waits_at(&list, "#nope"), external());
}

/// The offer `source_changed` makes for the first sighting of `created`
/// (written beside `files`), as the exact targets it names.
fn first_offer(files: &[(&str, &str)], created: &str) -> BTreeSet<String> {
    let mut all: Vec<(&str, &str)> = files.to_vec();
    all.push((created, "export const v = 2;\n"));
    let fixture = Fixture::new(&all);
    let mut project = fixture.load();
    offered(source_changed(&mut project, created, Some("export const v = 2;\n")))
}

/// A created file of a later alias base offers the address `@/x` waits at,
/// the first base, though `src/x.ts` is not the file created.
///
/// Control: drop the `waiting_addresses_for` extend in `source_changed`.
#[test]
fn a_created_later_alias_base_offers_the_address_waiting_at_the_first_base() {
    let tsconfig = alias_tsconfig(SRC_THEN_GENERATED);
    let offer = first_offer(&[("tsconfig.json", tsconfig.as_str())], "generated/x.ts");
    assert!(offer.contains("src/x"), "{offer:?}");
}

/// A created workspace package entry offers the address its waiting
/// importers are stored at.
///
/// Control: the `waiting_addresses_for` revert above.
#[test]
fn a_created_package_entry_offers_the_address_waiting_at_it() {
    let files = [WORKSPACE_ROOT, ("packages/p/package.json", r#"{"name":"@s/p","main":"lib/entry.ts"}"#)];
    let offer = first_offer(&files, "packages/p/lib/entry.ts");
    assert!(offer.contains("packages/p/lib/entry.ts"), "{offer:?}");

    // Without entry fields the waiting address is the first convention base,
    // not the created path.
    let bare = [
        WORKSPACE_ROOT,
        ("packages/q/package.json", r#"{"name":"@s/q"}"#),
        // The model reads a package.json only in a directory holding a file.
        ("packages/q/other.ts", SRC_X),
    ];
    let mut all = bare.to_vec();
    all.push(("packages/q/src/index.ts", SRC_X));
    let fixture = Fixture::new(&all);
    let project = fixture.load();
    let waiting = resolve_miss(&fixture, &project, "@s/q");
    let offer = first_offer(&bare, "packages/q/src/index.ts");
    assert!(offer.contains(&waiting), "{waiting} not in {offer:?}");
}

/// The address an importer of `specifier` waited at before the file was
/// created: stored by a model without any file of the package's entries.
fn resolve_miss(fixture: &Fixture, _project: &TsProject, specifier: &str) -> String {
    fixture.remove("packages/q/src/index.ts");
    let importer = format!("import {{ v }} from \"{specifier}\";\n");
    fixture.write(MAIN, importer.as_bytes());
    let (_, target, _) = stored_placeholder(fixture, MAIN, specifier);
    fixture.write("packages/q/src/index.ts", SRC_X.as_bytes());
    target.expect("an address")
}

/// With a nested config and a root one both mapping `@/*`, a file under the
/// nested config's base offers the nested address `apps/web/src/x`, which an
/// importer under `apps/web` waits at.
///
/// Control: ask only the root config in `derive_specifiers`.
#[test]
fn a_created_file_offers_the_address_of_a_nested_config() {
    let root = alias_tsconfig(r#"{"@/*":["src/*"]}"#);
    let nested = r#"{"compilerOptions":{"baseUrl":".","paths":{"@/*":["src/*"]}}}"#;
    let files = [
        ("tsconfig.json", root.as_str()),
        ("apps/web/tsconfig.json", nested),
        ("apps/web/other.ts", SRC_X),
        ("src/other.ts", SRC_X),
    ];
    let offer = first_offer(&files, "apps/web/src/x.ts");
    assert!(offer.contains("apps/web/src/x"), "{offer:?}");
}

/// Every selector `source_changed` returns is an exact `File` target, which
/// core answers by keyed lookup: never a specifier or prefix selector, which
/// would make it scan every import.
#[test]
fn every_selector_a_create_returns_is_an_exact_file_target() {
    let tsconfig = alias_tsconfig(SRC_THEN_GENERATED);
    let files = [
        ("tsconfig.json", tsconfig.as_str()),
        WORKSPACE_ROOT,
        ("packages/p/package.json", r#"{"name":"@s/p"}"#),
        ("package.json", r##"{"name":"root","workspaces":["packages/*"],"imports":{"#x":"./src/x.ts"}}"##),
    ];
    for created in ["generated/x.ts", "src/x.ts", "packages/p/src/index.ts"] {
        let mut all: Vec<(&str, &str)> = files[..1].to_vec();
        all.extend_from_slice(&files[2..]);
        all.push((created, "export const v = 2;\n"));
        let fixture = Fixture::new(&all);
        let mut project = fixture.load();
        let delta = source_changed(&mut project, created, Some("export const v = 2;\n"));
        let Some(ResolutionDelta::Affected { files, imports }) = delta else {
            panic!("{created}: {delta:?}");
        };
        assert!(files.is_empty(), "{created}");
        assert!(!imports.is_empty(), "{created}");
        for selector in &imports {
            assert!(
                matches!(
                    &selector.by,
                    ImportMatch::Target { scope_kind: TargetScopeKind::File, matcher: Matcher::Exact(_) }
                ),
                "{created}: {selector:?}"
            );
        }
    }
}

/// A package whose entry exists does not offer that entry when another file
/// of the package is created: no import can wait at a file that exists, and
/// the key would select every importer of the package.
///
/// Control: remove the existence filter in `waiting_addresses_for`.
#[test]
fn a_created_package_file_does_not_offer_the_existing_entry() {
    let files = [
        WORKSPACE_ROOT,
        ("packages/p/package.json", r#"{"name":"@s/p","exports":"./src/index.ts"}"#),
        ("packages/p/src/index.ts", "export const v = 1;\n"),
    ];
    let offer = first_offer(&files, "packages/p/src/other.ts");
    assert!(!offer.contains("packages/p/src/index.ts"), "{offer:?}");
}

/// Under `@/*: ["src/*", "generated/*"]` with `src/x.ts` existing, a created
/// `generated/x.ts` does not offer `src/x.ts`.
///
/// Control: the existence-filter revert above.
#[test]
fn a_created_later_alias_base_does_not_offer_an_existing_first_base() {
    let tsconfig = alias_tsconfig(SRC_THEN_GENERATED);
    let files = [("tsconfig.json", tsconfig.as_str()), ("src/x.ts", "export const v = 1;\n")];
    let offer = first_offer(&files, "generated/x.ts");
    assert!(!offer.contains("src/x.ts"), "{offer:?}");
}

/// The existence filter keeps the file's own path, and an address created in
/// the same batch is still offered by its own event: `src/x.ts` and
/// `generated/x.ts` both exist in the model, the event of the later base
/// does not name `src/x.ts` while the event of `src/x.ts` offers itself.
///
/// Control: the existence-filter revert above, without its `a != path`
/// guard (`src/x.ts` is no longer offered).
#[test]
fn the_existence_filter_keeps_the_created_path_itself() {
    let tsconfig = alias_tsconfig(r#"{"@/*":["src/*"]}"#);
    let offer = first_offer(&[("tsconfig.json", tsconfig.as_str())], "src/x.ts");
    assert!(offer.contains("src/x.ts"), "{offer:?}");

    let both = alias_tsconfig(SRC_THEN_GENERATED);
    let files = [("tsconfig.json", both.as_str()), ("generated/x.ts", "export const v = 1;\n")];
    let offer = first_offer(&files, "src/x.ts");
    assert!(offer.contains("src/x.ts"), "{offer:?}");
}

/// A wildcard `paths` entry with a static target, and an `imports` key with
/// one, offer that target when it is the created file: an import of
/// `@env/a` waits at `src/env.ts`, an address equal to the path.
///
/// Control: remove the static-target offer (`static_targets_naming`).
#[test]
fn a_created_static_alias_target_offers_its_own_path() {
    let tsconfig = alias_tsconfig(r#"{"@env/*":["src/env.ts"]}"#);
    let offer = first_offer(&[("tsconfig.json", tsconfig.as_str())], "src/env.ts");
    assert!(offer.contains("src/env.ts"), "paths: {offer:?}");

    let imports = [("package.json", r##"{"name":"root","imports":{"#env/*":"./src/env.ts"}}"##)];
    let offer = first_offer(&imports, "src/env.ts");
    assert!(offer.contains("src/env.ts"), "imports: {offer:?}");
}

// -------------------------------------------------------------------------
// source_changed: a `paths` target that climbs out of its capture
// -------------------------------------------------------------------------

/// The selectors of `delta` that are target prefixes (`StartsWith`).
fn prefixes(delta: &Option<ResolutionDelta>) -> Vec<String> {
    let Some(ResolutionDelta::Affected { imports, .. }) = delta else { return Vec::new() };
    imports
        .iter()
        .filter_map(|selector| match &selector.by {
            ImportMatch::Target { matcher: Matcher::StartsWith(prefix), .. } => Some(prefix.clone()),
            _ => None,
        })
        .collect()
}

/// Whether `delta` selects an import stored as targeting `target` (a linked
/// file or the address a waiting import sits at).
fn selects_target(delta: &Option<ResolutionDelta>, target: &str) -> bool {
    let Some(ResolutionDelta::Affected { imports, .. }) = delta else { return false };
    imports.iter().any(|selector| {
        matches!(&selector.by, ImportMatch::Target { scope_kind: TargetScopeKind::File, matcher } if matcher.matches(target))
    })
}

/// `files` (a tsconfig whose `paths` are `paths`, plus [`MAIN`] importing
/// `specifier`): the importer targets `stored` before `created` is
/// written, what `specifier` names afterwards, and the delta the plugin
/// answers for the create.
///
/// An importer already linked stores its file; a waiting one stores the
/// address it waits at.
fn climbing_create(
    paths: &str,
    extra: &[(&str, &str)],
    specifier: &str,
    stored: (&str, &str),
    created: &str,
    after: &str,
) -> Option<ResolutionDelta> {
    let tsconfig = alias_tsconfig(paths);
    let importer = format!("import {{ v }} from \"{specifier}\";\n");
    let mut files: Vec<(&str, &str)> = vec![("tsconfig.json", tsconfig.as_str()), (MAIN, importer.as_str())];
    files.extend_from_slice(extra);
    let fixture = Fixture::new(&files);
    let project = fixture.load();
    let (kind, target) = stored;
    if kind == "linked" {
        assert_eq!(resolves_to(&project, specifier).as_deref(), Some(target), "{specifier} before");
    } else {
        assert_eq!(resolves_to(&project, specifier), None, "{specifier} before");
        assert_eq!(waits_at(&files, specifier), resolved(target), "{specifier} waits");
    }
    fixture.write(created, b"export const v = 2;\n");
    let mut project = fixture.load();
    assert_eq!(resolves_to(&project, specifier).as_deref(), Some(after), "{specifier} after");
    source_changed(&mut project, created, Some("export const v = 2;\n"))
}

/// `["./*/..", "./gen/*"]`: `@m/lib/x` linked to `gen/lib/x.ts` moves to a
/// created `lib.ts` (`./lib/x/..`), a target no specifier derived from
/// `lib.ts` names. The delta selects it by the prefix `gen/lib/` of the
/// other target, and `source_changed` offers that prefix.
///
/// Control: `climbing_target_prefixes` returns no keys.
#[test]
fn a_created_file_a_climbing_target_reaches_selects_the_importers_linked_by_another_target() {
    let delta = climbing_create(
        r#"{"@m/*":["./*/..","./gen/*"]}"#,
        &[("gen/lib/x.ts", "export const v = 1;\n")],
        "@m/lib/x",
        ("linked", "gen/lib/x.ts"),
        "lib.ts",
        "lib.ts",
    );
    assert!(prefixes(&delta).iter().any(|prefix| prefix == "gen/lib/"), "{delta:?}");
    assert!(selects_target(&delta, "gen/lib/x.ts"), "{delta:?}");
}

/// `["./gen/*", "./*/.."]`: `@m/lib/x` waits at `gen/lib/x` (its first
/// base) and links to a created `lib.ts`, which no finite list of exact
/// keys names: the prefix selector does.
///
/// Control: `climbing_target_prefixes` returns no keys.
#[test]
fn a_created_file_a_climbing_target_reaches_selects_the_importers_waiting_at_another_target() {
    let delta = climbing_create(
        r#"{"@m/*":["./gen/*","./*/.."]}"#,
        &[],
        "@m/lib/x",
        ("waiting", "gen/lib/x"),
        "lib.ts",
        "lib.ts",
    );
    assert!(selects_target(&delta, "gen/lib/x"), "{delta:?}");
}

/// A partial head (`./src/p*/..`, capture `x` -> `src`) and a root one
/// (`./p*/..`, capture `x` -> the root) climb out of the whole capture:
/// the created `src/index.ts` (or root `index.ts`) takes `@m/x` over from
/// `gen/x.ts`.
///
/// Control: `Climb::consumes_capture_at` answers false.
#[test]
fn a_climb_that_consumes_a_partial_head_capture_selects_the_importers_of_the_other_target() {
    for (paths, created) in [
        (r#"{"@m/*":["./src/p*/..","./gen/*"]}"#, "src/index.ts"),
        (r#"{"@m/*":["./p*/..","./gen/*"]}"#, "index.ts"),
    ] {
        let delta = climbing_create(
            paths,
            &[("gen/x.ts", "export const v = 1;\n")],
            "@m/x",
            ("linked", "gen/x.ts"),
            created,
            created,
        );
        assert!(selects_target(&delta, "gen/x.ts"), "{paths} {created}: {delta:?}");
    }
}

/// A climb deeper than the capture (`./src/a/*/../..`, capture `x` ->
/// `src`) reaches an ancestor of the head's directory: `src/index.ts` takes
/// `@m/x` over from `gen/x.ts`.
///
/// Control: `Climb::consumes_capture_at` answers false.
#[test]
fn a_climb_deeper_than_its_capture_selects_the_importers_of_the_other_target() {
    let delta = climbing_create(
        r#"{"@m/*":["./src/a/*/../..","./gen/*"]}"#,
        &[("gen/x.ts", "export const v = 1;\n")],
        "@m/x",
        ("linked", "gen/x.ts"),
        "src/index.ts",
        "src/index.ts",
    );
    assert!(selects_target(&delta, "gen/x.ts"), "{delta:?}");
}

/// An exact entry next to the climbing wildcard: `@m/lib/special` linked to
/// `special.ts` through `./special` moves to a created `lib.ts` (the
/// wildcard's `./lib/special/..` comes first). The exact entry's own target
/// is offered, not only an importer waiting at it.
///
/// Control: `offer_family` skips the exact entries.
#[test]
fn an_exact_entry_next_to_a_climbing_target_selects_the_importers_linked_to_its_file() {
    let delta = climbing_create(
        r#"{"@m/*":["./*/.."],"@m/lib/special":["./special"]}"#,
        &[("special.ts", "export const v = 1;\n")],
        "@m/lib/special",
        ("linked", "special.ts"),
        "lib.ts",
        "lib.ts",
    );
    assert!(selects_target(&delta, "special.ts"), "{delta:?}");
}

/// A second target that climbs too (`./*/../../x`, capture `lib/y` -> `x`):
/// `@m/lib/y` linked to `x.ts` moves to a created `lib.ts`.
///
/// Control: `offer_target` treats every target as non-climbing.
#[test]
fn another_climbing_target_selects_the_importers_it_names_through_its_own_climb() {
    let delta = climbing_create(
        r#"{"@m/*":["./*/..","./*/../../x"]}"#,
        &[("x.ts", "export const v = 1;\n")],
        "@m/lib/y",
        ("linked", "x.ts"),
        "lib.ts",
        "lib.ts",
    );
    assert!(selects_target(&delta, "x.ts"), "{delta:?}");
}

/// A config without a `*`-then-`..` target (also one with `..` elsewhere)
/// adds no prefix selector, and a root index under a climbing config never
/// emits the empty prefix, which would select every import.
///
/// Control: `climbing_target_prefixes` emits a prefix for every config.
#[test]
fn an_ordinary_config_adds_no_prefix_selector_and_none_is_ever_empty() {
    for paths in [
        r#"{"@/*":["./src/*","./gen/*"]}"#,
        r#"{"@/*":["../lib/*"],"x":["./a/../b"]}"#,
        r#"{"@m/*":["./*/..","./*"]}"#,
        r#"{"@m/*":["./*/..","./"]}"#,
    ] {
        let tsconfig = alias_tsconfig(paths);
        let fixture =
            Fixture::new(&[("tsconfig.json", tsconfig.as_str()), ("index.ts", ""), ("src/a.ts", "")]);
        let mut project = fixture.load();
        for path in ["index.ts", "src/a.ts", "src/index.ts"] {
            let keys = climbing_target_prefixes(&project, path);
            assert!(keys.prefixes.iter().all(|prefix| !prefix.is_empty()), "{paths} {path}: {keys:?}");
            let delta = source_changed(&mut project, path, Some(""));
            assert!(prefixes(&delta).iter().all(|prefix| !prefix.is_empty()), "{paths} {path}: {delta:?}");
            if paths.starts_with(r#"{"@/*":["#) {
                assert_eq!(keys, Default::default(), "{paths} {path}");
                assert!(prefixes(&delta).is_empty(), "{paths} {path}: {delta:?}");
            }
        }
    }
}

// -------------------------------------------------------------------------
// GM-676: an unresolved import also waits at the static targets of the
// wildcard entries matching it
// -------------------------------------------------------------------------

const ENV_FALLBACK: &str = r#"{"@env/*":["generated/*","src/env.ts"]}"#;

/// The `resolved_module` placeholder [`MAIN`] stores for its import of
/// `specifier` (written beside `files`): its file scope and its extra
/// waiting scopes. `None` when the import is an `external_module`.
fn waiting_scopes(files: &[(&str, &str)], specifier: &str) -> Option<(String, Vec<String>)> {
    let importer = format!("import {{ v }} from \"{specifier}\";\n");
    let mut all: Vec<(&str, &str)> = files.to_vec();
    all.push((MAIN, &importer));
    let fixture = Fixture::new(&all);
    let graph = TypeScriptExtractor.extract(&fixture.load(), &RelPath::new(MAIN), &importer);
    let node = graph.nodes.iter().find(|node| node.native_kind.as_deref() == Some("resolved_module"))?;
    let target = node.target.as_ref().expect("a resolved_module carries a target");
    let scope = match &target.scope {
        g_mesh_plugin_sdk::wire::TargetScope::File(file) => file.clone(),
        other => panic!("not a file scope: {other:?}"),
    };
    Some((scope, target.also_scopes.clone()))
}

fn scopes(primary: &str, also: &[&str]) -> Option<(String, Vec<String>)> {
    Some((primary.to_string(), also.iter().map(|scope| scope.to_string()).collect()))
}

/// `@env/a` under `["generated/*", "src/env.ts"]` waits at `generated/a`
/// (its first base) and also at `src/env.ts`, whose create derives no
/// specifier.
///
/// Control: `miss_address` returns no `also`.
#[test]
fn an_unresolved_alias_import_also_waits_at_the_static_target_of_its_entry() {
    let tsconfig = alias_tsconfig(ENV_FALLBACK);
    assert_eq!(
        waiting_scopes(&[("tsconfig.json", tsconfig.as_str())], "@env/a"),
        scopes("generated/a", &["src/env.ts"])
    );
}

/// No extra scope when the entry has no static target, when the only static
/// target is the primary, when only the catch-all `"*"` lists one, when the
/// import resolves, or for a relative miss.
///
/// Controls: drop `is_wildcard_entry`'s catch-all exclusion from
/// `static_fallbacks` (the catch-all case gains `src/env.ts`); drop the
/// `also.retain(!= primary)` in `miss_address` (the static-first case lists
/// its primary).
#[test]
fn an_import_without_a_further_static_target_waits_nowhere_else() {
    let cases = [
        (r#"{"@env/*":["generated/*"]}"#, "generated/a"),
        (r#"{"@env/*":["src/env.ts","generated/*"]}"#, "src/env.ts"),
        (r#"{"@env/*":["generated/*"],"*":["gen/*","src/env.ts"]}"#, "generated/a"),
    ];
    for (paths, primary) in cases {
        let tsconfig = alias_tsconfig(paths);
        assert_eq!(
            waiting_scopes(&[("tsconfig.json", tsconfig.as_str())], "@env/a"),
            scopes(primary, &[]),
            "{paths}"
        );
    }

    let tsconfig = alias_tsconfig(ENV_FALLBACK);
    let resolving = [("tsconfig.json", tsconfig.as_str()), ("generated/a.ts", SRC_X)];
    assert_eq!(waiting_scopes(&resolving, "@env/a"), scopes("generated/a.ts", &[]), "it resolves");

    let relative =
        waiting_scopes(&[("tsconfig.json", tsconfig.as_str())], "./missing").expect("a resolved_module");
    assert!(relative.1.is_empty(), "a relative miss: {relative:?}");
}

/// Several static targets are all listed, in declaration order and once
/// each; one written without extension (`src/env`) is kept as written, and
/// it is exactly the key the create of `src/env.ts` offers, as `lib/env.ts`
/// is for its own create.
///
/// Controls: `miss_address` returns no `also`; the static-target offer
/// (`static_targets_naming`) removed (the offers lose both keys).
#[test]
fn every_static_target_is_a_waiting_scope_the_create_of_its_file_offers() {
    let tsconfig = alias_tsconfig(r#"{"@env/*":["generated/*","src/env","lib/env.ts","src/env"]}"#);
    let files = [("tsconfig.json", tsconfig.as_str())];
    let (primary, also) = waiting_scopes(&files, "@env/a").expect("a resolved_module");
    assert_eq!(primary, "generated/a");
    assert_eq!(also, vec!["src/env".to_string(), "lib/env.ts".to_string()]);

    let offer = first_offer(&files, "src/env.ts");
    assert!(offer.contains(&also[0]), "{offer:?}");
    let offer = first_offer(&files, "lib/env.ts");
    assert!(offer.contains(&also[1]), "{offer:?}");
}

/// Two wildcard entries matching one specifier that list the same static
/// target give it once.
///
/// Control: push without the `contains` check in `static_fallbacks`.
#[test]
fn a_static_target_of_two_matching_entries_is_listed_once() {
    let tsconfig = alias_tsconfig(r#"{"@env/*":["generated/*","src/env.ts"],"@*":["other/*","src/env.ts"]}"#);
    let (_, also) =
        waiting_scopes(&[("tsconfig.json", tsconfig.as_str())], "@env/a").expect("a resolved_module");
    assert_eq!(also, vec!["src/env.ts".to_string()]);
}

/// A `#` specifier (`#env/a.ts`: an `imports` target is used as written,
/// with no extension probing) under a wildcard `imports` key whose list
/// holds a static target also waits there (package.json `imports`, like `paths`); a key
/// whose static target comes first waits only there.
///
/// Control: drop the `#` arm of `static_fallbacks` (return empty).
#[test]
fn an_unresolved_hash_import_also_waits_at_the_static_target_of_its_key() {
    let later =
        [("package.json", r##"{"name":"root","imports":{"#env/*":["./generated/*","./src/env.ts"]}}"##)];
    let (primary, also) = waiting_scopes(&later, "#env/a.ts").expect("a resolved_module");
    assert_eq!(also, vec!["src/env.ts".to_string()], "primary {primary}");
    assert_ne!(primary, "src/env.ts");

    let first =
        [("package.json", r##"{"name":"root","imports":{"#env/*":["./src/env.ts","./generated/*"]}}"##)];
    assert_eq!(waiting_scopes(&first, "#env/a.ts"), scopes("src/env.ts", &[]));
}

/// A two-`*` paths target substitutes only its first `*` (tsc TS5062), on
/// both sides of a waiting key: `@env/a` under `["generated/*-*",
/// "src/env.ts"]` waits at `generated/a-*` (record), and the create of a
/// literal `generated/a-*.ts` offers exactly that key (create); the static
/// target stays a waiting scope its own create offers.
///
/// Control: `expand_paths_candidates` replaces every `*` (the record side
/// waits at `generated/a-a`, which no create offers).
/// Unix only (GM-684): the fixture writes a file named with `*`, which
/// Windows forbids in a file name, so the shape cannot occur there.
#[cfg(unix)]
#[test]
fn a_two_star_paths_target_waits_at_the_key_its_create_offers() {
    let tsconfig = alias_tsconfig(r#"{"@env/*":["generated/*-*","src/env.ts"]}"#);
    let files = [("tsconfig.json", tsconfig.as_str())];
    assert_eq!(waiting_scopes(&files, "@env/a"), scopes("generated/a-*", &["src/env.ts"]));

    let offer = first_offer(&files, "generated/a-*.ts");
    assert!(offer.contains("generated/a-*"), "{offer:?}");
    let offer = first_offer(&files, "src/env.ts");
    assert!(offer.contains("src/env.ts"), "{offer:?}");
}
