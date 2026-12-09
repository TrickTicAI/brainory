//! Pull one bounded chunk at a time. Dropping the body drops all upstream work.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::stream;
use store::Binding;

struct Download {
    bridge: Bridge,
    peer: SocketAddr,
    headers: HeaderMap,
    binding: Binding,
    request: Dispatch,
    next: Option<DispatchReply>,
    cursor: Option<String>,
    total: usize,
    done: bool,
    deadline: tokio::time::Instant,
}
#[allow(clippy::too_many_arguments)]
pub(super) fn response(
    bridge: Bridge,
    peer: SocketAddr,
    headers: HeaderMap,
    binding: Binding,
    request: Dispatch,
    reply: DispatchReply,
) -> Result<Response, Failure> {
    if reply.status != 200 || reply.download.is_none() || !reply.body.is_null() {
        return Err(Failure::upstream());
    }
    let id = request.request_id;
    let fence = request.fence.clone();
    let epoch = binding.scope.authority_epoch;
    let state = Download {
        bridge,
        peer,
        headers,
        binding,
        request,
        next: Some(reply),
        cursor: None,
        total: 0,
        done: false,
        deadline: tokio::time::Instant::now() + Duration::from_secs(900),
    };
    let stream = stream::try_unfold(state, |mut s| async move {
        if s.done {
            return Ok(None);
        }
        let timeout = s.bridge.timeout.min(
            s.deadline
                .saturating_duration_since(tokio::time::Instant::now()),
        );
        let result = tokio::time::timeout(timeout, chunk(&mut s)).await;
        match result {
            Ok(Ok(bytes)) => Ok(Some((Bytes::from(bytes), s))),
            _ => Err(std::io::Error::other("memory download unavailable")),
        }
    });
    let mut response = axum::body::Body::from_stream(stream).into_response();
    for (name, value) in [
        ("content-type", "application/octet-stream".to_owned()),
        (
            "content-disposition",
            "attachment; filename=memory-export.bin".to_owned(),
        ),
        ("x-memory-request-id", id.to_string()),
        ("x-memory-authority-epoch", epoch.to_string()),
        (
            "x-memory-policy-epochs",
            serde_json::to_string(&fence.policy_epochs).unwrap(),
        ),
        (
            "x-memory-permission-revision",
            fence.permission_revision.to_string(),
        ),
        (
            "x-memory-deletion-watermark",
            fence.deletion_watermark.to_string(),
        ),
    ] {
        response
            .headers_mut()
            .insert(name, value.parse().map_err(|_| Failure::upstream())?);
    }
    Ok(response)
}
async fn chunk(s: &mut Download) -> Result<Vec<u8>, Failure> {
    dispatch::recheck(&s.bridge, s.peer, &s.headers, &s.binding).await?;
    let credential = credentials::load(&s.bridge.credentials, s.binding.credential_id)?;
    let client = transport::client(s.bridge.timeout)?;
    let reply = match s.next.take() {
        Some(reply) => reply,
        None => {
            s.request.stream_cursor = s.cursor.clone();
            transport::dispatch(&client, &s.binding, &credential.0, &s.request).await?
        }
    };
    let current = transport::negotiate(&client, &s.binding, &credential.0).await?;
    dispatch::recheck(&s.bridge, s.peer, &s.headers, &s.binding).await?;
    if current.controls_version.as_deref() != Some(CONTROLS_VERSION)
        || current.fence != s.request.fence
        || reply.fence != current.fence
        || reply.status != 200
        || !reply.body.is_null()
        || !current
            .operations
            .iter()
            .any(|op| op == "GET /api/memory/v1/data/downloads/{handle}")
    {
        return Err(Failure::changed());
    }
    let chunk = reply.download.ok_or_else(Failure::upstream)?;
    if chunk.data_base64.len() > 87384
        || chunk.next_cursor.as_ref().is_some_and(|c| {
            c.len() > 256
                || c.is_empty()
                || !c.bytes().all(|b| b.is_ascii_graphic())
                || Some(c) == s.cursor.as_ref()
        })
    {
        return Err(Failure::upstream());
    }
    let bytes = STANDARD
        .decode(chunk.data_base64)
        .map_err(|_| Failure::upstream())?;
    if bytes.len() > 65536
        || (bytes.is_empty() && chunk.next_cursor.is_some())
        || s.total + bytes.len() > 256 * 1024 * 1024
    {
        return Err(Failure::upstream());
    }
    s.total += bytes.len();
    s.done = chunk.next_cursor.is_none();
    s.cursor = chunk.next_cursor;
    store::audit(
        &s.bridge.app.db,
        &s.binding,
        s.request.request_id,
        "GET /api/memory/v1/data/downloads/{handle}",
        if s.done { "completed" } else { "streaming" },
    )
    .await?;
    Ok(bytes)
}
