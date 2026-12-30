use super::*;
use crate::memory::providers::managed::retention;
use std::os::unix::fs::symlink;

fn directory(root: &std::path::Path, name: &str) -> PathBuf {
    let path = root.join(name);
    package::private_dir(&path).unwrap();
    fs::write(path.join("tool"), b"fixture").unwrap();
    path
}
fn proc_task(root: &std::path::Path) -> PathBuf {
    let task = root.join("123/task/123");
    fs::create_dir_all(task.join("fd")).unwrap();
    task
}

fn run_in_child(test: &str) -> bool {
    // Other tests fork to launch providers. A fork can inherit our flock's open
    // file description until exec, even with CLOEXEC, making immediate reclaim
    // after drop nondeterministic. Keep the lease lifecycle in a process that
    // runs only this test; do not weaken the reclamation assertions or sleep.
    const CHILD: &str = "MEMORY_RETENTION_ISOLATED_TEST";
    if std::env::var_os(CHILD).is_none() {
        let name = format!("memory::providers::managed::tests::retention_tests::{test}");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--test-threads=1", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "isolated retention test failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return true;
    }
    false
}

#[test]
fn retention_set_counts_and_abandoned_staging() {
    if run_in_child("retention_set_counts_and_abandoned_staging") {
        return;
    }
    let root = Root::new();
    let proc = Root::new();
    let active = directory(&root.0, "active");
    let pending = directory(&root.0, "pending");
    let previous = directory(&root.0, "previous");
    let abandoned = directory(&root.0, "abandoned-staging");
    let queued = directory(&root.0, "queued");
    let running = directory(&root.0, "running");
    let lease = Executable::managed(queued.join("tool"), &queued).unwrap();
    let task = proc_task(&proc.0);
    symlink(running.join("tool"), task.join("exe")).unwrap();
    let protected = vec![active.clone(), pending.clone(), previous.clone()];
    let stats = retention::collect(&root.0, &protected, &proc.0).unwrap();
    assert_eq!(stats.retained_packages, 5);
    assert_eq!(stats.retained_bytes, 35);
    assert_eq!(stats.removed_packages, 1);
    assert_eq!(stats.removed_bytes, 7);
    assert!(stats.deferred && !abandoned.exists());
    assert!(protected.iter().all(|p| p.exists()));
    drop(lease);
    fs::remove_file(task.join("exe")).unwrap();
    let retry = retention::collect(&root.0, &protected, &proc.0).unwrap();
    assert_eq!(retry.removed_packages, 2);
    assert_eq!(retry.retained_packages, 3);
    assert!(!retry.deferred && !queued.exists() && !running.exists());
}

#[test]
fn process_exe_cwd_and_open_file_each_prevent_removal() {
    for reference in ["exe", "cwd", "fd/9"] {
        let root = Root::new();
        let proc = Root::new();
        let package = directory(&root.0, "package");
        let task = proc_task(&proc.0);
        symlink(package.join("tool"), task.join(reference)).unwrap();
        let stats = retention::collect(&root.0, &[], &proc.0).unwrap();
        assert!(stats.deferred && package.exists(), "{reference}");
        fs::remove_file(task.join(reference)).unwrap();
        assert_eq!(
            retention::collect(&root.0, &[], &proc.0)
                .unwrap()
                .removed_packages,
            1
        );
    }
}

#[test]
fn unreadable_process_inventory_and_symlinks_fail_closed() {
    let root = Root::new();
    let proc = Root::new();
    let candidate = directory(&root.0, "candidate");
    let unavailable = proc.0.join("missing-proc");
    let stats = retention::collect(&root.0, &[], &unavailable).unwrap();
    assert!(stats.deferred && candidate.exists());
    let outside = Root::new();
    let target = directory(&outside.0, "untouched");
    symlink(&target, candidate.join("link")).unwrap();
    assert!(retention::collect(&root.0, &[], &proc.0).is_err());
    assert!(target.join("tool").exists());
    fs::remove_file(candidate.join("link")).unwrap();
}

#[tokio::test]
async fn failed_local_probe_reuses_one_verified_install_across_checks_and_restart() {
    let h = host(Tool::Codex).await;
    h.source.publish("0.163.0", true);
    {
        let mut versions = h.source.versions.lock().unwrap();
        let bytes = versions.get_mut("0.163.0").unwrap();
        *bytes = String::from_utf8(bytes.clone())
            .unwrap()
            .replace("--output-schema", "--unsupported-schema")
            .into_bytes();
    }
    h.manager.check(h.tenant, Tool::Codex).await.unwrap();
    assert!(
        h.manager
            .status(h.tenant, Tool::Codex)
            .await
            .unwrap()
            .refused
    );
    let mut tx = h.manager.pool.begin().await.unwrap();
    let first = Manager::state(&mut tx, h.tenant, Tool::Codex, false)
        .await
        .unwrap()
        .pending
        .unwrap();
    tx.commit().await.unwrap();
    h.manager
        .check_at(h.tenant, Tool::Codex, true, now())
        .await
        .unwrap();
    // Model a lost publication/policy edit; the verified sidecar still survives.
    reset(&h.manager, h.tenant, Tool::Codex, CliPolicy::FollowLatest).await;
    let restarted = Manager {
        root: h.manager.root.clone(),
        pool: h.manager.pool.clone(),
        source: h.source.clone(),
        started: Default::default(),
    };
    restarted
        .check_at(h.tenant, Tool::Codex, true, now())
        .await
        .unwrap();
    let mut tx = h.manager.pool.begin().await.unwrap();
    let state = Manager::state(&mut tx, h.tenant, Tool::Codex, false)
        .await
        .unwrap();
    assert_eq!(state.pending.unwrap().directory, first.directory);
    assert!(state.refused);
    assert_eq!(h.source.downloads.load(Ordering::SeqCst), 1);
    let root = h.manager.tool_root(h.tenant, Tool::Codex).unwrap();
    assert_eq!(
        fs::read_dir(root)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_type().unwrap().is_dir())
            .count(),
        1
    );
}

#[tokio::test]
async fn cleanup_preserves_queued_call_then_reclaims_it_after_drop() {
    let h = host(Tool::Codex).await;
    let proc = Root::new();
    h.source.publish("1.0.0", true);
    let queued = h
        .manager
        .select(h.tenant, Tool::Codex, true, qualify)
        .await
        .unwrap();
    for version in ["2.0.0", "3.0.0"] {
        h.source.publish(version, true);
        reset(&h.manager, h.tenant, Tool::Codex, CliPolicy::FollowLatest).await;
        h.manager
            .select(h.tenant, Tool::Codex, true, qualify)
            .await
            .unwrap();
    }
    let manager = h.manager.clone();
    let tenant = h.tenant;
    let proc_root = proc.0.clone();
    tokio::spawn(async move {
        manager
            .cleanup_with_proc(tenant, Tool::Codex, &proc_root)
            .await
    })
    .await
    .unwrap()
    .unwrap();
    assert!(queued.exists());
    qualify(queued.to_path_buf()).await.unwrap();
    let old = queued.to_path_buf();
    drop(queued);
    h.manager
        .cleanup_with_proc(h.tenant, Tool::Codex, &proc.0)
        .await
        .unwrap();
    assert!(!old.exists());
    let status = h.manager.status(h.tenant, Tool::Codex).await.unwrap();
    let storage = status.storage.as_ref().unwrap();
    assert_eq!(storage.retained_packages, 2);
    assert_eq!(storage.removed_packages, 1);
    assert!(storage.removed_bytes > 0);
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(json["storage"]["removed_packages"], 1);
    assert_eq!(serde_json::from_value::<CliStatus>(json).unwrap(), status);
}

#[tokio::test]
async fn uncommitted_state_blocks_cleanup_until_publication() {
    let h = host(Tool::Codex).await;
    let proc = Root::new();
    h.source.publish("1.0.0", true);
    let root = h.manager.tool_root(h.tenant, Tool::Codex).unwrap();
    let release = h.source.resolve(Tool::Codex, None).await.unwrap();
    let bytes = h.source.download(&release).await.unwrap();
    let package = package::Package::stage(&root, release, bytes).unwrap();
    let mut tx = h.manager.pool.begin().await.unwrap();
    let mut state = Manager::state(&mut tx, h.tenant, Tool::Codex, true)
        .await
        .unwrap();
    state.pending = Some(package.clone());
    Manager::save(&mut tx, h.tenant, Tool::Codex, &state)
        .await
        .unwrap();
    let manager = h.manager.clone();
    let tenant = h.tenant;
    let proc_root = proc.0.clone();
    let mut cleanup = tokio::spawn(async move {
        manager
            .cleanup_with_proc(tenant, Tool::Codex, &proc_root)
            .await
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut cleanup)
            .await
            .is_err()
    );
    assert!(package.directory.exists());
    tx.commit().await.unwrap();
    cleanup.await.unwrap().unwrap();
    assert!(package.directory.exists());
    assert_eq!(
        h.manager
            .status(tenant, Tool::Codex)
            .await
            .unwrap()
            .storage
            .unwrap()
            .retained_packages,
        1
    );
}

#[tokio::test]
async fn staging_operation_defers_cleanup_until_it_releases_its_lease() {
    if run_in_child("staging_operation_defers_cleanup_until_it_releases_its_lease") {
        return;
    }
    let h = host(Tool::Codex).await;
    let proc = Root::new();
    let operation = h.manager.operation(h.tenant, Tool::Codex).await.unwrap();
    let root = h.manager.tool_root(h.tenant, Tool::Codex).unwrap();
    let staging = directory(&root, "staging");
    h.manager
        .cleanup_with_proc(h.tenant, Tool::Codex, &proc.0)
        .await
        .unwrap();
    assert!(staging.exists());
    drop(operation);
    h.manager
        .cleanup_with_proc(h.tenant, Tool::Codex, &proc.0)
        .await
        .unwrap();
    assert!(!staging.exists());
}

#[test]
fn real_open_file_is_detected_without_a_managed_lease() {
    let root = Root::new();
    let proc = Root::new();
    let candidate = directory(&root.0, "open-file");
    let file = fs::File::open(candidate.join("tool")).unwrap();
    let pid = proc.0.join(std::process::id().to_string());
    fs::create_dir(&pid).unwrap();
    symlink(
        format!("/proc/{}/task", std::process::id()),
        pid.join("task"),
    )
    .unwrap();
    let stats = retention::collect(&root.0, &[], &proc.0).unwrap();
    assert!(stats.deferred && candidate.exists());
    drop(file);
    assert_eq!(
        retention::collect(&root.0, &[], &proc.0)
            .unwrap()
            .removed_packages,
        1
    );
    fs::remove_file(pid.join("task")).unwrap();
}

#[tokio::test]
async fn cancelled_cleanup_caller_does_not_release_publication_fence() {
    let h = host(Tool::Codex).await;
    let proc = Root::new();
    let root = h.manager.tool_root(h.tenant, Tool::Codex).unwrap();
    let abandoned = directory(&root, "abandoned");
    let mut tx = h.manager.pool.begin().await.unwrap();
    Manager::state(&mut tx, h.tenant, Tool::Codex, true)
        .await
        .unwrap();
    let manager = h.manager.clone();
    let tenant = h.tenant;
    let proc_root = proc.0.clone();
    let mut caller = tokio::spawn(async move {
        manager
            .cleanup_with_proc(tenant, Tool::Codex, &proc_root)
            .await
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut caller)
            .await
            .is_err()
    );
    assert!(retention::lock(&root, libc::LOCK_SH | libc::LOCK_NB).is_err());
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    // The separately owned cleanup still holds the root while waiting for tx.
    assert!(retention::lock(&root, libc::LOCK_SH | libc::LOCK_NB).is_err());
    tx.commit().await.unwrap();
    let _operation = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        h.manager.operation(tenant, Tool::Codex),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!abandoned.exists());
    assert_eq!(
        h.manager
            .status(tenant, Tool::Codex)
            .await
            .unwrap()
            .storage
            .unwrap()
            .removed_packages,
        1
    );
}

#[tokio::test]
async fn second_successful_check_keeps_the_existing_verified_package() {
    let h = host(Tool::Codex).await;
    h.source.publish("1.0.0", true);
    let first = h
        .manager
        .select(h.tenant, Tool::Codex, true, qualify)
        .await
        .unwrap();
    h.manager
        .check_at(h.tenant, Tool::Codex, true, now())
        .await
        .unwrap();
    let second = h
        .manager
        .select(h.tenant, Tool::Codex, true, qualify)
        .await
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(h.source.downloads.load(Ordering::SeqCst), 1);
}
