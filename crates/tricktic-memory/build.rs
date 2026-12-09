use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Every file under `dir`, as (address inside the site, absolute path), for the embedded settings site.
fn site_files(root: &Path, dir: &Path, files: &mut Vec<(String, PathBuf)>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|error| {
        panic!(
            "the built settings site is missing ({}: {error}); run `npm ci && npm run build` in apps/settings and commit apps/settings/dist",
            dir.display()
        )
    });
    for entry in entries {
        let path = entry.expect("settings site entry").path();
        if path.is_dir() {
            site_files(root, &path, files);
        } else {
            let name = path
                .strip_prefix(root)
                .expect("site file under its root")
                .to_str()
                .expect("site file names are UTF-8")
                .replace('\\', "/");
            files.push((name, path));
        }
    }
}

/// The settings site is built by Node ahead of time and committed, so this
/// build (and a release build from a clean checkout) only reads files.
fn embed_settings_site() {
    let app = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"))
        .join("../../apps/settings")
        .canonicalize()
        .expect("apps/settings exists");
    let dist = app.join("dist");
    let headers = app.join("security-headers.json");
    println!("cargo:rerun-if-changed={}", dist.display());
    println!("cargo:rerun-if-changed={}", headers.display());
    let mut files = Vec::new();
    site_files(&dist, &dist, &mut files);
    files.sort();
    assert!(
        files.iter().any(|(name, _)| name == "index.html"),
        "apps/settings/dist has no index.html; run `npm run build` in apps/settings and commit apps/settings/dist"
    );
    let mut source = String::from("static FILES: &[(&str, &[u8])] = &[\n");
    for (name, path) in &files {
        writeln!(source, "    ({name:?}, include_bytes!({path:?})),").expect("write to string");
    }
    writeln!(
        source,
        "];\nconst SECURITY_HEADERS: &str = include_str!({headers:?});"
    )
    .expect("write to string");
    let out =
        PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("settings_site_files.rs");
    std::fs::write(out, source).expect("write the settings site table");
}
fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
fn main() {
    // Track content and the actual worktree ref, including detached release
    // checkouts. Caller JSON cannot invent benchmark release provenance.
    println!("cargo:rerun-if-changed=../../migrations");
    println!("cargo:rerun-if-changed=../../crates");
    println!("cargo:rerun-if-changed=../../Cargo.lock");
    for name in [
        Some("HEAD".to_owned()),
        git(&["symbolic-ref", "-q", "HEAD"]),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(path) = git(&["rev-parse", "--path-format=absolute", "--git-path", &name]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let commit = git(&["rev-parse", "HEAD"])
        .filter(|v| v.len() == 40 && v.bytes().all(|c| c.is_ascii_hexdigit()))
        .unwrap_or_else(|| "unavailable".into());
    let dirty =
        git(&["status", "--porcelain", "--untracked-files=normal"]).is_none_or(|v| !v.is_empty());
    embed_settings_site();
    println!("cargo:rustc-env=MEMORY_BUILD_COMMIT={commit}");
    println!("cargo:rustc-env=MEMORY_BUILD_DIRTY={dirty}");
}
