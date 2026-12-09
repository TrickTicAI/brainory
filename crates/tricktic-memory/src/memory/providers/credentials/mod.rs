//! Server-only encrypted custody. No plaintext fallback, Debug, or value export.
//! Model keys are held once per account and provider (EX-17); per-project
//! copies are retired and only opened when adoption moves them to the account.
use super::registry::{Error, Result};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    XChaCha20Poly1305, XNonce,
};
use memory_protocol::{
    memory::{providers::Surface, Scope},
    Uuid,
};
use rand::{rngs::OsRng, RngCore};
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

/// Account credential providers: the vendor account that issued a key. Every
/// adapter reaching that vendor uses the same account key.
pub const OPENROUTER: &str = "openrouter";
pub const VOYAGE: &str = "voyage";
pub const CLAUDE_SUBSCRIPTION: &str = "claude-subscription";
pub const TEI_RERANK: &str = "tei-rerank";
/// Direct vendor API keys (EX-34).
pub const OPENAI: &str = "openai";
pub const GEMINI: &str = "gemini";
pub const GROK: &str = "grok";
pub const ANTHROPIC: &str = "anthropic";
/// A ChatGPT subscription login made by Codex device login (EX-33). Unlike a
/// key it renews itself, so its sealed copy is rewritten in place.
pub const CODEX_SUBSCRIPTION: &str = "codex-subscription";
pub mod login;
pub fn valid_provider(provider: &str) -> bool {
    let b = provider.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

pub struct Material(pub(crate) Vec<u8>);
impl Drop for Material {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}
pub struct Custody(XChaCha20Poly1305);
impl Custody {
    pub fn load(path: &Path) -> Result<Self> {
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| Error::Unavailable)?;
        let meta = file.metadata().map_err(|_| Error::Unavailable)?;
        // SAFETY: geteuid has no arguments or preconditions.
        if !meta.is_file()
            || meta.mode() & 0o077 != 0
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.len() != 32
        {
            return Err(Error::Unavailable);
        }
        let mut key = [0u8; 32];
        file.read_exact(&mut key).map_err(|_| Error::Unavailable)?;
        let cipher = Self::from_key(&key);
        key.fill(0);
        Ok(cipher)
    }
    fn from_key(key: &[u8; 32]) -> Self {
        Self(XChaCha20Poly1305::new(key.into()))
    }
    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self::from_key(&[9; 32])
    }
    fn aad(scope: &Scope, surface: Surface, id: Uuid, revision: i64) -> Vec<u8> {
        format!(
            "memory-provider:v1:{}:{}:{}:{}:{}",
            scope.tenant_id,
            scope.binding_id,
            surface.key(),
            id,
            revision
        )
        .into_bytes()
    }
    /// Account credentials are bound to tenant, provider, ID and revision, so
    /// a replacement never decrypts under an older revision or another account.
    fn account_aad(tenant: Uuid, provider: &str, id: Uuid, revision: i64) -> Vec<u8> {
        format!("memory-provider-account:v1:{tenant}:{provider}:{id}:{revision}").into_bytes()
    }
    /// Retired per-project copies are only ever opened, during adoption.
    #[cfg(test)]
    pub(crate) fn seal(
        &self,
        scope: &Scope,
        surface: Surface,
        id: Uuid,
        revision: i64,
        material: &[u8],
    ) -> Result<Vec<u8>> {
        self.seal_with(&Self::aad(scope, surface, id, revision), material)
    }
    pub(crate) fn open(
        &self,
        scope: &Scope,
        surface: Surface,
        id: Uuid,
        revision: i64,
        sealed: &[u8],
    ) -> Result<Material> {
        self.open_with(&Self::aad(scope, surface, id, revision), sealed)
    }
    pub(crate) fn seal_account(
        &self,
        tenant: Uuid,
        provider: &str,
        id: Uuid,
        revision: i64,
        material: &[u8],
    ) -> Result<Vec<u8>> {
        self.seal_with(&Self::account_aad(tenant, provider, id, revision), material)
    }
    pub(crate) fn open_account(
        &self,
        tenant: Uuid,
        provider: &str,
        id: Uuid,
        revision: i64,
        sealed: &[u8],
    ) -> Result<Material> {
        self.open_with(&Self::account_aad(tenant, provider, id, revision), sealed)
    }
    /// A login document is larger than a key and is not a single token, so it
    /// is sealed under its own envelope version with the same account binding.
    pub(crate) fn seal_login(
        &self,
        tenant: Uuid,
        provider: &str,
        id: Uuid,
        revision: i64,
        document: &[u8],
    ) -> Result<Vec<u8>> {
        if !(16..=login::MAX_DOCUMENT_BYTES).contains(&document.len()) {
            return Err(Error::Invalid);
        }
        self.encrypt(
            2,
            &Self::account_aad(tenant, provider, id, revision),
            document,
        )
    }
    fn seal_with(&self, aad: &[u8], material: &[u8]) -> Result<Vec<u8>> {
        if !(8..=4096).contains(&material.len()) || !material.iter().all(u8::is_ascii_graphic) {
            return Err(Error::Invalid);
        }
        self.encrypt(1, aad, material)
    }
    fn encrypt(&self, version: u8, aad: &[u8], material: &[u8]) -> Result<Vec<u8>> {
        let mut nonce = [0u8; 24];
        OsRng.fill_bytes(&mut nonce);
        let body = self
            .0
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: material, aad })
            .map_err(|_| Error::Unavailable)?;
        let mut result = vec![version];
        result.extend(nonce);
        result.extend(body);
        Ok(result)
    }
    fn open_with(&self, aad: &[u8], sealed: &[u8]) -> Result<Material> {
        let limit = match sealed.first() {
            Some(1) => 4096,
            Some(2) => login::MAX_DOCUMENT_BYTES,
            _ => return Err(Error::Unavailable),
        };
        if !(49..=limit + 41).contains(&sealed.len()) {
            return Err(Error::Unavailable);
        }
        self.0
            .decrypt(
                XNonce::from_slice(&sealed[1..25]),
                Payload {
                    msg: &sealed[25..],
                    aad,
                },
            )
            .map(Material)
            .map_err(|_| Error::Unavailable)
    }
}
