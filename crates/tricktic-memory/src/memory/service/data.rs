//! EX-63: the Your data routes (`/api/memory/v1/data/...`), in the shapes
//! `apps/settings/src/memory/data-controls` reads, and the worker's pass over
//! backups and data jobs. The catalog has already required the owner's
//! `memory.export` or `memory.erase` for each route.
use super::backups::{failure, if_match, limit, reply};
use super::*;
use crate::memory::{
    runtime_authority::RuntimeAuthority,
    safety::{
        self,
        backups::Backups,
        data::{Data, Execute, Selection},
    },
};
use base64::Engine;
use std::sync::Arc;

/// The adapter streams a download in pieces of this size.
const CHUNK: i64 = 64 * 1024;
/// The site takes the whole file; the screen refuses more than this.
const WHOLE: i64 = 256 * 1024 * 1024;

/// Job receipts contain identifiers, counts and status, never erased content.
/// Reauthorize only their watermark after an accepted erase may have advanced it.
/// Every other policy/scope field remains pinned to the original admission.
pub(super) async fn receipt_fence(
    a: &Authority,
    scope: &Scope,
    original: &Fence,
) -> Result<Fence, Failure> {
    a.store
        .receipt_fence(scope, original)
        .await
        .map_err(super::failure)
}

pub(super) fn content_free_receipt(method: &str, path: &str) -> bool {
    (method == "POST" && path == "/api/memory/v1/data/erasures")
        || (method == "GET"
            && (path == "/api/memory/v1/data/jobs"
                || path
                    .strip_prefix("/api/memory/v1/data/jobs/")
                    .is_some_and(|id| id.parse::<Uuid>().is_ok())))
}

pub(super) async fn dispatch(a: &Authority, r: Dispatch) -> Result<DispatchReply, Failure> {
    let rest = r
        .path
        .strip_prefix("/api/memory/v1/data/")
        .ok_or_else(Failure::invalid)?;
    let data = Data::new(a.store.clone(), a.pool.clone());
    let (s, f) = (&r.scope, &r.fence);
    let parts: Vec<&str> = rest.split('/').collect();
    let id = |v: &str| {
        v.parse::<Uuid>()
            .map_err(|_| Failure::new(StatusCode::NOT_FOUND, "not_found"))
    };
    let (status, body) = match (r.method.as_str(), parts.as_slice()) {
        ("POST", ["previews"]) => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Input {
                operation: String,
                selector: Selection,
            }
            let input: Input =
                serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?;
            (
                200,
                data.preview(s, f, &input.operation, input.selector).await,
            )
        }
        ("POST", [kind @ ("exports" | "erasures")]) => {
            let operation = if *kind == "exports" {
                "export"
            } else {
                "erase"
            };
            let input: Execute =
                serde_json::from_value(r.body.clone()).map_err(|_| Failure::invalid())?;
            match data
                .start(
                    s,
                    f,
                    operation,
                    input,
                    if_match(&r)?,
                    r.idempotency_key.as_deref(),
                )
                .await
            {
                Ok((created, job)) => (if created { 202 } else { 200 }, Ok(job)),
                Err(e) => (0, Err(e)),
            }
        }
        ("GET", ["jobs"]) => (200, data.jobs(s, limit(&r)?).await),
        ("GET", ["jobs", job]) => (200, data.job(s, id(job)?).await),
        ("POST", ["jobs", job, "retry"]) => {
            let expected = r.body["expected_revision"]
                .as_i64()
                .or(if_match(&r)?)
                .ok_or_else(Failure::invalid)?;
            (200, data.retry(s, id(job)?, expected).await)
        }
        ("POST", ["exports", job, "download"]) => {
            (200, data.download_handle(s, id(job)?, if_match(&r)?).await)
        }
        ("GET", ["downloads", handle]) => {
            // The adapter contract streams base64 pieces with a cursor.
            let offset = match r.stream_cursor.as_deref() {
                None => 0,
                Some(c) => c.parse::<i64>().map_err(|_| Failure::invalid())?,
            };
            let (bytes, next) = data
                .download(s, handle, offset, CHUNK)
                .await
                .map_err(failure)?;
            let mut out = reply(&r, 200, Value::Null);
            out.download = Some(DownloadChunk {
                data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                next_cursor: next.map(|n| n.to_string()),
            });
            return Ok(out);
        }
        _ => return Err(Failure::invalid()),
    };
    Ok(reply(&r, status, body.map_err(failure)?))
}

/// The whole export for a browser that asked with its session: the same
/// catalog, grant and policy checks as every route, then the bytes.
pub(super) async fn download(
    a: &Authority,
    scope: Scope,
    fence: Fence,
    path: &str,
) -> Result<Response, Failure> {
    let route = catalog::registry()
        .iter()
        .find(|r| r.method == "GET" && r.path == "/data/downloads/{handle}")
        .ok_or_else(Failure::invalid)?;
    let source = route.actual_source(path).ok_or_else(Failure::invalid)?;
    if catalog::withdrawn(route) {
        return Err(Failure::unsupported());
    }
    catalog::authorize(route, &scope, &Value::Null, Some(&fence))?;
    a.recheck(&scope, &fence).await?;
    let handle = source.rsplit('/').next().unwrap_or_default();
    let (bytes, _) = Data::new(a.store.clone(), a.pool.clone())
        .download(&scope, handle, 0, WHOLE)
        .await
        .map_err(failure)?;
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CONTENT_DISPOSITION, "attachment"),
        ],
        bytes,
    )
        .into_response())
}
/// Whether a site request is the export download, answered with bytes.
pub(super) fn is_download(method: &Method, path: &str) -> bool {
    method == Method::GET && path.starts_with("/data/downloads/")
}

impl Authority {
    /// Builder for a process that read its data-safety configuration.
    pub fn with_safety(mut self, settings: safety::Settings) -> Self {
        self.safety = Some(Arc::new(settings));
        self
    }
}

/// One worker pass over data safety: backups first (schedule, run, prove),
/// then one export or erase. Every failure is recorded on its row.
pub(in crate::memory) async fn safety_due(
    context: &RuntimeAuthority,
    settings: Arc<safety::Settings>,
) -> bool {
    let backups = Backups::new(context.pool().clone(), settings)
        .tick()
        .await
        .unwrap_or(false);
    let jobs = run_job(&Authority::with_context(context.clone()))
        .await
        .unwrap_or(false);
    backups || jobs
}

async fn run_job(a: &Authority) -> safety::Result<bool> {
    let data = Data::new(a.store.clone(), a.pool.clone());
    data.sweep().await?;
    let Some((job, grant, operation, attempt)) = data.claim().await? else {
        return Ok(false);
    };
    if attempt > 3 {
        data.finish(job, "failed", Some("interrupted")).await?;
        return Ok(true);
    }
    let capability = if operation == "erase" {
        "memory.erase"
    } else {
        "memory.export"
    };
    // The grant is read again before every step: a revoked grant, a changed
    // policy or a newer deletion stops the job where it is.
    let principal = || async {
        let (scope, fence) = a.grant_principal(grant).await.ok()?;
        (scope.actor_kind == ActorKind::Owner
            && !scope.read_only
            && scope.capabilities.iter().any(|c| c == capability))
        .then_some((scope, fence))
    };
    let Some((scope, fence)) = principal().await else {
        data.finish(job, "failed", Some("grant_revoked")).await?;
        return Ok(true);
    };
    if operation == "export" {
        match data.export(&scope, &fence, job).await {
            Ok(()) => data.finish(job, "completed", None).await?,
            Err(safety::Error::Invalid(code)) => data.finish(job, "failed", Some(code)).await?,
            Err(_) => data.finish(job, "failed", Some("export_failed")).await?,
        }
        return Ok(true);
    }
    let mut fenced = false;
    loop {
        let Some((scope, fence)) = principal().await else {
            data.finish(
                job,
                if fenced { "partial" } else { "failed" },
                Some("grant_revoked"),
            )
            .await?;
            return Ok(true);
        };
        match data.fence_chunk(&scope, &fence, job).await {
            Ok(true) => fenced = true,
            Ok(false) => break,
            Err(_) => {
                data.finish(
                    job,
                    if fenced { "partial" } else { "failed" },
                    Some("fence_failed"),
                )
                .await?;
                return Ok(true);
            }
        }
    }
    let Some((scope, fence)) = principal().await else {
        data.finish(job, "partial", Some("grant_revoked")).await?;
        return Ok(true);
    };
    match data.clean(&scope, &fence, job, a.context.selection()).await {
        Ok(None) => data.finish(job, "completed", None).await?,
        Ok(Some(stage)) => data.finish(job, "partial", Some(stage)).await?,
        Err(_) => data.finish(job, "partial", Some("cleanup_state")).await?,
    }
    Ok(true)
}
