//! Build script: cargo compiles and runs it before building the crate, like
//! an MSBuild target that runs before compilation. It puts `link.x` on the
//! linker search path for crates that link against this one, so `-Tlink.x`
//! in their `.cargo/config.toml` finds it.

use std::{env, fs, path::PathBuf};

fn main() {
    if env::var_os("CARGO_FEATURE_RT").is_none() {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    fs::copy("link.x", out.join("link.x")).expect("copying link.x to OUT_DIR");
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=link.x");
}
