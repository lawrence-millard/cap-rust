//! `/cli/authorize`: the browser page `cap auth login` opens. The user signs
//! in, approves the listed scopes, and the browser is sent back to the CLI's
//! loopback callback with a single-use code (OAuth 2.0 code flow + PKCE).

use axum::extract::{Form, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use serde::Deserialize;
use std::sync::Arc;

use super::SUPPORTED_SCOPES;
use super::tokens::random_secret;
use crate::auth;
use crate::routes::ui::{self, LOGO_SVG};
use crate::state::AppState;

const CLIENT_ID: &str = "cap-cli";
const CODE_TTL_SECS: i64 = 300;

#[derive(Deserialize, Clone, Default)]
pub struct AuthorizeParams {
    client_id: Option<String>,
    redirect_uri: Option<String>,
    response_type: Option<String>,
    state: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    scope: Option<String>,
}

#[derive(Deserialize)]
pub struct AuthorizeForm {
    #[serde(flatten)]
    params: AuthorizeParams,
    decision: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
}

/// A request that passed validation; safe to redirect back to.
struct Checked {
    redirect_uri: url::Url,
    state: String,
    challenge: String,
    scopes: Vec<String>,
}

/// Only loopback `http://127.0.0.1:<port>/callback` (or `localhost`) callbacks:
/// the code must never leave the machine that started the login.
pub fn valid_redirect_uri(raw: &str) -> Option<url::Url> {
    let url = url::Url::parse(raw).ok()?;
    let loopback = matches!(
        url.host_str(),
        Some("127.0.0.1") | Some("localhost") | Some("[::1]")
    );
    (url.scheme() == "http"
        && loopback
        && url.port().is_some()
        && url.path() == "/callback"
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

pub fn granted_scopes(requested: &str) -> Vec<String> {
    let requested: Vec<&str> = requested.split_whitespace().collect();
    SUPPORTED_SCOPES
        .iter()
        .filter(|scope| requested.contains(scope))
        .map(|scope| scope.to_string())
        .collect()
}

fn check(params: &AuthorizeParams) -> Result<Checked, &'static str> {
    if params.client_id.as_deref() != Some(CLIENT_ID) {
        return Err("Unknown client. Only the Cap CLI can sign in here.");
    }
    let redirect_uri = params
        .redirect_uri
        .as_deref()
        .and_then(valid_redirect_uri)
        .ok_or("The CLI callback address is not a local loopback address.")?;
    if params.response_type.as_deref() != Some("code")
        || params.code_challenge_method.as_deref() != Some("S256")
    {
        return Err("Unsupported sign-in request. Update the Cap CLI.");
    }
    let challenge = params
        .code_challenge
        .clone()
        .filter(|c| {
            c.len() == 43
                && c.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .ok_or("The sign-in request is missing its PKCE challenge.")?;
    let state = params
        .state
        .clone()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or("The sign-in request is missing its state.")?;
    let scopes = granted_scopes(params.scope.as_deref().unwrap_or(""));
    if scopes.is_empty() {
        return Err("The CLI did not ask for any permission this server supports.");
    }
    Ok(Checked {
        redirect_uri,
        state,
        challenge,
        scopes,
    })
}

fn callback(checked: &Checked, pairs: &[(&str, &str)]) -> Response {
    let mut url = checked.redirect_uri.clone();
    {
        let mut query = url.query_pairs_mut();
        for (key, value) in pairs {
            query.append_pair(key, value);
        }
        query.append_pair("state", &checked.state);
    }
    Redirect::to(url.as_str()).into_response()
}

/// GET /cli/authorize
pub async fn page(Query(params): Query<AuthorizeParams>) -> Response {
    match check(&params) {
        Ok(checked) => Html(render(&params, &checked.scopes, None)).into_response(),
        Err(message) => (StatusCode::BAD_REQUEST, Html(render_invalid(message))).into_response(),
    }
}

/// POST /cli/authorize
pub async fn submit(
    State(state): State<Arc<AppState>>,
    Form(form): Form<AuthorizeForm>,
) -> Response {
    let checked = match check(&form.params) {
        Ok(checked) => checked,
        Err(message) => {
            return (StatusCode::BAD_REQUEST, Html(render_invalid(message))).into_response();
        }
    };
    if form.decision != "approve" {
        return callback(&checked, &[("error", "access_denied")]);
    }
    let user_id = match auth::login_user(&state.db, &form.username, &form.password).await {
        Ok(user_id) => user_id,
        Err(_) => {
            return (
                StatusCode::UNAUTHORIZED,
                Html(render(
                    &form.params,
                    &checked.scopes,
                    Some("Invalid username or password"),
                )),
            )
                .into_response();
        }
    };

    let code = random_secret();
    let stored = sqlx::query(
        "INSERT INTO cli_auth_codes (code_hash, user_id, redirect_uri, code_challenge, scopes, expires_at) \
         VALUES ($1, $2, $3, $4, $5, now() + make_interval(secs => $6))",
    )
    .bind(auth::api_key_token_hash(&code))
    .bind(&user_id)
    .bind(form.params.redirect_uri.as_deref().unwrap_or_default())
    .bind(&checked.challenge)
    .bind(&checked.scopes)
    .bind(CODE_TTL_SECS as f64)
    .execute(&state.db)
    .await;
    if let Err(error) = stored {
        tracing::error!("cli authorize: storing code failed: {error}");
        return callback(&checked, &[("error", "server_error")]);
    }
    callback(&checked, &[("code", &code)])
}

fn scope_label(scope: &str) -> &'static str {
    match scope {
        "caps:read" => "See your recordings",
        "caps:write" => "Rename recordings and change who can see them",
        "caps:delete" => "Delete recordings",
        "caps:upload" => "Upload new recordings",
        "caps:comment" => "Comment and react",
        "profile:read" => "See your profile",
        "library:read" => "Browse your library",
        _ => "Other access",
    }
}

fn hidden_inputs(params: &AuthorizeParams) -> String {
    let fields = [
        ("client_id", &params.client_id),
        ("redirect_uri", &params.redirect_uri),
        ("response_type", &params.response_type),
        ("state", &params.state),
        ("code_challenge", &params.code_challenge),
        ("code_challenge_method", &params.code_challenge_method),
        ("scope", &params.scope),
    ];
    fields
        .iter()
        .filter_map(|(name, value)| {
            value.as_ref().map(|v| {
                format!(
                    r#"<input type="hidden" name="{name}" value="{}" />"#,
                    ui::html_escape(v)
                )
            })
        })
        .collect::<Vec<_>>()
        .join("\n    ")
}

const EXTRA_CSS: &str = r##"
  .scopes { list-style: none; margin: 0 0 20px; padding: 14px 16px; text-align: left;
    background: var(--bg-elevated); border: 1px solid var(--line); border-radius: var(--radius-sm); }
  .scopes li { font-size: 14px; color: var(--ink); padding: 4px 0 4px 24px; position: relative; }
  .scopes li::before { content: "✓"; position: absolute; left: 2px; color: var(--brand); font-weight: 700; }
  .actions { display: grid; gap: 8px; }
  button.secondary { background: transparent; color: var(--ink-soft); border: 1px solid var(--line-strong); }
  button.secondary:hover { background: var(--bg-elevated); }
"##;

fn render(params: &AuthorizeParams, scopes: &[String], error: Option<&str>) -> String {
    let error_html = error
        .map(|msg| {
            format!(
                r#"<div class="error" role="alert">{}</div>"#,
                ui::html_escape(msg)
            )
        })
        .unwrap_or_default();
    let scope_items = scopes
        .iter()
        .map(|s| format!("<li>{}</li>", scope_label(s)))
        .collect::<String>();
    let css = format!("{}{EXTRA_CSS}", ui::AUTH_CARD_CSS);
    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
{head}
</head>
<body>
<div class="card">
  <div class="brand">
    {logo}
    <div>
      <h1>Authorize Cap CLI</h1>
      <p class="subtitle">The <code>cap</code> command line tool wants to use your account on this server.</p>
    </div>
  </div>
  {error_html}
  <ul class="scopes">{scope_items}</ul>
  <form method="post" action="/cli/authorize">
    {hidden}
    <label class="field"><span>Username</span>
      <input type="text" name="username" placeholder="Your username" autofocus autocomplete="username" />
    </label>
    <label class="field"><span>Password</span>
      <input type="password" name="password" placeholder="Your password" autocomplete="current-password" />
    </label>
    <div class="actions">
      <button type="submit" name="decision" value="approve">Sign in &amp; authorize</button>
      <button type="submit" name="decision" value="deny" class="secondary" formnovalidate>Cancel</button>
    </div>
  </form>
</div>
</body>
</html>"##,
        head = ui::head("Authorize Cap CLI", &css),
        logo = LOGO_SVG,
        hidden = hidden_inputs(params),
    )
}

fn render_invalid(message: &str) -> String {
    format!(
        r##"<!DOCTYPE html>
<html lang="en">
<head>
{head}
</head>
<body>
<div class="card">
  <div class="brand">
    {logo}
    <div>
      <h1>Can&#39;t authorize</h1>
      <p class="subtitle">{message}</p>
    </div>
  </div>
  <p class="switch">Run <code>cap auth login</code> again from your terminal.</p>
</div>
</body>
</html>"##,
        head = ui::head("Authorize Cap CLI", ui::AUTH_CARD_CSS),
        logo = LOGO_SVG,
        message = ui::html_escape(message),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> AuthorizeParams {
        AuthorizeParams {
            client_id: Some("cap-cli".into()),
            redirect_uri: Some("http://127.0.0.1:53111/callback".into()),
            response_type: Some("code".into()),
            state: Some("abc".into()),
            code_challenge: Some("E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".into()),
            code_challenge_method: Some("S256".into()),
            scope: Some("caps:read caps:upload billing:write caps:read".into()),
        }
    }

    #[test]
    fn only_loopback_callbacks() {
        assert!(valid_redirect_uri("http://127.0.0.1:5000/callback").is_some());
        assert!(valid_redirect_uri("http://localhost:5000/callback").is_some());
        assert!(valid_redirect_uri("https://127.0.0.1:5000/callback").is_none());
        assert!(valid_redirect_uri("http://evil.example:5000/callback").is_none());
        assert!(valid_redirect_uri("http://127.0.0.1/callback").is_none());
        assert!(valid_redirect_uri("http://127.0.0.1:5000/other").is_none());
        assert!(valid_redirect_uri("http://user@127.0.0.1:5000/callback").is_none());
    }

    #[test]
    fn unsupported_scopes_are_dropped() {
        assert_eq!(
            granted_scopes("caps:read billing:write caps:upload caps:read"),
            vec!["caps:read", "caps:upload"]
        );
        assert!(granted_scopes("billing:write").is_empty());
    }

    #[test]
    fn request_validation() {
        assert!(check(&params()).is_ok());
        let mut p = params();
        p.client_id = Some("other".into());
        assert!(check(&p).is_err());
        let mut p = params();
        p.code_challenge_method = Some("plain".into());
        assert!(check(&p).is_err());
        let mut p = params();
        p.state = None;
        assert!(check(&p).is_err());
        let mut p = params();
        p.scope = Some("billing:write".into());
        assert!(check(&p).is_err());
    }

    #[test]
    fn page_escapes_echoed_values() {
        let mut p = params();
        p.state = Some("\"><script>".into());
        let html = render(&p, &["caps:read".into()], None);
        assert!(!html.contains("\"><script>"));
        assert!(html.contains("See your recordings"));
    }
}
