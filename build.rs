//! Build-time settings:
//! - `h5_1_12` / `h5_1_14` cfg flags for the HDF5 version hdf5-sys found;
//! - `HDF5BROWSR_VERSION`, the version printed by `--version`.

use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    hdf5_cfgs();
    version();
}

fn hdf5_cfgs() {
    println!("cargo::rustc-check-cfg=cfg(h5_1_12)");
    println!("cargo::rustc-check-cfg=cfg(h5_1_14)");
    let has = |v: &str| {
        std::env::vars().any(|(k, _)| k.starts_with(&format!("DEP_HDF5_VERSION_{v}")))
    };
    if has("1_12") || has("1_14") || has("2_") {
        println!("cargo::rustc-cfg=h5_1_12");
    }
    if has("1_14") || has("2_") {
        println!("cargo::rustc-cfg=h5_1_14");
    }
}

/// Takes the version from, in order: the `HDF5BROWSR_VERSION` variable (the
/// release workflow sets it to the pushed tag, e.g. `v1.2.3`), `git describe` in
/// a git checkout, or the version in Cargo.toml.
fn version() {
    println!("cargo::rerun-if-env-changed=HDF5BROWSR_VERSION");
    let pkg = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let version = std::env::var("HDF5BROWSR_VERSION")
        .ok()
        .map(|v| v.trim().trim_start_matches('v').to_owned())
        .filter(|v| !v.is_empty())
        .or_else(|| git_version(&pkg))
        .unwrap_or(pkg);
    println!("cargo::rustc-env=HDF5BROWSR_VERSION={version}");
}

/// `1.2.3` on a `v1.2.3` tag, `1.2.3-4-gabc1234` four commits later, and
/// `<Cargo.toml version>-dev+abc1234` before the first release tag.
fn git_version(pkg: &str) -> Option<String> {
    let root = std::env::var("CARGO_MANIFEST_DIR").ok()?;
    let git = Path::new(&root).join(".git");
    if !git.is_dir() {
        return None;
    }
    for p in ["HEAD", "refs/heads", "refs/tags", "packed-refs"] {
        let p = git.join(p);
        if p.exists() {
            println!("cargo::rerun-if-changed={}", p.display());
        }
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["describe", "--tags", "--match", "v[0-9]*", "--always"])
        .output()
        .ok()?;
    let described = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    if !out.status.success() || described.is_empty() {
        return None;
    }
    Some(match described.strip_prefix('v') {
        Some(tagged) => tagged.to_owned(),
        None => format!("{pkg}-dev+{described}"),
    })
}
