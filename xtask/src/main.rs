//! Project automation, run as `cargo xtask <task>`.
//!
//! Plain Rust instead of Makefiles or shell scripts: it runs the same way
//! everywhere Cargo does, and CI calls exactly what developers run locally.

use std::{env, path::PathBuf};

use xshell::{Shell, cmd};

const USAGE: &str = "\
usage: cargo xtask <task>

tasks:
  ci       fmt, clippy and tests; what CI runs";

fn main() -> xshell::Result<()> {
    let sh = Shell::new()?;
    sh.change_dir(project_root());

    match env::args().nth(1).as_deref() {
        Some("ci") => ci(&sh),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}

fn ci(sh: &Shell) -> xshell::Result<()> {
    cmd!(sh, "cargo fmt --all --check").run()?;
    cmd!(sh, "cargo clippy --workspace --all-targets -- -D warnings").run()?;
    // Alone, so that no other package turns its `std` feature on.
    cmd!(sh, "cargo clippy -p rmx-core --all-targets -- -D warnings").run()?;
    cmd!(sh, "cargo test --workspace").run()?;
    Ok(())
}

fn project_root() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .parent()
        .expect("xtask lives one level below the workspace root")
        .to_owned()
}
