//! Claude sign-in as a flow the service drives (EX-71): the selected CLI's
//! `setup-token` runs in a private home on a pseudo-terminal, the page shows
//! Claude's own link, the owner pastes back the code Claude shows them, and
//! the token the CLI then prints is sealed as the account's setup token. The
//! operator's own Claude home is never read or written, nothing opens a
//! browser on the server, and the token is in no reply.
use super::*;
use crate::memory::store::items::Access;
use memory_protocol::{memory::ActorKind, Uuid};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    os::fd::{FromRawFd, OwnedFd},
    process::Stdio,
    sync::Mutex,
};
use time::OffsetDateTime;
use tokio::sync::{oneshot, watch};

/// How long a started sign-in waits for its code.
pub const WINDOW: Duration = Duration::from_secs(15 * 60);
/// How long the CLI may take to show its link.
const ANNOUNCE: Duration = Duration::from_secs(30);
/// How long the CLI may take to print the token once the code is in.
const FINISH: Duration = Duration::from_secs(60);
/// The newest screen output kept for reading; the CLI redraws as it goes.
const MAX_SCREEN_BYTES: usize = 65_536;
/// Wide enough that neither the link nor the token is wrapped.
const COLUMNS: u16 = 2000;
const MAX_CODE_BYTES: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Pending,
    Approved,
    Expired,
    Failed,
}
/// What the CLI's run came to, read by the request that sent the code.
#[derive(Clone, PartialEq, Eq)]
enum Outcome {
    Waiting,
    Token(String),
    Ended,
}
struct Attempt {
    id: Uuid,
    state: State,
    /// Why it failed, from a fixed vocabulary.
    reason: Option<&'static str>,
    verification_url: String,
    expires_at: OffsetDateTime,
    /// The terminal's keyboard, while the CLI waits for the code.
    input: Option<std::fs::File>,
    outcome: watch::Receiver<Outcome>,
    stop: Option<oneshot::Sender<()>>,
}
impl Attempt {
    fn view(&self) -> Value {
        // Until the CLI has printed it there is no link to show.
        let pending = self.state == State::Pending && !self.verification_url.is_empty();
        let message = match (self.state, self.reason) {
            (State::Pending, _) => "Open the link, sign in to Claude and paste the code it shows.",
            (State::Approved, _) => "Claude is connected.",
            (State::Expired, _) => "The sign-in ran out before a code was pasted. Start again.",
            (State::Failed, Some("code_refused")) => {
                "Claude did not accept that code. Start again and paste the newest code."
            }
            (State::Failed, Some("not_saved")) => {
                "Claude signed in, but the new sign-in failed its test and was not saved. Start again."
            }
            (State::Failed, _) => "Claude did not complete the sign-in. Start again.",
        };
        json!({
            "id":self.id,"state":match self.state {
                State::Pending => "pending",
                State::Approved => "approved",
                State::Expired => "expired",
                State::Failed => "failed",
            },"reason":self.reason,
            "verification_url":pending.then_some(&self.verification_url),
            "expires_at":pending.then(|| self.expires_at.format(&time::format_description::well_known::Rfc3339).ok()).flatten(),
            "needs_code":pending,
            "message":message,
        })
    }
}

/// The Claude sign-in, one attempt per account, held by this process. A
/// restart ends a pending attempt; the owner starts again.
#[derive(Clone)]
pub struct ClaudeLogin(Arc<Inner>);
struct Inner {
    executable: PathBuf,
    managed: Option<crate::memory::providers::managed::Manager>,
    managed_default: bool,
    scratch: PathBuf,
    window: Duration,
    attempts: Mutex<BTreeMap<Uuid, Attempt>>,
}
/// Why a pasted code did not produce a token.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No sign-in is waiting for a code.
    NotWaiting,
    /// The CLI did not print a token for this code.
    Refused,
}

/// Claude's own link on the CLI's screen. Only Anthropic's sign-in hosts are
/// relayed, so a changed CLI cannot make the page show another link.
fn link(text: &str) -> Option<String> {
    static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    PATTERN
        .get_or_init(|| {
            regex::Regex::new(r"https://(?:claude\.ai|claude\.com)/[A-Za-z0-9/_.?=&%:+~-]{1,2000}")
                .expect("fixed pattern")
        })
        .find(text)
        .map(|m| m.as_str().to_owned())
}
fn token(text: &str) -> Option<String> {
    static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    PATTERN
        .get_or_init(|| {
            regex::Regex::new(r"sk-ant-oat01-[A-Za-z0-9_-]{20,400}").expect("fixed pattern")
        })
        .find(text)
        .map(|m| m.as_str().to_owned())
}
/// The screen without its colours, cursor moves and terminal titles.
fn plain(bytes: &[u8]) -> String {
    static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let escapes = PATTERN.get_or_init(|| {
        regex::Regex::new(
            r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]",
        )
        .expect("fixed pattern")
    });
    escapes
        .replace_all(&String::from_utf8_lossy(bytes), "")
        .into_owned()
}
/// A pseudo-terminal as wide as `COLUMNS`: the CLI asks for its code only on one.
fn terminal() -> std::result::Result<(OwnedFd, OwnedFd), Failure> {
    let (mut master, mut slave) = (-1, -1);
    let size = libc::winsize {
        ws_row: 50,
        ws_col: COLUMNS,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: both descriptors are out-parameters, the name is not requested,
    // the default terminal settings are used and `size` outlives the call.
    let made = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            &size,
        )
    };
    if made != 0 || master < 0 || slave < 0 {
        return Err(Failure::Unavailable);
    }
    // SAFETY: openpty returned two new descriptors this process now owns.
    Ok(unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) })
}

impl ClaudeLogin {
    /// The same operator-owned paths as the Claude subscription transport.
    pub fn new(executable: PathBuf, scratch: PathBuf) -> Result<Self> {
        if !executable.is_absolute() || !scratch.is_absolute() {
            return Err(Error::Invalid);
        }
        Ok(Self(Arc::new(Inner {
            executable,
            managed: None,
            managed_default: false,
            scratch,
            window: WINDOW,
            attempts: Mutex::new(BTreeMap::new()),
        })))
    }
    pub(crate) fn from_subscription(adapter: &ClaudeSubscription) -> Self {
        Self(Arc::new(Inner {
            executable: adapter.executable.clone(),
            managed: adapter.managed.clone(),
            managed_default: adapter.managed_default,
            scratch: adapter.scratch.clone(),
            window: WINDOW,
            attempts: Mutex::new(BTreeMap::new()),
        }))
    }
    /// A shorter wait for a code, for stand-in compositions.
    pub fn with_login_window(self, window: Duration) -> Self {
        let inner = Arc::try_unwrap(self.0).unwrap_or_else(|_| unreachable!("not yet shared"));
        Self(Arc::new(Inner { window, ..inner }))
    }
    fn view(&self, tenant: Uuid) -> Value {
        let attempts = self.0.attempts.lock().expect("login attempts");
        attempts
            .get(&tenant)
            .map_or_else(|| json!({"state":"none"}), Attempt::view)
    }
    /// Stops a pending attempt and forgets the last one.
    fn cancel(&self, tenant: Uuid) -> Value {
        let attempt = self
            .0
            .attempts
            .lock()
            .expect("login attempts")
            .remove(&tenant);
        // Dropping the sender stops the CLI and removes its private home.
        drop(attempt);
        json!({"state":"none","message":"No Claude sign-in is in progress."})
    }
    fn settle(&self, tenant: Uuid, id: Uuid, state: State, reason: Option<&'static str>) {
        let mut attempts = self.0.attempts.lock().expect("login attempts");
        if let Some(attempt) = attempts.get_mut(&tenant).filter(|a| a.id == id) {
            attempt.state = state;
            attempt.reason = reason;
            attempt.input = None;
            attempt.stop = None;
        }
    }
    /// Starts a sign-in, or returns the one already waiting.
    async fn start(&self, tenant: Uuid) -> std::result::Result<Value, Failure> {
        let inner = &self.0;
        if let Some(pending) = inner
            .attempts
            .lock()
            .expect("login attempts")
            .get(&tenant)
            .filter(|a| a.state == State::Pending)
        {
            return Ok(pending.view());
        }
        let mut executable =
            crate::memory::providers::managed::Executable::external(inner.executable.clone());
        if let Some(manager) = &inner.managed {
            manager.ensure_storage().map_err(|_| Failure::Unavailable)?;
            if inner.managed_default
                || manager
                    .has_policy(tenant, crate::memory::providers::managed::Tool::Claude)
                    .await
                    .map_err(|_| Failure::Unavailable)?
            {
                executable = manager
                    .select(
                        tenant,
                        crate::memory::providers::managed::Tool::Claude,
                        false,
                        |_| async { Ok(()) },
                    )
                    .await
                    .map_err(|_| Failure::Unavailable)?;
            }
        }
        let home = process::Home::new(&inner.scratch)?;
        process::pinned(&executable, &home).await?;
        let (master, slave) = terminal()?;
        let screen = |fd: &OwnedFd| fd.try_clone().map_err(|_| Failure::Unavailable);
        let mut command = process::command(&executable, &home);
        command
            .arg("setup-token")
            .env("TERM", "xterm-256color")
            .env("COLUMNS", COLUMNS.to_string())
            .env("LINES", "50")
            // The owner opens the link in their own browser, never the server.
            .env("BROWSER", "/bin/true")
            .stdin(Stdio::from(screen(&slave)?))
            .stdout(Stdio::from(screen(&slave)?))
            .stderr(Stdio::from(slave));
        let mut child = command.spawn().map_err(|_| Failure::Unavailable)?;
        // The command held the terminal's other end; only the CLI has it now,
        // so reading ends when the CLI does.
        drop(command);
        let group = process::Group(child.id().ok_or(Failure::Unavailable)?);
        let mut reader = std::fs::File::from(screen(&master)?);
        let input = std::fs::File::from(master);
        let (screen_in, mut screen_out) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n @ 1..) = reader.read(&mut chunk) {
                if screen_in.blocking_send(chunk[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        let id = Uuid::new_v4();
        let (stop, mut stopped) = oneshot::channel::<()>();
        let (announce, announced) = oneshot::channel::<()>();
        let (outcome, outcome_out) = watch::channel(Outcome::Waiting);
        inner.attempts.lock().expect("login attempts").insert(
            tenant,
            Attempt {
                id,
                state: State::Pending,
                reason: None,
                verification_url: String::new(),
                expires_at: OffsetDateTime::now_utc() + inner.window,
                input: Some(input),
                outcome: outcome_out,
                stop: Some(stop),
            },
        );
        let task = self.clone();
        tokio::spawn(async move {
            let _home = home;
            let _executable = executable;
            let (mut shown, mut announce) = (Vec::new(), Some(announce));
            let mut show = |bytes: Vec<u8>| {
                shown.extend_from_slice(&bytes);
                if shown.len() > MAX_SCREEN_BYTES {
                    shown.drain(..shown.len() - MAX_SCREEN_BYTES);
                }
                let text = plain(&shown);
                if announce.is_some() {
                    let Some(url) = link(&text) else { return };
                    let mut attempts = task.0.attempts.lock().expect("login attempts");
                    if let Some(attempt) = attempts.get_mut(&tenant).filter(|a| a.id == id) {
                        attempt.verification_url = url;
                        let _ = announce.take().expect("announce").send(());
                    }
                } else if let Some(token) = token(&text) {
                    outcome.send_if_modified(|o| {
                        let first = *o == Outcome::Waiting;
                        if first {
                            *o = Outcome::Token(token);
                        }
                        first
                    });
                }
            };
            let expiry = tokio::time::sleep(task.0.window);
            tokio::pin!(expiry);
            loop {
                tokio::select! {
                    _ = child.wait() => break,
                    // Cancelled: dropping the CLI, its group and home ends it.
                    _ = &mut stopped => return,
                    _ = &mut expiry => {
                        if *outcome.borrow() == Outcome::Waiting {
                            task.settle(tenant, id, State::Expired, None);
                        }
                        return;
                    }
                    Some(bytes) = screen_out.recv() => show(bytes),
                }
            }
            // The CLI can print and exit faster than its screen was read.
            while let Ok(Some(bytes)) =
                tokio::time::timeout(Duration::from_secs(1), screen_out.recv()).await
            {
                show(bytes);
            }
            drop(group);
            let ended = outcome.send_if_modified(|o| {
                let waiting = *o == Outcome::Waiting;
                if waiting {
                    *o = Outcome::Ended;
                }
                waiting
            });
            if ended {
                task.settle(tenant, id, State::Failed, Some("not_completed"));
            }
        });
        if tokio::time::timeout(ANNOUNCE, announced)
            .await
            .is_ok_and(|shown| shown.is_ok())
        {
            return Ok(self.view(tenant));
        }
        // The CLI never showed a link. Removing the attempt stops it.
        let mut attempts = inner.attempts.lock().expect("login attempts");
        if attempts.get(&tenant).is_some_and(|a| a.id == id) {
            attempts.remove(&tenant);
        }
        Err(Failure::Unavailable)
    }
    /// Types the owner's code into the waiting CLI and returns the token it
    /// prints. A refused code ends the attempt.
    async fn finish(
        &self,
        tenant: Uuid,
        code: &str,
    ) -> std::result::Result<(Uuid, String), Refusal> {
        let (mut input, mut outcome, id) = {
            let attempts = self.0.attempts.lock().expect("login attempts");
            let attempt = attempts
                .get(&tenant)
                .filter(|a| a.state == State::Pending && !a.verification_url.is_empty())
                .filter(|a| *a.outcome.borrow() == Outcome::Waiting)
                .ok_or(Refusal::NotWaiting)?;
            let input = attempt.input.as_ref().ok_or(Refusal::NotWaiting)?;
            (
                input.try_clone().map_err(|_| Refusal::NotWaiting)?,
                attempt.outcome.clone(),
                attempt.id,
            )
        };
        let code = code.as_bytes().to_vec();
        // Typed, then Enter on its own, as a person would: a pasted line
        // ending in Enter is read as text.
        let typed = tokio::task::spawn_blocking(move || {
            input.write_all(&code)?;
            input.flush()?;
            std::thread::sleep(Duration::from_millis(300));
            input.write_all(b"\r")?;
            input.flush()
        })
        .await;
        let token = match typed {
            Ok(Ok(())) => {
                tokio::time::timeout(FINISH, outcome.wait_for(|o| *o != Outcome::Waiting))
                    .await
                    .ok()
                    .and_then(|o| o.ok().map(|o| o.clone()))
            }
            _ => None,
        };
        match token {
            Some(Outcome::Token(token)) => Ok((id, token)),
            _ => {
                self.settle(tenant, id, State::Failed, Some("code_refused"));
                Err(Refusal::Refused)
            }
        }
    }
}

impl Providers {
    pub fn with_claude_login(mut self, login: ClaudeLogin) -> Self {
        self.claude_login = Some(login);
        self
    }
    /// The account's sign-in: `GET` reads it, `POST` starts one or returns
    /// the one already waiting, `DELETE` cancels it. Owner only.
    pub(in crate::memory::providers) async fn claude_login(
        &self,
        a: &Access,
        method: &str,
    ) -> Result<Value> {
        if a.scope.actor_kind != ActorKind::Owner {
            return Err(Error::Denied);
        }
        let login = self.claude_login.as_ref().ok_or(Error::NotFound)?;
        let tenant = a.scope.tenant_id;
        match method {
            "GET" => Ok(login.view(tenant)),
            "POST" => login.start(tenant).await.map_err(|_| Error::Unavailable),
            "DELETE" => Ok(login.cancel(tenant)),
            _ => Err(Error::NotFound),
        }
    }
    /// Types the owner's code into the waiting sign-in. The token it yields
    /// goes to the setup-token path; `saved` reports how that went.
    pub(in crate::memory::providers) async fn claude_login_code(
        &self,
        a: &Access,
        code: &str,
    ) -> Result<std::result::Result<(Uuid, String), Refusal>> {
        if a.scope.actor_kind != ActorKind::Owner {
            return Err(Error::Denied);
        }
        let login = self.claude_login.as_ref().ok_or(Error::NotFound)?;
        let code = code.trim();
        if code.is_empty()
            || code.len() > MAX_CODE_BYTES
            || !code.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(Error::Invalid);
        }
        Ok(login.finish(a.scope.tenant_id, code).await)
    }
    pub(in crate::memory::providers) fn claude_login_saved(
        &self,
        a: &Access,
        id: Uuid,
        saved: bool,
    ) {
        if let Some(login) = &self.claude_login {
            let (state, reason) = if saved {
                (State::Approved, None)
            } else {
                (State::Failed, Some("not_saved"))
            };
            login.settle(a.scope.tenant_id, id, state, reason);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    /// A stand-in for the pinned CLI's `setup-token`: it insists on a
    /// terminal, shows a link, reads one line and prints a token for any code
    /// but one starting with "bad". Nothing is contacted.
    const STAND_IN: &str = r#"#!/usr/bin/python3
import os, sys
if sys.argv[1:] == ['--version']:
    print('2.1.289 (Claude Code)')
    sys.exit(0)
assert sys.argv[1:] == ['setup-token'], sys.argv
assert os.isatty(0) and os.isatty(1), 'needs a terminal'
assert os.environ['BROWSER'] == '/bin/true' and os.getcwd() == os.environ['HOME']
assert all(k not in os.environ for k in ['ANTHROPIC_API_KEY', 'CLAUDE_CODE_OAUTH_TOKEN', 'DATABASE_URL'])
sys.stdout.write("\x1b[2J\x1b[1mBrowser didn't open? Use the url below to sign in:\x1b[0m\r\n\r\n"
                 "\x1b[94mhttps://claude.com/cai/oauth/authorize?code=true&client_id=synthetic&state=s1\x1b[0m\r\n\r\n"
                 "Paste code here if prompted > ")
sys.stdout.flush()
code = sys.stdin.readline().strip()
if code.startswith('bad'):
    sys.stdout.write("\r\nOAuth error: Invalid code\r\n")
    sys.exit(1)
sys.stdout.write("\r\n\x1b[32mLong-lived authentication token created successfully!\x1b[0m\r\n\r\n"
                 "sk-ant-oat01-synthetic-" + code.replace('#', '-') + "-fixture-only\r\n")
"#;
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn fixture() -> (Fixture, ClaudeLogin) {
        let root = std::env::temp_dir().join(format!("claude-login-test-{}", Uuid::new_v4()));
        let scratch = root.join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&scratch, fs::Permissions::from_mode(0o700)).unwrap();
        let executable = root.join("claude");
        fs::write(&executable, STAND_IN).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        // Under parallel tests another thread's fork may still hold the new
        // file open for writing; exec then fails with ETXTBSY until it closes.
        for attempt in 0.. {
            match std::process::Command::new(&executable)
                .arg("--version")
                .output()
            {
                Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && attempt < 1000 => {
                    std::thread::sleep(std::time::Duration::from_millis(5))
                }
                Err(e) => panic!("stand-in did not start: {e}"),
                Ok(_) => break,
            }
        }
        let login = ClaudeLogin::new(executable, scratch).unwrap();
        (Fixture(root), login)
    }
    fn homes(f: &Fixture) -> usize {
        fs::read_dir(f.0.join("scratch")).unwrap().count()
    }

    #[tokio::test]
    async fn shows_claudes_link_then_turns_the_pasted_code_into_a_token() {
        let (f, login) = fixture();
        let tenant = Uuid::new_v4();
        assert_eq!(login.view(tenant)["state"], "none");
        let started = login.start(tenant).await.unwrap();
        assert_eq!(started["state"], "pending");
        assert_eq!(started["needs_code"], true);
        assert_eq!(
            started["verification_url"],
            "https://claude.com/cai/oauth/authorize?code=true&client_id=synthetic&state=s1"
        );
        assert!(started["user_code"].is_null());
        // A second start returns the same waiting sign-in.
        assert_eq!(login.start(tenant).await.unwrap()["id"], started["id"]);
        let (id, token) = login.finish(tenant, "abc123#s1").await.unwrap();
        assert_eq!(token, "sk-ant-oat01-synthetic-abc123-s1-fixture-only");
        assert_eq!(started["id"], json!(id));
        login.settle(tenant, id, State::Approved, None);
        let done = login.view(tenant);
        assert_eq!(done["state"], "approved");
        // The link is gone once it is used, and the token is in no view.
        assert!(
            done["verification_url"].is_null() && done.get("needs_code") == Some(&json!(false))
        );
        assert!(!done.to_string().contains("sk-ant"));
        // The CLI exits and its private home is removed.
        for _ in 0..50 {
            if homes(&f) == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(homes(&f), 0);
        // Nothing is waiting for a code now.
        assert_eq!(
            login.finish(tenant, "again").await,
            Err(Refusal::NotWaiting)
        );
    }

    #[tokio::test]
    async fn sign_in_uses_the_subscription_configuration_and_accepts_a_newer_cli() {
        let (f, login) = fixture();
        let executable = login.0.executable.clone();
        fs::write(
            &executable,
            STAND_IN.replace("2.1.289 (Claude Code)", "2.2.0 (Claude Code)"),
        )
        .unwrap();
        let adapter = ClaudeSubscription::new(executable.clone(), login.0.scratch.clone()).unwrap();
        let selected = ClaudeLogin::from_subscription(&adapter);
        assert_eq!(selected.0.executable, executable);
        assert_eq!(selected.0.scratch, login.0.scratch);
        let tenant = Uuid::new_v4();
        assert_eq!(selected.start(tenant).await.unwrap()["state"], "pending");
        selected.cancel(tenant);
        drop(f);
    }

    #[tokio::test]
    async fn a_refused_code_ends_the_sign_in_and_cancel_stops_a_waiting_one() {
        let (f, login) = fixture();
        let tenant = Uuid::new_v4();
        login.start(tenant).await.unwrap();
        assert_eq!(
            login.finish(tenant, "bad-code").await,
            Err(Refusal::Refused)
        );
        let failed = login.view(tenant);
        assert_eq!(failed["state"], "failed");
        assert_eq!(failed["reason"], "code_refused");
        assert!(failed["verification_url"].is_null());

        let other = Uuid::new_v4();
        login.start(other).await.unwrap();
        assert_eq!(login.cancel(other)["state"], "none");
        assert_eq!(login.view(other)["state"], "none");
        assert_eq!(login.finish(other, "late").await, Err(Refusal::NotWaiting));
        for _ in 0..50 {
            if homes(&f) == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(homes(&f), 0);
    }

    #[tokio::test]
    async fn a_sign_in_runs_out_when_no_code_comes() {
        let (_f, login) = fixture();
        // Long enough for the stand-in to start and show its link on a busy
        // machine (CI ran out of 6 seconds); the wait below polls past it.
        let login = login.with_login_window(Duration::from_secs(15));
        let tenant = Uuid::new_v4();
        login.start(tenant).await.unwrap();
        for _ in 0..400 {
            if login.view(tenant)["state"] != "pending" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(login.view(tenant)["state"], "expired");
        assert_eq!(login.finish(tenant, "late").await, Err(Refusal::NotWaiting));
    }

    #[test]
    fn relays_only_claude_links_and_finds_the_token_on_a_noisy_screen() {
        let screen = b"\x1b]0;claude\x07\x1b[2J\x1b[1mBrowser didn't open? Use the url below to sign in:\x1b[0m\r\n\
            \x1b[94mhttps://claude.com/cai/oauth/authorize?code=true&client_id=9d1c&scope=user%3Ainference&state=Ab_c-1\x1b[0m\r\n\
            Paste code here if prompted > ";
        let text = plain(screen);
        assert_eq!(
            link(&text).as_deref(),
            Some("https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c&scope=user%3Ainference&state=Ab_c-1")
        );
        assert_eq!(link("Open https://evil.example/claude.ai/oauth"), None);
        assert_eq!(token(&text), None);
        let done = plain(b"\x1b[32m\xe2\x9c\x93 Long-lived authentication token created successfully!\x1b[0m\r\n\r\nYour OAuth token (valid for 1 year):\r\n\r\n\x1b[1msk-ant-oat01-Synthetic_fixture-only-0123456789\x1b[0m\r\n");
        assert_eq!(
            token(&done).as_deref(),
            Some("sk-ant-oat01-Synthetic_fixture-only-0123456789")
        );
        assert_eq!(
            token("export CLAUDE_CODE_OAUTH_TOKEN=sk-ant-oat01-<token>"),
            None
        );
    }
}
