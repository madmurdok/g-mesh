//! `g-mesh-plugin-gdscript`'s library half: the
//! [`Extractor`](g_mesh_plugin_sdk::Extractor) for Godot's GDScript and its
//! text scenes (`.tscn`). The design is
//! `docs/design/GM-755-gdscript-plugin.md`.

pub mod extractor;
pub mod project;
pub mod syntax;
pub mod tscn;

/// The language this plugin answers for; equals `plugin.toml`'s `language`.
pub const LANGUAGE: &str = "gdscript";

/// The structural engine's label, on every edge this plugin emits.
pub const ENGINE: &str = "tree-sitter";

#[cfg(test)]
mod testing;
