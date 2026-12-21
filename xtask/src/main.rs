//! Project automation, run as `cargo xtask <task>`.
//!
//! Plain Rust instead of Makefiles or shell scripts: it runs the same way
//! everywhere Cargo does, and CI calls exactly what developers run locally.

use std::{env, path::PathBuf};

use anyhow::{Context, Result, bail};
use xshell::{Shell, cmd};

const USAGE: &str = "\
usage: cargo xtask <task>

tasks:
  ci       fmt, clippy and tests; what CI runs
  doctor   check that the required external tools are installed";

fn main() -> Result<()> {
    let sh = Shell::new()?;
    sh.change_dir(project_root());

    match env::args().nth(1).as_deref() {
        Some("ci") => ci(&sh),
        Some("doctor") => doctor(&sh),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}

fn ci(sh: &Shell) -> Result<()> {
    doctor(sh)?;
    cmd!(sh, "cargo fmt --all --check").run()?;
    cmd!(sh, "cargo clippy --workspace --all-targets -- -D warnings").run()?;
    // Alone, so that no other package turns its `std` feature on.
    cmd!(sh, "cargo clippy -p rmx-core --all-targets -- -D warnings").run()?;
    cmd!(sh, "cargo test --workspace").run()?;
    Ok(())
}

/// Fails early with an install hint instead of deep inside a build script.
fn doctor(sh: &Shell) -> Result<()> {
    let zig = env::var("ZIG").unwrap_or_else(|_| "zig".to_owned());
    let version = cmd!(sh, "{zig} version").quiet().read().context(
        "zig not found; libghostty-vt's `vendored` feature needs Zig 0.17.x (or set ZIG)",
    )?;
    if !version.starts_with("0.17.") {
        bail!("found Zig {version}, but libghostty-vt needs 0.17.x (set ZIG to override)");
    }
    eprintln!("ok: zig {version}");
    Ok(())
}

fn project_root() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .parent()
        .expect("xtask lives one level below the workspace root")
        .to_owned()
}
