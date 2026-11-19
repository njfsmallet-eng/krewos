//! Consistent JSON error bodies for `/api/*` ingress routes.

use axum::Json;
use axum::async_trait;
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path, Query};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::middleware::map_response;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::store::StoreError;

/// Default max request body size for `/api/*` (production).
pub const DEFAULT_API_BODY_LIMIT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct ApiErrorBody {
    pub error: String,
    pub detail: String,
}

pub fn internal_api_error(detail: impl Into<String>) -> Response {
    api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", detail)
}

pub fn api_not_found(detail: impl Into<String>) -> Response {
    api_error(StatusCode::NOT_FOUND, "not_found", detail)
}

pub fn path_rejection_response(err: axum::extract::rejection::PathRejection) -> Response {
    api_error(StatusCode::BAD_REQUEST, "bad_request", err.to_string())
}

pub fn query_rejection_response(err: axum::extract::rejection::QueryRejection) -> Response {
    api_error(StatusCode::BAD_REQUEST, "bad_request", err.to_string())
}

/// `Path` extractor that maps decode/parse failures to the standard JSON `400 bad_request`.
pub struct ApiPath<T>(pub T);

#[async_trait]
impl<T, S> FromRequestParts<S> for ApiPath<T>
where
    T: DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Path::<T>::from_request_parts(parts, state).await {
            Ok(Path(value)) => Ok(ApiPath(value)),
            Err(err) => Err(path_rejection_response(err)),
        }
    }
}

/// `Query` extractor that maps decode/parse failures to the standard JSON `400 bad_request`.
pub struct ApiQuery<T>(pub T);

#[async_trait]
impl<T, S> FromRequestParts<S> for ApiQuery<T>
where
    T: DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(ApiQuery(value)),
            Err(err) => Err(query_rejection_response(err)),
        }
    }
}

pub async fn api_unknown_route() -> Response {
    api_not_found("no such api route")
}

pub fn api_error(status: StatusCode, error: &str, detail: impl Into<String>) -> Response {
    (
        status,
        Json(ApiErrorBody {
            error: error.into(),
            detail: detail.into(),
        }),
    )
        .into_response()
}

pub fn invalid_json_body() -> Response {
    api_error(
        StatusCode::BAD_REQUEST,
        "invalid_json",
        "request body is not valid JSON",
    )
}

pub fn payload_too_large() -> Response {
    api_error(
        StatusCode::PAYLOAD_TOO_LARGE,
        "payload_too_large",
        "request body exceeds the configured size limit",
    )
}

pub fn json_deserialize_error_response(err: &serde_json::Error) -> Response {
    use serde_json::error::Category;
    match err.classify() {
        Category::Syntax | Category::Eof | Category::Io => invalid_json_body(),
        Category::Data => api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unprocessable_entity",
            err.to_string(),
        ),
    }
}

pub fn parse_json_body<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Box<Response>> {
    serde_json::from_slice(bytes).map_err(|err| Box::new(json_deserialize_error_response(&err)))
}

pub fn store_error_response(err: StoreError) -> Response {
    match err {
        StoreError::NotFound { entity } => api_error(StatusCode::NOT_FOUND, "not_found", entity),
        StoreError::BadRequest { detail } => {
            api_error(StatusCode::BAD_REQUEST, "bad_request", detail)
        }
        StoreError::AgentNameTaken { existing_name } => api_error(
            StatusCode::CONFLICT,
            "agent_name_taken",
            format!(
                "An agent named \"{existing_name}\" already exists (names are case-insensitive)"
            ),
        ),
        StoreError::Unavailable => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "service_unavailable",
            "sqlite store not configured",
        ),
        StoreError::Busy => {
            let mut response = api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "store_busy",
                "SQLite operation queue is full",
            );
            response.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from_static("1"),
            );
            response
        }
        StoreError::FailClosed { detail } => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "service_unavailable",
            detail,
        ),
        StoreError::Internal { detail } => internal_api_error(detail),
        StoreError::UnknownAttachment => crate::attachments::unknown_attachment(),
        StoreError::TooManyAttachments { .. } => crate::attachments::too_many_attachments(),
        StoreError::AttachmentInUse => crate::attachments::attachment_in_use(),
        StoreError::UnsupportedSchema { .. } => internal_api_error("unsupported database schema"),
        StoreError::MigrationHistory { .. } => {
            internal_api_error("invalid database migration history")
        }
    }
}

async fn json_error_on_payload_too_large(response: Response) -> Response {
    let already_json = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    // Handlers that answer 413 with their own JSON code (e.g. `image_too_large`) keep it.
    if response.status() == StatusCode::PAYLOAD_TOO_LARGE && !already_json {
        payload_too_large()
    } else {
        response
    }
}

/// Attach request body size limit to an API router (`413` JSON when exceeded).
pub fn with_api_body_limit<S>(router: axum::Router<S>, limit_bytes: usize) -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    router
        .layer(map_response(json_error_on_payload_too_large))
        .layer(DefaultBodyLimit::max(limit_bytes))
}
