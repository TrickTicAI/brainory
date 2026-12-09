use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use memory_protocol::{memory::FacadeError, Uuid};

#[derive(Debug)]
pub(super) struct Failure {
    pub status: StatusCode,
    pub code: &'static str,
    pub request_id: Uuid,
}
impl Failure {
    pub fn new(status: StatusCode, code: &'static str) -> Self {
        Self {
            status,
            code,
            request_id: Uuid::new_v4(),
        }
    }
    pub fn unavailable() -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable")
    }
    pub fn denied() -> Self {
        Self::new(StatusCode::FORBIDDEN, "capability_denied")
    }
    pub fn invalid() -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_request")
    }
    pub fn unsupported() -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, "coverage_incomplete")
    }
    pub fn changed() -> Self {
        Self::new(StatusCode::CONFLICT, "policy_changed")
    }
    pub fn upstream() -> Self {
        Self::new(StatusCode::BAD_GATEWAY, "upstream_invalid_response")
    }
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(FacadeError {
                code: self.code.into(),
                message: crate::memory::errors::message(self.code).into(),
                request_id: self.request_id,
                retryable: self.status.is_server_error() || self.code == "rate_limited",
            }),
        )
            .into_response()
    }
}
