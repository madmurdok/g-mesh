//! Thin entry point: the whole command surface lives in `cli`, where it can
//! be unit-tested without taking over a real process's argv.

fn main() {
    if let Err(err) = g_mesh::run() {
        g_mesh::log_line!("g-mesh: {err:#}");
        std::process::exit(g_mesh::exit_code(&err));
    }
}
