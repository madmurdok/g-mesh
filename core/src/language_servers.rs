//! Which language server each semantic tier would run on this machine:
//! read-only probes shared by `g-mesh servers`, `g-mesh status`,
//! `g-mesh plugins install` and the MCP instructions
//! ([ADR 0046](../../docs/adr/0046-language-servers-provisioned-on-command.md)).
//!
//! Nothing here downloads or writes; installing is `cli::servers`'s, and this
//! module lives outside `cli` so the daemon can read it without reaching the
//! code that downloads.
//!
//! The lookup order is the plugins' (`plugins/sdk-lsp/src/resolve.rs` and each
//! plugin's `semantic::candidates`): the managed directory, then rustup for
//! Rust, then `PATH`. A change to one that the other does not follow makes
//! these answers disagree with what a plugin runs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use clap::ValueEnum;

/// The lowest Node major that runs both pyright and vtsls.
pub const MIN_NODE_MAJOR: u32 = 18;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum Language {
    Python,
    #[value(alias = "javascript")]
    Typescript,
    Rust,
    Go,
}

impl Language {
    pub const ALL: [Language; 4] = [Language::Python, Language::Typescript, Language::Rust, Language::Go];

    /// The plugin manifest's `language` id.
    pub fn name(self) -> &'static str {
        match self {
            Language::Python => "python",
            Language::Typescript => "typescript",
            Language::Rust => "rust",
            Language::Go => "go",
        }
    }

    /// The language whose server a plugin of manifest `language` id runs;
    /// `None` for a language g-mesh provisions no server for.
    pub fn from_id(id: &str) -> Option<Language> {
        match id {
            "python" => Some(Language::Python),
            "typescript" | "javascript" => Some(Language::Typescript),
            "rust" => Some(Language::Rust),
            "go" => Some(Language::Go),
            _ => None,
        }
    }
}

/// `<root>`: `$G_MESH_SERVERS_DIR`, else `~/.g-mesh/servers`. A relative
/// `$G_MESH_SERVERS_DIR` is an error: this command and the plugins run in
/// different directories, so it would name two places, the plugins' one
/// possibly inside the indexed project.
pub fn servers_dir() -> Result<PathBuf> {
    if let Some(dir) = crate::knobs::os_non_empty(&crate::knobs::SERVERS_DIR) {
        let dir = PathBuf::from(dir);
        anyhow::ensure!(
            dir.is_absolute(),
            "{} must be an absolute path, not {}",
            crate::knobs::SERVERS_DIR.name,
            dir.display()
        );
        return Ok(dir);
    }
    let home = dirs::home_dir().context("could not resolve home directory")?;
    Ok(home.join(".g-mesh").join("servers"))
}

/// The version directories of a server, oldest first by
/// [`compare_versions`]; dot-named ones are skipped.
pub fn installed_versions(server_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(server_dir) else { return Vec::new() };
    let mut versions: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect();
    versions.sort_by(|a, b| compare_versions(a, b));
    versions
}

/// Orders version directory names oldest first: runs of digits compare as
/// numbers (`22.9.0` before `22.24.0`), everything else as text.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    fn parts(name: &str) -> Vec<Result<u64, &str>> {
        name.split(['.', '-']).map(|part| part.parse::<u64>().map_err(|_| part)).collect()
    }
    let (a, b) = (parts(a), parts(b));
    for (x, y) in a.iter().zip(&b) {
        let order = match (x, y) {
            (Ok(x), Ok(y)) => x.cmp(y),
            (Ok(_), Err(_)) => std::cmp::Ordering::Less,
            (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
            (Err(x), Err(y)) => x.cmp(y),
        };
        if order.is_ne() {
            return order;
        }
    }
    a.len().cmp(&b.len())
}

/// `name` with this OS's executable suffix.
pub fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// The `node` on PATH and its major version, when it runs.
pub fn path_node() -> Option<(PathBuf, String, u32)> {
    let node = on_path("node")?;
    let version = version_line(&node)?;
    let major = version.trim().trim_start_matches('v').split('.').next()?.parse().ok()?;
    Some((node, version, major))
}

/// The rustup toolchain the Rust plugin runs rust-analyzer from: the
/// `RUSTUP_TOOLCHAIN` this process has, else `rustup default`, asked from a
/// directory no project configures, so a `rust-toolchain.toml` around the
/// current directory does not count (`plugins/rust/src/semantic.rs`,
/// `Toolchain::detect`, makes the same choice). `None` without rustup or a
/// default toolchain.
pub fn rustup_toolchain() -> Option<String> {
    if let Some(pin) = crate::knobs::lookup("RUSTUP_TOOLCHAIN").filter(|pin| !pin.trim().is_empty()) {
        return Some(pin);
    }
    let out = rustup(&["default"])?;
    out.split_whitespace().next().map(str::to_string)
}

/// `rustup <args>` run in the system temp directory; its trimmed stdout when
/// it succeeds and prints something.
pub fn rustup(args: &[&str]) -> Option<String> {
    let output = rustup_command(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let out = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!out.is_empty()).then_some(out)
}

/// A `rustup <args>` command run in the system temp directory, with stdin
/// closed.
pub fn rustup_command(args: &[&str]) -> Command {
    let mut command = Command::new(on_path("rustup").unwrap_or_else(|| PathBuf::from("rustup")));
    command.args(args).current_dir(std::env::temp_dir()).stdin(Stdio::null());
    command
}

/// rust-analyzer of [`rustup_toolchain`], when that component is installed.
pub fn rustup_rust_analyzer() -> Option<PathBuf> {
    on_path("rustup")?;
    let toolchain = rustup_toolchain()?;
    let path = PathBuf::from(rustup(&["which", "--toolchain", &toolchain, "rust-analyzer"])?);
    version_line(&path).map(|_| path)
}

/// The first `name` on PATH (on Windows also `name.exe`/`.cmd`/`.bat`).
pub fn on_path(name: &str) -> Option<PathBuf> {
    let path = crate::knobs::lookup_os("PATH")?;
    let suffixes: &[&str] = if cfg!(windows) { &[".exe", ".cmd", ".bat", ""] } else { &[""] };
    std::env::split_paths(&path)
        .flat_map(|dir| suffixes.iter().map(move |suffix| dir.join(format!("{name}{suffix}"))))
        .find(|candidate| candidate.is_file())
}

/// The first line `<program> --version` prints, when it exits successfully.
pub fn version_line(program: &Path) -> Option<String> {
    let output = Command::new(program).arg("--version").stdin(Stdio::null()).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Some(text.lines().next().unwrap_or("").trim().to_string())
}

/// How hard [`presence`] looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// File and `PATH` checks only; no process is started. For the MCP
    /// instructions, which are built during a session's `initialize`.
    Quick,
    /// Also runs `--version` and `rustup which`, so a server that is on disk
    /// but does not run counts as missing, and versions are known.
    Full,
}

/// Where a language's server resolves from, in the plugins' order (managed
/// directory, then rustup for Rust, then `PATH`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// In the managed directory. `current`: whether it is the pinned version
    /// (`None` when no pins were given); an older one still runs, since the
    /// plugins take any version directory.
    Managed { version: String, current: Option<bool>, path: PathBuf },
    /// rust-analyzer as a rustup component.
    Rustup { path: PathBuf },
    /// On `PATH`.
    Path { path: PathBuf },
    /// Go: the plugin uses the person's own Go toolchain.
    Toolchain { path: PathBuf },
    /// Nowhere a plugin looks. `no_node`: a managed npm server is there, but
    /// no Node to run it.
    Missing { no_node: bool },
}

/// One language's server as the plugins would find it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presence {
    pub language: Language,
    /// The server's name: `pyright`, `vtsls`, `tsgo`, `rust-analyzer`, `go`.
    pub server: &'static str,
    pub found: Found,
    /// What a server found outside the managed directory answered to
    /// `--version`; only with [`Probe::Full`].
    pub version: Option<String>,
}

impl Presence {
    /// Whether the semantic tier has a server to run.
    pub fn usable(&self) -> bool {
        !matches!(self.found, Found::Missing { .. })
    }

    /// The command that installs the server, or for Go what to install.
    pub fn fix(&self) -> String {
        match self.language {
            Language::Go => "install Go (https://go.dev/dl/)".to_string(),
            language => format!("run g-mesh servers install {}", language.name()),
        }
    }

    /// Where the server is found, or `MISSING` and the fix.
    pub fn describe(&self) -> String {
        // `--version` answers either `<version>` or `<server> <version> ...`.
        let server = match &self.version {
            Some(version) if version.starts_with(self.server) => version.clone(),
            Some(version) => format!("{} {version}", self.server),
            None => self.server.to_string(),
        };
        match &self.found {
            Found::Managed { version, current: Some(false), path } => format!(
                "{} {version} (g-mesh managed, {}; the pin is newer: {})",
                self.server,
                path.display(),
                self.fix()
            ),
            Found::Managed { version, path, .. } => {
                format!("{} {version} (g-mesh managed, {})", self.server, path.display())
            }
            Found::Rustup { path } => format!("{server} (rustup, {})", path.display()),
            Found::Path { path } => format!("{server} (PATH, {})", path.display()),
            Found::Toolchain { path } => format!("{server} (your Go toolchain, {})", path.display()),
            Found::Missing { no_node: true } => {
                format!("MISSING (no Node {MIN_NODE_MAJOR} or newer for {}) - {}", self.server, self.fix())
            }
            Found::Missing { no_node: false } => format!("MISSING - {}", self.fix()),
        }
    }

    /// The line `servers install`, `servers status`, `plugins install` and the
    /// installers end with. `plugin`: whether the language's plugin is
    /// installed, `None` when plugin discovery failed.
    pub fn install_line(&self, plugin: Option<bool>) -> String {
        let plugin = match plugin {
            Some(true) => "plugin ok".to_string(),
            Some(false) => format!("no plugin (g-mesh plugins install {})", self.language.name()),
            None => "plugin unknown".to_string(),
        };
        let tier = self.describe();
        match tier.strip_prefix("MISSING") {
            Some(rest) => format!("{}: {plugin}, semantic tier MISSING{rest}", self.language.name()),
            None => format!("{}: {plugin}, semantic tier: {tier}", self.language.name()),
        }
    }
}

/// The pinned version of each managed server, for [`Found::Managed`]'s
/// `current`.
#[derive(Debug, Clone, Copy)]
pub struct Pins {
    pub pyright: &'static str,
    pub vtsls: &'static str,
    pub ts_native: &'static str,
    pub rust_analyzer: &'static str,
}

/// `language`'s server under `root` (the managed directory) and on this
/// machine. The one answer `servers status`, `g-mesh status`, the MCP
/// instructions and `plugins install` share.
pub fn presence(root: &Path, language: Language, probe: Probe, pins: Option<&Pins>) -> Presence {
    match language {
        Language::Python => npm_presence(root, language, &PYRIGHT_LAYOUT, probe, pins.map(|p| p.pyright)),
        Language::Typescript => typescript_presence(root, probe, pins),
        Language::Rust => rust_presence(root, probe, pins.map(|p| p.rust_analyzer)),
        Language::Go => {
            let found = match on_path("go") {
                Some(path) => Found::Toolchain { path },
                None => Found::Missing { no_node: false },
            };
            Presence { language, server: "go", found, version: None }
        }
    }
}

/// The TypeScript plugin's server in the order it resolves them: the native
/// server (managed, then a version 7 `tsc` on `PATH`, then `tsgo` on
/// `PATH`), then vtsls (managed, then `PATH`). The vtsls answer stands when
/// none is there. A `tsc` on `PATH` counts only under [`Probe::Full`]: most
/// are TypeScript 5 or 6, which the plugin refuses, and only `--version`
/// tells them apart.
fn typescript_presence(root: &Path, probe: Probe, pins: Option<&Pins>) -> Presence {
    let language = Language::Typescript;
    let native = ts_native_layout();
    let presence = |found, version| Presence { language, server: "tsgo", found, version };
    if let Some((version, current, path)) =
        managed_version(&root.join("tsgo"), pins.map(|p| p.ts_native), Path::new(&native))
    {
        return presence(Found::Managed { version, current, path }, None);
    }
    if probe == Probe::Full {
        if let Some(path) = on_path("tsc") {
            let version = version_line(&path);
            if version.as_deref().is_some_and(is_native_tsc_version) {
                return presence(Found::Path { path }, version);
            }
        }
    }
    if let Some(path) = on_path("tsgo") {
        let version = match probe {
            Probe::Quick => None,
            Probe::Full => version_line(&path),
        };
        return presence(Found::Path { path }, version);
    }
    npm_presence(root, language, &VTSLS_LAYOUT, probe, pins.map(|p| p.vtsls))
}

/// Whether a `tsc --version` line (`Version 7.1.2`) is the native port: a
/// TypeScript 5 or 6 `tsc` has no language server.
fn is_native_tsc_version(line: &str) -> bool {
    let version = line.strip_prefix("Version ").unwrap_or(line);
    version.split('.').next().and_then(|major| major.parse::<u32>().ok()).is_some_and(|major| major >= 7)
}

/// The native server's platform: the `@typescript/typescript-<platform>`
/// package name suffix, `None` where none is published or pinned. The Go
/// binary is static, so musl Linux takes the glibc build's package.
pub fn ts_native_platform() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("darwin-arm64")
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some("darwin-x64")
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some("linux-arm64")
    } else if cfg!(all(target_os = "linux", target_arch = "arm")) {
        Some("linux-arm")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux-x64")
    } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
        Some("win32-arm64")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("win32-x64")
    } else {
        None
    }
}

/// The native server's binary inside a `tsgo/<version>` directory
/// (`lib/tsc.exe` on Windows). A host with no package gets a path that no
/// directory holds.
fn ts_native_layout() -> String {
    let platform = ts_native_platform().unwrap_or("unsupported");
    format!("node_modules/@typescript/typescript-{platform}/lib/{}", exe("tsc"))
}

/// One [`Presence::install_line`] per language; plugin discovery runs once.
pub fn install_lines(root: &Path, languages: &[Language], probe: Probe, pins: Option<&Pins>) -> Vec<String> {
    let plugins = crate::plugin_manifest::discover(&crate::plugin_manifest::default_roots()).ok();
    languages
        .iter()
        .map(|&language| {
            let plugin = plugins.as_ref().map(|plugins| plugins.manifests.contains_key(language.name()));
            presence(root, language, probe, pins).install_line(plugin)
        })
        .collect()
}

/// Where an npm server sits in a version directory, and its `PATH` names.
struct NpmLayout {
    server: &'static str,
    /// The language server entry point, relative to the version directory.
    script: &'static str,
    /// The binary the plugin looks for on `PATH`.
    path_bin: &'static str,
    /// The binary that answers `--version` (pyright's server does not).
    version_bin: &'static str,
}

const PYRIGHT_LAYOUT: NpmLayout = NpmLayout {
    server: "pyright",
    script: "node_modules/pyright/langserver.index.js",
    path_bin: "pyright-langserver",
    version_bin: "pyright",
};

const VTSLS_LAYOUT: NpmLayout = NpmLayout {
    server: "vtsls",
    script: "node_modules/@vtsls/language-server/bin/vtsls.js",
    path_bin: "vtsls",
    version_bin: "vtsls",
};

/// The version directory of a server, among those that hold `relative`: the
/// `pinned` one, else the newest.
fn managed_version(
    server_dir: &Path,
    pinned: Option<&str>,
    relative: &Path,
) -> Option<(String, Option<bool>, PathBuf)> {
    let versions: Vec<String> = installed_versions(server_dir)
        .into_iter()
        .filter(|version| server_dir.join(version).join(relative).is_file())
        .collect();
    let (version, current) = match pinned {
        Some(pinned) if versions.iter().any(|version| version == pinned) => (pinned.to_string(), Some(true)),
        Some(_) => (versions.last()?.clone(), Some(false)),
        None => (versions.last()?.clone(), None),
    };
    let path = server_dir.join(&version).join(relative);
    Some((version, current, path))
}

/// A managed Node of any version, as the plugins take it.
pub fn any_managed_node(root: &Path) -> Option<PathBuf> {
    let node_dir = root.join("node");
    installed_versions(&node_dir)
        .into_iter()
        .rev()
        .map(|version| node_dir.join(version).join("bin").join(exe("node")))
        .find(|node| node.is_file())
}

/// Whether a Node that runs pyright and vtsls exists: the one on `PATH`
/// (any version under [`Probe::Quick`]) or a managed one.
fn node_usable(root: &Path, probe: Probe) -> bool {
    if any_managed_node(root).is_some() {
        return true;
    }
    match probe {
        Probe::Quick => on_path("node").is_some(),
        Probe::Full => path_node().is_some_and(|(_, _, major)| major >= MIN_NODE_MAJOR),
    }
}

fn npm_presence(
    root: &Path,
    language: Language,
    layout: &NpmLayout,
    probe: Probe,
    pinned: Option<&str>,
) -> Presence {
    let presence = |found, version| Presence { language, server: layout.server, found, version };
    let managed = managed_version(&root.join(layout.server), pinned, Path::new(layout.script));
    let no_node = managed.is_some() && !node_usable(root, probe);
    if let (Some((version, current, path)), false) = (managed, no_node) {
        return presence(Found::Managed { version, current, path }, None);
    }
    match on_path(layout.path_bin) {
        Some(path) => {
            let version = match probe {
                Probe::Quick => None,
                Probe::Full => on_path(layout.version_bin).and_then(|bin| version_line(&bin)),
            };
            presence(Found::Path { path }, version)
        }
        None => presence(Found::Missing { no_node }, None),
    }
}

fn rust_presence(root: &Path, probe: Probe, pinned: Option<&str>) -> Presence {
    let presence =
        |found, version| Presence { language: Language::Rust, server: "rust-analyzer", found, version };
    let binary = Path::new("bin").join(exe("rust-analyzer"));
    if let Some((version, current, path)) = managed_version(&root.join("rust-analyzer"), pinned, &binary) {
        return presence(Found::Managed { version, current, path }, None);
    }
    match probe {
        Probe::Full => {
            if let Some(path) = rustup_rust_analyzer() {
                let version = version_line(&path);
                return presence(Found::Rustup { path }, version);
            }
            match on_path("rust-analyzer").filter(|path| !is_rustup_proxy(path)) {
                Some(path) => match version_line(&path) {
                    Some(version) => presence(Found::Path { path }, Some(version)),
                    None => presence(Found::Missing { no_node: false }, None),
                },
                None => presence(Found::Missing { no_node: false }, None),
            }
        }
        Probe::Quick => match on_path("rust-analyzer") {
            Some(path) if !is_rustup_proxy(&path) => presence(Found::Path { path }, None),
            _ => match rustup_component_binary() {
                Some(path) => presence(Found::Rustup { path }, None),
                None => presence(Found::Missing { no_node: false }, None),
            },
        },
    }
}

/// Whether `path` is rustup's proxy: it sits beside `rustup` and runs the
/// toolchain's component only when that component is installed.
fn is_rustup_proxy(path: &Path) -> bool {
    path.parent().is_some_and(|dir| dir.join(exe("rustup")).is_file())
}

/// The `rust-analyzer` component binary of the toolchain the Rust plugin runs
/// ([`rustup_toolchain`]), found by file checks alone: the toolchain is
/// `RUSTUP_TOOLCHAIN`, else `default_toolchain` in rustup's `settings.toml`
/// (`$RUSTUP_HOME`, else `~/.rustup`), and its directory is
/// `toolchains/<name>` or `toolchains/<name>-<host>`.
fn rustup_component_binary() -> Option<PathBuf> {
    let home = match crate::knobs::lookup_os("RUSTUP_HOME").filter(|value| !value.is_empty()) {
        Some(home) => PathBuf::from(home),
        None => dirs::home_dir()?.join(".rustup"),
    };
    let toolchain = match crate::knobs::lookup("RUSTUP_TOOLCHAIN").filter(|pin| !pin.trim().is_empty()) {
        Some(pin) => pin,
        None => {
            let settings = fs::read_to_string(home.join("settings.toml")).ok()?;
            let settings: toml::Value = toml::from_str(&settings).ok()?;
            settings.get("default_toolchain")?.as_str()?.to_string()
        }
    };
    let prefix = format!("{toolchain}-");
    let entries = fs::read_dir(home.join("toolchains")).ok()?;
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name == toolchain.as_str() || name.starts_with(&prefix)
        })
        .map(|entry| entry.path().join("bin").join(exe("rust-analyzer")))
        .find(|path| path.is_file())
}

/// Of the manifest `language` ids given, those whose server is missing on
/// this machine, by [`Probe::Quick`] (no process started): `(installable,
/// toolchain)`, the ones `g-mesh servers install` fixes and the ones that
/// need their own toolchain (Go). Ids with no known server are left out;
/// with no resolvable managed directory, nothing is reported.
pub fn missing_quick(languages: impl IntoIterator<Item = String>) -> (Vec<String>, Vec<String>) {
    let Ok(root) = servers_dir() else { return (Vec::new(), Vec::new()) };
    let mut installable = Vec::new();
    let mut toolchain = Vec::new();
    for id in languages {
        let Some(language) = Language::from_id(&id) else { continue };
        if presence(&root, language, Probe::Quick, None).usable() {
            continue;
        }
        match language {
            Language::Go => toolchain.push(id),
            _ => installable.push(id),
        }
    }
    installable.sort();
    toolchain.sort();
    (installable, toolchain)
}

#[cfg(test)]
mod tests;
