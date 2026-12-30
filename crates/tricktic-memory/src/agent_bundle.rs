//! Compile-time allowlist; remote commands cannot supply executable bundle data.
use memory_protocol::memory::integration::{Bundle, BundleManifest, BUNDLE_VERSION};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Match Python json.dumps(files, sort_keys=True, separators=(",", ":"))
/// including its default ensure_ascii=True and UTF-16 surrogate escaping.
fn canonical(files: &BTreeMap<&str, &str>) -> String {
    let json = serde_json::to_string(files).expect("string map serialization");
    let mut ascii = String::with_capacity(json.len());
    for c in json.chars() {
        if c < '\u{7f}' {
            ascii.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                use std::fmt::Write;
                write!(&mut ascii, "\\u{unit:04x}").expect("string write");
            }
        }
    }
    ascii
}

pub fn manifest() -> BundleManifest {
    let files = files();
    let bytes = canonical(&files);
    BundleManifest {
        contract_version: BUNDLE_VERSION.into(),
        client_protocol_version: memory_protocol::memory_client::VERSION,
        sha256: hex::encode(Sha256::digest(bytes.as_bytes())),
        canonical_bytes: bytes.len(),
        file_count: files.len(),
    }
}

pub fn bundle() -> Bundle {
    Bundle {
        manifest: manifest(),
        files: files()
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect(),
    }
}

pub fn files() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        (
            "memory_search_hint.py",
            include_str!("../../../clients/agent/memory_search_hint.py"),
        ),
        (
            "native_evidence.py",
            include_str!("../../../clients/agent/native_evidence.py"),
        ),
        (
            "capture/secret-syntax.json",
            include_str!("../../../clients/agent/capture/secret-syntax.json"),
        ),
        (
            "memory_pointer_resolver.py",
            include_str!("../../../clients/agent/memory_pointer_resolver.py"),
        ),
        (
            "context/__init__.py",
            include_str!("../../../clients/agent/context/__init__.py"),
        ),
        (
            "context/client.py",
            include_str!("../../../clients/agent/context/client.py"),
        ),
        (
            "context/repository.py",
            include_str!("../../../clients/agent/context/repository.py"),
        ),
        (
            "context/render.py",
            include_str!("../../../clients/agent/context/render.py"),
        ),
        (
            "context/policy.py",
            include_str!("../../../clients/agent/context/policy.py"),
        ),
        (
            "context/__main__.py",
            include_str!("../../../clients/agent/context/__main__.py"),
        ),
        (
            "local_sync/transport.py",
            include_str!("../../../clients/agent/local_sync/transport.py"),
        ),
        (
            "local_sync/__init__.py",
            include_str!("../../../clients/agent/local_sync/__init__.py"),
        ),
        (
            "local_sync/files.py",
            include_str!("../../../clients/agent/local_sync/files.py"),
        ),
        (
            "local_sync/client.py",
            include_str!("../../../clients/agent/local_sync/client.py"),
        ),
        (
            "local_sync/state.py",
            include_str!("../../../clients/agent/local_sync/state.py"),
        ),
        (
            "local_sync/host.py",
            include_str!("../../../clients/agent/local_sync/host.py"),
        ),
        (
            "memory_local_sync_hook.py",
            include_str!("../../../clients/agent/memory_local_sync_hook.py"),
        ),
        (
            "capture/__init__.py",
            include_str!("../../../clients/agent/capture/__init__.py"),
        ),
        (
            "capture/claude.py",
            include_str!("../../../clients/agent/capture/claude.py"),
        ),
        (
            "capture/codex.py",
            include_str!("../../../clients/agent/capture/codex.py"),
        ),
        (
            "capture/collector.py",
            include_str!("../../../clients/agent/capture/collector.py"),
        ),
        (
            "capture/excerpts.py",
            include_str!("../../../clients/agent/capture/excerpts.py"),
        ),
        (
            "capture/common.py",
            include_str!("../../../clients/agent/capture/common.py"),
        ),
        (
            "capture/redaction.py",
            include_str!("../../../clients/agent/capture/redaction.py"),
        ),
        (
            "capture/state.py",
            include_str!("../../../clients/agent/capture/state.py"),
        ),
        (
            "capture/transport.py",
            include_str!("../../../clients/agent/capture/transport.py"),
        ),
        (
            "capture/output.py",
            include_str!("../../../clients/agent/capture/output.py"),
        ),
        (
            "capture/profiles.py",
            include_str!("../../../clients/agent/capture/profiles.py"),
        ),
        (
            "codex_session_hook.py",
            include_str!("../../../clients/agent/codex_session_hook.py"),
        ),
        (
            "documents/__init__.py",
            include_str!("../../../clients/agent/documents/__init__.py"),
        ),
        (
            "documents/intake.py",
            include_str!("../../../clients/agent/documents/intake.py"),
        ),
        (
            "installer/__init__.py",
            include_str!("../../../clients/agent/installer/__init__.py"),
        ),
        (
            "installer/codex.py",
            include_str!("../../../clients/agent/installer/codex.py"),
        ),
        (
            "installer/files.py",
            include_str!("../../../clients/agent/installer/files.py"),
        ),
        (
            "installer/main.py",
            include_str!("../../../clients/agent/installer/main.py"),
        ),
        (
            "installer/muse.py",
            include_str!("../../../clients/agent/installer/muse.py"),
        ),
        (
            "installer/native.py",
            include_str!("../../../clients/agent/installer/native.py"),
        ),
        (
            "memory_capture_hook.py",
            include_str!("../../../clients/agent/memory_capture_hook.py"),
        ),
        (
            "automatic_context.py",
            include_str!("../../../clients/agent/automatic_context.py"),
        ),
        (
            "memory_session_hook.py",
            include_str!("../../../clients/agent/memory_session_hook.py"),
        ),
        (
            "tricktic-mem",
            include_str!("../../../clients/agent/tricktic-mem"),
        ),
        (
            "tricktic_memory_mcp.py",
            include_str!("../../../clients/agent/tricktic_memory_mcp.py"),
        ),
        (
            "muse_session_hook.py",
            include_str!("../../../clients/agent/muse_session_hook.py"),
        ),
        (
            "host/__init__.py",
            include_str!("../../../clients/agent/host/__init__.py"),
        ),
        (
            "host/capture.py",
            include_str!("../../../clients/agent/host/capture.py"),
        ),
        (
            "host/cli.py",
            include_str!("../../../clients/agent/host/cli.py"),
        ),
        (
            "host/scorecard.py",
            include_str!("../../../clients/agent/host/scorecard.py"),
        ),
        (
            "host/client.py",
            include_str!("../../../clients/agent/host/client.py"),
        ),
        (
            "host/instructions.py",
            include_str!("../../../clients/agent/host/instructions.py"),
        ),
        (
            "host/hook.py",
            include_str!("../../../clients/agent/host/hook.py"),
        ),
        (
            "host/standing.py",
            include_str!("../../../clients/agent/host/standing.py"),
        ),
        (
            "host/memory.py",
            include_str!("../../../clients/agent/host/memory.py"),
        ),
        (
            "host/presentation.py",
            include_str!("../../../clients/agent/host/presentation.py"),
        ),
        (
            "installer/agents.py",
            include_str!("../../../clients/agent/installer/agents.py"),
        ),
        (
            "installer/host.py",
            include_str!("../../../clients/agent/installer/host.py"),
        ),
        (
            "muse_capture_hook.py",
            include_str!("../../../clients/agent/muse_capture_hook.py"),
        ),
        (
            "host_install.py",
            include_str!("../../../clients/agent/host_install.py"),
        ),
        (
            "agy_hook.py",
            include_str!("../../../clients/agent/agy_hook.py"),
        ),
        (
            "capture/agy.py",
            include_str!("../../../clients/agent/capture/agy.py"),
        ),
        (
            "installer/agy.py",
            include_str!("../../../clients/agent/installer/agy.py"),
        ),
        (
            "installer/builtin.py",
            include_str!("../../../clients/agent/installer/builtin.py"),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_matches_installer_and_handles_unicode() {
        assert_eq!(
            manifest().sha256,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../clients/agent/installer/bundle-revision.txt"
            ))
            .trim()
        );
        assert_eq!(
            canonical(&BTreeMap::from([("z", "é😀\u{7f}"), ("a", "\n")])),
            r#"{"a":"\n","z":"\u00e9\ud83d\ude00\u007f"}"#
        );
    }
}
