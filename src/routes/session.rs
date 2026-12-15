use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect};
use serde::Deserialize;

use crate::auth;
use crate::error::ApiError;
use crate::routes::ui::{self, LOGO_SVG};
use crate::state::AppState;
use std::sync::Arc;

#[derive(Deserialize)]
#[allow(dead_code)]
pub struct SessionRequestParams {
    #[serde(rename = "type")]
    pub request_type: Option<String>,
    pub port: Option<u16>,
    pub platform: Option<String>,
    /// Anti-CSRF value Cap Desktop checks on the sign-in callback.
    pub state: Option<String>,
}

/// Cap's rule for the sign-in `state` (`desktopSessionRequestQuerySchema`).
/// Cap Desktop probes a custom server with a malformed `state` and expects a
/// 400 before it trusts the server to echo `state` back.
pub fn valid_sign_in_state(state: &str) -> bool {
    (16..=128).contains(&state.len())
        && state
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn checked_state(state: Option<String>) -> Result<Option<String>, ApiError> {
    match state {
        Some(state) if state.is_empty() => Ok(None),
        Some(state) if valid_sign_in_state(&state) => Ok(Some(state)),
        Some(_) => Err(ApiError::BadRequest("invalid state".into())),
        None => Ok(None),
    }
}

#[derive(Deserialize)]
pub struct SessionForm {
    pub action: String,
    pub username: String,
    pub password: String,
    pub port: Option<u16>,
    #[serde(default)]
    pub state: Option<String>,
}

/// GET /api/desktop/session/request?type=api_key&port=...&platform=...
/// Shows a login/register page. On success the desktop receives an API key.
pub async fn request(
    State(state): State<Arc<AppState>>,
    Query(params): Query<SessionRequestParams>,
) -> Result<axum::response::Response, ApiError> {
    let sign_in_state = checked_state(params.state)?;
    let html = render_session_page(
        params.port,
        sign_in_state.as_deref(),
        state.config.cap_signups,
        None,
    );
    Ok((StatusCode::OK, Html(html)).into_response())
}

/// POST /api/desktop/session/request  (form body)
pub async fn request_post(
    State(state): State<Arc<AppState>>,
    axum::extract::Form(form): axum::extract::Form<SessionForm>,
) -> Result<axum::response::Response, ApiError> {
    let username = form.username.trim().to_string();
    let sign_in_state = checked_state(form.state.clone())?;
    let st = sign_in_state.as_deref();

    let user_id = match form.action.as_str() {
        "register" => {
            if !state.config.cap_signups {
                return Ok((
                    StatusCode::FORBIDDEN,
                    Html(render_session_page(
                        form.port,
                        st,
                        state.config.cap_signups,
                        Some("Registration is disabled on this server"),
                    )),
                )
                    .into_response());
            }
            match auth::register_user(&state.db, &username, &form.password).await {
                Ok(uid) => uid,
                Err(e) => {
                    return Ok((
                        StatusCode::BAD_REQUEST,
                        Html(render_session_page(
                            form.port,
                            st,
                            state.config.cap_signups,
                            Some(&e.to_string()),
                        )),
                    )
                        .into_response());
                }
            }
        }
        "login" => match auth::login_user(&state.db, &username, &form.password).await {
            Ok(uid) => uid,
            Err(_) => {
                return Ok((
                    StatusCode::UNAUTHORIZED,
                    Html(render_session_page(
                        form.port,
                        st,
                        state.config.cap_signups,
                        Some("Invalid username or password"),
                    )),
                )
                    .into_response());
            }
        },
        _ => return Err(ApiError::BadRequest("invalid action".into())),
    };

    // mint an API key for the desktop device
    let key = auth::mint_api_key(&state.db, &user_id, "desktop").await?;

    let mut params = format!("type=api_key&api_key={key}&user_id={user_id}");
    if let Some(st) = st {
        // Validated to URL-safe characters above.
        params.push_str(&format!("&state={st}"));
    }

    if let Some(port) = form.port {
        if port == 0 {
            return Err(ApiError::BadRequest("invalid port".into()));
        }
        let url = format!("http://127.0.0.1:{port}/?{params}");
        return Ok(Redirect::to(&url).into_response());
    }

    let url = format!("cap-desktop://signin?{params}");
    Ok(Redirect::to(&url).into_response())
}

fn render_session_page(
    port: Option<u16>,
    sign_in_state: Option<&str>,
    signups: bool,
    error: Option<&str>,
) -> String {
    let error_html = match error {
        Some(msg) => format!(
            r#"<div class="error" role="alert">{}</div>"#,
            ui::html_escape(msg)
        ),
        None => String::new(),
    };
    let port_val = port.unwrap_or_default();
    // Only URL-safe characters reach here (`checked_state`), so no escaping.
    let state_input = match sign_in_state {
        Some(st) => format!(r#"<input type="hidden" name="state" value="{st}" />"#),
        None => String::new(),
    };
    let register_row = if signups {
        r##"<p class="switch">Don&#39;t have an account? <a href="#" onclick="show('register');return false;">Sign up here</a></p>"##
            .to_string()
    } else {
        String::new()
    };
    let register_panel = if signups {
        format!(
            r##"<div id="register" class="form hidden">
  <form method="post" action="/api/desktop/session/request">
    <input type="hidden" name="action" value="register" />
    <input type="hidden" name="port" value="{port_val}" />
    {state_input}
    <label class="field"><span>Username</span>
      <input type="text" name="username" placeholder="Choose a username" autocomplete="username" required />
    </label>
    <label class="field"><span>Password</span>
      <input type="password" name="password" placeholder="At least 8 characters" autocomplete="new-password" required minlength="8" />
    </label>
    <button type="submit">Create account &amp; connect</button>
  </form>
  <p class="switch">Already have an account? <a href="#" onclick="show('login');return false;">Log in</a></p>
</div>"##,
            port_val = port_val,
            state_input = state_input,
        )
    } else {
        String::new()
    };

    let css = r##"
  body {
    display: grid;
    place-items: center;
    padding: 24px;
    min-height: 100vh;
  }
  .card {
    width: min(400px, 100%);
    padding: 40px 32px 32px;
    border-radius: 20px;
    background: var(--bg-muted);
    border: 1px solid var(--line);
    box-shadow: var(--shadow);
    text-align: center;
  }
  .brand {
    display: grid;
    place-items: center;
    gap: 14px;
    margin-bottom: 28px;
  }
  .brand .logo-mark { width: 40px; height: 40px; }
  h1 {
    margin: 0;
    font-size: 22px;
    font-weight: 700;
    letter-spacing: -0.02em;
    color: var(--ink);
  }
  .subtitle {
    margin: 6px 0 0;
    color: var(--ink-soft);
    font-size: 14px;
    line-height: 1.5;
  }
  form { text-align: left; }
  .field {
    display: grid;
    gap: 6px;
    margin-bottom: 12px;
  }
  .field span {
    font-size: 13px;
    font-weight: 500;
    color: var(--ink-soft);
  }
  input {
    width: 100%;
    padding: 12px 14px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--line-strong);
    background: var(--bg-elevated);
    color: var(--ink);
    font: inherit;
    font-size: 15px;
    outline: none;
    transition: border-color .15s ease, box-shadow .15s ease;
  }
  input::placeholder { color: var(--ink-faint); }
  input:focus {
    border-color: var(--brand);
    box-shadow: 0 0 0 3px var(--brand-soft);
  }
  button {
    width: 100%;
    margin-top: 4px;
    padding: 12px 16px;
    border: 0;
    border-radius: var(--radius-sm);
    background: var(--ink);
    color: #fff;
    font: inherit;
    font-size: 15px;
    font-weight: 600;
    cursor: pointer;
    transition: background .15s ease, transform .06s ease;
  }
  button:hover { background: #000; }
  button:active { transform: translateY(1px); }
  .switch {
    margin: 18px 0 0;
    font-size: 13px;
    color: var(--ink-soft);
    text-align: center;
  }
  .hidden { display: none; }
  .error {
    background: var(--danger-bg);
    border: 1px solid var(--danger-line);
    color: var(--danger);
    padding: 10px 12px;
    border-radius: var(--radius-sm);
    font-size: 13px;
    margin-bottom: 16px;
    text-align: left;
  }
"##;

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
      <h1>Sign in to Cap</h1>
      <p class="subtitle">Authorize Cap Desktop on this server.</p>
    </div>
  </div>
  {error_html}
  <div id="login" class="form">
  <form method="post" action="/api/desktop/session/request">
    <input type="hidden" name="action" value="login" />
    <input type="hidden" name="port" value="{port_val}" />
    {state_input}
    <label class="field"><span>Username</span>
      <input type="text" name="username" placeholder="Your username" autofocus autocomplete="username" required />
    </label>
    <label class="field"><span>Password</span>
      <input type="password" name="password" placeholder="Your password" autocomplete="current-password" required />
    </label>
    <button type="submit">Log in &amp; connect</button>
  </form>
  {register_row}
  </div>
  {register_panel}
</div>
<script>
  function show(name) {{
    document.getElementById('login').classList.toggle('hidden', name !== 'login');
    var r = document.getElementById('register');
    if (r) r.classList.toggle('hidden', name !== 'register');
  }}
</script>
</body>
</html>"##,
        head = ui::head("Sign in to Cap", css),
        logo = LOGO_SVG,
        port_val = port_val,
        state_input = state_input,
        error_html = error_html,
        register_row = register_row,
        register_panel = register_panel,
    )
}

#[cfg(test)]
mod tests {
    use super::{checked_state, valid_sign_in_state};

    #[test]
    fn sign_in_state_follows_cap_rule() {
        assert!(valid_sign_in_state("abcdefghijklmnopqrstuvwxyz012345"));
        assert!(valid_sign_in_state("AAAAAAAAAAAAAAA-_"));
        assert!(!valid_sign_in_state("x"));
        assert!(!valid_sign_in_state("abcdefghijklmnop&x=1"));
        assert!(!valid_sign_in_state(&"a".repeat(129)));
    }

    #[test]
    fn empty_state_is_absent_and_malformed_is_rejected() {
        assert_eq!(checked_state(Some(String::new())).unwrap(), None);
        assert_eq!(checked_state(None).unwrap(), None);
        assert!(checked_state(Some("x".into())).is_err());
    }
}
