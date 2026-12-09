use sha2::{Digest, Sha256};
pub fn hash_secret(secret: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"remote-session-v1:");
    hasher.update(secret.as_bytes());
    hex::encode(hasher.finalize())
}
/// Settings sign-in secrets (session tokens, setup codes) hash in their own
/// domain, so one can never match an agent, service or host credential hash.
pub fn hash_settings_secret(kind: &str, secret: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"tricktic-memory-settings-v1:");
    hasher.update(kind.as_bytes());
    hasher.update(b":");
    hasher.update(secret.as_bytes());
    hex::encode(hasher.finalize())
}
