//! Injected release bytes only. Never reaches a vendor or an installed CLI.
use super::*;
struct FixtureSource {
    version: String,
    bytes: Vec<u8>,
}
#[async_trait::async_trait]
impl source::Source for FixtureSource {
    async fn resolve(&self, tool: Tool, _: Option<&str>) -> Result<source::Release> {
        Ok(source::Release {
            version: self.version.clone(),
            bytes: self.bytes.len() as u64,
            sha256: digest(&self.bytes),
            url: "https://fixture.invalid/not-fetched".into(),
            executable: tool.key().into(),
            archive: false,
        })
    }
    async fn download(&self, _: &source::Release) -> Result<Vec<u8>> {
        Ok(self.bytes.clone())
    }
}
impl Manager {
    pub(crate) fn fixture(
        root: PathBuf,
        pool: sqlx::PgPool,
        version: &str,
        bytes: Vec<u8>,
    ) -> Self {
        Self {
            root,
            pool,
            source: Arc::new(FixtureSource {
                version: version.into(),
                bytes,
            }),
            started: Default::default(),
        }
    }
}
pub(crate) fn remove_fixture_tree(root: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    fn writable(path: &std::path::Path) {
        if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
            for entry in std::fs::read_dir(path).unwrap() {
                writable(&entry.unwrap().path());
            }
        }
    }
    writable(root);
    std::fs::remove_dir_all(root).unwrap();
}
