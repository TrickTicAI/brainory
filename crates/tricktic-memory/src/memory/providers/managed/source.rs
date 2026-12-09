//! Port of ADE host_tools Codex source and Claude release/transport, 48dca4c56.
//! Exact official metadata binds the complete payload. Never run vendor installers.
//! Codex resolves from the public release pages and asset downloads, which do
//! not spend the host's shared anonymous api.github.com allowance (EX-77);
//! the REST API is only a fallback.
use super::*;
use regex::Regex;
use serde_json::Value;
use std::{sync::LazyLock, time::Duration};

const CODEX: &str = "https://api.github.com/repos/openai/codex/releases";
const PAGES: &str = "https://github.com/openai/codex/releases";
const CLAUDE: &str = "https://downloads.claude.ai/claude-code-releases";
const MAX_METADATA: usize = 2 * 1024 * 1024;
const MAX_PAGE: usize = 8 * 1024 * 1024;
const MAX_REFUSAL: usize = 16 * 1024;
pub(super) const MAX_PACKAGE: usize = 512 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(in crate::memory::providers) struct Release {
    pub version: String,
    pub url: String,
    pub sha256: String,
    pub bytes: u64,
    pub executable: String,
    pub archive: bool,
}
#[async_trait::async_trait]
pub(super) trait Source: Send + Sync {
    async fn resolve(&self, tool: Tool, version: Option<&str>) -> Result<Release>;
    async fn download(&self, release: &Release) -> Result<Vec<u8>>;
}
/// One response after trusted redirects. A refusal keeps a bounded body so a
/// rate limit can be told apart from an outage.
pub(super) struct Reply {
    pub status: u16,
    pub url: reqwest::Url,
    pub length: Option<u64>,
    pub retry_after: Option<String>,
    pub remaining: Option<String>,
    pub reset: Option<String>,
    pub body: Vec<u8>,
}
#[async_trait::async_trait]
pub(super) trait Http: Send + Sync {
    /// `Error::Network` only when no response arrived; `Error::Limit` when a
    /// successful body exceeds `max`. A HEAD request reads no body.
    async fn send(&self, head: bool, url: reqwest::Url, max: usize) -> Result<Reply>;
}
struct Web(reqwest::Client);
#[async_trait::async_trait]
impl Http for Web {
    async fn send(&self, head: bool, url: reqwest::Url, max: usize) -> Result<Reply> {
        let request = if head {
            self.0.head(url)
        } else {
            self.0.get(url)
        };
        let mut response = request.send().await.map_err(|_| Error::Network)?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.trim().to_owned())
        };
        let mut reply = Reply {
            status: response.status().as_u16(),
            url: response.url().clone(),
            // reqwest reports a HEAD body size of zero; read the header itself.
            length: header("content-length").and_then(|v| v.parse().ok()),
            retry_after: header("retry-after"),
            remaining: header("x-ratelimit-remaining"),
            reset: header("x-ratelimit-reset"),
            body: Vec::new(),
        };
        if head {
            return Ok(reply);
        }
        let success = response.status().is_success();
        let max = if success { max } else { MAX_REFUSAL };
        if success && reply.length.is_some_and(|n| n > max as u64) {
            return Err(Error::Limit);
        }
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if reply.body.len().saturating_add(chunk.len()) > max => {
                    if success {
                        return Err(Error::Limit);
                    }
                    break;
                }
                Ok(Some(chunk)) => reply.body.extend_from_slice(&chunk),
                Ok(None) => break,
                Err(_) if success => return Err(Error::Network),
                Err(_) => break,
            }
        }
        Ok(reply)
    }
}
/// A 429, or a 403 carrying GitHub's rate-limit headers or wording, is a rate
/// limit with its stated reset; any other refusal is an unreachable source.
pub(super) fn classify(reply: &Reply, now: i64) -> Result<()> {
    match reply.status {
        200..=299 => Ok(()),
        404 => Err(Error::NotFound),
        429 | 403 if reply.status == 429 || limited(reply) => Err(Error::RateLimited {
            until: until(reply, now),
        }),
        _ => Err(Error::Network),
    }
}
fn limited(reply: &Reply) -> bool {
    reply.remaining.as_deref() == Some("0")
        || reply.retry_after.is_some()
        || String::from_utf8_lossy(&reply.body)
            .to_ascii_lowercase()
            .contains("rate limit")
}
/// `Retry-After` (seconds or an HTTP date) wins over `x-ratelimit-reset`
/// (epoch seconds). Implausible values are dropped, never trusted.
fn until(reply: &Reply, now: i64) -> Option<i64> {
    let after = reply.retry_after.as_deref().and_then(|v| {
        v.parse::<i64>()
            .ok()
            .filter(|s| *s >= 0)
            .map(|s| now.saturating_add(s))
            .or_else(|| {
                time::OffsetDateTime::parse(v, &time::format_description::well_known::Rfc2822)
                    .ok()
                    .map(|t| t.unix_timestamp())
            })
    });
    after
        .or_else(|| reply.reset.as_deref().and_then(|v| v.parse().ok()))
        .filter(|t| (now - 86_400..=now + 86_400).contains(t))
}
pub(super) struct Official(Box<dyn Http>);
impl Official {
    pub fn new() -> Result<Self> {
        Ok(Self(Box::new(Web(reqwest::Client::builder()
            .no_proxy()
            .https_only(true)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .user_agent("TrickTic-Memory-managed-cli/1")
            .redirect(reqwest::redirect::Policy::custom(|a| {
                if a.previous().len() < 4 && trusted(a.url()) {
                    a.follow()
                } else {
                    a.stop()
                }
            }))
            .build()
            .map_err(|_| Error::Network)?))))
    }
    #[cfg(test)]
    pub fn with(http: impl Http + 'static) -> Self {
        Self(Box::new(http))
    }
    async fn fetch(&self, head: bool, url: &str, max: usize) -> Result<Reply> {
        let url = reqwest::Url::parse(url).map_err(|_| Error::InvalidTarget)?;
        if !trusted(&url) {
            return Err(Error::InvalidTarget);
        }
        let reply = self.0.send(head, url, max).await?;
        classify(&reply, now())?;
        if !trusted(&reply.url) {
            return Err(Error::Network);
        }
        Ok(reply)
    }
    async fn read(&self, url: &str, max: usize) -> Result<Vec<u8>> {
        Ok(self.fetch(false, url, max).await?.body)
    }
    /// The latest release redirect names the exact tag; the tag's asset list
    /// gives each asset's digest and shown size; a HEAD of the official
    /// download gives the exact byte count, which must agree with that size.
    async fn codex_pages(&self, expected: Option<&str>) -> Result<Release> {
        let version = match expected {
            Some(v) => v.to_owned(),
            None => {
                let reply = self.fetch(true, &format!("{PAGES}/latest"), 0).await?;
                let path = reply.url.path().to_owned();
                path.strip_prefix("/openai/codex/releases/tag/rust-v")
                    .filter(|v| valid_version(v) && reply.url.host_str() == Some("github.com"))
                    .filter(|_| reply.url.query().is_none() && reply.url.fragment().is_none())
                    .ok_or(Error::InvalidTarget)?
                    .to_owned()
            }
        };
        let page = self
            .read(
                &format!("{PAGES}/expanded_assets/rust-v{version}"),
                MAX_PAGE,
            )
            .await?;
        let page = std::str::from_utf8(&page).map_err(|_| Error::InvalidTarget)?;
        let assets = page_assets(page, &version);
        let (name, executable) = choose(&version, |n| assets.iter().any(|a| a.name == n))?;
        let matches: Vec<_> = assets.iter().filter(|a| a.name == name).collect();
        if matches.len() != 1 {
            return Err(Error::InvalidTarget);
        }
        let a = matches[0];
        let sha256 = a.sha256.clone().ok_or(Error::InvalidTarget)?;
        let shown = a.shown.ok_or(Error::InvalidTarget)?;
        let url = format!("{PAGES}/download/rust-v{version}/{name}");
        let head = self.fetch(true, &url, 0).await?;
        let bytes = head.length.filter(|n| *n > 0).ok_or(Error::InvalidTarget)?;
        if bytes > MAX_PACKAGE as u64 {
            return Err(Error::Limit);
        }
        if !agrees(shown, bytes) {
            return Err(Error::InvalidTarget);
        }
        Ok(Release {
            version,
            url,
            sha256,
            bytes,
            executable,
            archive: true,
        })
    }
}
struct PageAsset {
    name: String,
    sha256: Option<String>,
    /// The size as the page shows it, in bytes, to three significant figures.
    shown: Option<f64>,
}
static DIGEST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"sha256:([0-9a-f]{64})").unwrap());
static SHOWN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r">\s*([0-9]{1,4}(?:\.[0-9]{1,3})?) (B|Bytes|KB|MB|GB)\s*<").unwrap()
});
/// Each asset entry starts at its exact download link; its digest and shown
/// size are read only from that entry, never from a neighbour.
fn page_assets(page: &str, version: &str) -> Vec<PageAsset> {
    let marker = format!("href=\"/openai/codex/releases/download/rust-v{version}/");
    page.split(marker.as_str())
        .skip(1)
        .filter_map(|entry| {
            let name = entry.split('"').next()?;
            let safe = !name.is_empty()
                && name.len() <= 200
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c));
            safe.then(|| PageAsset {
                name: name.to_owned(),
                sha256: DIGEST.captures(entry).map(|c| c[1].to_owned()),
                shown: SHOWN.captures(entry).and_then(|c| {
                    let unit = match &c[2] {
                        "KB" => 1024f64,
                        "MB" => 1024f64 * 1024f64,
                        "GB" => 1024f64 * 1024f64 * 1024f64,
                        _ => 1f64,
                    };
                    c[1].parse::<f64>().ok().map(|n| n * unit)
                }),
            })
        })
        .collect()
}
/// GitHub rounds shown sizes to three significant figures (binary units).
fn agrees(shown: f64, bytes: u64) -> bool {
    let bytes = bytes as f64;
    (bytes - shown).abs() <= (shown * 0.01).max(1.0)
}
/// The supported packages for this platform, most preferred first, with the
/// executable's path inside each.
fn choose(version: &str, present: impl Fn(&str) -> bool) -> Result<(String, String)> {
    let triple = triple()?;
    let arch = if std::env::consts::ARCH == "aarch64" {
        "arm64"
    } else {
        "x64"
    };
    let names = [
        (format!("codex-package-{triple}.tar.gz"), "bin/codex".into()),
        (
            format!("codex-npm-linux-{arch}-{version}.tgz"),
            format!("package/vendor/{triple}/codex/codex"),
        ),
        (
            format!("codex-npm-{version}.tgz"),
            format!("package/vendor/{triple}/codex/codex"),
        ),
        (format!("codex-{triple}.tar.gz"), format!("codex-{triple}")),
    ];
    names
        .into_iter()
        .find(|(n, _)| present(n))
        .ok_or(Error::Unsupported)
}
fn trusted(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none_or(|p| p == 443)
        && matches!(
            url.host_str(),
            Some(
                "api.github.com"
                    | "github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
                    | "downloads.claude.ai"
            )
        )
}
pub(crate) fn valid_version(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.as_bytes()[0].is_ascii_digit()
        && !s.contains("..")
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c))
}
fn hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn triple() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok("x86_64-unknown-linux-musl"),
        ("linux", "aarch64") => Ok("aarch64-unknown-linux-musl"),
        _ => Err(Error::Unsupported),
    }
}
fn codex(bytes: &[u8], expected: Option<&str>) -> Result<Release> {
    let v: Value = serde_json::from_slice(bytes)?;
    let version = v["tag_name"]
        .as_str()
        .and_then(|s| s.strip_prefix("rust-v"))
        .filter(|s| valid_version(s))
        .ok_or(Error::InvalidTarget)?;
    if v["id"].as_u64().unwrap_or(0) == 0
        || v["draft"] != false
        || expected.is_some_and(|s| s != version)
        || (expected.is_none() && v["prerelease"] != false)
    {
        return Err(Error::InvalidTarget);
    }
    let assets = v["assets"].as_array().ok_or(Error::InvalidTarget)?;
    let (name, executable) = choose(version, |n| assets.iter().any(|a| a["name"] == n))?;
    let matches: Vec<_> = assets.iter().filter(|a| a["name"] == name).collect();
    if matches.len() != 1 {
        return Err(Error::InvalidTarget);
    }
    let a = matches[0];
    let id = a["id"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or(Error::InvalidTarget)?;
    if a["state"] != "uploaded" || assets.iter().filter(|a| a["id"] == id).count() != 1 {
        return Err(Error::InvalidTarget);
    }
    let url = format!("https://github.com/openai/codex/releases/download/rust-v{version}/{name}");
    if a["browser_download_url"] != url {
        return Err(Error::InvalidTarget);
    }
    let sha256 = a["digest"]
        .as_str()
        .and_then(|s| s.strip_prefix("sha256:"))
        .filter(|s| hash(s))
        .ok_or(Error::InvalidTarget)?
        .to_owned();
    let bytes = a["size"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= MAX_PACKAGE as u64)
        .ok_or(Error::Limit)?;
    Ok(Release {
        version: version.into(),
        url,
        sha256,
        bytes,
        executable,
        archive: true,
    })
}
#[async_trait::async_trait]
impl Source for Official {
    async fn resolve(&self, tool: Tool, version: Option<&str>) -> Result<Release> {
        if version.is_some_and(|s| !valid_version(s)) {
            return Err(Error::InvalidTarget);
        }
        if tool == Tool::Codex {
            let pages = match self.codex_pages(version).await {
                Ok(release) => return Ok(release),
                Err(e) => e,
            };
            let url = version.map_or_else(
                || format!("{CODEX}/latest"),
                |v| format!("{CODEX}/tags/rust-v{v}"),
            );
            let api = match self.read(&url, MAX_METADATA).await {
                Ok(bytes) => codex(&bytes, version),
                Err(e) => Err(e),
            };
            return api.map_err(|api| later(pages, api));
        }
        triple()?;
        let version = match version {
            Some(v) => v.to_owned(),
            None => String::from_utf8(self.read(&format!("{CLAUDE}/latest"), 128).await?)
                .map_err(|_| Error::InvalidTarget)?
                .trim()
                .to_owned(),
        };
        if !valid_version(&version) {
            return Err(Error::InvalidTarget);
        }
        let bytes = self
            .read(&format!("{CLAUDE}/{version}/manifest.json"), 65536)
            .await?;
        let manifest: Value = serde_json::from_slice(&bytes)?;
        match self
            .read(&format!("{CLAUDE}/{version}/manifest.json.sig"), 16384)
            .await
        {
            Ok(sig) => super::signature::verify(&bytes, &sig)?,
            Err(Error::NotFound) if manifest["manifestSignatureEnforcement"].is_null() => {}
            Err(e) => return Err(e),
        }
        if manifest["version"] != version {
            return Err(Error::InvalidTarget);
        }
        let platform = if std::env::consts::ARCH == "aarch64" {
            "linux-arm64"
        } else {
            "linux-x64"
        };
        let a = &manifest["platforms"][platform];
        let sha256 = a["checksum"]
            .as_str()
            .filter(|s| hash(s))
            .ok_or(Error::InvalidTarget)?
            .to_owned();
        let size = a["size"]
            .as_u64()
            .filter(|n| *n > 0 && *n <= MAX_PACKAGE as u64)
            .ok_or(Error::Limit)?;
        if !a["binary"].is_null() && a["binary"] != "claude" {
            return Err(Error::InvalidTarget);
        }
        Ok(Release {
            url: format!("{CLAUDE}/{version}/{platform}/claude"),
            version,
            sha256,
            bytes: size,
            executable: "claude".into(),
            archive: false,
        })
    }
    async fn download(&self, release: &Release) -> Result<Vec<u8>> {
        self.read(&release.url, release.bytes.min(MAX_PACKAGE as u64) as usize)
            .await
    }
}

/// When both Codex sources fail, a rate limit on either is the reason shown;
/// otherwise the release pages' own refusal is.
fn later(pages: Error, api: Error) -> Error {
    match (pages, api) {
        (Error::RateLimited { until: a }, Error::RateLimited { until: b }) => {
            Error::RateLimited { until: a.max(b) }
        }
        (e @ Error::RateLimited { .. }, _) | (_, e @ Error::RateLimited { .. }) => e,
        (pages, _) => pages,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::HashMap,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        },
    };
    #[test]
    fn official_codex_metadata_binds_exact_asset_size_digest_and_version() {
        let name = format!("codex-package-{}.tar.gz", triple().unwrap());
        let mut release = serde_json::json!({"id":7,"tag_name":"rust-v1.2.3","draft":false,"prerelease":false,
            "assets":[{"id":8,"name":name,"state":"uploaded","size":100,"digest":format!("sha256:{}", "a".repeat(64)),
                "browser_download_url":format!("https://github.com/openai/codex/releases/download/rust-v1.2.3/{name}")} ]});
        let parse = |v: &Value, expected| codex(&serde_json::to_vec(v).unwrap(), expected);
        let chosen = parse(&release, Some("1.2.3")).unwrap();
        assert_eq!(chosen.executable, "bin/codex");
        assert!(parse(&release, Some("1.2.4")).is_err());
        release["assets"][0]["digest"] = Value::Null;
        assert!(parse(&release, None).is_err());
        release["assets"][0]["digest"] = Value::String(format!("sha256:{}", "a".repeat(64)));
        release["assets"][0]["browser_download_url"] =
            Value::String("https://example.invalid/package".into());
        assert!(parse(&release, None).is_err());
        assert!(super::super::signature::verify(b"{}", b"invalid signature").is_err());
    }

    /// A fake release source over HTTP: exact routes, every request recorded.
    #[derive(Default)]
    struct Fake {
        routes: Mutex<HashMap<(bool, String), Route>>,
        seen: Mutex<Vec<String>>,
        offline: AtomicBool,
    }
    #[derive(Clone, Default)]
    struct Route {
        status: u16,
        to: Option<String>,
        length: Option<u64>,
        retry_after: Option<String>,
        remaining: Option<String>,
        reset: Option<String>,
        body: Vec<u8>,
    }
    fn ok(body: impl Into<Vec<u8>>) -> Route {
        Route {
            status: 200,
            body: body.into(),
            ..Default::default()
        }
    }
    impl Fake {
        fn route(&self, head: bool, url: &str, route: Route) {
            self.routes
                .lock()
                .unwrap()
                .insert((head, url.into()), route);
        }
        fn hosts(&self) -> Vec<String> {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .map(|u| {
                    reqwest::Url::parse(u)
                        .unwrap()
                        .host_str()
                        .unwrap()
                        .to_owned()
                })
                .collect()
        }
    }
    #[async_trait::async_trait]
    impl Http for Arc<Fake> {
        async fn send(&self, head: bool, url: reqwest::Url, max: usize) -> Result<Reply> {
            self.seen.lock().unwrap().push(url.to_string());
            if self.offline.load(Ordering::SeqCst) {
                return Err(Error::Network);
            }
            let route = self
                .routes
                .lock()
                .unwrap()
                .get(&(head, url.to_string()))
                .cloned()
                .unwrap_or(Route {
                    status: 404,
                    ..Default::default()
                });
            if route.status == 200 && !head && route.body.len() > max {
                return Err(Error::Limit);
            }
            Ok(Reply {
                status: route.status,
                url: route.to.map_or(url, |u| reqwest::Url::parse(&u).unwrap()),
                length: route.length.or((!head).then_some(route.body.len() as u64)),
                retry_after: route.retry_after,
                remaining: route.remaining,
                reset: route.reset,
                body: if head { Vec::new() } else { route.body },
            })
        }
    }
    /// GitHub's expanded asset list, reduced to the markup the parser reads.
    fn page(version: &str, assets: &[(&str, &str, &str)]) -> String {
        let mut html = String::from("<ul>");
        for (name, digest, shown) in assets {
            html += &format!(
                r#"<li class="Box-row"><a href="/openai/codex/releases/download/rust-v{version}/{name}" rel="nofollow"><span class="text-bold">{name}</span></a>
<span class="Truncate-text">sha256:{digest}</span><clipboard-copy value="sha256:{digest}"></clipboard-copy>
<span class="color-fg-muted text-right">{shown}</span><span><relative-time datetime="2026-10-15T21:30:13Z"></relative-time></span></li>"#
            );
        }
        html + r#"<li class="Box-row"><a href="/openai/codex/archive/refs/tags/rust-v1.2.3.tar.gz">Source code</a></li></ul>"#
    }
    fn package() -> Vec<u8> {
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        {
            let mut tar = tar::Builder::new(&mut gzip);
            let mut h = tar::Header::new_gnu();
            h.set_size(7);
            h.set_mode(0o755);
            h.set_cksum();
            tar.append_data(&mut h, "bin/codex", &b"fixture"[..])
                .unwrap();
            tar.finish().unwrap();
        }
        gzip.finish().unwrap()
    }
    const API_LIMIT: &str = r#"{"message":"API rate limit exceeded for 192.0.2.1."}"#;
    /// Release pages that work, plus an exhausted anonymous API allowance.
    fn codex_host(bytes: &[u8]) -> (Arc<Fake>, String) {
        let fake = Arc::new(Fake::default());
        let name = format!("codex-package-{}.tar.gz", triple().unwrap());
        let download = format!("{PAGES}/download/rust-v1.2.3/{name}");
        fake.route(
            true,
            &format!("{PAGES}/latest"),
            Route {
                status: 200,
                to: Some(format!("{PAGES}/tag/rust-v1.2.3")),
                ..Default::default()
            },
        );
        let sigstore = format!("{name}.sigstore");
        fake.route(
            false,
            &format!("{PAGES}/expanded_assets/rust-v1.2.3"),
            ok(page(
                "1.2.3",
                &[
                    (sigstore.as_str(), &"b".repeat(64), "8.29 KB"),
                    (name.as_str(), &digest(bytes), &format!("{} B", bytes.len())),
                ],
            )),
        );
        fake.route(
            true,
            &download,
            Route {
                status: 200,
                to: Some("https://release-assets.githubusercontent.com/github-production-release-asset/1/2".into()),
                length: Some(bytes.len() as u64),
                ..Default::default()
            },
        );
        fake.route(false, &download, ok(bytes.to_vec()));
        for url in [
            format!("{CODEX}/latest"),
            format!("{CODEX}/tags/rust-v1.2.3"),
        ] {
            fake.route(
                false,
                &url,
                Route {
                    status: 403,
                    remaining: Some("0".into()),
                    reset: Some((now() + 900).to_string()),
                    body: API_LIMIT.into(),
                    ..Default::default()
                },
            );
        }
        (fake, download)
    }
    #[tokio::test]
    async fn codex_resolves_from_release_pages_while_the_api_is_rate_limited() {
        let bytes = package();
        let (fake, download) = codex_host(&bytes);
        let source = Official::with(fake.clone());
        for version in [None, Some("1.2.3")] {
            let release = source.resolve(Tool::Codex, version).await.unwrap();
            assert_eq!(release.version, "1.2.3");
            assert_eq!(release.url, download);
            assert_eq!(release.sha256, digest(&bytes));
            assert_eq!(release.bytes, bytes.len() as u64);
            assert_eq!(release.executable, "bin/codex");
        }
        let release = source.resolve(Tool::Codex, None).await.unwrap();
        let root = std::env::temp_dir().join(format!("memory-cli-source-{}", Uuid::new_v4()));
        super::super::package::private_dir(&root).unwrap();
        let fetched = source.download(&release).await.unwrap();
        super::super::package::Package::stage(&root, release.clone(), fetched)
            .unwrap()
            .verify()
            .unwrap();
        // The anonymous REST allowance is never spent when the pages work.
        assert!(fake.hosts().iter().all(|h| h != "api.github.com"));
        // A tampered asset of the same size is refused before it is staged.
        let mut tampered = bytes.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        fake.route(false, &download, ok(tampered));
        let fetched = source.download(&release).await.unwrap();
        assert!(matches!(
            super::super::package::Package::stage(&root.join("tampered"), release.clone(), fetched),
            Err(Error::Integrity)
        ));
        // A download whose exact size disagrees with the page is refused, and
        // the rate-limited fallback is reported as the rate limit it is.
        let head = fake.routes.lock().unwrap()[&(true, download.clone())].clone();
        fake.route(
            true,
            &download,
            Route {
                length: Some(bytes.len() as u64 * 2),
                ..head
            },
        );
        let refused = source.resolve(Tool::Codex, None).await.unwrap_err();
        assert!(
            matches!(refused, Error::RateLimited { until: Some(_) }),
            "{refused}"
        );
        assert!(refused.to_string().contains("rate limited until"));
        super::super::fixtures::remove_fixture_tree(&root);
    }
    #[tokio::test]
    async fn api_fallback_keeps_exact_release_checks() {
        let bytes = package();
        let (fake, download) = codex_host(&bytes);
        // Release pages changed their markup: the REST API is the fallback.
        fake.route(
            false,
            &format!("{PAGES}/expanded_assets/rust-v1.2.3"),
            ok("<ul></ul>"),
        );
        let name = download.rsplit('/').next().unwrap();
        let release = serde_json::json!({"id":7,"tag_name":"rust-v1.2.3","draft":false,"prerelease":false,
            "assets":[{"id":8,"name":name,"state":"uploaded","size":bytes.len(),"digest":format!("sha256:{}", digest(&bytes)),
                "browser_download_url":download}]});
        fake.route(
            false,
            &format!("{CODEX}/latest"),
            ok(serde_json::to_vec(&release).unwrap()),
        );
        let chosen = Official::with(fake.clone())
            .resolve(Tool::Codex, None)
            .await
            .unwrap();
        assert_eq!(
            (chosen.sha256, chosen.bytes),
            (digest(&bytes), bytes.len() as u64)
        );
    }
    #[tokio::test]
    async fn rate_limits_are_not_outages_and_no_network_is() {
        let (fake, _) = codex_host(&package());
        fake.route(
            false,
            &format!("{PAGES}/expanded_assets/rust-v1.2.3"),
            Route {
                status: 429,
                retry_after: Some("120".into()),
                ..Default::default()
            },
        );
        let source = Official::with(fake.clone());
        // The later of the two stated resets is the one to wait for.
        let Err(Error::RateLimited { until: Some(until) }) =
            source.resolve(Tool::Codex, None).await
        else {
            panic!("a rate limit must be reported as one");
        };
        assert!((now() + 880..=now() + 900).contains(&until));
        fake.offline.store(true, Ordering::SeqCst);
        let offline = source.resolve(Tool::Codex, None).await.unwrap_err();
        assert!(matches!(offline, Error::Network));
        assert!(offline.to_string().contains("could not be reached"));

        let reply =
            |status, retry_after: Option<&str>, remaining: Option<&str>, body: &str| Reply {
                status,
                url: reqwest::Url::parse("https://github.com/").unwrap(),
                length: None,
                retry_after: retry_after.map(Into::into),
                remaining: remaining.map(Into::into),
                reset: Some("1792120000".into()),
                body: body.into(),
            };
        let at = 1_792_116_000;
        let limited = |r: &Reply| match classify(r, at) {
            Err(Error::RateLimited { until }) => Some(until),
            _ => None,
        };
        assert_eq!(
            limited(&reply(429, None, None, "")),
            Some(Some(1_792_120_000))
        );
        assert_eq!(
            limited(&reply(403, None, Some("0"), "")),
            Some(Some(1_792_120_000))
        );
        assert_eq!(
            limited(&reply(403, Some("30"), None, "")),
            Some(Some(at + 30))
        );
        assert_eq!(
            limited(&reply(403, None, None, API_LIMIT)),
            Some(Some(1_792_120_000))
        );
        assert!(matches!(
            classify(&reply(403, None, Some("12"), "Forbidden"), at),
            Err(Error::Network)
        ));
        assert!(matches!(
            classify(&reply(503, None, None, ""), at),
            Err(Error::Network)
        ));
        assert!(matches!(
            classify(&reply(404, None, None, ""), at),
            Err(Error::NotFound)
        ));
        let mut far = reply(429, None, None, "");
        far.reset = Some("99999999999".into());
        assert_eq!(limited(&far), Some(None));
    }
    #[tokio::test]
    async fn claude_never_uses_github_and_reports_its_rate_limit() {
        let manifest = include_bytes!("fixtures/current-manifest.json");
        let signature = include_bytes!("fixtures/current-manifest.json.sig");
        let fake = Arc::new(Fake::default());
        fake.route(false, &format!("{CLAUDE}/latest"), ok("2.1.288\n"));
        fake.route(
            false,
            &format!("{CLAUDE}/2.1.288/manifest.json"),
            ok(&manifest[..]),
        );
        fake.route(
            false,
            &format!("{CLAUDE}/2.1.288/manifest.json.sig"),
            ok(&signature[..]),
        );
        let source = Official::with(fake.clone());
        let release = source.resolve(Tool::Claude, None).await.unwrap();
        assert_eq!(release.version, "2.1.288");
        assert!(fake.hosts().iter().all(|h| h == "downloads.claude.ai"));
        fake.route(
            false,
            &format!("{CLAUDE}/latest"),
            Route {
                status: 429,
                retry_after: Some("60".into()),
                ..Default::default()
            },
        );
        assert!(matches!(
            source.resolve(Tool::Claude, None).await,
            Err(Error::RateLimited { until: Some(_) })
        ));
    }
}
