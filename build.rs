//! Build script: cargo compiles and runs it before building the crate, like
//! an MSBuild target that runs before compilation. It does two things:
//!
//! - Stamps the version of the boot images from git, as
//!   `Nerdbank.GitVersioning` does for a .NET build: `RPI_HAL_VERSION`, which
//!   the crate exposes as `rpi_hal::VERSION`.
//! - Puts `link.x` on the linker search path for crates that link against
//!   this one, so `-Tlink.x` in their `.cargo/config.toml` finds it.

use std::{env, fs, path::PathBuf, process::Command};

use nerdbank_gitversioning::{GitContext, GitEngine, VersionOracle};

fn main() {
    stamp_version();
    if env::var_os("CARGO_FEATURE_RT").is_some() {
        let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
        fs::copy("link.x", out.join("link.x")).expect("copying link.x to OUT_DIR");
        println!("cargo:rustc-link-search={}", out.display());
        println!("cargo:rerun-if-changed=link.x");
    }
}

fn stamp_version() {
    let version = nbgv_version().unwrap_or_else(|reason| {
        // Not worth failing a build over, but worth saying why it looks odd.
        println!("cargo:warning=falling back to git describe: {reason}");
        git(&["describe", "--tags", "--always", "--dirty"])
            .unwrap_or_else(|| "0.0.0-unknown".to_owned())
    });
    println!("cargo:rustc-env=RPI_HAL_VERSION={version}");

    println!("cargo:rerun-if-changed=version.json");
    // Rerun on a commit or checkout. In a worktree `.git` is a file, so ask
    // git where HEAD, its log and the index are rather than naming `.git/HEAD`.
    for path in ["HEAD", "logs/HEAD", "index"] {
        if let Some(p) = git(&["rev-parse", "--git-path", path]) {
            println!("cargo:rerun-if-changed={p}");
        }
    }
}

/// The version Nerdbank.GitVersioning calculates from `version.json` and the
/// number of commits since it last changed.
fn nbgv_version() -> Result<String, String> {
    let context = GitContext::create(".", None, GitEngine::ReadOnly)
        .map_err(|e| format!("opening the repository: {e}"))?;
    let oracle =
        VersionOracle::new(&context, None).map_err(|e| format!("calculating the version: {e}"))?;
    Ok(oracle.assembly_informational_version())
}

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
