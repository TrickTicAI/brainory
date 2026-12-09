//! EX-39: HTTPS with a certificate the owner installed.
//!
//! Memory never issues or renews a certificate (decision of 12 October 2026,
//! docs/plans/memory-settings-ui.md). The owner pastes a certificate and its
//! key into the first-run guide; they are checked, kept as two private files
//! on this computer and served on the ports the owner chose, for the settings
//! site and the agent API. Replacing the certificate is the same step again
//! and needs no restart: each new connection reads the current one.
use axum::Router;
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName};
use std::{
    io::{self, Write},
    net::{IpAddr, SocketAddr},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, RwLock},
    time::Duration,
};
use time::OffsetDateTime;

const CERTIFICATE_FILE: &str = "certificate.pem";
const KEY_FILE: &str = "key.pem";
const HANDSHAKE: Duration = Duration::from_secs(10);

/// Why a certificate was not installed, or is not being served.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Problem {
    Certificate,
    Key,
    Mismatch,
    Expired,
    Name,
    Port,
    Storage,
}

impl Problem {
    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Certificate => "certificate_not_readable",
            Self::Key => "certificate_key_not_readable",
            Self::Mismatch => "certificate_key_mismatch",
            Self::Expired => "certificate_expired",
            Self::Name => "certificate_name_mismatch",
            Self::Port => "port_unavailable",
            Self::Storage => "certificate_not_saved",
        }
    }
}

/// A checked certificate and key, ready to serve.
pub(super) struct Installed {
    config: Arc<rustls::ServerConfig>,
    leaf: CertificateDer<'static>,
    pub(super) expires_at: OffsetDateTime,
}

impl Installed {
    /// Reads PEM text: the certificate first, then any chain; one private key.
    /// The key must belong to the certificate, and the certificate must not
    /// have run out.
    pub(super) fn parse(certificate: &str, key: &str) -> Result<Self, Problem> {
        let chain = CertificateDer::pem_slice_iter(certificate.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| Problem::Certificate)?;
        let leaf = chain.first().cloned().ok_or(Problem::Certificate)?;
        let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).map_err(|_| Problem::Key)?;
        let expires_at = not_after(&leaf).ok_or(Problem::Certificate)?;
        if expires_at <= OffsetDateTime::now_utc() {
            return Err(Problem::Expired);
        }
        let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|_| Problem::Certificate)?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(|error| match error {
            rustls::Error::InconsistentKeys(_) => Problem::Mismatch,
            rustls::Error::InvalidCertificate(_) => Problem::Certificate,
            _ => Problem::Key,
        })?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            config: Arc::new(config),
            leaf,
            expires_at,
        })
    }

    /// Whether the certificate is for this name, as a browser would check it.
    pub(super) fn names(&self, host: &str) -> bool {
        let host = host.trim_matches(|c| c == '[' || c == ']');
        let Ok(name) = ServerName::try_from(host.to_owned()) else {
            return false;
        };
        rustls::server::ParsedCertificate::try_from(&self.leaf).is_ok_and(|certificate| {
            rustls::client::verify_server_name(&certificate, &name).is_ok()
        })
    }
}

/// One DER element: its tag, its content and what follows it.
fn element(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (length, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let bytes = usize::from(first & 0x7f);
        if bytes == 0 || bytes > 4 || rest.len() < bytes {
            return None;
        }
        let length = rest[..bytes]
            .iter()
            .fold(0usize, |length, byte| (length << 8) | usize::from(*byte));
        (length, &rest[bytes..])
    };
    (rest.len() >= length).then(|| (tag, &rest[..length], &rest[length..]))
}

/// The date a certificate runs out: `notAfter` of its validity (RFC 5280).
fn not_after(certificate: &[u8]) -> Option<OffsetDateTime> {
    const SEQUENCE: u8 = 0x30;
    let (SEQUENCE, certificate, _) = element(certificate)? else {
        return None;
    };
    let (SEQUENCE, mut body, _) = element(certificate)? else {
        return None;
    };
    // An explicit version comes first in every certificate but version 1.
    if let (0xa0, _, rest) = element(body)? {
        body = rest;
    }
    // Serial number, signature algorithm and issuer come before the validity.
    for _ in 0..3 {
        body = element(body)?.2;
    }
    let (SEQUENCE, validity, _) = element(body)? else {
        return None;
    };
    let (tag, text, _) = element(element(validity)?.2)?;
    let digits = std::str::from_utf8(text).ok()?.strip_suffix('Z')?;
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let (year, rest): (i32, &str) = match (tag, digits.len()) {
        // UTCTime has a two-digit year: 50 and above is 19xx.
        (0x17, 12) => {
            let year: i32 = digits[..2].parse().ok()?;
            (
                if year >= 50 { 1900 + year } else { 2000 + year },
                &digits[2..],
            )
        }
        (0x18, 14) => (digits[..4].parse().ok()?, &digits[4..]),
        _ => return None,
    };
    let part = |index: usize| rest.get(index * 2..index * 2 + 2)?.parse::<u8>().ok();
    let month = time::Month::try_from(part(0)?).ok()?;
    time::Date::from_calendar_date(year, month, part(1)?)
        .ok()?
        .with_hms(part(2)?, part(3)?, part(4)?)
        .ok()
        .map(time::PrimitiveDateTime::assume_utc)
}

/// Where the installed certificate and its key are kept: a private folder
/// beside the service's own configuration.
pub(super) fn directory() -> Option<PathBuf> {
    std::env::var_os("TRICKTIC_MEMORY_TLS_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".config/tricktic-memory/tls"))
        })
        .filter(|path| path.is_absolute())
}

fn private_write(directory: &Path, name: &str, text: &str) -> io::Result<()> {
    let temporary = directory.join(format!(".{name}.new"));
    let _ = std::fs::remove_file(&temporary);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&temporary, directory.join(name))
}

/// Keeps the pair for the next start. The key is written first, so a
/// certificate on disk always has its key.
pub(super) fn save(directory: &Path, certificate: &str, key: &str) -> Result<(), Problem> {
    let write = || -> io::Result<()> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
        std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))?;
        private_write(directory, KEY_FILE, key)?;
        private_write(directory, CERTIFICATE_FILE, certificate)
    };
    write().map_err(|_| Problem::Storage)
}

pub(super) fn load(directory: &Path) -> Option<(String, String)> {
    Some((
        std::fs::read_to_string(directory.join(CERTIFICATE_FILE)).ok()?,
        std::fs::read_to_string(directory.join(KEY_FILE)).ok()?,
    ))
}

pub(super) fn remove(directory: &Path) {
    for name in [CERTIFICATE_FILE, KEY_FILE] {
        let _ = std::fs::remove_file(directory.join(name));
    }
}

/// Which router a listener serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    Site,
    Agents,
}

struct Running {
    role: Role,
    port: u16,
    task: tokio::task::JoinHandle<()>,
}

/// The HTTPS listeners of one service process.
pub(super) struct Listeners {
    bind: IpAddr,
    /// The settings site and the agent API, set once both are built.
    routers: OnceLock<(Router, Router)>,
    current: Arc<RwLock<Option<Arc<rustls::ServerConfig>>>>,
    running: tokio::sync::Mutex<Vec<Running>>,
}

impl Listeners {
    pub(super) fn new(bind: IpAddr) -> Self {
        Self {
            bind,
            routers: OnceLock::new(),
            current: Arc::default(),
            running: tokio::sync::Mutex::default(),
        }
    }

    pub(super) fn attach(&self, site: Router, agents: Router) {
        let _ = self.routers.set((site, agents));
    }

    /// Serves this certificate on these ports. A port already served keeps
    /// its listener and only gets the new certificate. Every new port is
    /// opened before anything is closed, so a port that cannot be opened
    /// changes nothing.
    pub(super) async fn serve(
        &self,
        installed: &Installed,
        site_port: u16,
        agent_port: u16,
    ) -> Result<(), Problem> {
        let (site, agents) = self.routers.get().ok_or(Problem::Port)?;
        let wanted = [
            (Role::Site, site_port, site),
            (Role::Agents, agent_port, agents),
        ];
        let mut running = self.running.lock().await;
        let mut opened = Vec::new();
        for (role, port, router) in wanted {
            if running.iter().any(|r| r.role == role && r.port == port) {
                continue;
            }
            let listener = tokio::net::TcpListener::bind(SocketAddr::new(self.bind, port))
                .await
                .map_err(|_| Problem::Port)?;
            opened.push((role, port, listener, router.clone()));
        }
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = Some(installed.config.clone());
        running.retain(|r| {
            let keep = wanted
                .iter()
                .any(|(role, port, _)| r.role == *role && r.port == *port);
            if !keep {
                r.task.abort();
            }
            keep
        });
        for (role, port, listener, router) in opened {
            let task = tokio::spawn(accept(listener, self.current.clone(), router));
            running.push(Running { role, port, task });
        }
        Ok(())
    }

    pub(super) async fn stop(&self) {
        for running in self.running.lock().await.drain(..) {
            running.task.abort();
        }
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// One listener and every connection it accepted. Stopping the listener
/// (aborting this task) drops the set, which ends those connections too: an
/// address the owner switched off stops answering at once, not when a browser
/// happens to close its connection.
async fn accept(
    listener: tokio::net::TcpListener,
    current: Arc<RwLock<Option<Arc<rustls::ServerConfig>>>>,
    router: Router,
) {
    let mut connections = tokio::task::JoinSet::new();
    loop {
        // Forget the connections that have ended.
        while connections.try_join_next().is_some() {}
        let Ok((stream, _)) = listener.accept().await else {
            // Out of file descriptors or similar: wait instead of spinning.
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        };
        let Some(config) = current.read().unwrap_or_else(|e| e.into_inner()).clone() else {
            continue;
        };
        let service = hyper_util::service::TowerToHyperService::new(router.clone());
        connections.spawn(async move {
            let acceptor = tokio_rustls::TlsAcceptor::from(config);
            let Ok(Ok(stream)) = tokio::time::timeout(HANDSHAKE, acceptor.accept(stream)).await
            else {
                return;
            };
            // HTTP/1.1, as the plain listeners serve it.
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use base64::Engine;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

    /// A DER length-prefixed element, for building a certificate's outline.
    fn der(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        // DER wants the shortest form of a length.
        match content.len() {
            length if length < 0x80 => out.push(length as u8),
            length if length < 0x100 => out.extend([0x81, length as u8]),
            length => out.extend([0x82, (length >> 8) as u8, length as u8]),
        }
        out.extend(content);
        out
    }

    fn pem(label: &str, der: &[u8]) -> String {
        let text = base64::engine::general_purpose::STANDARD.encode(der);
        let lines: Vec<&str> = text
            .as_bytes()
            .chunks(64)
            .map(|line| std::str::from_utf8(line).unwrap())
            .collect();
        format!(
            "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
            lines.join("\n")
        )
    }

    /// A throwaway self-signed certificate for `name` and its key, as PEM,
    /// made here so no key is ever kept in the repository. `days` from now
    /// is when it runs out; a negative number makes one that already has.
    pub(in crate::memory::service::settings) fn certificate(
        name: &str,
        days: i64,
    ) -> (String, String) {
        const ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
        const EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
        const PRIME256V1: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
        const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
        const SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1d, 0x11];
        let random = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random).unwrap();
        let key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &random)
                .unwrap();
        let sequence = |parts: &[Vec<u8>]| der(0x30, &parts.concat());
        let bits = |content: &[u8]| der(0x03, &[&[0u8][..], content].concat());
        let utc = |at: OffsetDateTime| {
            let text = format!(
                "{:02}{:02}{:02}{:02}{:02}{:02}Z",
                at.year() % 100,
                u8::from(at.month()),
                at.day(),
                at.hour(),
                at.minute(),
                at.second()
            );
            der(0x17, text.as_bytes())
        };
        let algorithm = sequence(&[der(0x06, ECDSA_SHA256)]);
        let who = sequence(&[der(
            0x31,
            &sequence(&[der(0x06, COMMON_NAME), der(0x0c, name.as_bytes())]),
        )]);
        let now = OffsetDateTime::now_utc();
        let alternative = sequence(&[
            der(0x06, SUBJECT_ALT_NAME),
            der(0x04, &sequence(&[der(0x82, name.as_bytes())])),
        ]);
        let body = sequence(&[
            der(0xa0, &der(0x02, &[2])),
            der(0x02, &[1]),
            algorithm.clone(),
            who.clone(),
            sequence(&[
                utc(now + time::Duration::days(days.min(0) - 1)),
                utc(now + time::Duration::days(days)),
            ]),
            who,
            sequence(&[
                sequence(&[der(0x06, EC_PUBLIC_KEY), der(0x06, PRIME256V1)]),
                bits(key.public_key().as_ref()),
            ]),
            der(0xa3, &sequence(&[alternative])),
        ]);
        let signature = key.sign(&random, &body).unwrap();
        let certificate = sequence(&[body, algorithm, bits(signature.as_ref())]);
        (
            pem("CERTIFICATE", &certificate),
            pem("PRIVATE KEY", pkcs8.as_ref()),
        )
    }

    #[test]
    fn checks_a_real_certificate_and_its_key() {
        let (first, key) = certificate("memory.test", 30);
        let installed = Installed::parse(&first, &key).unwrap();
        let days = (installed.expires_at - OffsetDateTime::now_utc()).whole_days();
        assert!((29..=30).contains(&days), "{days}");
        assert!(installed.names("memory.test"));
        assert!(installed.names("MEMORY.test"));
        assert!(!installed.names("other.test"));
        assert!(!installed.names("127.0.0.1"));

        // Another certificate's key, a certificate that has run out, and a
        // chain whose first certificate is not the key's.
        let (other, other_key) = certificate("memory.test", 30);
        assert_eq!(
            Installed::parse(&first, &other_key).err(),
            Some(Problem::Mismatch)
        );
        let (old, old_key) = certificate("memory.test", -1);
        assert_eq!(
            Installed::parse(&old, &old_key).err(),
            Some(Problem::Expired)
        );
        assert_eq!(
            Installed::parse(&format!("{other}{first}"), &key).err(),
            Some(Problem::Mismatch)
        );
        assert!(Installed::parse(&format!("{first}{other}"), &key).is_ok());
        assert_eq!(Installed::parse(&first, &first).err(), Some(Problem::Key));
    }

    fn outline(version: bool, not_after: (u8, &str)) -> Vec<u8> {
        let mut body = Vec::new();
        if version {
            body.extend(der(0xa0, &der(0x02, &[2])));
        }
        body.extend(der(0x02, &[1]));
        body.extend(der(0x30, &[]));
        body.extend(der(0x30, &[0; 200]));
        let mut validity = der(0x17, b"240101000000Z");
        validity.extend(der(not_after.0, not_after.1.as_bytes()));
        body.extend(der(0x30, &validity));
        der(0x30, &der(0x30, &body))
    }

    #[test]
    fn reads_the_date_a_certificate_runs_out() {
        let date = |version, tag, text| not_after(&outline(version, (tag, text)));
        assert_eq!(
            date(true, 0x17, "270314153000Z"),
            Some(time::macros::datetime!(2027-03-14 15:30:00 UTC))
        );
        assert_eq!(
            date(false, 0x18, "20510102030405Z"),
            Some(time::macros::datetime!(2051-01-02 03:04:05 UTC))
        );
        assert_eq!(
            date(true, 0x17, "991231235959Z"),
            Some(time::macros::datetime!(1999-12-31 23:59:59 UTC))
        );
        for bad in [
            "270314153000",
            "2703141530Z",
            "27031415300aZ",
            "271314153000Z",
        ] {
            assert_eq!(date(true, 0x17, bad), None, "{bad}");
        }
        assert_eq!(not_after(&[0x30, 0x82, 0xff]), None);
        assert_eq!(not_after(b"not a certificate"), None);
    }

    #[test]
    fn refuses_text_that_is_not_a_certificate_or_key() {
        assert_eq!(
            Installed::parse("nothing here", "nor here").err(),
            Some(Problem::Certificate)
        );
        let certificate = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
        assert_eq!(
            Installed::parse(certificate, "no key").err(),
            Some(Problem::Key)
        );
    }

    #[test]
    fn keeps_the_pair_private() {
        let folder =
            std::env::temp_dir().join(format!("tm-tls-{}", memory_protocol::Uuid::new_v4()));
        let directory = folder.join("tls");
        save(&directory, "certificate", "key").unwrap();
        save(&directory, "certificate two", "key two").unwrap();
        assert_eq!(
            load(&directory),
            Some(("certificate two".into(), "key two".into()))
        );
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&directory), 0o700);
        assert_eq!(mode(&directory.join(KEY_FILE)), 0o600);
        remove(&directory);
        assert_eq!(load(&directory), None);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
