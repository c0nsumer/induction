use std::path::{Path, PathBuf};
use std::process::Command;

/// What a git command prints, if it works and prints anything.
fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

fn git_hash() -> Option<String> {
    std::env::var("GIT_HASH")
        .ok()
        .map(|hash| hash.trim().to_owned())
        .filter(|hash| !hash.is_empty())
        .or_else(|| git(&["rev-parse", "HEAD"]))
}

/// Run this script again when `path` changes. Only if it's there: told to
/// watch a path which doesn't exist, cargo runs the script on every build,
/// and compiles the whole crate again each time.
fn watch(path: &Path) {
    if path.exists() {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}

fn main() {
    let mut version = env!("CARGO_PKG_VERSION").to_string();

    if let Some(hash) = git_hash() {
        version = format!("{} ({})", version, hash.get(..7).unwrap_or(&hash));
    }

    println!("cargo:rustc-env=VERSION_STRING={}", version);
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-env-changed=GIT_HASH");

    // In a worktree `.git` is a file, and HEAD and the branches are
    // elsewhere. Without git, or outside a repository, there's nothing to
    // watch.
    let dir = |arg| git(&["rev-parse", arg]).map(PathBuf::from);
    if let (Some(git_dir), Some(common_dir)) = (dir("--git-dir"), dir("--git-common-dir")) {
        // HEAD only changes when another branch is checked out. A new commit
        // moves the branch it names, which is a file under refs/heads, or a
        // line in packed-refs.
        let head = git_dir.join("HEAD");
        watch(&head);

        let branch = std::fs::read_to_string(&head)
            .ok()
            .and_then(|head| head.trim().strip_prefix("ref: ").map(str::to_owned))
            .map(|name| common_dir.join(name))
            .filter(|branch| branch.exists());
        match branch {
            Some(branch) => watch(&branch),
            // The branch is only in packed-refs. Its first commit from here
            // makes the file.
            None => watch(&common_dir.join("refs/heads")),
        }
        watch(&common_dir.join("packed-refs"));
    }
}
