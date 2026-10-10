//! The build's identity for `--debug-line` and the screenshot sidecar: the
//! short commit sha, and whether the client tree differed from it when this
//! build ran. A screenshot that carries its build can be matched to the code
//! that drew it; one that does not has to be dated by guesswork.
//!
//! No dependency: `git` is asked directly, and a tree without git (a source
//! tarball, a machine without it on PATH) builds with `unknown`.

use std::path::Path;
use std::process::Command;

fn git(args: &[&str], dir: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into());
    let here = Path::new(&manifest);
    // `client/`, the tree a binary is built from. `crates/` is its parent.
    let client = here.join("../..");
    let sha = git(&["rev-parse", "--short=7", "HEAD"], here).unwrap_or_else(|| "unknown".into());
    // Tracked changes under `client/` only: the specs and the RE half do not
    // change what this binary does.
    let dirty = match Command::new("git")
        .args(["diff", "--quiet", "HEAD", "--", "."])
        .current_dir(&client)
        .status()
    {
        Ok(s) if s.code() == Some(1) => "+dirty",
        _ => "",
    };
    println!("cargo:rustc-env=ACRE_BUILD_SHA={sha}");
    println!("cargo:rustc-env=ACRE_BUILD_DIRTY={dirty}");
    // Re-run when HEAD moves (a commit, a checkout) and when a client source
    // changes — never on `.git/index`, which `git status` rewrites and which
    // would rebuild this crate for nothing.
    if let (Some(gd), Some(cd)) = (
        git(&["rev-parse", "--absolute-git-dir"], here),
        git(&["rev-parse", "--git-common-dir"], here),
    ) {
        let cd = if Path::new(&cd).is_absolute() {
            Path::new(&cd).to_path_buf()
        } else {
            here.join(cd)
        };
        println!("cargo:rerun-if-changed={gd}/HEAD");
        println!("cargo:rerun-if-changed={}", cd.join("refs/heads").display());
        println!(
            "cargo:rerun-if-changed={}",
            cd.join("packed-refs").display()
        );
    }
    println!("cargo:rerun-if-changed={}", here.join("..").display());
    println!("cargo:rerun-if-changed=build.rs");
    exe_icon(here);
}

/// Item ICON1: `assets/acre.ico` as the `acre` exe's icon resource 1 —
/// the first icon in the file, which Explorer shows. Windows targets only,
/// through the Windows SDK's `rc.exe` (`embed-resource`, a build-only
/// dependency). A machine with no `rc.exe` still builds: the result is a
/// `cargo:warning` and an exe with no icon resource, never a failed build.
#[cfg(windows)]
fn exe_icon(here: &Path) {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let ico = here.join("assets/acre.ico");
    println!("cargo:rerun-if-changed={}", ico.display());
    let Ok(out) = std::env::var("OUT_DIR") else {
        return;
    };
    // The script names the icon by absolute path, so rc.exe's working
    // directory does not matter; rc accepts '/' separators.
    let rc = Path::new(&out).join("acre-icon.rc");
    let script = format!(
        "1 ICON \"{}\"\n",
        ico.display().to_string().replace('\\', "/")
    );
    if std::fs::write(&rc, script).is_err() {
        println!("cargo:warning=acre: could not write the icon script; no exe icon");
        return;
    }
    match embed_resource::compile_for(&rc, ["acre"], embed_resource::NONE) {
        embed_resource::CompilationResult::Ok | embed_resource::CompilationResult::NotWindows => {}
        other => println!("cargo:warning=acre: exe icon not embedded ({other})"),
    }
}

#[cfg(not(windows))]
fn exe_icon(_: &Path) {}
