//! The settings site: the static files built from `apps/settings`, compiled into
//! this binary by `build.rs`. Serving them reads no file, runs no Node and needs
//! no ADE or Metrix checkout. This module only hands out the files; the
//! settings listener (`settings.rs`) serves them beside sign-in and the
//! settings API.
use axum::{
    body::Body,
    http::{header, HeaderName, HeaderValue, Method, StatusCode, Uri},
    response::Response,
};
use std::sync::LazyLock;

include!(concat!(env!("OUT_DIR"), "/settings_site_files.rs"));

/// Vite names everything under `assets/` after its content, so it never changes.
const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const REVALIDATE: &str = "no-cache";

/// One policy for the site, shared with the browser test (`apps/settings/security-headers.json`).
static HEADERS: LazyLock<Vec<(HeaderName, HeaderValue)>> = LazyLock::new(|| {
    let parsed: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(SECURITY_HEADERS).expect("security-headers.json is an object");
    parsed
        .iter()
        .map(|(name, value)| {
            (
                HeaderName::from_bytes(name.as_bytes()).expect("security header name"),
                HeaderValue::from_str(value.as_str().expect("security header value is text"))
                    .expect("security header value"),
            )
        })
        .collect()
});

pub struct Asset {
    pub bytes: &'static [u8],
    pub content_type: &'static str,
    pub cache_control: &'static str,
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, extension)| extension) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("json") => "application/json",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// The embedded file for a request path. Only exact names from the built site
/// match, so there is nothing to traverse.
pub fn asset(path: &str) -> Option<Asset> {
    let name = match path.strip_prefix('/')? {
        "" => "index.html",
        name => name,
    };
    let (name, bytes) = FILES.iter().find(|(candidate, _)| *candidate == name)?;
    Some(Asset {
        bytes,
        content_type: content_type(name),
        cache_control: if name.starts_with("assets/") {
            IMMUTABLE
        } else {
            REVALIDATE
        },
    })
}

fn respond(
    status: StatusCode,
    content_type: &'static str,
    cache: &'static str,
    body: Body,
) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    secure(&mut response);
    response
}

/// EX-38: the content policy for the pages shown inside the ADE's Memory
/// window: the site's own policy with these page origins, and nobody else,
/// allowed to frame it. `None` when no origin is given.
pub(super) fn framed_by(origins: &[&str]) -> Option<HeaderValue> {
    if origins.is_empty() {
        return None;
    }
    let policy = HEADERS
        .iter()
        .find(|(name, _)| name == header::CONTENT_SECURITY_POLICY)
        .and_then(|(_, value)| value.to_str().ok())?;
    let closed = "frame-ancestors 'none'";
    if !policy.contains(closed) {
        return None;
    }
    HeaderValue::from_str(
        &policy.replace(closed, &format!("frame-ancestors {}", origins.join(" "))),
    )
    .ok()
}

/// Puts the site's policy on an answer; the settings listener uses it for
/// its API answers too.
pub(super) fn secure(response: &mut Response) {
    for (name, value) in HEADERS.iter() {
        response.headers_mut().insert(name.clone(), value.clone());
    }
}

/// The site's files and nothing else: pages live after `#/` in the address, so
/// there is no per-page rule, and every other path or method is refused.
pub(super) async fn serve(method: Method, uri: Uri) -> Response {
    let plain = "text/plain; charset=utf-8";
    if method != Method::GET && method != Method::HEAD {
        let mut response = respond(
            StatusCode::METHOD_NOT_ALLOWED,
            plain,
            "no-store",
            Body::empty(),
        );
        response
            .headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return response;
    }
    match asset(uri.path()) {
        Some(found) => {
            let length = found.bytes.len();
            let body = if method == Method::HEAD {
                Body::empty()
            } else {
                Body::from(found.bytes)
            };
            let mut response = respond(
                StatusCode::OK,
                found.content_type,
                found.cache_control,
                body,
            );
            response
                .headers_mut()
                .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
            response
        }
        None => respond(
            StatusCode::NOT_FOUND,
            plain,
            "no-store",
            Body::from("Not found"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::to_bytes, http::Request, Router};
    use tower::ServiceExt;

    fn router() -> Router {
        Router::new().fallback(serve)
    }

    async fn request(method: &str, path: &str) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let response = router()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 8 << 20).await.unwrap().to_vec();
        (parts.status, parts.headers, bytes)
    }

    fn text(headers: &axum::http::HeaderMap, name: &str) -> String {
        headers
            .get(name)
            .map(|value| value.to_str().unwrap().to_owned())
            .unwrap_or_default()
    }

    /// `./assets/...` addresses in the built page.
    fn referenced(index: &str) -> Vec<String> {
        index
            .split(['"', '\''])
            .filter_map(|part| part.strip_prefix("./"))
            .filter(|part| !part.is_empty())
            .map(|part| format!("/{part}"))
            .collect()
    }

    #[tokio::test]
    async fn serves_the_built_page_and_everything_it_loads() {
        let (status, headers, body) = request("GET", "/").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(text(&headers, "content-type"), "text/html; charset=utf-8");
        assert_eq!(text(&headers, "cache-control"), "no-cache");
        let index = String::from_utf8(body).unwrap();
        assert!(
            index.contains("<div id=\"root\"></div>") && index.contains("<title>Memory</title>")
        );
        assert_eq!(request("GET", "/index.html").await.2, index.as_bytes());

        let loaded = referenced(&index);
        assert!(
            loaded.iter().any(|path| path.ends_with(".js"))
                && loaded.iter().any(|path| path.ends_with(".css"))
        );
        for path in loaded {
            let (status, headers, body) = request("GET", &path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert!(!body.is_empty(), "{path}");
            assert_eq!(
                text(&headers, "content-length"),
                body.len().to_string(),
                "{path}"
            );
            if path.starts_with("/assets/") {
                assert_eq!(text(&headers, "cache-control"), IMMUTABLE, "{path}");
            }
            let expected = match path.rsplit_once('.').unwrap().1 {
                "js" => "text/javascript; charset=utf-8",
                "css" => "text/css; charset=utf-8",
                "svg" => "image/svg+xml",
                "png" => "image/png",
                other => panic!("unexpected file type {other}"),
            };
            assert_eq!(text(&headers, "content-type"), expected, "{path}");
        }
    }

    #[tokio::test]
    async fn sends_a_strict_policy_on_every_answer() {
        for path in ["/", "/missing", "/assets/missing.js"] {
            let (_, headers, _) = request("GET", path).await;
            let policy = text(&headers, "content-security-policy");
            assert!(
                policy.starts_with("default-src 'none'; script-src 'self'; style-src 'self';"),
                "{path}: {policy}"
            );
            assert!(
                !policy.contains("unsafe")
                    && !policy.contains('*')
                    && policy.contains("frame-ancestors 'none'")
            );
            assert_eq!(text(&headers, "x-content-type-options"), "nosniff");
            assert_eq!(text(&headers, "referrer-policy"), "no-referrer");
        }
        // The policy forbids inline scripts and styles, so the built page must have none.
        let index = String::from_utf8(request("GET", "/").await.2).unwrap();
        assert!(
            !index.contains("<style")
                && !index.contains(" style=")
                && !index.contains("http://")
                && !index.contains("https://")
        );
        for script in index.split("<script").skip(1) {
            assert!(
                script.split('>').next().unwrap().contains("src="),
                "inline script in the built page"
            );
        }
    }

    #[tokio::test]
    async fn serves_only_its_own_files() {
        for path in [
            "/missing",
            "/../Cargo.toml",
            "/assets/../index.html",
            "/assets/",
            "//index.html",
            "/%2e%2e/Cargo.toml",
            "/api/settings/v1/session",
            "/api/memory/v1/health",
        ] {
            let (status, _, body) = request("GET", path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
            assert_eq!(body, b"Not found", "{path}");
        }
        for method in ["POST", "PUT", "DELETE", "PATCH"] {
            let (status, headers, _) = request(method, "/").await;
            assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method}");
            assert_eq!(text(&headers, "allow"), "GET, HEAD");
        }
        let (status, headers, body) = request("HEAD", "/").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.is_empty() && text(&headers, "content-length") != "0");
    }

    #[test]
    fn embeds_a_small_site_without_source_maps() {
        assert!(
            FILES.windows(2).all(|pair| pair[0].0 < pair[1].0),
            "files are sorted and unique"
        );
        assert!(FILES.iter().all(|(name, _)| !name.ends_with(".map")
            && !name.starts_with('/')
            && !name.contains("..")));
        let total: usize = FILES.iter().map(|(_, bytes)| bytes.len()).sum();
        assert!(total < 2 << 20, "the embedded site is {total} bytes");
    }
}
