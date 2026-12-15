//! `/api/v1/auth/*`: exchange a `/cli/authorize` code for a CLI token, check
//! it, and revoke it.

use axum::extract::State;
use axum::response::Json;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

use super::{AgentCaller, CLI_TOKEN_PREFIX, TokenKind, V1Error, V1Json, db_error, with_request_id};
use crate::auth;
use crate::state::AppState;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenRequest {
    code: String,
    code_verifier: String,
    redirect_uri: String,
}

/// RFC 7636 S256: `BASE64URL(SHA256(verifier))`.
pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// 43-128 unreserved characters (RFC 7636 section 4.1).
pub fn valid_pkce_verifier(verifier: &str) -> bool {
    (43..=128).contains(&verifier.len())
        && verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

pub fn random_secret() -> String {
    use rand_core::{OsRng, RngCore};
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

type CodeRow = (
    String,
    String,
    String,
    Vec<String>,
    chrono::DateTime<chrono::Utc>,
);

/// POST /api/v1/auth/token
pub async fn exchange(
    State(state): State<Arc<AppState>>,
    V1Json(body): V1Json<TokenRequest>,
) -> Result<Json<Value>, V1Error> {
    if !valid_pkce_verifier(&body.code_verifier) {
        return Err(V1Error::bad_request(
            "codeVerifier is not a valid PKCE verifier",
        ));
    }
    // Single use: the row is gone whether or not the checks below pass.
    let row = sqlx::query_as::<_, CodeRow>(
        "DELETE FROM cli_auth_codes WHERE code_hash = $1 \
         RETURNING user_id, redirect_uri, code_challenge, scopes, expires_at",
    )
    .bind(auth::api_key_token_hash(&body.code))
    .fetch_optional(&state.db)
    .await
    .map_err(db_error)?
    .ok_or_else(|| V1Error::unauthorized("Authorization code is invalid or already used"))?;
    let (user_id, redirect_uri, challenge, scopes, expires_at) = row;
    if expires_at <= chrono::Utc::now() {
        return Err(V1Error::unauthorized("Authorization code expired"));
    }
    if redirect_uri != body.redirect_uri || challenge != pkce_challenge(&body.code_verifier) {
        return Err(V1Error::unauthorized(
            "Authorization code does not match this login",
        ));
    }

    let token = format!("{CLI_TOKEN_PREFIX}{}", random_secret());
    let expires_at = chrono::Utc::now() + chrono::Duration::seconds(state.config.jwt_ttl_secs);
    sqlx::query(
        "INSERT INTO cli_tokens (user_id, token_hash, scopes, expires_at) VALUES ($1, $2, $3, $4)",
    )
    .bind(&user_id)
    .bind(auth::api_key_token_hash(&token))
    .bind(&scopes)
    .bind(expires_at)
    .execute(&state.db)
    .await
    .map_err(db_error)?;
    sqlx::query("DELETE FROM cli_auth_codes WHERE expires_at < now()")
        .execute(&state.db)
        .await
        .ok();

    Ok(with_request_id(json!({
        "accessToken": token,
        "tokenType": "Bearer",
        "expiresAt": expires_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "scopes": scopes,
    })))
}

/// GET /api/v1/auth/status
pub async fn status(caller: AgentCaller) -> Json<Value> {
    with_request_id(json!({
        "authenticated": true,
        "tokenKind": caller.kind.as_str(),
        "expiresAt": caller
            .expires_at
            .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        "scopes": caller.scopes,
    }))
}

/// POST /api/v1/auth/revoke. Desktop keys and JWTs are left alone
/// (`revoked: false`); revoke those from `/api/api-keys`.
pub async fn revoke(
    State(state): State<Arc<AppState>>,
    caller: AgentCaller,
) -> Result<Json<Value>, V1Error> {
    let revoked = match (caller.kind, caller.token_id) {
        (TokenKind::Agent, Some(id)) => {
            sqlx::query("DELETE FROM cli_tokens WHERE id = $1")
                .bind(id)
                .execute(&state.db)
                .await
                .map_err(db_error)?
                .rows_affected()
                > 0
        }
        _ => false,
    };
    Ok(with_request_id(json!({ "revoked": revoked })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_rfc7636_example() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn verifier_shape() {
        assert!(valid_pkce_verifier(&"a".repeat(43)));
        assert!(!valid_pkce_verifier(&"a".repeat(42)));
        assert!(!valid_pkce_verifier(&"a".repeat(129)));
        assert!(!valid_pkce_verifier(&format!("{}+", "a".repeat(43))));
    }

    #[test]
    fn secrets_are_unique_and_url_safe() {
        let a = random_secret();
        assert_ne!(a, random_secret());
        assert_eq!(a.len(), 43);
        assert!(
            a.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
    }
}
