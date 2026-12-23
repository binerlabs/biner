use std::{env, path::Path, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("/usr/bin/git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8(out.stdout).ok())
        .flatten()
        .map(|s| s.trim().to_owned())
}

fn main() {
    // Cargo's default package scan does not see branch changes or an index-only commit.
    for input in [
        "src",
        "assets/gallery",
        "tests",
        "build.rs",
        "Cargo.toml",
        "Cargo.lock",
    ] {
        println!("cargo:rerun-if-changed={input}");
    }
    let mut revision = None;
    let mut dirty = "unknown";
    if git(&["ls-files", "--error-unmatch", "Cargo.toml"]).is_some() {
        let branch = git(&["symbolic-ref", "-q", "HEAD"]);
        for name in ["HEAD", "index", "packed-refs"]
            .into_iter()
            .chain(branch.as_deref())
        {
            if let Some(path) = git(&["rev-parse", "--git-path", name])
                && !path.chars().any(char::is_control)
                && Path::new(&path).exists()
            {
                println!("cargo:rerun-if-changed={path}");
            }
        }
        revision = git(&["rev-parse", "--verify", "HEAD"])
            .filter(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()));
        if let Some(status) = git(&[
            "status",
            "--porcelain=v1",
            "--untracked-files=normal",
            "--",
            "src",
            "assets/gallery",
            "tests",
            "build.rs",
            "Cargo.toml",
            "Cargo.lock",
        ]) {
            dirty = if status.is_empty() { "false" } else { "true" };
        }
    }
    println!(
        "cargo:rustc-env=BINER_REVISION={}",
        revision.as_deref().unwrap_or("unknown")
    );
    println!("cargo:rustc-env=BINER_DIRTY={dirty}");
    println!(
        "cargo:rustc-env=BINER_TARGET={}",
        env::var("TARGET").unwrap()
    );
    println!(
        "cargo:rustc-env=BINER_PROFILE={}",
        env::var("PROFILE").unwrap()
    );
}
