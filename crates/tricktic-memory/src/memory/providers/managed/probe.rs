//! Local qualification never inherits logins or makes a model request.
use super::*;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};
// shell_tool controls command-tool availability. unified_exec controls resumable
// execution and ignores user opt-outs; its enabled status does not mean shell
// tools are exposed. Do not require that implementation flag to be false.
// https://learn.chatgpt.com/docs/config-file/config-reference
pub(crate) const CODEX_TOOLS_OFF: &[&str] = &[
    "shell_tool",
    "apps",
    "plugins",
    "hooks",
    "multi_agent",
    "image_generation",
    "browser_use",
    "computer_use",
    "skill_search",
    "tool_suggest",
    "sleep_tool",
    "goals",
    "memories",
];
struct Home(PathBuf);
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
struct Group(u32);
impl Drop for Group {
    fn drop(&mut self) {
        if self.0 > 1 && self.0 <= i32::MAX as u32 {
            // SAFETY: this process group was created for this probe only.
            unsafe {
                libc::kill(-(self.0 as i32), libc::SIGKILL);
            }
        }
    }
}
async fn run(tool: Tool, path: &Path, home: &Path, args: &[&str]) -> Result<String> {
    let mut c = Command::new(path);
    c.env_clear()
        .env("HOME", home)
        .env("CODEX_HOME", home)
        .env("CLAUDE_CONFIG_DIR", home)
        .env("TMPDIR", home)
        .env("DISABLE_AUTOUPDATER", "1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    if tool == Tool::Codex {
        c.args(["-c", "check_for_update_on_startup=false"]);
        for feature in CODEX_TOOLS_OFF {
            c.args(["--disable", feature]);
        }
    }
    c.args(args);
    let mut child = c.spawn().map_err(|_| Error::Probe)?;
    let _group = Group(child.id().ok_or(Error::Probe)?);
    let mut out = child.stdout.take().ok_or(Error::Probe)?.take(131073);
    let mut bytes = Vec::new();
    let operation = async {
        out.read_to_end(&mut bytes)
            .await
            .map_err(|_| Error::Probe)?;
        if bytes.len() > 131072 || !child.wait().await.map_err(|_| Error::Probe)?.success() {
            return Err(Error::Probe);
        }
        String::from_utf8(bytes).map_err(|_| Error::Probe)
    };
    tokio::time::timeout(Duration::from_secs(10), operation)
        .await
        .map_err(|_| Error::Probe)?
}
pub(super) async fn local(tool: Tool, path: &Path, version: &str, root: &Path) -> Result<()> {
    let home = Home(root.join(format!("probe-{}", Uuid::new_v4())));
    package::private_dir(&home.0)?;
    let line = run(tool, path, &home.0, &["--version"]).await?;
    let expected = match tool {
        Tool::Codex => format!("codex-cli {version}"),
        Tool::Claude => format!("{version} (Claude Code)"),
    };
    if line.trim() != expected {
        return Err(Error::Probe);
    }
    let args: &[&str] = match tool {
        Tool::Codex => &["exec", "--help"],
        Tool::Claude => &["--help"],
    };
    let help = run(tool, path, &home.0, args).await?;
    let required: &[&str] = match tool {
        Tool::Codex => &[
            "--output-schema",
            "--json",
            "--ephemeral",
            "--sandbox",
            "--ignore-user-config",
            "--ignore-rules",
        ],
        Tool::Claude => &[
            "--json-schema",
            "--output-format",
            "--tools",
            "--strict-mcp-config",
            "--safe-mode",
            "--no-session-persistence",
        ],
    };
    if required.iter().any(|s| !help.contains(s)) {
        return Err(Error::Probe);
    }
    if tool == Tool::Codex {
        let features = run(tool, path, &home.0, &["features", "list"]).await?;
        for feature in CODEX_TOOLS_OFF {
            if !features.lines().any(|line| {
                let words: Vec<_> = line.split_whitespace().collect();
                words.first() == Some(feature) && words.last() == Some(&"false")
            }) {
                return Err(Error::Probe);
            }
        }
    }
    Ok(())
}
