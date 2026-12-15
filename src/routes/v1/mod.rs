//! Cap CLI / agent API (`/api/v1`), the surface `cap auth login`, `cap caps`
//! and `cap upload` talk to. Wire shapes follow upstream
//! `packages/web-domain/src/Agent.ts`; see `docs/CAP-COMPAT.md` for coverage.

use axum::Router;
use axum::extract::{FromRef, FromRequestParts};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::auth::{self, User};
use crate::error::ApiError;
use crate::state::AppState;

pub mod authorize;
mod caps;
mod tokens;
mod uploads;

/// Scopes cap-server can grant. Requests for others are dropped, not refused,
/// so newer CLIs asking for org/billing scopes still sign in.
pub const SUPPORTED_SCOPES: &[&str] = &[
    "caps:read",
    "library:read",
    "caps:upload",
    "caps:write",
    "caps:delete",
    "caps:comment",
    "profile:read",
];

/// What a Desktop API key or JWT may do on `/api/v1` (upstream "legacy" tokens).
const LEGACY_SCOPES: &[&str] = SUPPORTED_SCOPES;

/// Synthetic organization: cap-server has no orgs, but the CLI expects one.
pub const PERSONAL_ORG_ID: &str = "personal";

pub const CLI_TOKEN_PREFIX: &str = "cap_cli_";

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/auth/token", post(tokens::exchange))
        .route("/auth/status", get(tokens::status))
        .route("/auth/revoke", post(tokens::revoke))
        .route("/me", get(caps::me))
        .route("/organizations", get(caps::organizations))
        .route("/caps", get(caps::list))
        .route(
            "/caps/{id}",
            get(caps::get).patch(caps::update).delete(caps::delete),
        )
        .route("/caps/{id}/status", get(caps::status))
        .route("/caps/{id}/download", get(caps::download))
        .route("/operations/{id}", get(caps::operation))
        .route("/uploads", post(uploads::create))
        .route("/uploads/{id}/complete", post(uploads::complete))
        .fallback(not_found)
}

async fn not_found() -> V1Error {
    V1Error::not_found("This endpoint is not available on this Cap server")
}

pub fn request_id() -> String {
    format!("req_{}", uuid::Uuid::new_v4().simple())
}

/// Error body the Cap CLI parses (`AgentApiError`).
#[derive(Debug)]
pub struct V1Error {
    status: StatusCode,
    tag: &'static str,
    code: &'static str,
    message: String,
    hint: Option<&'static str>,
}

impl V1Error {
    fn new(status: StatusCode, tag: &'static str, code: &'static str, message: &str) -> Self {
        Self {
            status,
            tag,
            code,
            message: message.to_string(),
            hint: None,
        }
    }

    pub fn bad_request(message: &str) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "AgentBadRequestError",
            "INVALID_REQUEST",
            message,
        )
    }

    pub fn unauthorized(message: &str) -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "AgentAuthenticationError",
            "AUTH_REQUIRED",
            message,
        )
        .with_hint("Run `cap auth login` again")
    }

    pub fn expired() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "AgentAuthenticationError",
            "TOKEN_EXPIRED",
            "This Cap CLI login has expired",
        )
        .with_hint("Run `cap auth login` again")
    }

    pub fn forbidden(code: &'static str, message: &str) -> Self {
        Self::new(StatusCode::FORBIDDEN, "AgentForbiddenError", code, message)
    }

    pub fn not_found(message: &str) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "AgentNotFoundError",
            "NOT_FOUND",
            message,
        )
    }

    pub fn not_ready(message: &str) -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "AgentNotReadyError",
            "NOT_READY",
            message,
        )
    }

    pub fn unavailable(message: &str) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "AgentTemporaryUnavailableError",
            "TEMPORARY_UNAVAILABLE",
            message,
        )
    }

    fn with_hint(mut self, hint: &'static str) -> Self {
        self.hint = Some(hint);
        self
    }
}

impl IntoResponse for V1Error {
    fn into_response(self) -> Response {
        let retryable = self.status == StatusCode::SERVICE_UNAVAILABLE;
        let mut body = json!({
            "_tag": self.tag,
            "code": self.code,
            "message": self.message,
            "retryable": retryable,
            "retryAfterMs": null,
            "requestId": request_id(),
        });
        if let Some(hint) = self.hint {
            body["hint"] = json!(hint);
        }
        (self.status, axum::Json(body)).into_response()
    }
}

impl From<ApiError> for V1Error {
    fn from(error: ApiError) -> Self {
        match error {
            ApiError::Unauthorized => V1Error::unauthorized("Authentication required"),
            ApiError::Forbidden => V1Error::forbidden("FORBIDDEN", "You do not own this Cap"),
            ApiError::NotFound | ApiError::VideoNotFound => V1Error::not_found("Cap not found"),
            ApiError::BadRequest(message) => V1Error::bad_request(&message),
            ApiError::Internal(message) => {
                tracing::error!("v1 internal error: {message}");
                V1Error::unavailable("The Cap server hit an internal error")
            }
        }
    }
}

pub fn db_error(error: sqlx::Error) -> V1Error {
    V1Error::from(ApiError::Internal(error.to_string()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    /// `cap_cli_…` token from `cap auth login`.
    Agent,
    /// A Desktop API key or account JWT.
    Legacy,
}

impl TokenKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TokenKind::Agent => "agent",
            TokenKind::Legacy => "legacy",
        }
    }
}

/// Caller of a `/api/v1` route.
#[derive(Debug, Clone)]
pub struct AgentCaller {
    pub user: User,
    pub kind: TokenKind,
    pub token_id: Option<i64>,
    pub scopes: Vec<String>,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl AgentCaller {
    pub fn user_id(&self) -> &str {
        &self.user.id
    }

    pub fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|s| s == scope)
    }

    pub fn require(&self, scope: &'static str) -> Result<(), V1Error> {
        if self.has_scope(scope) {
            Ok(())
        } else {
            Err(V1Error {
                hint: Some("Run `cap auth login` with a profile that includes this scope"),
                ..V1Error::forbidden("SCOPE_REQUIRED", &format!("This token lacks `{scope}`"))
            })
        }
    }
}

type CliTokenRow = (
    i64,
    Vec<String>,
    chrono::DateTime<chrono::Utc>,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

impl<S> FromRequestParts<S> for AgentCaller
where
    S: Send + Sync,
    Arc<AppState>: FromRef<S>,
{
    type Rejection = V1Error;

    async fn from_request_parts(parts: &mut Parts, outer: &S) -> Result<Self, Self::Rejection> {
        let state = Arc::<AppState>::from_ref(outer);
        let bearer = parts
            .headers
            .get("Authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| V1Error::unauthorized("Missing bearer token"))?;

        if bearer.starts_with(CLI_TOKEN_PREFIX) {
            let row = sqlx::query_as::<_, CliTokenRow>(
                "SELECT t.id, t.scopes, t.expires_at, u.id, u.name, u.email, u.username \
                 FROM cli_tokens t JOIN users u ON u.id = t.user_id WHERE t.token_hash = $1",
            )
            .bind(auth::api_key_token_hash(bearer))
            .fetch_optional(&state.db)
            .await
            .map_err(db_error)?
            .ok_or_else(|| V1Error::unauthorized("This Cap CLI token is not valid"))?;
            if row.2 <= chrono::Utc::now() {
                return Err(V1Error::expired());
            }
            sqlx::query("UPDATE cli_tokens SET last_used_at = now() WHERE id = $1")
                .bind(row.0)
                .execute(&state.db)
                .await
                .ok();
            return Ok(AgentCaller {
                user: User {
                    id: row.3,
                    name: row.4,
                    email: row.5,
                    username: row.6,
                },
                kind: TokenKind::Agent,
                token_id: Some(row.0),
                scopes: row.1,
                expires_at: Some(row.2),
            });
        }

        let user = auth::CurrentUser::from_request_parts(parts, outer)
            .await
            .map_err(|_| V1Error::unauthorized("This token is not valid on this Cap server"))?;
        Ok(AgentCaller {
            user: user.0,
            kind: TokenKind::Legacy,
            token_id: None,
            scopes: LEGACY_SCOPES.iter().map(|s| s.to_string()).collect(),
            expires_at: None,
        })
    }
}

/// JSON body extractor whose rejections use the v1 error shape.
pub struct V1Json<T>(pub T);

impl<T, S> axum::extract::FromRequest<S> for V1Json<T>
where
    T: serde::de::DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = V1Error;

    async fn from_request(req: axum::extract::Request, state: &S) -> Result<Self, Self::Rejection> {
        match axum::Json::<T>::from_request(req, state).await {
            Ok(axum::Json(value)) => Ok(V1Json(value)),
            Err(rejection) => Err(V1Error::bad_request(&rejection.body_text())),
        }
    }
}

pub fn with_request_id(mut body: Value) -> axum::Json<Value> {
    body["requestId"] = json!(request_id());
    axum::Json(body)
}
