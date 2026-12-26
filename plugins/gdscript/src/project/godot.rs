//! The `project.godot` reader: its `[autoload]` section, read as data.
//!
//! The file is Godot's ini-like `ConfigFile` text. An autoload line is
//! `Name="*res://path.gd"`: the `*` marks it enabled as a global name, and
//! a line without it is loaded but not reachable by name, so it is skipped.

use std::collections::BTreeMap;

/// Every enabled autoload of `text`: its global name and its path as written
/// (`res://autoload/events.gd`).
pub fn autoloads(text: &str) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    let mut in_autoload = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_autoload = line == "[autoload]";
            continue;
        }
        if !in_autoload || line.starts_with(';') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        let Some(path) = value.strip_prefix("\"*").and_then(|rest| rest.strip_suffix('"')) else {
            continue;
        };
        let name = name.trim();
        if !name.is_empty() && !path.is_empty() {
            found.insert(name.to_string(), path.to_string());
        }
    }
    found
}
