use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;

#[derive(Debug)]
pub enum AppError {
    DatabaseError(sqlx::Error),
    NotFound(String),
    Unauthorized,
    BadRequest(String),
    Conflict(String),
    Forbidden(String),
    PayloadTooLarge(String),
    TooManyRequests(String),
    /// The account must set a new password before it can do anything else.
    PasswordChangeRequired,
    /// The session is valid but its account is deactivated or not approved:
    /// the session is over. The message says which.
    AccountInactive(&'static str),
    /// The session is valid but its account is not an admin: the admin
    /// dashboard's session is over.
    NotAdmin,
    /// No session, or one that has expired or been revoked: 401 with the code
    /// `session_expired`. A wrong current password is a 401 as well, and the
    /// dashboards tell the two apart by this code.
    SessionExpired,
    /// This can't be undone, and the session is too old to vouch for the person.
    PasswordRequired,
    /// The push would take the account past its storage quota.
    StorageQuotaExceeded,
    /// Too many attempts: the client should wait this long before trying again.
    RateLimited {
        retry_after_secs: u64,
    },
    InternalError(String),
    InternalServerError,
    /// A refusal a client acts on, which it knows by `code` rather than by the
    /// message. The fields of `extra`, an object, go into the body beside them.
    Coded {
        status: StatusCode,
        code: &'static str,
        message: String,
        extra: Option<serde_json::Value>,
    },
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AppError::DatabaseError(e) => write!(f, "Database error: {}", e),
            AppError::NotFound(msg) => write!(f, "Not found: {}", msg),
            AppError::Unauthorized => write!(f, "Unauthorized"),
            AppError::BadRequest(msg) => write!(f, "Bad request: {}", msg),
            AppError::Conflict(msg) => write!(f, "Conflict: {}", msg),
            AppError::Forbidden(msg) => write!(f, "Forbidden: {}", msg),
            AppError::PayloadTooLarge(msg) => write!(f, "Payload too large: {}", msg),
            AppError::TooManyRequests(msg) => write!(f, "Too many requests: {}", msg),
            AppError::PasswordChangeRequired => write!(f, "Password change required"),
            AppError::AccountInactive(msg) => write!(f, "Forbidden: {}", msg),
            AppError::NotAdmin => write!(f, "Forbidden: Admin access required"),
            AppError::SessionExpired => write!(f, "Unauthorized: no live session"),
            AppError::PasswordRequired => write!(f, "Password required"),
            AppError::StorageQuotaExceeded => write!(f, "Storage quota exceeded"),
            AppError::RateLimited { retry_after_secs } => {
                write!(f, "Rate limited for {} seconds", retry_after_secs)
            }
            AppError::InternalError(msg) => write!(f, "Internal error: {}", msg),
            AppError::InternalServerError => write!(f, "Internal server error"),
            AppError::Coded { code, message, .. } => write!(f, "{}: {}", code, message),
        }
    }
}

impl std::error::Error for AppError {}

impl From<sqlx::Error> for AppError {
    fn from(err: sqlx::Error) -> Self {
        AppError::DatabaseError(err)
    }
}

impl From<crate::services::AdminError> for AppError {
    fn from(err: crate::services::AdminError) -> Self {
        use crate::services::AdminError;

        match err {
            AdminError::UserNotFound(_) => AppError::NotFound("User not found".to_string()),
            AdminError::DeviceNotFound(_) => AppError::NotFound("Device not found".to_string()),
            AdminError::LastAdmin | AdminError::WeakPassword(_) | AdminError::AmbiguousId(_) => {
                AppError::BadRequest(err.to_string())
            }
            AdminError::AlreadyInState(_) => AppError::Conflict(err.to_string()),
            AdminError::Database(e) => AppError::DatabaseError(e),
            AdminError::PasswordHash(e) => AppError::InternalError(e),
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        if matches!(self, AppError::PasswordChangeRequired) {
            let body = Json(json!({
                "error": "You must change your password before continuing",
                "code": "password_change_required"
            }));
            return (StatusCode::FORBIDDEN, body).into_response();
        }

        if let AppError::AccountInactive(message) = self {
            let body = Json(json!({ "error": message, "code": "account_inactive" }));
            return (StatusCode::FORBIDDEN, body).into_response();
        }

        if matches!(self, AppError::SessionExpired) {
            let body = Json(json!({ "error": "Unauthorized", "code": "session_expired" }));
            return (StatusCode::UNAUTHORIZED, body).into_response();
        }

        if matches!(self, AppError::NotAdmin) {
            let body = Json(json!({ "error": "Admin access required", "code": "not_admin" }));
            return (StatusCode::FORBIDDEN, body).into_response();
        }

        if matches!(self, AppError::PasswordRequired) {
            let body = Json(json!({
                "error": "Enter your password to do this",
                "code": "password_required"
            }));
            return (StatusCode::FORBIDDEN, body).into_response();
        }

        if matches!(self, AppError::StorageQuotaExceeded) {
            let body = Json(json!({
                "error": "This account has reached its storage quota",
                "code": "storage_quota_exceeded"
            }));
            return (StatusCode::INSUFFICIENT_STORAGE, body).into_response();
        }

        if let AppError::RateLimited { retry_after_secs } = self {
            let body = Json(json!({
                "error": format!("Too many attempts. Try again in {} seconds.", retry_after_secs),
                "code": "rate_limited",
                "retryAfter": retry_after_secs
            }));
            let headers = [(
                axum::http::header::RETRY_AFTER,
                retry_after_secs.to_string(),
            )];
            return (StatusCode::TOO_MANY_REQUESTS, headers, body).into_response();
        }

        if let AppError::Coded { status, code, message, extra } = self {
            // Anything else has no field names to go under, and would be lost
            debug_assert!(
                extra.as_ref().is_none_or(serde_json::Value::is_object),
                "extra must be an object"
            );
            let mut body = json!({ "error": message, "code": code });
            if let (Some(fields), Some(serde_json::Value::Object(extra))) =
                (body.as_object_mut(), extra)
            {
                fields.extend(extra);
            }
            return (status, Json(body)).into_response();
        }

        let (status, error_message) = match self {
            AppError::DatabaseError(e) => {
                tracing::error!("Database error: {}", e);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Database error".to_string(),
                )
            }
            AppError::NotFound(msg) => (StatusCode::NOT_FOUND, msg),
            AppError::Unauthorized => (StatusCode::UNAUTHORIZED, "Unauthorized".to_string()),
            AppError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg),
            AppError::Conflict(msg) => (StatusCode::CONFLICT, msg),
            AppError::Forbidden(msg) => (StatusCode::FORBIDDEN, msg),
            AppError::PayloadTooLarge(msg) => (StatusCode::PAYLOAD_TOO_LARGE, msg),
            AppError::TooManyRequests(msg) => (StatusCode::TOO_MANY_REQUESTS, msg),
            AppError::PasswordChangeRequired
            | AppError::AccountInactive(_)
            | AppError::SessionExpired
            | AppError::NotAdmin
            | AppError::PasswordRequired
            | AppError::StorageQuotaExceeded
            | AppError::RateLimited { .. }
            | AppError::Coded { .. } => {
                unreachable!("handled above")
            }
            AppError::InternalError(msg) => {
                tracing::error!("Internal error: {}", msg);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error".to_string(),
                )
            }
            AppError::InternalServerError => {
                tracing::error!("Internal server error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal server error".to_string(),
                )
            }
        };

        let body = Json(json!({
            "error": error_message
        }));

        (status, body).into_response()
    }
}

pub type AppResult<T> = Result<T, AppError>;

/// The longest framework message that is passed on to the client.
const MAX_PLAIN_ERROR_BYTES: usize = 8 * 1024;

/// Middleware that gives every API error the one shape, `{ "error": "..." }`.
///
/// Handlers answer through `AppError`, which already has it. What doesn't is the
/// framework: a body it can't parse, a missing query parameter, a wrong method, a
/// body over the limit, or a bare status from a layer. Those keep their status
/// and their message, and gain the shape.
pub async fn json_error_bodies(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};

    let is_api = request.uri().path().starts_with("/api/");
    let response = next.run(request).await;

    let status = response.status();
    if !is_api || !(status.is_client_error() || status.is_server_error()) {
        return response;
    }

    let is_json = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("application/json"));
    if is_json {
        return response;
    }

    let (mut parts, body) = response.into_parts();
    let message = axum::body::to_bytes(body, MAX_PLAIN_ERROR_BYTES)
        .await
        .ok()
        .and_then(|bytes| String::from_utf8(bytes.to_vec()).ok())
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| status.canonical_reason().unwrap_or("Error").to_string());

    parts.headers.remove(CONTENT_LENGTH);
    parts.headers.remove(CONTENT_TYPE);
    (parts, Json(json!({ "error": message }))).into_response()
}
