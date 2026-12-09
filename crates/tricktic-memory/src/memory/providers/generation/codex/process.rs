//! No shell, inherited credentials, owner configuration, hooks, tools or
//! persisted sessions. Every run gets its own private home, removed afterwards.
use super::*;
use memory_protocol::Uuid;
use std::{
    fs,
    io::Read,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
    process::Stdio,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

/// Diagnostics are read only to classify a failure; they are never stored.
const MAX_DIAGNOSTIC_BYTES: usize = 16_384;
/// Tool families the pinned CLI can offer. Every one is switched off.
use crate::memory::providers::managed::CODEX_TOOLS_OFF as TOOLS_OFF;

pub(super) struct Output {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}
pub(super) struct Home(pub PathBuf);
impl Home {
    pub fn new(root: &Path, purpose: &str) -> std::result::Result<Self, Failure> {
        let meta = fs::symlink_metadata(root).map_err(|_| Failure::Unavailable)?;
        // Operator creates this private runtime directory at authorized install.
        // SAFETY: geteuid takes no arguments and has no preconditions.
        if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
            return Err(Failure::Unavailable);
        }
        let home = Self(root.join(format!("codex-{purpose}-{}", Uuid::new_v4())));
        for path in [home.0.clone(), home.work()] {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(path)
                .map_err(|_| Failure::Unavailable)?;
        }
        Ok(home)
    }
    /// The model's working root: empty, and apart from the login file.
    fn work(&self) -> PathBuf {
        self.0.join("work")
    }
    fn login(&self) -> PathBuf {
        self.0.join("auth.json")
    }
    pub fn write(&self, name: &str, bytes: &[u8]) -> std::result::Result<PathBuf, Failure> {
        use std::io::Write;
        let path = self.0.join(name);
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .and_then(|mut f| f.write_all(bytes))
            .map_err(|_| Failure::Unavailable)?;
        Ok(path)
    }
    pub fn write_login(&self, document: &[u8]) -> std::result::Result<(), Failure> {
        self.write("auth.json", document).map(|_| ())
    }
    /// The login file as the CLI left it, if it is a bounded regular file.
    pub fn read_login(&self) -> Option<Material> {
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.login())
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() > MAX_DOCUMENT_BYTES as u64 {
            return None;
        }
        let mut bytes = Material(Vec::new());
        file.take(MAX_DOCUMENT_BYTES as u64 + 1)
            .read_to_end(&mut bytes.0)
            .ok()?;
        (bytes.0.len() <= MAX_DOCUMENT_BYTES).then_some(bytes)
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
pub(super) struct Group(pub u32);
impl Drop for Group {
    fn drop(&mut self) {
        if self.0 > 1 && self.0 <= i32::MAX as u32 {
            // SAFETY: this is the process group created for this one invocation.
            // Kill on cancellation as well as timeout, including descendants.
            unsafe {
                libc::kill(-(self.0 as i32), libc::SIGKILL);
            }
        }
    }
}
/// The CLI sees only its private home: never the operator's own Codex home,
/// an API key, a proxy or any other inherited variable.
pub(super) fn command(executable: &Path, home: &Home) -> Command {
    let mut c = Command::new(executable);
    c.env_clear()
        .current_dir(home.work())
        .env("HOME", &home.0)
        .env("CODEX_HOME", &home.0)
        .env("TMPDIR", &home.0)
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env("NO_COLOR", "1")
        // The login lives in this home's file, never in a desktop keyring.
        .args([
            "-c",
            "cli_auth_credentials_store=\"file\"",
            "-c",
            "check_for_update_on_startup=false",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    c
}
pub(super) async fn execute(
    mut command: Command,
    input: &[u8],
    timeout: Duration,
    limit: usize,
) -> std::result::Result<Output, Failure> {
    let mut child = command.spawn().map_err(|_| Failure::NotSent)?;
    let _group = Group(child.id().ok_or(Failure::Unknown)?);
    let mut stdin = child.stdin.take().ok_or(Failure::Unknown)?;
    let mut out = child
        .stdout
        .take()
        .ok_or(Failure::Unknown)?
        .take((limit + 1) as u64);
    let mut err = child.stderr.take().ok_or(Failure::Unknown)?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let operation = async {
        let write = async move {
            stdin.write_all(input).await?;
            stdin.shutdown().await?;
            drop(stdin);
            Ok::<_, std::io::Error>(())
        };
        let read = async {
            out.read_to_end(&mut stdout).await?;
            if stdout.len() > limit {
                return Err(std::io::Error::other("bounded output exceeded"));
            }
            Ok(())
        };
        // Keep the head and drain the rest so a chatty CLI never blocks.
        let diagnostics = async {
            let mut chunk = [0u8; 4096];
            loop {
                let n = err.read(&mut chunk).await?;
                if n == 0 {
                    return Ok::<_, std::io::Error>(());
                }
                let room = MAX_DIAGNOSTIC_BYTES - stderr.len();
                stderr.extend_from_slice(&chunk[..n.min(room)]);
            }
        };
        let (_, (), (), status) = tokio::try_join!(write, read, diagnostics, child.wait())?;
        Ok::<_, std::io::Error>(status.success())
    };
    let success = tokio::time::timeout(timeout, operation)
        .await
        .map_err(|_| Failure::Unknown)?
        .map_err(|_| Failure::Unknown)?;
    Ok(Output {
        success,
        stdout,
        stderr,
    })
}
/// No model request has been sent during this local capability check.
pub(super) async fn pinned(executable: &Path, home: &Home) -> std::result::Result<(), Failure> {
    let mut probe = command(executable, home);
    probe.arg("--version");
    let version = execute(probe, b"", Duration::from_secs(5), 256)
        .await
        .map_err(|_| Failure::Unavailable)?;
    if !version.success
        || !String::from_utf8_lossy(&version.stdout)
            .trim()
            .strip_prefix("codex-cli ")
            .is_some_and(crate::memory::providers::managed::valid_version)
    {
        return Err(Failure::Unavailable);
    }
    Ok(())
}
/// One headless turn: the answer must match the schema, and nothing else runs.
pub(super) async fn generate(
    codex: &Inner,
    executable: &Path,
    home: &Home,
    model: &Model,
    request: &Request,
) -> std::result::Result<Output, Failure> {
    pinned(executable, home).await?;
    let schema =
        serde_json::to_vec(&schemas::schema(request.mode)).map_err(|_| Failure::Unavailable)?;
    let schema = home.write(&format!("schema-{}.json", Uuid::new_v4()), &schema)?;
    // A JSON string is a valid TOML basic string, so the fixed mode rules
    // reach the CLI as one literal value.
    let rules =
        serde_json::to_string(&prompts::prompt(request.mode)).map_err(|_| Failure::Unavailable)?;
    let evidence = serde_json::to_vec(&request.evidence).map_err(|_| Failure::Unavailable)?;
    let mut c = command(executable, home);
    c.args([
        "exec",
        "--ignore-user-config",
        "--ignore-rules",
        "--ephemeral",
        "--skip-git-repo-check",
        "--sandbox",
        "read-only",
        "--color",
        "never",
        "--json",
        "-c",
        "web_search=\"disabled\"",
        "-c",
        "mcp_servers={}",
        "-c",
        "project_doc_max_bytes=0",
        "-c",
        "check_for_update_on_startup=false",
        "-c",
        "analytics.enabled=false",
    ]);
    for feature in TOOLS_OFF {
        c.args(["--disable", feature]);
    }
    c.arg("-c")
        .arg(format!("developer_instructions={rules}"))
        .arg("--model")
        .arg(&model.model)
        .arg("--cd")
        .arg(home.work())
        .arg("--output-schema")
        .arg(schema);
    if request.mode.recall_time() {
        // Low reasoning effort keeps researcher calls short (EX-158 benchmark).
        c.args(["-c", "model_reasoning_effort=\"low\""]);
    }
    // Evidence travels only on stdin, not process arguments or a prompt file.
    execute(c, &evidence, codex.timeout, MAX_EVENT_BYTES).await
}
/// The models the connected login offers, as the CLI's catalog JSON.
pub(super) async fn models(
    _codex: &Inner,
    executable: &Path,
    home: &Home,
) -> std::result::Result<Output, Failure> {
    pinned(executable, home).await?;
    let mut c = command(executable, home);
    c.args(["debug", "models"]);
    execute(c, b"", Duration::from_secs(30), MAX_CATALOG_BYTES).await
}
