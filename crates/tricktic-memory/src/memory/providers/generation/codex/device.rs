//! Device login as a flow the service drives: the CLI prints a link and a
//! one-time code, the owner approves in their own browser, and the resulting
//! login is sealed. It runs in a private home; the operator's own Codex home
//! is never read or written.
use super::*;
use crate::memory::providers::credentials::login::Signer;
use std::{collections::BTreeMap, process::Stdio, sync::Mutex};
use time::OffsetDateTime;
use tokio::{io::AsyncReadExt, sync::oneshot};

/// Codex device codes last fifteen minutes.
pub(super) const WINDOW: Duration = Duration::from_secs(15 * 60);
const ANNOUNCE: Duration = Duration::from_secs(30);
const MAX_SCREEN_BYTES: usize = 65_536;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum State {
    Pending,
    Approved,
    Expired,
    Failed,
}
impl State {
    fn key(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Expired => "expired",
            Self::Failed => "failed",
        }
    }
}
struct Attempt {
    id: Uuid,
    state: State,
    /// Why it failed, from a fixed vocabulary.
    reason: Option<&'static str>,
    verification_url: String,
    user_code: String,
    expires_at: OffsetDateTime,
    stop: Option<oneshot::Sender<()>>,
}
impl Attempt {
    fn view(&self) -> Value {
        // Until the CLI has printed them there is no link or code to show.
        let pending = self.state == State::Pending && !self.user_code.is_empty();
        let message = match (self.state, self.reason) {
            (State::Pending, _) => {
                "Open the link, sign in and enter the code. This page finishes by itself."
            }
            (State::Approved, _) => "Codex is connected.",
            (State::Expired, _) => "The code expired before it was approved. Start again.",
            (State::Failed, Some("not_saved")) => {
                "The login was approved but could not be saved. Start again."
            }
            (State::Failed, _) => "Codex did not complete the login. Start again.",
        };
        json!({
            "id":self.id,"state":self.state.key(),"reason":self.reason,
            "verification_url":pending.then_some(&self.verification_url),
            "user_code":pending.then_some(&self.user_code),
            "expires_at":pending.then(|| self.expires_at.format(&time::format_description::well_known::Rfc3339).ok()).flatten(),
            "message":message,
        })
    }
}
/// One attempt per account, held by this process. A restart ends a pending
/// attempt; the owner starts again.
pub(super) struct Device {
    window: Duration,
    attempts: Mutex<BTreeMap<Uuid, Attempt>>,
}
/// The link and code on the CLI's screen. Only the provider's own sign-in
/// hosts are relayed, so a changed CLI cannot make the page show another link.
fn screen(bytes: &[u8]) -> Option<(String, String)> {
    static PATTERNS: std::sync::OnceLock<[regex::Regex; 3]> = std::sync::OnceLock::new();
    let [colors, link, code] = PATTERNS.get_or_init(|| {
        [
            r"\x1b\[[0-9;]*[A-Za-z]",
            r"https://(?:auth\.openai\.com|chatgpt\.com)/[A-Za-z0-9/_.?=&%-]{1,200}",
            r"\b[A-Z0-9]{4}-[A-Z0-9]{4,6}\b",
        ]
        .map(|p| regex::Regex::new(p).expect("fixed pattern"))
    });
    let text = String::from_utf8_lossy(bytes);
    let text = colors.replace_all(&text, "");
    let link = link.find(&text)?;
    let code = code.find(&text[link.end()..])?;
    Some((link.as_str().to_owned(), code.as_str().to_owned()))
}
impl Device {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            attempts: Mutex::new(BTreeMap::new()),
        }
    }
    pub fn view(&self, tenant: Uuid) -> Value {
        let attempts = self.attempts.lock().expect("login attempts");
        attempts
            .get(&tenant)
            .map_or_else(|| json!({"state":"none"}), Attempt::view)
    }
    /// Stops a pending attempt and forgets the last one.
    pub fn cancel(&self, tenant: Uuid) -> Value {
        let attempt = self
            .attempts
            .lock()
            .expect("login attempts")
            .remove(&tenant);
        // Dropping the sender stops the CLI and removes its private home.
        drop(attempt);
        json!({"state":"none","message":"No Codex login is in progress."})
    }
    fn settle(&self, tenant: Uuid, id: Uuid, state: State, reason: Option<&'static str>) {
        let mut attempts = self.attempts.lock().expect("login attempts");
        if let Some(attempt) = attempts.get_mut(&tenant).filter(|a| a.id == id) {
            attempt.state = state;
            attempt.reason = reason;
            attempt.stop = None;
        }
    }
}
fn relay<R>(mut stream: R, screen: tokio::sync::mpsc::Sender<Vec<u8>>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut chunk = [0u8; 1024];
        while let Ok(n @ 1..) = stream.read(&mut chunk).await {
            if screen.send(chunk[..n].to_vec()).await.is_err() {
                break;
            }
        }
    });
}
impl CodexSubscription {
    pub(super) fn login_view(&self, tenant: Uuid) -> Value {
        self.0.device.view(tenant)
    }
    pub(super) fn login_cancel(&self, tenant: Uuid) -> Value {
        self.0.device.cancel(tenant)
    }
    /// Starts a device login, or returns the one already waiting. `by` is
    /// who asked, recorded in the account's history once it is approved.
    pub(super) async fn login_start(
        &self,
        tenant: Uuid,
        by: Option<Signer>,
    ) -> std::result::Result<Value, Failure> {
        let device = &self.0.device;
        if let Some(pending) = device
            .attempts
            .lock()
            .expect("login attempts")
            .get(&tenant)
            .filter(|a| a.state == State::Pending)
        {
            return Ok(pending.view());
        }
        if let Some(manager) = &self.0.managed {
            manager.ensure_storage().map_err(|_| Failure::Unavailable)?;
        }
        let home = process::Home::new(&self.0.scratch, "login")?;
        let executable = self.0.login_executable(tenant).await?;
        process::pinned(&executable, &home).await?;
        let mut command = process::command(&executable, &home);
        command
            .args(["login", "--device-auth"])
            .stdin(Stdio::null());
        let mut child = command.spawn().map_err(|_| Failure::Unavailable)?;
        let group = process::Group(child.id().ok_or(Failure::Unavailable)?);
        let id = Uuid::new_v4();
        let (stop, mut stopped) = oneshot::channel::<()>();
        let (announce, announced) = oneshot::channel::<()>();
        // The attempt exists before its outcome can: a fast approval must
        // find it. It is shown only once the CLI has printed a link and code.
        device.attempts.lock().expect("login attempts").insert(
            tenant,
            Attempt {
                id,
                state: State::Pending,
                reason: None,
                verification_url: String::new(),
                user_code: String::new(),
                expires_at: OffsetDateTime::now_utc() + device.window,
                stop: Some(stop),
            },
        );
        let task = self.0.clone();
        tokio::spawn(async move {
            let _executable = executable;
            // The CLI may print its instructions on either stream.
            let (screen_in, mut screen_out) = tokio::sync::mpsc::channel(16);
            if let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) {
                relay(out, screen_in.clone());
                relay(err, screen_in);
            }
            let (mut shown, mut announce) = (Vec::new(), Some(announce));
            let mut show = |bytes: Vec<u8>| {
                let room = MAX_SCREEN_BYTES - shown.len();
                shown.extend_from_slice(&bytes[..bytes.len().min(room)]);
                let Some((link, code)) = announce.is_some().then(|| screen(&shown)).flatten()
                else {
                    return;
                };
                let mut attempts = task.device.attempts.lock().expect("login attempts");
                if let Some(attempt) = attempts.get_mut(&tenant).filter(|a| a.id == id) {
                    (attempt.verification_url, attempt.user_code) = (link, code);
                    let _ = announce.take().expect("announce").send(());
                }
            };
            let expiry = tokio::time::sleep(task.device.window);
            tokio::pin!(expiry);
            let approved = loop {
                tokio::select! {
                    status = child.wait() => break status.is_ok_and(|s| s.success()),
                    // Cancelled: dropping the group and home ends the CLI.
                    _ = &mut stopped => return,
                    _ = &mut expiry => {
                        task.device.settle(tenant, id, State::Expired, None);
                        return;
                    }
                    Some(bytes) = screen_out.recv() => show(bytes),
                }
            };
            // The CLI can print and exit faster than its screen was read.
            while let Ok(Some(bytes)) =
                tokio::time::timeout(Duration::from_secs(1), screen_out.recv()).await
            {
                show(bytes);
            }
            drop(group);
            let (state, reason) = match (approved, home.read_login()) {
                (true, Some(login)) => {
                    match task.logins.connect(tenant, &login.0, by.as_ref()).await {
                        Ok(_) => (State::Approved, None),
                        Err(_) => (State::Failed, Some("not_saved")),
                    }
                }
                (true, None) => (State::Failed, Some("no_login")),
                _ => (State::Failed, Some("not_completed")),
            };
            task.device.settle(tenant, id, state, reason);
        });
        if tokio::time::timeout(ANNOUNCE, announced)
            .await
            .is_ok_and(|shown| shown.is_ok())
        {
            return Ok(device.view(tenant));
        }
        // The CLI never showed a link and code. Removing the attempt stops it.
        let mut attempts = device.attempts.lock().expect("login attempts");
        if attempts.get(&tenant).is_some_and(|a| a.id == id) {
            attempts.remove(&tenant);
        }
        Err(Failure::Unavailable)
    }
}
