use super::*;
use crate::memory::control_plane::protected_root::Root;
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::PathBuf,
};
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("memory-generation-test-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
    fn root(&self, id: Uuid) -> Root {
        /* SAFETY: geteuid has no preconditions. */
        Root::open(&self.0, unsafe { libc::geteuid() }, id).unwrap()
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn put(root: &Root, value: &Manifest) -> Head {
    let lock = root.lock(true).unwrap();
    let head = value.head().unwrap();
    lock.root
        .replace(
            &store::filename(value.revision),
            &value.canonical().unwrap(),
            true,
        )
        .unwrap();
    lock.root
        .replace(
            "generation-head.json",
            &serde_json::to_vec(&head).unwrap(),
            false,
        )
        .unwrap();
    head
}
fn next(first: &Manifest) -> Manifest {
    let mut next = first.clone();
    next.previous = Some(first.head().unwrap());
    next.revision += 1;
    next.publication_id = Uuid::new_v4();
    next.restore_generation = Uuid::new_v4();
    next
}
#[test]
fn held_pin_fences_cooperative_publishers_and_rejects_uncooperative_head_change() {
    let value = candidate();
    let directory = Directory::new();
    let root = directory.root(value.root_id);
    let head = put(&root, &value);
    let pin = Pin::acquire(&root, &head).unwrap();
    assert!(root.lock(true).is_err());
    let changed = next(&value);
    fs::write(
        directory.0.join("generation-head.json"),
        serde_json::to_vec(&changed.head().unwrap()).unwrap(),
    )
    .unwrap();
    assert!(pin.recheck().is_err());
    assert!(Pin::acquire(&root, &head).is_err());
}
#[test]
fn renamed_root_and_symlink_alias_cannot_reuse_descriptor_custody() {
    let value = candidate();
    let directory = Directory::new();
    let holder = Directory::new();
    let root = directory.root(value.root_id);
    let head = put(&root, &value);
    let pin = Pin::acquire(&root, &head).unwrap();
    let alias = holder.0.join("alias");
    symlink(&directory.0, &alias).unwrap();
    // SAFETY: geteuid has no preconditions.
    assert!(Root::open(&alias, unsafe { libc::geteuid() }, value.root_id).is_err());
    fs::rename(&directory.0, holder.0.join("saved")).unwrap();
    fs::create_dir(&directory.0).unwrap();
    fs::set_permissions(&directory.0, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(pin.recheck().is_err());
}
#[test]
fn hardlink_or_writable_head_and_rewritten_artifact_fail() {
    for mode in [0, 1, 2] {
        let value = candidate();
        let directory = Directory::new();
        let root = directory.root(value.root_id);
        let head = put(&root, &value);
        let path = directory.0.join("generation-head.json");
        match mode {
            0 => fs::hard_link(&path, directory.0.join("extra-link")).unwrap(),
            1 => fs::set_permissions(&path, fs::Permissions::from_mode(0o660)).unwrap(),
            _ => {
                let mut changed = value.clone();
                changed
                    .imports
                    .values_mut()
                    .next()
                    .unwrap()
                    .preserved_tombstones += 1;
                fs::write(
                    directory.0.join(store::filename(1)),
                    changed.canonical().unwrap(),
                )
                .unwrap();
            }
        }
        assert!(Pin::acquire(&root, &head).is_err());
    }
}
#[test]
fn history_rejects_reused_generation_missing_predecessor_and_unproved_restore_epoch() {
    let first = candidate();
    let directory = Directory::new();
    let root = directory.root(first.root_id);
    put(&root, &first);
    let second = next(&first);
    let lock = root.lock(true).unwrap();
    assert!(store::verify_history(&lock, &second).is_ok());
    let mut reused = second.clone();
    reused.restore_generation = first.restore_generation;
    assert!(store::verify_history(&lock, &reused).is_err());
    let mut restore = second.clone();
    restore
        .imports
        .values_mut()
        .next()
        .unwrap()
        .identity
        .authority_epoch += 1;
    assert!(matches!(
        store::verify_history(&lock, &restore),
        Err(Error::MissingEvidence)
    ));
    fs::remove_file(directory.0.join(store::filename(1))).unwrap();
    assert!(store::verify_history(&lock, &second).is_err());
}
