//! No shell, inherited credentials, owner hooks, tools, or persisted transcripts.
use super::*;
use memory_protocol::Uuid;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    process::Stdio,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

pub(super) struct Output {
    pub success: bool,
    pub bytes: Vec<u8>,
}
pub(super) struct Home(pub(super) PathBuf);
impl Home {
    pub(super) fn new(root: &std::path::Path) -> std::result::Result<Self, Failure> {
        let meta = fs::symlink_metadata(root).map_err(|_| Failure::Unavailable)?;
        // Operator creates this private runtime directory at authorized install.
        // SAFETY: geteuid takes no arguments and has no preconditions.
        if !meta.is_dir() || meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() } {
            return Err(Failure::Unavailable);
        }
        let path = root.join(format!("claude-memory-{}", Uuid::new_v4()));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|_| Failure::Unavailable)?;
        Ok(Self(path))
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
pub(super) struct Group(pub(super) u32);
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
pub(super) fn command(executable: &std::path::Path, home: &Home) -> Command {
    let mut c = Command::new(executable);
    c.env_clear()
        .current_dir(&home.0)
        .env("HOME", &home.0)
        .env("CLAUDE_CONFIG_DIR", home.0.join("config"))
        .env("TMPDIR", &home.0)
        .env("CLAUDE_CODE_TMPDIR", &home.0)
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("DISABLE_AUTOUPDATER", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    c
}
async fn execute(
    mut command: Command,
    input: &[u8],
    timeout: Duration,
    limit: usize,
) -> std::result::Result<Output, Failure> {
    let mut child = command.spawn().map_err(|_| Failure::NotSent)?;
    let _group = Group(child.id().ok_or(Failure::Unknown)?);
    let mut stdin = child.stdin.take().ok_or(Failure::Unknown)?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or(Failure::Unknown)?
        .take((limit + 1) as u64);
    let mut bytes = Vec::new();
    let operation = async {
        let write = async move {
            stdin.write_all(input).await?;
            stdin.shutdown().await?;
            drop(stdin);
            Ok::<_, std::io::Error>(())
        };
        let read = async {
            stdout.read_to_end(&mut bytes).await?;
            if bytes.len() > limit {
                return Err(std::io::Error::other("bounded output exceeded"));
            }
            Ok(())
        };
        let (_, (), status) = tokio::try_join!(write, read, child.wait())?;
        Ok::<_, std::io::Error>(status.success())
    };
    let success = tokio::time::timeout(timeout, operation)
        .await
        .map_err(|_| Failure::Unknown)?
        .map_err(|_| Failure::Unknown)?;
    // A failed run still prints its JSON result; the caller reads only its
    // fixed-vocabulary fields.
    Ok(Output { success, bytes })
}
/// Check the selected CLI version without sending a model request.
/// Managed candidates pass the full adapter qualification before generation.
pub(super) async fn pinned(
    executable: &std::path::Path,
    home: &Home,
) -> std::result::Result<(), Failure> {
    let mut probe = command(executable, home);
    probe.arg("--version");
    let version = execute(probe, b"", Duration::from_secs(5), 256)
        .await
        .map_err(|_| Failure::Unavailable)?;
    if !version.success
        || !String::from_utf8_lossy(&version.bytes)
            .trim()
            .strip_suffix(" (Claude Code)")
            .is_some_and(crate::memory::providers::managed::valid_version)
    {
        return Err(Failure::Unavailable);
    }
    Ok(())
}
pub(super) async fn run(
    adapter: &ClaudeSubscription,
    model: &Model,
    request: &Request,
    token: &str,
    evidence: &[u8],
) -> std::result::Result<Output, Failure> {
    let home = Home::new(&adapter.scratch)?;
    pinned(&adapter.executable, &home).await?;
    let (schema, prompt, wire_evidence) = if request.mode == Mode::PromotionAudit {
        let (schema, evidence) = audit::input(request).map_err(|_| Failure::Unavailable)?;
        let prompt = format!(
            "{} Transport format: results is an object keyed by the candidate id slots in the evidence. Return one verdict under every required slot, including rejected or uncertain candidates (approved=false). Do not add an id field or any other keys. Slots are local to this request, not memory identifiers.",
            prompts::prompt(request.mode)
        );
        (
            Some(schema),
            prompt,
            Some(serde_json::to_vec(&evidence).map_err(|_| Failure::Unavailable)?),
        )
    } else if request.mode == Mode::TaskStartChoice {
        (
            None,
            format!("{} {}", prompts::prompt(request.mode), chooser::FORMAT),
            Some(chooser::evidence(request)?),
        )
    } else {
        (
            Some(schemas::schema(request.mode)),
            prompts::prompt(request.mode),
            None,
        )
    };
    let mut c = command(&adapter.executable, &home);
    c.env("CLAUDE_CODE_OAUTH_TOKEN", token)
        .env(
            "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
            if request.mode.recall_time() {
                "1024"
            } else if matches!(request.mode, Mode::Distill | Mode::Guidance) {
                // EX-202: up to ten facts from one conversation part.
                "8192"
            } else {
                "4096"
            },
        )
        .env("CLAUDE_CODE_MAX_RETRIES", "0")
        .env("CLAUDE_CODE_NONSTREAMING_TIMEOUT_RETRIES", "0")
        .env("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1")
        .env("CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK", "1")
        // A normal answer takes two turns (the structured output, then the
        // close). Room for three schema retries keeps one malformed answer
        // from failing the call (EX-19).
        .env(
            "MAX_STRUCTURED_OUTPUT_RETRIES",
            if request.mode.recall_time() { "0" } else { "3" },
        )
        .args([
            "-p",
            "--safe-mode",
            "--no-session-persistence",
            "--setting-sources",
            "",
            "--settings",
            "{\"disableAllHooks\":true}",
            "--tools",
            "",
            "--strict-mcp-config",
            "--mcp-config",
            "{\"mcpServers\":{}}",
            "--disable-slash-commands",
            "--no-chrome",
            "--permission-mode",
            "dontAsk",
            "--permission-prompts",
            "none",
            "--max-turns",
            &match request.mode {
                Mode::BoundedRecall => 2,
                Mode::TaskStartChoice => 1,
                _ => MAX_TURNS,
            }
            .to_string(),
            "--output-format",
            "json",
            "--model",
            &model.model,
            "--system-prompt",
            &prompt,
        ]);
    if let Some(schema) = schema {
        c.arg("--json-schema")
            .arg(serde_json::to_string(&schema).map_err(|_| Failure::Unavailable)?);
    }
    // Recall uses low effort to meet its synchronous deadline. The Haiku 5.5
    // Writer also needs low effort to fit real handoffs in its output limit.
    if request.mode.recall_time()
        || (request.mode == Mode::Distill && model.model == "claude-haiku-5-5")
    {
        c.args(["--effort", "low"]);
    }
    // Evidence travels only on stdin, not process arguments or a prompt file.
    // No --bare: this CLI version's bare mode bypasses subscription auth.
    // No --remote/--cloud: enqueue receipts are not completed structured jobs.
    execute(
        c,
        wire_evidence.as_deref().unwrap_or(evidence),
        adapter.timeout,
        MAX_OUTPUT_BYTES,
    )
    .await
}
