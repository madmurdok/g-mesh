//! The plugin answers `unchanged` to a version-only edit of a workspace
//! member's `package.json`, through the real `g-mesh plugins check` and its
//! `capabilities.resolution-delta-version-bump` leg.
//!
//! [`PluginCheck`](g_mesh_plugin_sdk::testing::PluginCheck) writes a manifest
//! that never declares `resolution_delta`, under which that leg is a SKIP, so
//! this test runs the kit itself over the shipped `plugin.toml`, with
//! `semantic_pass` off (no language server) and the command pointed at the
//! cargo-built binary. `g-mesh` is found as the kit finds it: `G_MESH_BIN`
//! if set, else beside this crate's binary (`cargo build -p g-mesh`).

use std::path::{Path, PathBuf};
use std::process::Command;

use g_mesh_plugin_sdk::testing::G_MESH_BIN_ENV;
use g_mesh_plugin_sdk::MANIFEST_PATH_ENV;

const MANIFEST: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml"));
const BINARY: &str = env!("CARGO_BIN_EXE_g-mesh-plugin-typescript");
const RESOLUTION_DELTA: &str = "capabilities.resolution-delta-version-bump";

/// A directory removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!("g-mesh-ts-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Scratch(root)
    }

    fn write(&self, path: &str, contents: &str) -> PathBuf {
        let full = self.0.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, contents).unwrap();
        full
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn core_binary() -> PathBuf {
    if let Some(explicit) = std::env::var_os(G_MESH_BIN_ENV).filter(|value| !value.is_empty()) {
        return PathBuf::from(explicit);
    }
    let name = if cfg!(windows) { "g-mesh.exe" } else { "g-mesh" };
    let beside = Path::new(BINARY).parent().expect("the plugin binary has a directory").join(name);
    assert!(beside.is_file(), "no g-mesh at {} - build it with `cargo build -p g-mesh`", beside.display());
    beside
}

/// The verdict the report gives check `id`, from its `  PASS  <id>` line.
fn verdict<'a>(stdout: &'a str, id: &str) -> Option<&'a str> {
    stdout.lines().find_map(|line| {
        let rest = line.strip_prefix("  ")?;
        ["PASS", "FAIL", "SKIP"].into_iter().find(|word| {
            rest.strip_prefix(word)
                .and_then(|tail| tail.strip_prefix("  "))
                .and_then(|tail| tail.split_whitespace().next())
                == Some(id)
        })
    })
}

/// A pnpm workspace whose one member, `packages/geom`, has a `package.json`
/// with an entry point and no `version`: the shallowest watched file the bump
/// can edit is that member manifest, which the plugin projects into its
/// facts. The report names the bumped file and the answer, and the fixture
/// is left as it was.
///
/// Control: project the whole manifest in `facts::package_facts` (the bump
/// answers `affected`: FAIL).
#[test]
fn a_version_bump_of_a_workspace_members_package_json_answers_unchanged() {
    let fixture = Scratch::new("version-bump-fixture");
    fixture.write("pnpm-workspace.yaml", "packages:\n  - \"packages/*\"\n");
    let package_json = fixture.write(
        "packages/geom/package.json",
        "{\n  \"name\": \"@fx/geom\",\n  \"main\": \"./src/index.ts\"\n}\n",
    );
    fixture.write("packages/geom/src/index.ts", "export const origin = 0;\n");
    fixture.write("src/main.ts", "import { origin } from \"@fx/geom\";\nexport const here = origin;\n");
    let before = std::fs::read(&package_json).unwrap();

    assert!(MANIFEST.contains("resolution_delta = true"), "the shipped manifest declares resolution_delta");
    assert!(MANIFEST.contains("semantic_pass = true"), "the shipped manifest's capability line moved");
    let command = "command = \"${G_MESH_BIN_DIR}/g-mesh-plugin-typescript\"";
    assert!(MANIFEST.contains(command), "the shipped manifest's spawn command moved");
    let plugins = Scratch::new("version-bump-plugin");
    let manifest = plugins.write(
        "typescript/plugin.toml",
        &MANIFEST
            .replace("semantic_pass = true", "semantic_pass = false")
            .replace(command, &format!("command = {BINARY:?}")),
    );

    let output = Command::new(core_binary())
        .args(["plugins", "check"])
        .arg(manifest.parent().unwrap())
        .arg("--fixture")
        .arg(&fixture.0)
        .env(MANIFEST_PATH_ENV, &manifest)
        .output()
        .expect("g-mesh plugins check runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report = format!("{stdout}\nstderr:\n{}", String::from_utf8_lossy(&output.stderr));

    assert_eq!(verdict(&stdout, RESOLUTION_DELTA), Some("PASS"), "{report}");
    assert!(stdout.contains("resolution-delta: version bump of packages/geom/package.json"), "{report}");
    assert!(stdout.contains(r#"resolution-delta: resolutionChanged -> {"kind":"unchanged"}"#), "{report}");
    assert_eq!(std::fs::read(&package_json).unwrap(), before, "the kit must never modify the fixture");
}
