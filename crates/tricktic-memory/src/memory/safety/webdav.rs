//! The offsite copy on a Nextcloud WebDAV folder, ported from Metrix's backup
//! target: HTTPS only, a dedicated folder, an app password sent only as basic
//! authentication, never in an address, and no redirects followed.
use super::dump::Step;
use reqwest::{Method, StatusCode, Url};
use std::{path::Path, time::Duration};

pub(super) struct Target {
    collection: Url,
    username: String,
    password: String,
    client: reqwest::Client,
}
impl Drop for Target {
    fn drop(&mut self) {
        // Not a guarantee for every copy the client made, but this one goes.
        // SAFETY: zeroing the string's own initialised bytes keeps it valid UTF-8.
        unsafe { self.password.as_bytes_mut().fill(0) };
    }
}

/// The address rules the screen also applies (`apps/settings/src/memory/backups`).
pub(super) fn validate(base_url: &str, backup_path: &str, loopback_http: bool) -> Step<Url> {
    let url = Url::parse(base_url).map_err(|_| "offsite_url_invalid")?;
    let loopback = url
        .host_str()
        .is_some_and(|h| h == "127.0.0.1" || h == "localhost" || h == "[::1]");
    if !(url.scheme() == "https" || (loopback_http && loopback && url.scheme() == "http"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.host_str().is_none()
    {
        return Err("offsite_url_invalid");
    }
    let segments: Vec<&str> = backup_path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty()
        || segments.len() > 16
        || segments
            .iter()
            .any(|s| *s == "." || *s == ".." || s.len() > 128 || s.contains(['\\', '\0']))
    {
        return Err("offsite_path_invalid");
    }
    let mut collection = url;
    {
        let mut path = collection
            .path_segments_mut()
            .map_err(|_| "offsite_url_invalid")?;
        path.pop_if_empty();
        for segment in segments {
            path.push(segment);
        }
        path.push("");
    }
    Ok(collection)
}

impl Target {
    pub(super) fn new(
        base_url: &str,
        backup_path: &str,
        username: &str,
        password: String,
        loopback_http: bool,
    ) -> Step<Self> {
        let collection = validate(base_url, backup_path, loopback_http)?;
        if username.trim().is_empty() || password.is_empty() {
            return Err("credential_missing");
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(3600))
            .build()
            .map_err(|_| "offsite_unreachable")?;
        Ok(Self {
            collection,
            username: username.into(),
            password,
            client,
        })
    }
    fn request(&self, method: Method, url: Url) -> reqwest::RequestBuilder {
        self.client
            .request(method, url)
            .basic_auth(&self.username, Some(&self.password))
    }
    fn refusal(status: StatusCode) -> &'static str {
        match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => "offsite_credential_rejected",
            StatusCode::NOT_FOUND | StatusCode::CONFLICT => "offsite_path_missing",
            StatusCode::INSUFFICIENT_STORAGE => "offsite_full",
            _ => "offsite_unreachable",
        }
    }
    /// The folder answers and the credential is accepted.
    pub(super) async fn check(&self) -> Step<()> {
        let response = self
            .request(
                Method::from_bytes(b"PROPFIND").expect("method"),
                self.collection.clone(),
            )
            .header("Depth", "0")
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|_| "offsite_unreachable")?;
        match response.status().as_u16() {
            200 | 207 => Ok(()),
            _ => Err(Self::refusal(response.status())),
        }
    }
    /// Creates the folder chain when missing; an existing folder is fine.
    async fn ensure(&self) -> Step<()> {
        if self.check().await.is_ok() {
            return Ok(());
        }
        let segments: Vec<String> = self
            .collection
            .path_segments()
            .map(|s| s.filter(|p| !p.is_empty()).map(str::to_owned).collect())
            .unwrap_or_default();
        let mut url = self.collection.clone();
        url.set_path("/");
        for segment in segments {
            url.path_segments_mut()
                .map_err(|_| "offsite_url_invalid")?
                .pop_if_empty()
                .push(&segment)
                .push("");
            let response = self
                .request(Method::from_bytes(b"MKCOL").expect("method"), url.clone())
                .send()
                .await
                .map_err(|_| "offsite_unreachable")?;
            if !(response.status().is_success()
                || response.status() == StatusCode::METHOD_NOT_ALLOWED)
            {
                // Parent folders above the user's own root refuse MKCOL;
                // only the last one has to be creatable.
                continue;
            }
        }
        self.check().await
    }
    fn file(&self, name: &str) -> Step<Url> {
        let mut url = self.collection.clone();
        url.path_segments_mut()
            .map_err(|_| "offsite_url_invalid")?
            .pop_if_empty()
            .push(name);
        Ok(url)
    }
    /// Uploads a file under a temporary name, then moves it into place, so a
    /// partial upload never carries the archive's name.
    pub(super) async fn upload(&self, path: &Path, name: &str) -> Step<()> {
        self.ensure().await?;
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|_| "archive_unavailable")?;
        let length = file
            .metadata()
            .await
            .map_err(|_| "archive_unavailable")?
            .len();
        let partial = format!("{name}.partial");
        let response = self
            .request(Method::PUT, self.file(&partial)?)
            .header(reqwest::header::CONTENT_LENGTH, length)
            .body(reqwest::Body::from(file))
            .send()
            .await
            .map_err(|_| "offsite_unreachable")?;
        if !response.status().is_success() {
            return Err(Self::refusal(response.status()));
        }
        let response = self
            .request(
                Method::from_bytes(b"MOVE").expect("method"),
                self.file(&partial)?,
            )
            .header("Destination", self.file(name)?.as_str())
            .header("Overwrite", "T")
            .send()
            .await
            .map_err(|_| "offsite_unreachable")?;
        if !response.status().is_success() {
            return Err(Self::refusal(response.status()));
        }
        Ok(())
    }
    pub(super) async fn delete(&self, name: &str) -> Step<()> {
        let response = self
            .request(Method::DELETE, self.file(name)?)
            .send()
            .await
            .map_err(|_| "offsite_unreachable")?;
        if response.status().is_success() || response.status() == StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(Self::refusal(response.status()))
        }
    }
}
