//! The embedding model a project selects, as the `g-mesh` binary reports
//! and fetches it: the stand-in for an unpublished `cre`, an unknown
//! `G_MESH_EMBED_MODEL`, and the one-shot migration of an old
//! `config.toml`. Driven as subprocesses, each with a g-mesh home of its
//! own, so the environment is set on the child and never on this process.
//!
//! No network: a fetch finds every file already at its pinned size.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use g_mesh::testkit::paths::state_dir::project_hash;

use crate::common::IsolatedHome;

const BIN: &str = env!("CARGO_BIN_EXE_g-mesh");

const VARIANT_SOURCE: &str = include_str!("../../../core-embed/src/variant.rs");
const MODEL_SOURCE: &str = include_str!("../../../core-embed/src/model.rs");

const JINA: &str = "jina-embeddings-v2-base-code";
const CRE: &str = "g-mesh-coderankembed-ft";

/// The environment a test sets on purpose, removed from what the child
/// inherits.
const SELECTION_ENV: [&str; 3] = ["G_MESH_EMBED_MODEL", "G_MESH_MODEL_DIR", "G_MESH_MODEL_BASE_URL"];

fn size(text: &str) -> u64 {
    text.trim()
        .trim_end_matches([',', ';'])
        .replace('_', "")
        .parse()
        .unwrap_or_else(|_| panic!("not a size: {text}"))
}

/// `field`'s value in `variant.rs`'s `const <spec>: EmbedVariantSpec`.
fn spec_size(spec: &str, field: &str) -> u64 {
    let prefix = format!("{field}: ");
    let value = VARIANT_SOURCE
        .lines()
        .skip_while(|line| !line.starts_with(&format!("pub const {spec}: EmbedVariantSpec")))
        .take_while(|line| *line != "};")
        .find_map(|line| line.trim().strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("no `{prefix}` in variant.rs's {spec}"));
    if value.starts_with("DEFAULT_ONNX_SIZE") {
        let line = MODEL_SOURCE
            .lines()
            .find_map(|line| line.strip_prefix("pub const DEFAULT_ONNX_SIZE: u64 = "))
            .expect("DEFAULT_ONNX_SIZE in embedding/model.rs");
        return size(line);
    }
    size(value)
}

/// `spec`'s two files at their pinned sizes in `dir`.
fn place(dir: &Path, spec: &str) {
    std::fs::create_dir_all(dir).unwrap();
    for (name, field) in [("model.onnx", "onnx_size"), ("tokenizer.json", "tokenizer_size")] {
        File::create(dir.join(name)).unwrap().set_len(spec_size(spec, field)).unwrap();
    }
}

/// A project root and a g-mesh home (`G_MESH_HOME`) of its own; `HOME` is
/// the g-mesh home's parent, so `~/.g-mesh/models` is inside it too.
struct Setup {
    root: tempfile::TempDir,
    home: IsolatedHome,
}

impl Setup {
    fn new() -> Self {
        Self { root: tempfile::tempdir().unwrap(), home: IsolatedHome::new() }
    }

    /// The project's state directory under this test's g-mesh home.
    fn state_dir(&self) -> PathBuf {
        self.home.projects_root().join(project_hash(self.root.path()).unwrap())
    }

    fn user_home(&self) -> PathBuf {
        self.home.dir.join("user")
    }

    /// `g-mesh <args>` from the project, with `env` set.
    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(BIN);
        command.args(args).current_dir(self.root.path());
        for name in SELECTION_ENV {
            command.env_remove(name);
        }
        command.env(g_mesh::testkit::paths::HOME_ENV, &self.home.dir).env("HOME", self.user_home());
        for (name, value) in env {
            command.env(name, value);
        }
        command.output().unwrap_or_else(|err| panic!("failed to run g-mesh {args:?}: {err}"))
    }

    /// `g-mesh status`'s `embedding model:` line, and its stderr.
    fn embedding_line(&self, env: &[(&str, &str)]) -> (String, String) {
        let output = self.run(&["status"], env);
        let (stdout, stderr) = texts(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        let line = stdout
            .lines()
            .find_map(|line| line.trim_start().strip_prefix("embedding model:"))
            .unwrap_or_else(|| panic!("no embedding model line:\n{stdout}"))
            .trim()
            .to_string();
        (line, stderr)
    }
}

fn texts(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// `g-mesh status` names the embedding model the daemon would load: the
/// default, or jina standing in for an unpublished `cre`.
#[test]
fn status_names_the_embedding_model_and_its_stand_in() {
    let setup = Setup::new();
    assert_eq!(setup.embedding_line(&[]).0, JINA);
    assert_eq!(
        setup.embedding_line(&[("G_MESH_EMBED_MODEL", "cre")]).0,
        format!("{JINA} (stand-in for {CRE}: not published)")
    );
}

/// An unknown `G_MESH_EMBED_MODEL` leaves `g-mesh status` on the project's
/// model and logs nothing: the daemon is the one that reports it.
///
/// *Control:* resolve with `embed_model_settings` in `status.rs`'s
/// `embedding_status` -> the "names no embedding model" line is printed.
#[test]
fn status_with_an_unknown_embed_model_logs_nothing() {
    let setup = Setup::new();
    let (line, stderr) = setup.embedding_line(&[("G_MESH_EMBED_MODEL", "bogus")]);
    assert_eq!(line, JINA);
    assert!(!stderr.contains("names no embedding model"), "{stderr}");
}

/// A symlinked `config.toml` holding the old default line is left a link to
/// an unchanged target, and the migration says so once over two runs: it is
/// marked although it was not applied.
#[cfg(unix)]
#[test]
fn a_symlinked_old_config_is_left_alone_and_reported_once() {
    let setup = Setup::new();
    let state = setup.state_dir();
    std::fs::create_dir_all(&state).unwrap();
    let target = setup.home.dir.join("shared-config.toml");
    let old = format!("[embedding]\nmodel = \"{JINA}\"\n");
    std::fs::write(&target, &old).unwrap();
    let config = state.join("config.toml");
    std::os::unix::fs::symlink(&target, &config).unwrap();

    let mut stderr = String::new();
    for _ in 0..2 {
        let (line, err) = setup.embedding_line(&[]);
        assert_eq!(line, JINA);
        stderr.push_str(&err);
    }
    assert_eq!(stderr.matches("embedding-model-default").count(), 1, "{stderr}");
    assert!(std::fs::symlink_metadata(&config).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), old);
    let marker = std::fs::read_to_string(state.join("config-migrations")).unwrap();
    assert!(marker.lines().any(|line| line == "embedding-model-default"), "{marker}");
}

/// `model fetch` with `cre` selected and unpublished fetches jina into
/// jina's own directory, saying so; with a directory named it refuses the
/// unpublished model.
#[cfg(unix)]
#[test]
fn fetch_of_an_unpublished_cre_fetches_jina_in_its_place() {
    let setup = Setup::new();
    let jina_dir = setup.user_home().join(".g-mesh").join("models").join(JINA);
    place(&jina_dir, "JINA");

    let output = setup.run(&["model", "fetch", "--no-rerank"], &[("G_MESH_EMBED_MODEL", "cre")]);
    let (stdout, stderr) = texts(&output);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains(&format!("embedding model {CRE} is not published yet - using {JINA}")),
        "{stdout}"
    );
    assert!(stdout.contains(&format!("model ready in {}", jina_dir.display())), "{stdout}");
    assert!(!setup.user_home().join(".g-mesh").join("models").join(CRE).exists());

    let named = setup.home.dir.join("named");
    let output = setup.run(
        &["model", "fetch", "--no-rerank", "--dir", named.to_str().unwrap()],
        &[("G_MESH_EMBED_MODEL", "cre")],
    );
    let (stdout, stderr) = texts(&output);
    assert!(!output.status.success(), "{stdout}\n{stderr}");
    assert!(stderr.contains(&format!("the {CRE} embedding model is not published yet")), "{stderr}");
}

/// `model fetch` does not overwrite a directory holding the other
/// variant's `model.onnx`.
#[test]
fn fetch_refuses_a_directory_holding_the_other_variant() {
    let setup = Setup::new();
    let dir = setup.home.dir.join("holds-cre");
    place(&dir, "CRE");
    let output = setup.run(&["model", "fetch", "--no-rerank", "--dir", dir.to_str().unwrap()], &[]);
    let (stdout, stderr) = texts(&output);
    assert!(!output.status.success(), "{stdout}\n{stderr}");
    assert!(stderr.contains(&format!("holds embedding model {CRE}, not {JINA}")), "{stderr}");
    assert_eq!(std::fs::metadata(dir.join("model.onnx")).unwrap().len(), spec_size("CRE", "onnx_size"));
}
