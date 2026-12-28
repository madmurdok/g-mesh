//! Per-project and global TOML configuration.
//!
//! Two files, both optional:
//!
//! - `~/.g-mesh/projects/<hash>/config.toml` - [`ProjectConfig`], one
//!   developer's preferences for one project (plugin idle timeout, core idle
//!   timeout, embedding model). Lives next to the project's `index.db`,
//!   under the same per-project state directory
//!   `storage::connection::project_dir` already computes from the project
//!   root's hash - so this module does not invent a second way to find "the"
//!   directory for a project, it reuses the one the index already lives in.
//! - `~/.g-mesh/config.toml` - [`GlobalConfig`], settings that apply across
//!   every project: the GC warning switch and threshold, the machine-wide
//!   embedding cache's switch and size bound, and the search rerank's switch.
//!
//! Neither file is ever inside a project's own git repo - both live under
//! the user's home directory, the same as the index itself - so there is
//! nothing here for a project's `.gitignore` to need to know about.
//!
//! # Missing file is not an error
//!
//! A project (or a machine) that has never run `g-mesh config` has no
//! `config.toml` at all, and that has to be exactly as valid as one that
//! spells out every field: [`read_project_config`] and [`read_global_config`]
//! (and the lower-level [`read_toml_or_default`] they share) return the
//! documented defaults for a missing file rather than erroring. A config file
//! that exists but only sets *some* fields gets the same treatment field by
//! field, via `#[serde(default)]` on every struct here - so hand-editing in
//! just one setting does not require filling in the rest.
//!
//! # Why plain structs instead of hand-rolled parsing
//!
//! Every field already has a documented default (see the architecture doc's
//! Lifecycle & Operational Model section), so the natural representation is
//! a `serde`-derived struct with a `Default` impl per section - the same
//! pattern this crate already uses for its `serde_json` types, just fed
//! through the `toml` crate's (de)serializer instead of JSON's.
//!
//! # Who reads them
//!
//! The daemon's startup and the CLI commands read these files and hand plain
//! values to the modules that use them. `embedding::settings` turns the
//! embedding sections plus their environment overrides into
//! `embedding::EmbeddingSettings`, once per daemon or CLI run.

mod migrate;

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::paths::state_dir::StateDir;

// ---------------------------------------------------------------------------
// Per-project config
// ---------------------------------------------------------------------------

/// One project's preferences, stored at
/// `~/.g-mesh/projects/<hash>/config.toml`.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ProjectConfig {
    pub plugin: PluginConfig,
    pub daemon: DaemonConfig,
    pub embedding: EmbeddingConfig,
}

/// `[plugin]`: how long the language plugin process is allowed to sit idle
/// before it is put to sleep, and (task GM-274) an optional circuit breaker on
/// its process tree's resident memory. See `daemon::plugin` / task #38 for the
/// idle-timeout consumer, and `daemon::plugin_host::PluginSupervisor::
/// check_memory_limit` / `daemon::memory` for the memory-limit one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PluginConfig {
    pub idle_timeout_minutes: u64,
    /// `memoryLimitMb` on disk. Absent (`None`, the documented default) means
    /// exactly today's behaviour - idle sleep only, nothing sampled - per the
    /// architecture doc's "Plugin memory limit" section: "absent means idle
    /// sleep only, exactly today's behaviour; a number means idle sleep plus
    /// the limit." One number for every language's plugin tree; there is no
    /// per-language override (see that section for why).
    ///
    /// **A circuit breaker, not a ceiling** (GM-304). A tree found over this
    /// number is stopped so it cannot keep exceeding it; it is not held under
    /// the number in the first place, and cannot be, because sampling reports
    /// memory that is already resident. A plugin may cross this figure once
    /// and by a wide margin - measured against a real rust-analyzer, by the
    /// whole 563-580MB of a cold semantic pass. The architecture doc's
    /// "Plugin memory limit" section carries the argument; the `g-mesh config`
    /// wizard says the same thing to whoever is choosing the number.
    pub memory_limit_mb: Option<u64>,
}

impl Default for PluginConfig {
    fn default() -> Self {
        // Documented default: architecture doc, "plugin.idleTimeoutMinutes
        // (default 1h)" and "memoryLimitMb ... absent (the default) = no
        // limit, idle sleep only".
        Self { idle_timeout_minutes: 60, memory_limit_mb: None }
    }
}

/// `[daemon]`: how long the daemon core is allowed to sit idle (zero MCP
/// requests) before it exits cleanly. Read by
/// `daemon::lifecycle::IdleTimeouts::from_config`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DaemonConfig {
    pub core_idle_timeout_hours: u64,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        // Documented default: architecture doc,
        // "daemon.coreIdleTimeoutHours (default 24h)".
        Self { core_idle_timeout_hours: 24 }
    }
}

/// `[embedding]`: which embedding model this project's semantic search uses.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct EmbeddingConfig {
    /// `None`: no model chosen, so the built-in default applies and follows
    /// it when it changes. `Some`: a choice, written as it is on every save,
    /// the default's own name included.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

// ---------------------------------------------------------------------------
// Global config
// ---------------------------------------------------------------------------

/// Settings shared across every project, stored at `~/.g-mesh/config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct GlobalConfig {
    pub cleanup: CleanupConfig,
    #[serde(rename = "embeddingCache")]
    pub embedding_cache: EmbeddingCacheConfig,
    pub rerank: RerankConfig,
}

/// `[rerank]`: whether `search_code` reorders its top rows with the
/// cross-encoder (`embedding::rerank`), and which one. The environment
/// variables `G_MESH_RERANK=off` and `G_MESH_RERANK_MODEL` override `enabled`
/// and `model`. Read once per daemon or CLI run, at its start
/// (`embedding::settings::embedding_settings`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RerankConfig {
    pub enabled: bool,
    /// `qat` or `l6` (`embedding::rerank::RerankVariant`); unset is the
    /// default variant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl Default for RerankConfig {
    fn default() -> Self {
        Self { enabled: true, model: None }
    }
}

/// `[embeddingCache]`: the machine-wide embedding cache under
/// `$G_MESH_HOME/embedding-cache/` (`embedding::cache`). The environment
/// variable `G_MESH_EMBEDDING_CACHE=off` overrides `enabled`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EmbeddingCacheConfig {
    pub enabled: bool,
    /// The size the cache file is trimmed back under, oldest entries first,
    /// at the end of a reindex that added to it.
    pub max_size_mb: u64,
}

impl Default for EmbeddingCacheConfig {
    fn default() -> Self {
        Self { enabled: true, max_size_mb: 512 }
    }
}

/// `[cleanup]`: the GC warning `cli::clean` and every other interactive
/// command are documented to print (never an automatic deletion - see
/// `cli::clean`'s module docs), plus the threshold `cli::clean::run` uses to
/// decide what `clean expired` treats as stale. `idle_threshold_days` is
/// wired to that deletion decision; `enabled` is not consulted there - it
/// only gates the warning print, a separate consumer (task #62).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CleanupConfig {
    /// Whether interactive commands print the idle-project warning at all.
    /// The architecture doc does not pin a default for the switch itself
    /// (only for the threshold) - `true` is chosen here so the warning this
    /// feature exists to show is on by default, matching the "warn, never
    /// delete automatically" framing the rest of `cleanup` follows.
    pub enabled: bool,
    pub idle_threshold_days: u64,
}

impl Default for CleanupConfig {
    fn default() -> Self {
        // Documented default: architecture doc, "cleanup.idleThresholdDays
        // (default 90)" - what `cli::clean::run` falls back to when no
        // `~/.g-mesh/config.toml` exists.
        Self { enabled: true, idle_threshold_days: 90 }
    }
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

/// `~/.g-mesh/projects/<hash>/config.toml` for the given (canonicalized)
/// project root - the same per-project directory
/// `storage::connection::project_dir` computes for `index.db`, so a
/// project's config and its index always agree on where they live.
pub fn project_config_path(root: &Path) -> Result<PathBuf> {
    Ok(StateDir::of(root)?.config_file())
}

/// `~/.g-mesh/config.toml`, or `$G_MESH_HOME/config.toml`.
pub fn global_config_path() -> Result<PathBuf> {
    Ok(crate::paths::state_dir::global_config_file(&crate::paths::g_mesh_home()?))
}

// ---------------------------------------------------------------------------
// Read / write
// ---------------------------------------------------------------------------

/// Reads the project's `config.toml`, or the documented defaults if it does
/// not exist. The file's pending one-shot migrations
/// ([`migrate::migrate_project_config`]) run first; one that fails logs a
/// line and the read goes on.
pub fn read_project_config(root: &Path) -> Result<ProjectConfig> {
    let path = project_config_path(root)?;
    migrate::migrate_project_config(&path);
    read_toml_or_default(&path)
}

/// Writes the project's `config.toml`, creating its state directory
/// (`~/.g-mesh/projects/<hash>/`) if this is the first thing to touch it.
///
/// Through `connection::ensure_project_dir` rather than letting `write_toml`
/// create the directory on its way past, so that a project configured but
/// never indexed still records which root it belongs to - otherwise it would
/// be the one kind of state directory `clean orphaned` could never judge.
pub fn write_project_config(root: &Path, config: &ProjectConfig) -> Result<()> {
    StateDir::ensure(root)?;
    let path = project_config_path(root)?;
    write_toml(&path, config)?;
    migrate::mark_written(&path);
    Ok(())
}

/// Reads the global `config.toml`, or the documented defaults if it does
/// not exist.
pub fn read_global_config() -> Result<GlobalConfig> {
    read_toml_or_default(&global_config_path()?)
}

/// Writes the global `config.toml`, creating `~/.g-mesh/` if needed.
pub fn write_global_config(config: &GlobalConfig) -> Result<()> {
    write_toml(&global_config_path()?, config)
}

/// Deserializes `T` from `path`, or `T::default()` if `path` does not exist.
/// Any other I/O error (permissions, a directory where a file was expected)
/// or a file that exists but does not parse as valid TOML for `T` is still
/// reported - only "there is no file here yet" is treated as "use the
/// defaults".
fn read_toml_or_default<T: Default + DeserializeOwned>(path: &Path) -> Result<T> {
    match fs::read_to_string(path) {
        Ok(contents) => {
            toml::from_str(&contents).with_context(|| format!("failed to parse config at {}", path.display()))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(err) => Err(err).with_context(|| format!("failed to read config at {}", path.display())),
    }
}

fn write_toml<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create config directory {}", parent.display()))?;
    }
    let contents = toml::to_string_pretty(value).context("failed to serialize config to TOML")?;
    fs::write(path, contents).with_context(|| format!("failed to write config at {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::state_dir::project_dir;

    #[test]
    fn a_missing_project_config_reads_as_documented_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        let config: ProjectConfig = read_toml_or_default(&path).unwrap();
        assert_eq!(config, ProjectConfig::default());
        assert_eq!(config.plugin.idle_timeout_minutes, 60);
        assert_eq!(config.daemon.core_idle_timeout_hours, 24);
        assert_eq!(config.embedding.model, None);
    }

    #[test]
    fn a_missing_global_config_reads_as_documented_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        let config: GlobalConfig = read_toml_or_default(&path).unwrap();
        assert_eq!(config, GlobalConfig::default());
        assert!(config.cleanup.enabled);
        assert_eq!(config.cleanup.idle_threshold_days, 90);
        assert!(config.embedding_cache.enabled);
        assert_eq!(config.embedding_cache.max_size_mb, 512);
        assert!(config.rerank.enabled);
    }

    #[test]
    fn a_hand_written_rerank_section_is_read_by_its_documented_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[rerank]\nenabled = false\n").unwrap();
        let config: GlobalConfig = read_toml_or_default(&path).unwrap();
        assert_eq!(config.rerank, RerankConfig { enabled: false, model: None });
        assert_eq!(config.embedding_cache, EmbeddingCacheConfig::default());
    }

    #[test]
    fn a_hand_written_embedding_cache_section_is_read_by_its_documented_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[embeddingCache]\nenabled = false\nmaxSizeMb = 100\n").unwrap();

        let config: GlobalConfig = read_toml_or_default(&path).unwrap();
        assert_eq!(config.embedding_cache, EmbeddingCacheConfig { enabled: false, max_size_mb: 100 });
        assert_eq!(config.cleanup, CleanupConfig::default());
    }

    #[test]
    fn writing_then_reading_a_project_config_round_trips_every_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        let config = ProjectConfig {
            plugin: PluginConfig { idle_timeout_minutes: 15, memory_limit_mb: Some(4096) },
            daemon: DaemonConfig { core_idle_timeout_hours: 8 },
            embedding: EmbeddingConfig { model: Some("custom-model".to_string()) },
        };
        write_toml(&path, &config).unwrap();

        let read_back: ProjectConfig = read_toml_or_default(&path).unwrap();
        assert_eq!(read_back, config);
    }

    /// The other half of the round trip above: `memory_limit_mb` left `None`
    /// (the documented default) round-trips as `None`, not as a literal
    /// `0` or an absent-vs-present ambiguity - the acceptance criterion this
    /// task is judged on at the config layer ("with no key set, behaviour is
    /// identical").
    #[test]
    fn a_project_config_with_no_memory_limit_round_trips_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        let config = ProjectConfig {
            plugin: PluginConfig { idle_timeout_minutes: 60, memory_limit_mb: None },
            ..ProjectConfig::default()
        };
        write_toml(&path, &config).unwrap();

        let read_back: ProjectConfig = read_toml_or_default(&path).unwrap();
        assert_eq!(read_back.plugin.memory_limit_mb, None);

        // And the field is simply absent from the TOML, not written as some
        // explicit "off" sentinel - matching every other `Option`-shaped
        // field this module already round-trips this way.
        let contents = fs::read_to_string(&path).unwrap();
        assert!(!contents.contains("memoryLimitMb"), "{contents}");
    }

    #[test]
    fn writing_then_reading_a_global_config_round_trips_every_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");

        let config = GlobalConfig {
            cleanup: CleanupConfig { enabled: false, idle_threshold_days: 30 },
            embedding_cache: EmbeddingCacheConfig { enabled: false, max_size_mb: 64 },
            rerank: RerankConfig { enabled: false, model: Some("l6".to_string()) },
        };
        write_toml(&path, &config).unwrap();

        let read_back: GlobalConfig = read_toml_or_default(&path).unwrap();
        assert_eq!(read_back, config);
    }

    #[test]
    fn a_partial_project_config_falls_back_to_defaults_for_omitted_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[plugin]\nidleTimeoutMinutes = 5\n").unwrap();

        let config: ProjectConfig = read_toml_or_default(&path).unwrap();
        assert_eq!(config.plugin.idle_timeout_minutes, 5);
        // Omitted [daemon] and [embedding] tables still fall back to their
        // documented defaults.
        assert_eq!(config.daemon.core_idle_timeout_hours, 24);
        assert_eq!(config.embedding.model, None);
    }

    #[test]
    fn writing_a_project_config_creates_the_state_directory() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("does").join("not").join("exist");
        let path = nested.join("config.toml");

        write_toml(&path, &ProjectConfig::default()).unwrap();

        assert!(path.exists());
    }

    /// Field names on disk are the camelCase form the architecture doc
    /// documents (`idleTimeoutMinutes`, `coreIdleTimeoutHours`,
    /// `idleThresholdDays`), not Rust's snake_case.
    #[test]
    fn field_names_on_disk_are_camel_case() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        write_toml(&path, &ProjectConfig::default()).unwrap();

        let contents = fs::read_to_string(&path).unwrap();
        assert!(contents.contains("idleTimeoutMinutes"), "{contents}");
        assert!(contents.contains("coreIdleTimeoutHours"), "{contents}");

        let global_dir = tempfile::tempdir().unwrap();
        let global_path = global_dir.path().join("config.toml");
        write_toml(&global_path, &GlobalConfig::default()).unwrap();
        let global_contents = fs::read_to_string(&global_path).unwrap();
        assert!(global_contents.contains("idleThresholdDays"), "{global_contents}");
        assert!(global_contents.contains("[embeddingCache]"), "{global_contents}");
        assert!(global_contents.contains("maxSizeMb"), "{global_contents}");
    }

    /// [`project_config_path`] and [`global_config_path`] resolve without
    /// touching the filesystem beyond a directory canonicalization - neither
    /// creates anything, so pointing them at real inputs in a test cannot
    /// leave anything behind on the developer's machine.
    #[test]
    fn project_config_path_is_config_toml_inside_the_projects_state_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let expected = project_dir(tmp.path()).unwrap().join("config.toml");
        assert_eq!(project_config_path(tmp.path()).unwrap(), expected);
    }

    #[test]
    fn global_config_path_is_config_toml_directly_under_the_g_mesh_home() {
        let home = crate::paths::g_mesh_home().unwrap();
        assert_eq!(global_config_path().unwrap(), home.join("config.toml"));
    }

    /// A project's state directory, removed on drop.
    struct Project {
        root: tempfile::TempDir,
    }

    impl Project {
        fn new() -> Self {
            Self { root: tempfile::tempdir().unwrap() }
        }

        fn root(&self) -> &Path {
            self.root.path()
        }

        fn config_text(&self) -> String {
            fs::read_to_string(project_config_path(self.root()).unwrap()).unwrap()
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            if let Ok(dir) = project_dir(self.root.path()) {
                let _ = fs::remove_dir_all(dir);
            }
        }
    }

    const OLD_DEFAULT_MODEL: &str = "jina-embeddings-v2-base-code";
    const OLD_DEFAULT_LINE: &str = "model = \"jina-embeddings-v2-base-code\"";

    /// A project that chose no model is written with no model line, so it
    /// follows the default; a chosen model, the default's own name
    /// included, is written.
    ///
    /// *Control:* `skip_serializing_if` that also skips the default's name
    /// on `EmbeddingConfig::model` -> the chosen default is not written.
    #[test]
    fn only_a_chosen_model_is_written() {
        let unchosen = toml::to_string_pretty(&ProjectConfig::default()).unwrap();
        assert!(!unchosen.lines().any(|line| line.trim_start().starts_with("model")), "{unchosen}");
        let chosen = ProjectConfig {
            embedding: EmbeddingConfig { model: Some(OLD_DEFAULT_MODEL.to_string()) },
            ..ProjectConfig::default()
        };
        let text = toml::to_string_pretty(&chosen).unwrap();
        assert!(text.lines().any(|line| line == OLD_DEFAULT_LINE), "{text}");
    }

    /// Reading a config `init` wrote before drops its default model line
    /// once; the same line written afterwards is the user's and is read.
    #[test]
    fn reading_an_old_init_config_drops_its_default_model_line_once() {
        let project = Project::new();
        let state = StateDir::ensure(project.root()).unwrap();
        let path = project_config_path(project.root()).unwrap();
        assert_eq!(path.parent(), Some(state.path()));
        let old = format!("[embedding]\n{OLD_DEFAULT_LINE}\n");
        fs::write(&path, &old).unwrap();

        assert_eq!(read_project_config(project.root()).unwrap().embedding.model, None);
        assert_eq!(project.config_text(), "[embedding]\n");

        fs::write(&path, &old).unwrap();
        assert_eq!(
            read_project_config(project.root()).unwrap().embedding.model.as_deref(),
            Some(OLD_DEFAULT_MODEL)
        );
        assert_eq!(project.config_text(), old);
    }

    /// A config this version writes is never migrated: its model line is a
    /// choice, kept by the next read, the default's own name included.
    ///
    /// *Control:* drop the `migrate::mark_written` call from
    /// `write_project_config` -> the read removes the line.
    #[test]
    fn a_model_line_this_version_writes_survives_the_next_read() {
        let project = Project::new();
        let chosen = ProjectConfig {
            embedding: EmbeddingConfig { model: Some(OLD_DEFAULT_MODEL.to_string()) },
            ..ProjectConfig::default()
        };
        write_project_config(project.root(), &chosen).unwrap();
        assert_eq!(read_project_config(project.root()).unwrap(), chosen);
        assert!(project.config_text().lines().any(|line| line == OLD_DEFAULT_LINE));
    }

    /// An unparseable config still fails the read as before, the migration
    /// notwithstanding, and is left as it was.
    #[test]
    fn an_unparseable_config_still_fails_the_read_unchanged() {
        let project = Project::new();
        StateDir::ensure(project.root()).unwrap();
        let broken = format!("[embedding]\n{OLD_DEFAULT_LINE}\nbroken =\n");
        fs::write(project_config_path(project.root()).unwrap(), &broken).unwrap();
        assert!(read_project_config(project.root()).is_err());
        assert_eq!(project.config_text(), broken);
    }

    /// No config: the defaults, and no state directory made by the read.
    #[test]
    fn reading_a_missing_config_makes_no_state_directory() {
        let project = Project::new();
        assert_eq!(read_project_config(project.root()).unwrap(), ProjectConfig::default());
        assert!(!project_dir(project.root()).unwrap().exists());
    }
}
