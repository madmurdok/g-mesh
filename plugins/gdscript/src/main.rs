//! `g-mesh-plugin-gdscript`: the entry point the SDK's [`run`] loop drives.

use g_mesh_plugin_sdk::{run, PluginSpec};

use g_mesh_plugin_gdscript::extractor::GdExtractor;

fn main() -> ! {
    run(GdExtractor, PluginSpec::from_manifest_str(include_str!("../plugin.toml")), None)
}
