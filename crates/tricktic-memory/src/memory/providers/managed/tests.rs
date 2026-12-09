use super::*;
use source::{Release, Source};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    },
};

struct Root(PathBuf);
impl Root {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("memory-cli-test-{}", Uuid::new_v4()));
        package::private_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        fn writable(p: &std::path::Path) {
            if p.is_dir() {
                fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
                for entry in fs::read_dir(p).unwrap() {
                    writable(&entry.unwrap().path());
                }
            }
        }
        writable(&self.0);
        fs::remove_dir_all(&self.0).unwrap();
    }
}
struct FakeSource {
    tool: Tool,
    versions: Mutex<BTreeMap<String, Vec<u8>>>,
    latest: Mutex<String>,
    offline: AtomicBool,
    limited: Mutex<Option<Option<i64>>>,
    tamper: AtomicBool,
    resolutions: AtomicUsize,
    downloads: AtomicUsize,
    hold: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
impl FakeSource {
    fn new(tool: Tool) -> Arc<Self> {
        Arc::new(Self {
            tool,
            versions: Mutex::new(BTreeMap::new()),
            latest: Mutex::new(String::new()),
            offline: AtomicBool::new(false),
            limited: Mutex::new(None),
            tamper: AtomicBool::new(false),
            resolutions: AtomicUsize::new(0),
            downloads: AtomicUsize::new(0),
            hold: AtomicBool::new(false),
            entered: Default::default(),
            release: Default::default(),
        })
    }
    fn publish(&self, version: &str, qualified: bool) {
        let features = CODEX_TOOLS_OFF
            .iter()
            .filter(|s| **s != "unified_exec")
            .map(|s| format!("{s} stable false"))
            .chain(std::iter::once("unified_exec stable true".into()))
            .collect::<Vec<_>>()
            .join("\\n");
        let version_line = if self.tool == Tool::Codex {
            format!("codex-cli {version}")
        } else {
            format!("{version} (Claude Code)")
        };
        let script = format!(
            r##"#!/usr/bin/python3
import os, sys, json, time
assert not any(k in os.environ for k in ['OPENAI_API_KEY', 'ANTHROPIC_API_KEY', 'CLAUDE_CODE_OAUTH_TOKEN'])
assert os.environ['HOME'] == os.environ['CODEX_HOME']
args = sys.argv[1:]
if '--version' in args: print('{version_line}')
elif '--help' in args: print('--output-schema --json --ephemeral --sandbox --ignore-user-config --ignore-rules --json-schema --output-format --tools --strict-mcp-config --safe-mode --no-session-persistence')
elif 'features' in args: print('{features}')
else:
    if '--fixture-hold' in args:
        open(args[2], 'w').close()
        while not os.path.exists(args[1]): time.sleep(0.01)
    print(json.dumps({{'qualified': {qualified}, 'version': '{version}'}}))
"##,
            qualified = if qualified { "True" } else { "False" }
        );
        self.versions
            .lock()
            .unwrap()
            .insert(version.into(), script.into_bytes());
        *self.latest.lock().unwrap() = version.into();
    }
}
#[async_trait::async_trait]
impl Source for FakeSource {
    async fn resolve(&self, tool: Tool, version: Option<&str>) -> Result<Release> {
        self.resolutions.fetch_add(1, Ordering::SeqCst);
        if self.hold.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        if self.offline.load(Ordering::SeqCst) {
            return Err(Error::Network);
        }
        if let Some(until) = *self.limited.lock().unwrap() {
            return Err(Error::RateLimited { until });
        }
        let version = version
            .map(str::to_owned)
            .unwrap_or_else(|| self.latest.lock().unwrap().clone());
        let all = self.versions.lock().unwrap();
        let bytes = all.get(&version).ok_or(Error::NotFound)?;
        Ok(Release {
            version,
            sha256: digest(bytes),
            bytes: bytes.len() as u64,
            url: "https://fixture.invalid/never-requested".into(),
            executable: tool.key().into(),
            archive: false,
        })
    }
    async fn download(&self, r: &Release) -> Result<Vec<u8>> {
        self.downloads.fetch_add(1, Ordering::SeqCst);
        let mut bytes = self.versions.lock().unwrap()[&r.version].clone();
        if self.tamper.load(Ordering::SeqCst) {
            bytes[0] ^= 1;
        }
        Ok(bytes)
    }
}
async fn qualify(path: PathBuf) -> Result<()> {
    let root = Root::new();
    let out = tokio::process::Command::new(path)
        .env_clear()
        .env("HOME", &root.0)
        .env("CODEX_HOME", &root.0)
        .arg("--fixture-request")
        .output()
        .await
        .map_err(|_| Error::AuthenticatedProbe)?;
    let value: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    if out.status.success() && value["qualified"] == true {
        Ok(())
    } else {
        Err(Error::AuthenticatedProbe)
    }
}
async fn reset(manager: &Manager, tenant: Uuid, tool: Tool, policy: CliPolicy) {
    let mut tx = manager.pool.begin().await.unwrap();
    let mut state = Manager::state(&mut tx, tenant, tool, true).await.unwrap();
    state.checked = None;
    state.policy = policy;
    state.pending = None;
    state.refused = false;
    Manager::save(&mut tx, tenant, tool, &state).await.unwrap();
    tx.commit().await.unwrap();
    manager.check(tenant, tool).await.unwrap();
}
#[tokio::test]
async fn codex_lifecycle() {
    lifecycle(Tool::Codex).await;
}
#[tokio::test]
async fn codex_qualification_checks_shell_access_not_resumable_execution() {
    let root = Root::new();
    let source = FakeSource::new(Tool::Codex);
    source.publish("1.2.3", true);
    let script = String::from_utf8(source.versions.lock().unwrap()["1.2.3"].clone()).unwrap();
    assert!(script.contains("unified_exec stable true"));
    let script = script.replace(
        "args = sys.argv[1:]",
        "args = sys.argv[1:]\nassert any(args[i:i+2] == ['--disable', 'shell_tool'] for i in range(len(args)))",
    );
    let executable = root.0.join("codex");
    fs::write(&executable, &script).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    probe::local(Tool::Codex, &executable, "1.2.3", &root.0)
        .await
        .unwrap();

    // A CLI that exposes shell access despite our restriction must still fail.
    fs::write(
        &executable,
        script.replace("shell_tool stable false", "shell_tool stable true"),
    )
    .unwrap();
    assert!(matches!(
        probe::local(Tool::Codex, &executable, "1.2.3", &root.0).await,
        Err(Error::Probe)
    ));
}
#[tokio::test]
async fn claude_lifecycle() {
    lifecycle(Tool::Claude).await;
}
struct Host {
    manager: Manager,
    source: Arc<FakeSource>,
    tenant: Uuid,
    root: Root,
    _database: crate::db::scratch::ScratchDatabase,
}
async fn host(tool: Tool) -> Host {
    let (pool, database) = crate::db::scratch::ScratchDatabase::migrated("managedcli").await;
    let user: Uuid = sqlx::query_scalar(
        "INSERT INTO users(display_name) VALUES('managed fixture') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let (tenant, authority) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO memory_facade_authorities(id,installation_id,base_url,epoch) VALUES($1,$2,'http://127.0.0.1:1',1)").bind(authority).bind(Uuid::new_v4()).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO memory_facade_accounts(id,user_id,authority_id,upstream_owner_id) VALUES($1,$2,$3,'managed-fixture')").bind(tenant).bind(user).bind(authority).execute(&pool).await.unwrap();
    let root = Root::new();
    let source = FakeSource::new(tool);
    let manager = Manager {
        root: root.0.clone(),
        pool,
        source: source.clone(),
        started: Default::default(),
    };
    Host {
        manager,
        source,
        tenant,
        root,
        _database: database,
    }
}
async fn lifecycle(tool: Tool) {
    let Host {
        manager,
        source,
        tenant,
        root,
        _database,
    } = host(tool).await;
    let pool = manager.pool.clone();
    source.publish("1.0.0", true);
    source.hold.store(true, Ordering::SeqCst);
    let checking = manager.clone();
    let check = tokio::spawn(async move { checking.check(tenant, tool).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), source.entered.notified())
        .await
        .unwrap();
    // Another process's maintenance attempt returns while the first one is
    // downloading, without issuing another release-source request.
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        manager.check(tenant, tool),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(source.resolutions.load(Ordering::SeqCst), 1);
    source.release.notify_one();
    check.await.unwrap().unwrap();
    let login = manager.select(tenant, tool, false, qualify).await.unwrap();
    assert!(manager.status(tenant, tool).await.unwrap().in_use.is_none());
    let first = manager.select(tenant, tool, true, qualify).await.unwrap();
    assert_eq!(first, login);
    // An already selected call keeps a concrete package path while later work upgrades.
    let release = root.0.join("release-running");
    let entered = root.0.join("entered-running");
    let running = tokio::process::Command::new(&first)
        .env_clear()
        .env("HOME", &root.0)
        .env("CODEX_HOME", &root.0)
        .arg("--fixture-hold")
        .arg(&release)
        .arg(&entered)
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !entered.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    source.publish("1.1.0", true);
    reset(&manager, tenant, tool, CliPolicy::FollowLatest).await;
    let second = manager.select(tenant, tool, true, qualify).await.unwrap();
    assert_ne!(first, second);
    fs::write(release, b"finish").unwrap();
    let finished = running.wait_with_output().await.unwrap();
    let output: serde_json::Value = serde_json::from_slice(&finished.stdout).unwrap();
    assert_eq!(output["version"], "1.0.0");
    qualify(first.to_path_buf()).await.unwrap();
    source.publish("1.2.0", false);
    reset(&manager, tenant, tool, CliPolicy::FollowLatest).await;
    assert_eq!(
        manager.select(tenant, tool, true, qualify).await.unwrap(),
        second
    );
    let refused = manager.status(tenant, tool).await.unwrap();
    assert!(refused.refused);
    assert_eq!(refused.candidate.as_deref(), Some("1.2.0"));
    assert!(refused.reason.unwrap().contains("structured-output"));
    reset(
        &manager,
        tenant,
        tool,
        CliPolicy::Stay {
            version: "1.0.0".into(),
        },
    )
    .await;
    let pinned = manager.select(tenant, tool, true, qualify).await.unwrap();
    source.publish("2.0.0", true);
    reset(
        &manager,
        tenant,
        tool,
        CliPolicy::Stay {
            version: "1.0.0".into(),
        },
    )
    .await;
    assert_eq!(
        manager.select(tenant, tool, true, qualify).await.unwrap(),
        pinned
    );
    source.offline.store(true, Ordering::SeqCst);
    reset(&manager, tenant, tool, CliPolicy::FollowLatest).await;
    assert_eq!(
        manager.select(tenant, tool, true, qualify).await.unwrap(),
        pinned
    );
    assert!(manager
        .status(tenant, tool)
        .await
        .unwrap()
        .reason
        .unwrap()
        .contains("could not be reached"));
    source.offline.store(false, Ordering::SeqCst);
    source.publish("2.1.0", true);
    {
        // A release can download correctly but no longer implement required
        // flags. Refuse it before invoking the authenticated qualifier.
        let mut versions = source.versions.lock().unwrap();
        let script = String::from_utf8(versions["2.1.0"].clone()).unwrap();
        versions.insert(
            "2.1.0".into(),
            script
                .replace("--output-schema", "--removed-output-schema-flag")
                .replace("--json-schema", "--removed-json-schema-flag")
                .into_bytes(),
        );
    }
    reset(&manager, tenant, tool, CliPolicy::FollowLatest).await;
    assert_eq!(
        manager
            .select(tenant, tool, true, |_| async {
                panic!("local qualification failure must not send an authenticated request")
            })
            .await
            .unwrap(),
        pinned
    );
    assert!(manager
        .status(tenant, tool)
        .await
        .unwrap()
        .reason
        .unwrap()
        .contains("disabled-tools"));
    source.publish("2.2.0", true);
    source.tamper.store(true, Ordering::SeqCst);
    reset(&manager, tenant, tool, CliPolicy::FollowLatest).await;
    assert_eq!(
        manager.select(tenant, tool, true, qualify).await.unwrap(),
        pinned
    );
    assert!(manager
        .status(tenant, tool)
        .await
        .unwrap()
        .reason
        .unwrap()
        .contains("integrity"));
    drop(manager);
    let restarted = Manager {
        root: root.0.clone(),
        pool,
        source,
        started: Default::default(),
    };
    assert_eq!(
        restarted.select(tenant, tool, true, qualify).await.unwrap(),
        pinned
    );
    assert!(first.exists() && second.exists());
    // A tampered installed file is refused even when the release source is offline.
    fs::set_permissions(&pinned, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(restarted.select(tenant, tool, true, qualify).await.is_err());
}

#[test]
fn package_rechecks_every_companion_and_rejects_links_and_traversal() {
    use std::io::Write;
    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        {
            let mut tar = tar::Builder::new(&mut gzip);
            for (name, bytes) in entries {
                let mut h = tar::Header::new_gnu();
                h.set_size(bytes.len() as u64);
                h.set_mode(0o755);
                h.set_cksum();
                tar.append_data(&mut h, name, *bytes).unwrap();
            }
            tar.finish().unwrap();
        }
        gzip.flush().unwrap();
        gzip.finish().unwrap()
    }
    let root = Root::new();
    let bytes = archive(&[
        ("bin/codex", b"fixture"),
        ("resources/helper", b"companion"),
    ]);
    let release = Release {
        version: "1.0".into(),
        url: "fixture".into(),
        sha256: digest(&bytes),
        bytes: bytes.len() as u64,
        executable: "bin/codex".into(),
        archive: true,
    };
    let package = package::Package::stage(&root.0, release, bytes).unwrap();
    package.verify().unwrap();
    let helper = package.directory.join("resources/helper");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&helper, b"changed").unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o500)).unwrap();
    assert!(package.verify().is_err());
    assert!(!source::valid_version("../escape"));
    assert!(!source::valid_version("1.0/escape"));
}

#[test]
fn archive_links_traversal_and_duplicate_files_are_refused() {
    fn bytes(kind: tar::EntryType, name: &str, duplicate: bool) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        for _ in 0..if duplicate { 2 } else { 1 } {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(kind);
            h.set_mode(0o755);
            h.set_size(0);
            // Build raw adversarial headers; the fixture must not normalize the path.
            h.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            if kind.is_symlink() {
                h.set_link_name("/etc/passwd").unwrap();
            }
            h.set_cksum();
            tar.append(&h, std::io::empty()).unwrap();
        }
        let raw = tar.into_inner().unwrap();
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut gzip, &raw).unwrap();
        gzip.finish().unwrap()
    }
    for (kind, name, duplicate) in [
        (tar::EntryType::Symlink, "codex", false),
        (tar::EntryType::Regular, "../escape", false),
        (tar::EntryType::Regular, "codex", true),
    ] {
        let root = Root::new();
        let content = bytes(kind, name, duplicate);
        let release = Release {
            version: "1.0".into(),
            url: "fixture".into(),
            sha256: digest(&content),
            bytes: content.len() as u64,
            executable: "codex".into(),
            archive: true,
        };
        assert!(package::Package::stage(&root.0, release, content).is_err());
    }
}

/// The release source's stated reset passes without waiting in the test.
async fn reset_passes(manager: &Manager, tenant: Uuid, tool: Tool) {
    sqlx::query("UPDATE memory_managed_clis SET state=jsonb_set(state,'{retry_at}',to_jsonb($3::bigint)) WHERE account_id=$1 AND tool=$2")
        .bind(tenant).bind(tool.key()).bind(now() - 1).execute(&manager.pool).await.unwrap();
}
async fn retry_at(manager: &Manager, tenant: Uuid, tool: Tool) -> Option<i64> {
    let mut tx = manager.pool.begin().await.unwrap();
    Manager::state(&mut tx, tenant, tool, false)
        .await
        .unwrap()
        .retry_at
}
#[tokio::test]
async fn codex_rate_limit_then_recovery_after_reset() {
    let tool = Tool::Codex;
    let Host {
        manager,
        source,
        tenant,
        _database,
        ..
    } = host(tool).await;
    source.publish("1.0.0", true);
    let reset = now() + 600;
    *source.limited.lock().unwrap() = Some(Some(reset));
    manager.check(tenant, tool).await.unwrap();
    let status = manager.status(tenant, tool).await.unwrap();
    let reason = status.reason.unwrap();
    assert!(status.refused && status.in_use.is_none());
    assert!(
        reason.contains("rate limited until") && !reason.contains("could not be reached"),
        "{reason}"
    );
    assert!(reason.contains(&super::utc(reset).unwrap()));
    let retry = retry_at(&manager, tenant, tool).await.unwrap();
    assert_eq!(retry, reset + 60);
    let history: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT detail FROM memory_account_settings_history WHERE account_id=$1 AND action='cli_check_rate_limited' AND subject=$2 AND actor_kind='system'",
    )
    .bind(tenant)
    .bind(tool.provider())
    .fetch_all(&manager.pool)
    .await
    .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["until"], super::rfc3339(reset).unwrap());
    // Before the reset, neither the scheduler nor a call asks the source again.
    manager.check(tenant, tool).await.unwrap();
    assert!(manager.select(tenant, tool, false, qualify).await.is_err());
    assert_eq!(source.resolutions.load(Ordering::SeqCst), 1);
    // Still limited after the reset: the backoff doubles, without a second
    // History entry for the same period.
    reset_passes(&manager, tenant, tool).await;
    *source.limited.lock().unwrap() = Some(None);
    manager.check(tenant, tool).await.unwrap();
    assert_eq!(source.resolutions.load(Ordering::SeqCst), 2);
    let retry = retry_at(&manager, tenant, tool).await.unwrap();
    assert!((now() + 110..=now() + 120).contains(&retry), "{retry}");
    assert!(manager
        .status(tenant, tool)
        .await
        .unwrap()
        .reason
        .unwrap()
        .contains("rate limited"));
    // Recovery after the reset installs and qualifies the release.
    reset_passes(&manager, tenant, tool).await;
    *source.limited.lock().unwrap() = None;
    manager.check(tenant, tool).await.unwrap();
    assert_eq!(source.resolutions.load(Ordering::SeqCst), 3);
    assert_eq!(retry_at(&manager, tenant, tool).await, None);
    manager.select(tenant, tool, true, qualify).await.unwrap();
    let status = manager.status(tenant, tool).await.unwrap();
    assert_eq!(status.in_use.as_deref(), Some("1.0.0"));
    assert!(!status.refused && status.reason.is_none());
    let entries: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_account_settings_history WHERE account_id=$1 AND action='cli_check_rate_limited'",
    )
    .bind(tenant)
    .fetch_one(&manager.pool)
    .await
    .unwrap();
    assert_eq!(entries, 1);
}

#[tokio::test]
async fn legacy_state_publishes_attempts_and_hourly_recovery() {
    let h = host(Tool::Codex).await;
    let tool = Tool::Codex;
    let at = now() - 10000;
    // Exact pre-EX-77 shape: no retry_at, limited or check_outcome keys.
    let legacy = serde_json::json!({"policy":{"mode":"follow_latest"},"revision":0,
        "checked":at-150000,"active":null,"pending":null,"candidate":null,
        "reason":"The official release source could not be reached.","refused":true});
    sqlx::query("INSERT INTO memory_managed_clis(account_id,tool,state) VALUES($1,'codex',$2)")
        .bind(h.tenant)
        .bind(legacy)
        .execute(&h.manager.pool)
        .await
        .unwrap();
    h.source.offline.store(true, Ordering::SeqCst);
    h.manager.sweep(&[(tool, true)], true, at).await.unwrap();
    let status = h.manager.status(h.tenant, tool).await.unwrap();
    assert_eq!(status.last_check, rfc3339(at));
    assert_eq!(status.next_check, rfc3339(at + 3600));
    assert_eq!(status.check_outcome.as_deref(), Some("failed"));
    h.manager
        .sweep(&[(tool, true)], false, at + 3599)
        .await
        .unwrap();
    assert_eq!(h.source.resolutions.load(Ordering::SeqCst), 1);
    h.manager
        .sweep(&[(tool, true)], false, at + 3600)
        .await
        .unwrap();
    assert_eq!(h.source.resolutions.load(Ordering::SeqCst), 2);
    // Restart triggers a fresh check, even within the ordinary hourly window.
    h.manager
        .sweep(&[(tool, true)], true, at + 3610)
        .await
        .unwrap();
    assert_eq!(h.source.resolutions.load(Ordering::SeqCst), 3);
    h.source.offline.store(false, Ordering::SeqCst);
    h.source.publish("1.0.0", true);
    h.manager
        .sweep(&[(tool, true)], false, at + 7210)
        .await
        .unwrap();
    assert_eq!(h.source.resolutions.load(Ordering::SeqCst), 4);
    // A fake admitted signed-in call qualifies and activates the staged package.
    h.manager
        .select(h.tenant, tool, true, qualify)
        .await
        .unwrap();
    assert_eq!(
        h.manager
            .status(h.tenant, tool)
            .await
            .unwrap()
            .in_use
            .as_deref(),
        Some("1.0.0")
    );
}

#[tokio::test]
async fn startup_records_inflight_attempt_and_preserves_policy_edit() {
    let h = host(Tool::Codex).await;
    h.source.publish("1.0.0", true);
    h.source.hold.store(true, Ordering::SeqCst);
    h.manager.start(vec![(Tool::Codex, true)]);
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        h.source.entered.notified(),
    )
    .await
    .unwrap();
    let status = h.manager.status(h.tenant, Tool::Codex).await.unwrap();
    assert!(status.last_check.is_some());
    assert_eq!(status.check_outcome.as_deref(), Some("running"));
    // Editing while the source is blocked must win over the downloaded result.
    sqlx::query("UPDATE memory_managed_clis SET state=jsonb_set(state,'{revision}','1') WHERE account_id=$1")
        .bind(h.tenant).execute(&h.manager.pool).await.unwrap();
    h.source.release.notify_one();
    // Acquire the maintenance advisory lock after the running check releases it.
    let mut tx = h.manager.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,73))")
        .bind(format!("maintenance:{}:codex", h.tenant))
        .execute(&mut *tx)
        .await
        .unwrap();
    let status = h.manager.status(h.tenant, Tool::Codex).await.unwrap();
    assert_eq!(status.revision, 1);
    assert!(status.candidate.is_none());
}

#[tokio::test]
async fn scheduled_rate_limit_honors_reset_and_restart_then_recovers() {
    let h = host(Tool::Codex).await;
    let at = now() - 660;
    h.source.publish("1.0.0", true);
    *h.source.limited.lock().unwrap() = Some(Some(at + 600));
    h.manager
        .sweep(&[(Tool::Codex, true)], true, at)
        .await
        .unwrap();
    h.manager
        .sweep(&[(Tool::Codex, true)], true, at + 659)
        .await
        .unwrap();
    assert_eq!(h.source.resolutions.load(Ordering::SeqCst), 1);
    assert_eq!(
        h.manager
            .status(h.tenant, Tool::Codex)
            .await
            .unwrap()
            .next_check,
        rfc3339(at + 660)
    );
    *h.source.limited.lock().unwrap() = None;
    h.manager
        .sweep(&[(Tool::Codex, true)], false, at + 660)
        .await
        .unwrap();
    assert_eq!(h.source.resolutions.load(Ordering::SeqCst), 2);
    h.manager
        .select(h.tenant, Tool::Codex, true, qualify)
        .await
        .unwrap();
    assert_eq!(
        h.manager
            .status(h.tenant, Tool::Codex)
            .await
            .unwrap()
            .in_use
            .as_deref(),
        Some("1.0.0")
    );
}

#[test]
fn corrupt_future_backoff_is_bounded_and_future_clock_recovers() {
    let s = State {
        checked: Some(100),
        retry_at: Some(i64::MAX),
        ..Default::default()
    };
    assert!(!s.due(100 + MAX_RESET + 3599));
    assert!(s.due(100 + MAX_RESET + 3600));
    assert!(s.due(99));
}

#[tokio::test]
async fn abandoned_check_retains_attempt_and_releases_maintenance_lock() {
    let h = host(Tool::Codex).await;
    h.source.publish("1.0.0", true);
    h.source.hold.store(true, Ordering::SeqCst);
    let manager = h.manager.clone();
    let tenant = h.tenant;
    let check = tokio::spawn(async move { manager.check(tenant, Tool::Codex).await });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        h.source.entered.notified(),
    )
    .await
    .unwrap();
    check.abort();
    assert!(check.await.unwrap_err().is_cancelled());
    let status = h.manager.status(tenant, Tool::Codex).await.unwrap();
    assert!(status.last_check.is_some());
    assert_eq!(status.check_outcome.as_deref(), Some("running"));
    // Synchronize rollback of the cancelled transaction before simulating restart.
    let mut tx = h.manager.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,73))")
        .bind(format!("maintenance:{tenant}:codex"))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    h.manager
        .sweep(&[(Tool::Codex, true)], true, now())
        .await
        .unwrap();
    assert_eq!(h.source.resolutions.load(Ordering::SeqCst), 2);
    assert_eq!(
        h.manager
            .status(tenant, Tool::Codex)
            .await
            .unwrap()
            .check_outcome
            .as_deref(),
        Some("completed")
    );
}

#[tokio::test]
async fn invalid_storage_is_a_recorded_attempt() {
    let mut h = host(Tool::Codex).await;
    let blocked = h.root.0.join("not-a-directory");
    fs::write(&blocked, b"fixture").unwrap();
    h.manager.root = blocked;
    h.manager.check(h.tenant, Tool::Codex).await.unwrap();
    let status = h.manager.status(h.tenant, Tool::Codex).await.unwrap();
    assert!(status.last_check.is_some() && status.next_check.is_some());
    assert_eq!(status.check_outcome.as_deref(), Some("failed"));
    assert_eq!(
        status.reason.as_deref(),
        Some(Error::Integrity.to_string().as_str())
    );
}

#[tokio::test]
async fn source_recovery_unblocks_an_already_staged_package() {
    let h = host(Tool::Codex).await;
    let at = now() - 7200;
    h.source.publish("1.0.0", true);
    h.manager
        .sweep(&[(Tool::Codex, true)], true, at)
        .await
        .unwrap();
    h.source.offline.store(true, Ordering::SeqCst);
    h.manager
        .sweep(&[(Tool::Codex, true)], false, at + 3600)
        .await
        .unwrap();
    assert!(
        h.manager
            .status(h.tenant, Tool::Codex)
            .await
            .unwrap()
            .refused
    );
    h.source.offline.store(false, Ordering::SeqCst);
    h.manager
        .sweep(&[(Tool::Codex, true)], false, at + 7200)
        .await
        .unwrap();
    assert!(
        !h.manager
            .status(h.tenant, Tool::Codex)
            .await
            .unwrap()
            .refused
    );
    h.manager
        .select(h.tenant, Tool::Codex, true, qualify)
        .await
        .unwrap();
    assert_eq!(
        h.manager
            .status(h.tenant, Tool::Codex)
            .await
            .unwrap()
            .in_use
            .as_deref(),
        Some("1.0.0")
    );
}

#[tokio::test]
async fn slow_rate_limit_response_keeps_backoff_after_response() {
    let h = host(Tool::Codex).await;
    let at = now();
    *h.source.limited.lock().unwrap() = Some(None);
    h.source.hold.store(true, Ordering::SeqCst);
    let manager = h.manager.clone();
    let tenant = h.tenant;
    let check = tokio::spawn(async move { manager.check_at(tenant, Tool::Codex, false, at).await });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        h.source.entered.notified(),
    )
    .await
    .unwrap();
    // Model a slow release response, not a rate-limit wait already elapsed.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    h.source.release.notify_one();
    check.await.unwrap().unwrap();
    let retry = retry_at(&h.manager, tenant, Tool::Codex).await.unwrap();
    assert!(retry >= at + 61);
    h.manager
        .sweep(&[(Tool::Codex, true)], false, retry - 1)
        .await
        .unwrap();
    assert_eq!(h.source.resolutions.load(Ordering::SeqCst), 1);
}

#[path = "retention_tests.rs"]
mod retention_tests;

#[tokio::test]
async fn bounded_selection_uses_only_active_without_refresh_or_qualification() {
    let h = host(Tool::Claude).await;
    h.source.publish("1.0.0", true);
    h.manager.check(h.tenant, Tool::Claude).await.unwrap();
    let before = h.manager.status(h.tenant, Tool::Claude).await.unwrap();
    assert!(matches!(
        h.manager.select_active(h.tenant, Tool::Claude).await,
        Err(Error::Unqualified)
    ));
    assert_eq!(
        h.manager.status(h.tenant, Tool::Claude).await.unwrap(),
        before
    );
    let active = h
        .manager
        .select(h.tenant, Tool::Claude, true, qualify)
        .await
        .unwrap();
    h.source.publish("2.0.0", true);
    h.manager.check(h.tenant, Tool::Claude).await.unwrap();
    let before = h.manager.status(h.tenant, Tool::Claude).await.unwrap();
    let resolutions = h.source.resolutions.load(Ordering::SeqCst);
    h.source.offline.store(true, Ordering::SeqCst);
    let selected = h
        .manager
        .select_active(h.tenant, Tool::Claude)
        .await
        .unwrap();
    assert_eq!(selected, active);
    assert_eq!(h.source.resolutions.load(Ordering::SeqCst), resolutions);
    assert_eq!(
        h.manager.status(h.tenant, Tool::Claude).await.unwrap(),
        before
    );
}
