//! `g-mesh model fetch` and `g-mesh model status` under each rerank variant
//! setting, as a subprocess with its own home: the variant comes from the
//! process environment and the global config, which only a fresh process
//! reads as the product does.
//!
//! No network: every model file is placed at its pinned size first, and
//! `fetch` keeps a file of its pinned size.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use g_mesh::testkit::embedding::model::MODEL_DIR_ENV;
use g_mesh::testkit::embedding::rerank::{RERANK_ENV, RERANK_MODEL_DIR_ENV, RERANK_MODEL_ENV};

const BIN: &str = env!("CARGO_BIN_EXE_g-mesh");

const RERANK_SOURCE: &str = include_str!("../../../core-embed/src/rerank.rs");
const EMBEDDING_SOURCE: &str = include_str!("../../../core-embed/src/model.rs");
const MODEL_CLI_SOURCE: &str = include_str!("../../src/cli/model.rs");

#[cfg(unix)]
const L6_DIR_NAME: &str = "ms-marco-MiniLM-L6-v2";

fn size(text: &str) -> u64 {
    text.trim()
        .trim_end_matches([',', ';'])
        .replace('_', "")
        .parse()
        .unwrap_or_else(|_| panic!("not a size: {text}"))
}

/// `field`'s value in the `spec` (`L6`, `QAT`) `VariantSpec` of the rerank
/// module.
fn spec_size(spec: &str, field: &str) -> u64 {
    let prefix = format!("{field}: ");
    let header = format!("pub const {spec}: VariantSpec");
    RERANK_SOURCE
        .lines()
        .skip_while(|line| !line.starts_with(&header))
        .take_while(|line| *line != "};")
        .find_map(|line| line.trim().strip_prefix(&prefix).map(size))
        .unwrap_or_else(|| panic!("no `{prefix}` in rerank.rs's {spec}"))
}

/// `field`'s quoted string value in the `spec` `VariantSpec` of the rerank
/// module.
fn spec_str(spec: &str, field: &str) -> String {
    let prefix = format!("{field}: \"");
    let header = format!("pub const {spec}: VariantSpec");
    RERANK_SOURCE
        .lines()
        .skip_while(|line| !line.starts_with(&header))
        .take_while(|line| *line != "};")
        .find_map(|line| {
            line.trim().strip_prefix(&prefix).map(|rest| rest.trim_end_matches("\",").to_string())
        })
        .unwrap_or_else(|| panic!("no `{prefix}` in rerank.rs's {spec}"))
}

fn l6_size(field: &str) -> u64 {
    spec_size("L6", field)
}

/// The embedding model's (`model.onnx`, `tokenizer.json`) pinned sizes.
fn embedding_sizes() -> [(&'static str, u64); 2] {
    let onnx = EMBEDDING_SOURCE
        .lines()
        .find_map(|line| line.strip_prefix("pub const DEFAULT_ONNX_SIZE: u64 = ").map(size))
        .expect("DEFAULT_ONNX_SIZE in embedding/model.rs");
    let tokenizer = MODEL_CLI_SOURCE
        .lines()
        .skip_while(|line| !line.starts_with("const FILES: [RemoteFile; 2]"))
        .take_while(|line| *line != "];")
        .filter_map(|line| line.trim().strip_prefix("size: "))
        .nth(1)
        .map(size)
        .expect("the tokenizer's size in cli/model.rs's FILES");
    [("model.onnx", onnx), ("tokenizer.json", tokenizer)]
}

fn place(dir: &Path, files: [(&str, u64); 2]) {
    std::fs::create_dir_all(dir).unwrap();
    for (name, size) in files {
        File::create(dir.join(name)).unwrap().set_len(size).unwrap();
    }
}

/// A home of its own: `~/.g-mesh` (the global config, the rerank models'
/// default directories) and the embedding model, present at its sizes. `HOME`
/// redirects the home directory on Unix only.
struct Home {
    home: tempfile::TempDir,
    cwd: tempfile::TempDir,
    embedding_dir: PathBuf,
}

impl Home {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let embedding_dir = home.path().join("embedding");
        place(&embedding_dir, embedding_sizes());
        Self { home, cwd: tempfile::tempdir().unwrap(), embedding_dir }
    }

    fn g_mesh_home(&self) -> PathBuf {
        self.home.path().join(".g-mesh")
    }

    #[cfg(unix)]
    fn rerank_dir(&self, dir_name: &str) -> PathBuf {
        self.g_mesh_home().join("models").join(dir_name)
    }

    fn place_l6(&self, dir: &Path) {
        place(dir, [("model.onnx", l6_size("onnx_size")), ("tokenizer.json", l6_size("tokenizer_size"))]);
    }

    /// `qat`'s files in a directory of their own, as the measurement setup
    /// keeps them (its only copy while it is unpublished).
    fn place_qat(&self) -> PathBuf {
        let dir = self.home.path().join("qat");
        place(
            &dir,
            [
                ("model.onnx", spec_size("QAT", "onnx_size")),
                ("tokenizer.json", spec_size("QAT", "tokenizer_size")),
            ],
        );
        dir
    }

    #[cfg(unix)]
    fn write_global_config(&self, toml: &str) {
        std::fs::create_dir_all(self.g_mesh_home()).unwrap();
        std::fs::write(self.g_mesh_home().join("config.toml"), toml).unwrap();
    }

    /// `g-mesh model <args>` with `env` set over a clean rerank setting.
    /// `HOME` redirects `dirs::home_dir` on Unix only; on Windows the real
    /// profile directory is used.
    fn model(&self, args: &[&str], env: &[(&str, &Path)]) -> Output {
        let mut command = Command::new(BIN);
        command
            .arg("model")
            .args(args)
            .current_dir(self.cwd.path())
            .env("HOME", self.home.path())
            .env("G_MESH_HOME", self.g_mesh_home())
            .env(MODEL_DIR_ENV, &self.embedding_dir)
            // Unreachable base URL: a download from it fails. The rerank models
            // still fall back to their own host when their files are missing.
            .env("G_MESH_MODEL_BASE_URL", "http://127.0.0.1:9")
            .env_remove(RERANK_ENV)
            .env_remove(RERANK_MODEL_ENV)
            .env_remove(RERANK_MODEL_DIR_ENV)
            .env_remove("G_MESH_RERANK_BETA");
        for (name, value) in env {
            command.env(name, value);
        }
        command.output().expect("failed to run `g-mesh model`")
    }
}

fn stdout_of(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "exit {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}", output.status.code());
    stdout
}

// `dirs::home_dir` ignores `HOME` on Windows, so the default rerank model
// directory cannot be redirected there: the tests below that rely on it run
// on Unix only.
/// The environment's `l6` beats the config's `qat`: no note.
#[test]
#[cfg(unix)]
fn the_environment_variant_beats_the_global_config() {
    let home = Home::new();
    home.place_l6(&home.rerank_dir(L6_DIR_NAME));
    home.write_global_config("[rerank]\nmodel = \"qat\"\n");
    let stdout = stdout_of(&home.model(&["fetch"], &[(RERANK_MODEL_ENV, Path::new("l6"))]));
    assert!(!stdout.contains("not published"), "{stdout}");
    assert!(stdout.contains("rerank model l6 ready in"), "{stdout}");
}

/// With no variant set, `G_MESH_RERANK_MODEL_DIR` is where the default `qat`
/// is fetched and reported.
#[test]
fn a_rerank_directory_with_no_variant_set_holds_the_default_qat() {
    let home = Home::new();
    let own = home.place_qat();
    let stdout = stdout_of(&home.model(&["fetch"], &[(RERANK_MODEL_DIR_ENV, &own)]));
    assert!(stdout.contains(&format!("rerank model qat ready in {}", own.display())), "{stdout}");
    assert_eq!(stdout.matches("already present").count(), 4, "{stdout}");
    assert!(!stdout.contains("not published"), "{stdout}");

    let status = stdout_of(&home.model(&["status"], &[(RERANK_MODEL_DIR_ENV, &own)]));
    assert!(status.contains(&format!("directory: {}", own.display())), "{status}");
    assert!(status.contains("search_code can rerank with this model"), "{status}");
}

fn onnx_len(dir: &Path) -> u64 {
    std::fs::metadata(dir.join("model.onnx")).unwrap().len()
}

/// `G_MESH_RERANK_MODEL_DIR` holding the other variant's files: `l6`
/// selected over `qat`'s files, and the default `qat` over `l6`'s. `model
/// fetch` refuses before replacing anything and says why.
///
/// *Control:* drop the `other_variant_in` check in `fetch_rerank` -> the
/// fetch starts replacing the held `model.onnx` (and fails on the dead
/// mirror without the refusal).
#[test]
fn fetch_never_replaces_another_variants_model() {
    let home = Home::new();
    let qat_dir = home.place_qat();
    let l6_dir = home.home.path().join("my-l6");
    home.place_l6(&l6_dir);
    for (variant, dir, held, wanted, size) in [
        (Some("l6"), &qat_dir, "qat", "l6", spec_size("QAT", "onnx_size")),
        (None, &l6_dir, "l6", "qat", l6_size("onnx_size")),
    ] {
        let mut env = vec![(RERANK_MODEL_DIR_ENV, dir.as_path())];
        if let Some(variant) = variant {
            env.push((RERANK_MODEL_ENV, Path::new(variant)));
        }
        let output = home.model(&["fetch"], &env);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{variant:?}: {stdout}\n{stderr}");
        assert!(
            stderr.contains(&format!("{} holds rerank model {held}, not {wanted}", dir.display())),
            "{variant:?}: {stderr}"
        );
        assert!(!stdout.contains("replacing") && !stdout.contains("downloading model.onnx"), "{stdout}");
        assert_eq!(onnx_len(dir), size);
    }
}

/// With no variant set, `model status` reports `qat` at its pinned
/// repository and revision, in `qat`'s own default directory.
///
/// *Control (it):* `RerankVariant::DEFAULT = Self::L6` in
/// `core-embed/src/rerank.rs` -> the status names `l6`.
#[test]
#[cfg(unix)]
fn with_no_variant_set_model_status_reports_qat_at_its_pin() {
    let home = Home::new();
    let stdout = stdout_of(&home.model(&["status"], &[]));
    let repo = spec_str("QAT", "repo");
    assert!(stdout.contains(&format!("rerank model: qat ({repo})")), "{stdout}");
    assert!(stdout.contains(&format!("revision:  {}", spec_str("QAT", "revision"))), "{stdout}");
    let dir = home.rerank_dir(&spec_str("QAT", "dir_name"));
    assert!(stdout.contains(&format!("directory: {}", dir.display())), "{stdout}");
}

/// The rollback: `G_MESH_RERANK_MODEL=l6` selects `l6` in its own directory
/// even with `qat`'s files in place, and `[rerank] model = "l6"` does the
/// same.
///
/// *Control (it):* make `select_variant` in `core-embed/src/settings.rs`
/// ignore a value naming `l6` (return `(RerankVariant::DEFAULT, false)`) ->
/// the status names `qat`.
#[test]
#[cfg(unix)]
fn the_l6_rollback_selects_l6_over_the_default_qat() {
    let home = Home::new();
    let qat_dir = home.rerank_dir(&spec_str("QAT", "dir_name"));
    place(
        &qat_dir,
        [
            ("model.onnx", spec_size("QAT", "onnx_size")),
            ("tokenizer.json", spec_size("QAT", "tokenizer_size")),
        ],
    );
    let l6_dir = home.rerank_dir(L6_DIR_NAME);
    let check = |stdout: &str| {
        assert!(stdout.contains(&format!("rerank model: l6 ({})", spec_str("L6", "repo"))), "{stdout}");
        assert!(stdout.contains(&format!("directory: {}", l6_dir.display())), "{stdout}");
        assert!(!stdout.contains("rerank model: qat"), "{stdout}");
    };
    check(&stdout_of(&home.model(&["status"], &[(RERANK_MODEL_ENV, Path::new("l6"))])));
    home.write_global_config("[rerank]\nmodel = \"l6\"\n");
    check(&stdout_of(&home.model(&["status"], &[])));
}
