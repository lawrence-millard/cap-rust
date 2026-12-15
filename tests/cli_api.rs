// Cap CLI (`/api/v1`) integration tests: browser sign-in with PKCE, then the
// calls `cap caps` and `cap upload` make. Need DATABASE_URL, like tests/api.rs:
//
//   DATABASE_URL=postgres://... cargo test --test cli_api -- --ignored
mod common;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::*;
use serde_json::json;
use sha2::{Digest, Sha256};

const REDIRECT: &str = "http://127.0.0.1:53682/callback";
const VERIFIER: &str = "verifier-verifier-verifier-verifier-verifier-0001";

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn authorize_query(scope: &str) -> String {
    format!(
        "client_id=cap-cli&redirect_uri={}&response_type=code&state=st4te&code_challenge={}&code_challenge_method=S256&scope={}",
        urlencode(REDIRECT),
        challenge(VERIFIER),
        urlencode(scope)
    )
}

fn urlencode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// Approve `/cli/authorize` in the "browser"; returns the callback Location.
async fn approve(
    app: &axum::Router,
    username: &str,
    password: &str,
    scope: &str,
) -> (StatusCode, String) {
    let body = format!(
        "{}&decision=approve&username={}&password={}",
        authorize_query(scope),
        urlencode(username),
        urlencode(password)
    );
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/cli/authorize")
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let location = resp
        .headers()
        .get("location")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    (status, location)
}

fn query_value(location: &str, key: &str) -> Option<String> {
    url::Url::parse(location)
        .ok()?
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

/// Full `cap auth login`: returns the bearer header for the CLI token.
async fn cli_login(app: &axum::Router, username: &str, scope: &str) -> String {
    let (status, location) = approve(app, username, "test1234", scope).await;
    assert!(status.is_redirection(), "approve returned {status}");
    assert!(location.starts_with(REDIRECT));
    assert_eq!(query_value(&location, "state").as_deref(), Some("st4te"));
    let code = query_value(&location, "code").expect("code in callback");
    let (status, token) = call(
        app,
        "POST",
        "/api/v1/auth/token",
        None,
        Some(json!({"code": code, "codeVerifier": VERIFIER, "redirectUri": REDIRECT})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{token}");
    assert_eq!(token["tokenType"], "Bearer");
    let access = token["accessToken"].as_str().unwrap();
    assert!(access.starts_with("cap_cli_"));
    format!("Bearer {access}")
}

#[tokio::test]
#[ignore]
async fn cli_authorize_page_validates_requests() {
    let app = app().await;
    let (status, html) = {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/cli/authorize?{}",
                        authorize_query("caps:read billing:write")
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        (resp.status(), body_text(resp).await)
    };
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("Authorize Cap CLI"));
    assert!(html.contains("See your recordings"));

    let bad = authorize_query("caps:read").replace(
        &urlencode(REDIRECT),
        &urlencode("https://evil.example/callback"),
    );
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/cli/authorize?{bad}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let (_, _, username) = register(&app, "cliauth").await;
    let (status, _) = approve(&app, &username, "wrong-password", "caps:read").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/cli/authorize")
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "{}&decision=deny",
                    authorize_query("caps:read")
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    let location = resp.headers()["location"].to_str().unwrap().to_string();
    assert_eq!(
        query_value(&location, "error").as_deref(),
        Some("access_denied")
    );
    assert_eq!(query_value(&location, "state").as_deref(), Some("st4te"));
}

#[tokio::test]
#[ignore]
async fn cli_codes_are_single_use_and_bound_to_the_verifier() {
    let app = app().await;
    let (_, _, username) = register(&app, "clicode").await;
    let (_, location) = approve(&app, &username, "test1234", "caps:read").await;
    let code = query_value(&location, "code").unwrap();

    let wrong = json!({"code": code, "codeVerifier": "x".repeat(43), "redirectUri": REDIRECT});
    let (status, body) = call(&app, "POST", "/api/v1/auth/token", None, Some(wrong)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "AUTH_REQUIRED");

    // The failed attempt burned the code.
    let right = json!({"code": code, "codeVerifier": VERIFIER, "redirectUri": REDIRECT});
    let (status, _) = call(&app, "POST", "/api/v1/auth/token", None, Some(right)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = call(
        &app,
        "POST",
        "/api/v1/auth/token",
        None,
        Some(json!({"code": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "INVALID_REQUEST");
}

#[tokio::test]
#[ignore]
async fn cli_login_upload_list_edit_download_delete() {
    let app = app().await;
    let (api_key, user_id, username) = register(&app, "cliflow").await;
    let auth = cli_login(
        &app,
        &username,
        "caps:read caps:write caps:delete caps:upload profile:read organizations:read",
    )
    .await;
    let auth = auth.as_str();

    let (status, body) = call(&app, "GET", "/api/v1/auth/status", Some(auth), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["tokenKind"], "agent");
    assert!(
        body["scopes"]
            .as_array()
            .unwrap()
            .contains(&json!("caps:upload"))
    );
    assert!(
        !body["scopes"]
            .as_array()
            .unwrap()
            .contains(&json!("organizations:read"))
    );

    let (status, me) = call(&app, "GET", "/api/v1/me", Some(auth), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["id"], user_id.as_str());
    let (status, orgs) = call(&app, "GET", "/api/v1/organizations", Some(auth), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(orgs["organizations"][0]["id"], "personal");

    // cap upload demo.mp4
    let (status, upload) = call(
        &app,
        "POST",
        "/api/v1/uploads",
        Some(auth),
        Some(json!({"fileName": "Demo take.mp4", "contentType": "video/mp4", "contentLength": 2048, "durationSeconds": 3.5})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{upload}");
    let id = upload["id"].as_str().unwrap().to_string();
    assert_eq!(upload["shareUrl"], format!("http://test.local/s/{id}"));
    assert_eq!(upload["upload"]["type"], "put");
    let raw_key = upload["rawFileKey"].as_str().unwrap().to_string();

    let complete = json!({"rawFileKey": raw_key, "contentLength": 2048});
    let uri = format!("/api/v1/uploads/{id}/complete");
    let (status, body) = call(&app, "POST", &uri, Some(auth), Some(complete.clone())).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "complete before upload: {body}"
    );
    assert_eq!(body["code"], "NOT_READY");

    let (status, cap) = call(
        &app,
        "GET",
        &format!("/api/v1/caps/{id}/status"),
        Some(auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cap["overall"], "processing");

    let put_url = upload["upload"]["url"]
        .as_str()
        .unwrap()
        .replace("http://test.local", "");
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(put_url)
                .header(header::CONTENT_LENGTH, "2048")
                .body(Body::from(vec![7u8; 2048]))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let (status, body) = call(&app, "POST", &uri, Some(auth), Some(complete.clone())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["processing"], "started");
    let (_, body) = call(&app, "POST", &uri, Some(auth), Some(complete)).await;
    assert_eq!(body["processing"], "already-complete");

    // cap caps list / get
    let (status, list) = call(&app, "GET", "/api/v1/caps?limit=10", Some(auth), None).await;
    assert_eq!(status, StatusCode::OK);
    let caps = list["caps"].as_array().unwrap();
    assert_eq!(caps.len(), 1);
    assert_eq!(caps[0]["title"], "Demo take");
    assert_eq!(caps[0]["durationMs"], 3500.0);
    assert_eq!(caps[0]["status"]["overall"], "ready");
    assert_eq!(caps[0]["capabilities"]["delete"]["allowed"], true);
    assert!(list["nextCursor"].is_null());
    let (_, found) = call(&app, "GET", "/api/v1/caps?search=demo", Some(auth), None).await;
    assert_eq!(found["caps"].as_array().unwrap().len(), 1);
    let (_, none) = call(&app, "GET", "/api/v1/caps?search=nothing", Some(auth), None).await;
    assert!(none["caps"].as_array().unwrap().is_empty());

    // Another account's token cannot see it.
    let (other_key, _, _) = register(&app, "clioutsider").await;
    let other = format!("Bearer {other_key}");
    let (status, _) = call(
        &app,
        "GET",
        &format!("/api/v1/caps/{id}"),
        Some(&other),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // cap caps update
    let (status, updated) = call(
        &app,
        "PATCH",
        &format!("/api/v1/caps/{id}"),
        Some(auth),
        Some(json!({"title": "Renamed", "public": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["title"], "Renamed");
    assert_eq!(updated["public"], false);

    // cap caps download
    let (status, dl) = call(
        &app,
        "GET",
        &format!("/api/v1/caps/{id}/download"),
        Some(auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dl["fileName"], "Renamed.mp4");
    let media = dl["url"].as_str().unwrap().replace("http://test.local", "");
    let resp = app
        .clone()
        .oneshot(Request::builder().uri(media).body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Desktop API keys work as legacy v1 tokens.
    let legacy = format!("Bearer {api_key}");
    let (status, body) = call(&app, "GET", "/api/v1/auth/status", Some(&legacy), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["tokenKind"], "legacy");

    // cap caps delete
    let (status, op) = call(
        &app,
        "DELETE",
        &format!("/api/v1/caps/{id}"),
        Some(auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(op["state"], "succeeded");
    let (status, _) = call(
        &app,
        "GET",
        &format!("/api/v1/operations/{}", op["id"].as_str().unwrap()),
        Some(auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&app, "GET", &format!("/api/v1/caps/{id}"), Some(auth), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // cap auth logout
    let (status, body) = call(&app, "POST", "/api/v1/auth/revoke", Some(auth), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["revoked"], true);
    let (status, body) = call(&app, "GET", "/api/v1/auth/status", Some(auth), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "AUTH_REQUIRED");
}

#[tokio::test]
#[ignore]
async fn cli_scopes_are_enforced() {
    let app = app().await;
    let (_, _, username) = register(&app, "cliscope").await;
    let auth = cli_login(&app, &username, "caps:read").await;
    let (status, body) = call(
        &app,
        "POST",
        "/api/v1/uploads",
        Some(&auth),
        Some(json!({"fileName": "a.mp4", "contentType": "video/mp4"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "SCOPE_REQUIRED");
    let (status, body) = call(&app, "GET", "/api/v1/not-a-route", Some(&auth), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "NOT_FOUND");
    let (status, body) = call(&app, "GET", "/api/v1/caps", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "AUTH_REQUIRED");
}

#[tokio::test]
#[ignore]
async fn home_page_shows_connect_steps() {
    let app = app().await;
    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = body_text(resp).await;
    assert!(html.contains("Connect Cap Desktop"));
    assert!(html.contains("http://test.local"));
    assert!(html.contains("Database"));
}
