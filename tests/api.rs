// Integration tests against a real Postgres.
//
// These are ignored by default because they need DATABASE_URL pointing at a
// scratch database (the schema is created fresh and can be destroyed). Run with:
//
//   DATABASE_URL=postgres://... cargo test -- --ignored
//
// The tests use a single shared app instance; the DB is wiped between tests.
use axum::body::Body;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{Request, StatusCode, header};
use cap_server::config::Config;
use cap_server::routes::router;
use cap_server::state::AppState;
use http_body_util::BodyExt;
use serde_json::Value;
use std::sync::Arc;
use tower::ServiceExt;

fn test_config() -> Config {
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL required");
    Config {
        database_url,
        web_url: "http://test.local".into(),
        cap_signups: true,
        jwt_ttl_secs: 3600,
        storage_dir: std::env::temp_dir().join(format!("cap-rust-tests-{}", uuid::Uuid::new_v4())),
        port: 8080,
        sign_secret: "test-secret-test-secret-test-secret".into(),
        ffmpeg_path: "ffmpeg".into(),
        plan_upgraded: true,
        db_max_connections: 5,
        storage_backend: cap_server::config::StorageBackend::Local,
        s3: None,
        cors_origins: Vec::new(),
        video_default_public: true,
    }
}

async fn app() -> axum::Router {
    app_with_config(test_config()).await
}

async fn app_with_config(config: Config) -> axum::Router {
    let state = Arc::new(AppState::new(config).await.expect("init app state"));
    sqlx::migrate!("./migrations")
        .run(&state.db)
        .await
        .expect("migrations");
    router(state)
}

async fn upload_result_mp4(app: &axum::Router, auth: &str, video_id: &str) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/upload/signed")
                .header(AUTHORIZATION, auth)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"videoId": video_id, "subpath": "result.mp4"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let upload_url = json_body(resp).await["presignedPutData"]["url"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(&upload_url)
                .header(CONTENT_TYPE, "video/mp4")
                .header(header::CONTENT_LENGTH, "1024")
                .body(Body::from(vec![0u8; 1024]))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

async fn body_text(resp: axum::response::Response) -> String {
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    String::from_utf8_lossy(&bytes).to_string()
}

async fn json_body(resp: axum::response::Response) -> Value {
    serde_json::from_str(&body_text(resp).await).expect("valid json")
}

/// Register a fresh user, return (api_key, user_id, username).
async fn register(app: &axum::Router, username: &str) -> (String, String, String) {
    let username = format!("{username}-{}", &uuid::Uuid::new_v4().to_string()[..8]);
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/register")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"username": username, "password": "test1234"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v = json_body(resp).await;
    let token = v["token"].as_str().unwrap().to_string();
    let user_id = v["user"]["id"].as_str().unwrap().to_string();
    // exchange JWT for an api key via the session flow so both paths are covered
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/desktop/session/request")
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "action=login&username={username}&password=test1234&port=9999"
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    let loc = resp
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let api_key = loc
        .split("api_key=")
        .nth(1)
        .and_then(|s| s.split('&').next())
        .unwrap()
        .to_string();
    let _ = token;
    (api_key, user_id, username)
}

#[tokio::test]
#[ignore]
async fn health_check() {
    let app = app().await;
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v = json_body(resp).await;
    assert_eq!(v["status"], "ok");
}

#[tokio::test]
#[ignore]
async fn unauthenticated_requests_rejected() {
    let app = app().await;
    for uri in [
        "/api/desktop/plan",
        "/api/desktop/user/profile",
        "/api/desktop/video/create",
    ] {
        let resp = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "expected 401 for {uri}"
        );
    }
}

#[tokio::test]
#[ignore]
async fn register_and_login_roundtrip() {
    let app = app().await;
    let (api_key, _, username) = register(&app, "alice").await;

    // wrong password rejected
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"username": username, "password": "wrongpass"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // successful login
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"username": username, "password": "test1234"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(json_body(resp).await["token"].as_str().is_some());

    // duplicate register rejected
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/register")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"username": username, "password": "test1234"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // oversized password rejected
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/auth/register")
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "username": format!("bigpw-{}", &uuid::Uuid::new_v4().to_string()[..8]),
                        "password": "x".repeat(1025)
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // api key works for desktop endpoints
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/desktop/plan")
                .header(AUTHORIZATION, format!("Bearer {api_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
#[ignore]
async fn video_lifecycle_upload_and_playback() {
    let app = app().await;
    let (api_key, _, _) = register(&app, "bob").await;
    let auth = format!("Bearer {api_key}");

    // create video
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/desktop/video/create?recordingMode=desktopMP4&name=test")
                .header(AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let video_id = json_body(resp).await["id"].as_str().unwrap().to_string();

    // get signed put url
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/upload/signed")
                .header(AUTHORIZATION, &auth)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"videoId": video_id, "subpath": "result.mp4"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let upload_url = json_body(resp).await["presignedPutData"]["url"]
        .as_str()
        .unwrap()
        .to_string();

    // upload bytes
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(&upload_url)
                .header(CONTENT_TYPE, "video/mp4")
                .header(header::CONTENT_LENGTH, "1024")
                .body(Body::from(vec![0u8; 1024]))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // share page loads
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/s/{video_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // playlist redirects to signed media
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/playlist?videoId={video_id}&videoType=mp4"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let media_url = resp
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // full GET
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&media_url)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("public, max-age=31536000, immutable")
    );

    // range request -> 206 partial
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&media_url)
                .header(header::RANGE, "bytes=0-99")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);

    // unsatisfiable range -> 416
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&media_url)
                .header(header::RANGE, "bytes=999999-9999999")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::RANGE_NOT_SATISFIABLE);
}

#[tokio::test]
#[ignore]
async fn ownership_enforced() {
    let app = app().await;
    let (alice_key, _, _) = register(&app, "carol").await;
    let (bob_key, _, _) = register(&app, "dave").await;

    // carol creates a video
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/desktop/video/create?recordingMode=desktopMP4")
                .header(AUTHORIZATION, format!("Bearer {alice_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let video_id = json_body(resp).await["id"].as_str().unwrap().to_string();

    // dave cannot delete carol's video
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/desktop/video/delete?videoId={video_id}"))
                .header(AUTHORIZATION, format!("Bearer {bob_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // dave cannot upload to carol's video
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/upload/signed")
                .header(AUTHORIZATION, format!("Bearer {bob_key}"))
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"videoId": video_id, "subpath": "result.mp4"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
#[ignore]
async fn video_status_endpoint() {
    let app = app().await;
    let (api_key, _, _) = register(&app, "erin").await;
    let auth = format!("Bearer {api_key}");

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/desktop/video/create?recordingMode=desktopSegments")
                .header(AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let video_id = json_body(resp).await["id"].as_str().unwrap().to_string();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/desktop/video/status?videoId={video_id}"))
                .header(AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v = json_body(resp).await;
    // not yet muxing -> null status
    assert!(v["muxStatus"].is_null() || v["muxStatus"] == "error");
}

#[tokio::test]
#[ignore]
async fn path_traversal_rejected_on_upload() {
    let app = app().await;
    let (api_key, _, _) = register(&app, "frank").await;
    let auth = format!("Bearer {api_key}");

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/upload/signed")
                .header(AUTHORIZATION, &auth)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"videoId": "x", "subpath": "../evil"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore]
async fn video_default_public_false_sets_private_access_mode() {
    let mut config = test_config();
    config.video_default_public = false;
    let app = app_with_config(config).await;
    let (api_key, _, _) = register(&app, "dave").await;
    let auth = format!("Bearer {api_key}");

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/desktop/video/create?recordingMode=desktopMP4&name=private-by-default")
                .header(AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let video_id = json_body(resp).await["id"].as_str().unwrap().to_string();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/videos/{video_id}"))
                .header(AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json_body(resp).await;
    assert_eq!(body["public"], false);
    assert_eq!(body["accessMode"], "private");
}

#[tokio::test]
#[ignore]
async fn password_access_gates_share_and_playlist() {
    let app = app().await;
    let (api_key, _, _) = register(&app, "gina").await;
    let auth = format!("Bearer {api_key}");

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/desktop/video/create?recordingMode=desktopMP4&name=secret")
                .header(AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let video_id = json_body(resp).await["id"].as_str().unwrap().to_string();
    upload_result_mp4(&app, &auth, &video_id).await;

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/videos/{video_id}/access"))
                .header(AUTHORIZATION, &auth)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"mode": "password", "password": "hunter2!!"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/s/{video_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let html = body_text(resp).await;
    assert!(html.contains("Password protected"));

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/playlist?videoId={video_id}&videoType=mp4"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/public/videos/{video_id}/access/unlock"))
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"password": "hunter2!!"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/playlist?videoId={video_id}&videoType=mp4"))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);

    // Rotating the password bumps the cookie epoch; the old cookie must stop working.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/videos/{video_id}/access"))
                .header(AUTHORIZATION, &auth)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"mode": "password", "password": "hunter2!!"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/playlist?videoId={video_id}&videoType=mp4"))
                .header(header::COOKIE, &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore]
async fn downloads_enabled_blocks_explicit_download_query() {
    let app = app().await;
    let (api_key, _, _) = register(&app, "hank").await;
    let auth = format!("Bearer {api_key}");

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/desktop/video/create?recordingMode=desktopMP4")
                .header(AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let video_id = json_body(resp).await["id"].as_str().unwrap().to_string();
    upload_result_mp4(&app, &auth, &video_id).await;

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/videos/{video_id}/collaboration"))
                .header(AUTHORIZATION, &auth)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"downloadsEnabled": false}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/playlist?videoId={video_id}&videoType=mp4&download=true"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Streaming playlist without download=true remains allowed for public videos.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/playlist?videoId={video_id}&videoType=mp4"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/s/{video_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(body_text(resp).await.contains("nodownload"));
}

#[tokio::test]
#[ignore]
async fn desktop_delete_missing_and_invalid_create_id() {
    let app = app().await;
    let (api_key, _, _) = register(&app, "ivy").await;
    let auth = format!("Bearer {api_key}");

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/desktop/video/delete?videoId=does-not-exist")
                .header(AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/desktop/video/create?videoId=bad/id&recordingMode=desktopMP4")
                .header(AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/desktop/video/create?videoId=.&recordingMode=desktopMP4")
                .header(AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore]
async fn private_media_uses_private_cache_control() {
    let app = app().await;
    let (api_key, _, _) = register(&app, "jade").await;
    let auth = format!("Bearer {api_key}");

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/desktop/video/create?recordingMode=desktopMP4")
                .header(AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let video_id = json_body(resp).await["id"].as_str().unwrap().to_string();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri(format!("/api/videos/{video_id}/access"))
                .header(AUTHORIZATION, &auth)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"mode": "private"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/upload/signed")
                .header(AUTHORIZATION, &auth)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"videoId": video_id, "subpath": "result.mp4"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let upload_url = json_body(resp).await["presignedPutData"]["url"]
        .as_str()
        .unwrap()
        .to_string();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(&upload_url)
                .header(CONTENT_TYPE, "video/mp4")
                .header(header::CONTENT_LENGTH, "64")
                .body(Body::from(vec![1u8; 64]))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/videos/{video_id}/download"))
                .header(AUTHORIZATION, &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT);
    let media_url = resp
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(&media_url)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-store")
    );
}

async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    auth: Option<&str>,
    content_type: Option<&str>,
    body: Body,
) -> axum::response::Response {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(auth) = auth {
        req = req.header(AUTHORIZATION, auth);
    }
    if let Some(content_type) = content_type {
        req = req.header(CONTENT_TYPE, content_type);
    }
    app.clone().oneshot(req.body(body).unwrap()).await.unwrap()
}

fn is_cap_id(id: &str) -> bool {
    id.len() == 15
        && id
            .bytes()
            .all(|b| b"0123456789abcdefghjkmnpqrstvwxyz".contains(&b))
}

/// The upload sequence Cap Desktop (GPUI) runs: reserve an id, create with it,
/// retry with requireExisting, and the plan check for that recording.
#[tokio::test]
#[ignore]
async fn gpui_desktop_reserved_id_upload_flow() {
    let app = app().await;
    let (api_key, _, _) = register(&app, "gpui").await;
    let auth = format!("Bearer {api_key}");

    let resp = send(
        &app,
        "GET",
        "/api/desktop/video/new-id",
        Some(&auth),
        None,
        Body::empty(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let id = json_body(resp).await["id"].as_str().unwrap().to_string();
    assert!(is_cap_id(&id), "{id}");

    // A retry for a recording the server never saw (or the owner deleted).
    let resp = send(
        &app,
        "GET",
        &format!("/api/desktop/video/create?recordingMode=desktopMP4&videoId={id}&createWithId=true&requireExisting=true"),
        Some(&auth),
        None,
        Body::empty(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert!(body_text(resp).await.contains("Video not found"));

    let resp = send(
        &app,
        "GET",
        &format!("/api/desktop/video/create?recordingMode=desktopMP4&videoId={id}&createWithId=true&name=Demo&durationInSecs=12.5&width=1920&height=1080&fps=30"),
        Some(&auth),
        None,
        Body::empty(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = json_body(resp).await;
    assert_eq!(v["id"], id.as_str());
    assert_eq!(v["share_url"], format!("http://test.local/s/{id}"));

    // Re-create without a name keeps the existing name.
    let resp = send(
        &app,
        "GET",
        &format!("/api/desktop/video/create?recordingMode=desktopMP4&videoId={id}&createWithId=true&requireExisting=true"),
        Some(&auth),
        None,
        Body::empty(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = send(
        &app,
        "GET",
        &format!("/api/videos/{id}"),
        Some(&auth),
        None,
        Body::empty(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(json_body(resp).await["name"], "Demo");

    // A reserved id must use Cap's format when it creates a new row.
    let resp = send(
        &app,
        "GET",
        "/api/desktop/video/create?recordingMode=desktopMP4&videoId=not-a-cap-id&createWithId=true",
        Some(&auth),
        None,
        Body::empty(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(body_text(resp).await.contains("invalid_video_id"));

    let resp = send(
        &app,
        "GET",
        &format!("/api/desktop/plan?videoId={id}"),
        Some(&auth),
        None,
        Body::empty(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = json_body(resp).await;
    assert_eq!(v["upgraded"], true);
    assert_eq!(v["recording_limit_applies"], false);

    let resp = send(
        &app,
        "GET",
        "/api/desktop/plan",
        Some(&auth),
        None,
        Body::empty(),
    )
    .await;
    assert!(
        json_body(resp)
            .await
            .get("recording_limit_applies")
            .is_none()
    );

    // Another user cannot claim the id.
    let (other_key, _, _) = register(&app, "gpui-other").await;
    let resp = send(
        &app,
        "GET",
        &format!(
            "/api/desktop/video/create?recordingMode=desktopMP4&videoId={id}&createWithId=true"
        ),
        Some(&format!("Bearer {other_key}")),
        None,
        Body::empty(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
#[ignore]
async fn gpui_desktop_side_endpoints() {
    let app = app().await;
    let (api_key, _, _) = register(&app, "gpuiside").await;
    let auth = format!("Bearer {api_key}");

    // Logs: multipart form, auth optional.
    let boundary = "capboundary";
    let multipart = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"log\"\r\n\r\nhello\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"os\"\r\n\r\nmacos\r\n--{boundary}--\r\n"
    );
    let ct = format!("multipart/form-data; boundary={boundary}");
    for auth in [None, Some(auth.as_str())] {
        let resp = send(
            &app,
            "POST",
            "/api/desktop/logs",
            auth,
            Some(&ct),
            Body::from(multipart.clone()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // Screenshot replaced: 400 for a recording, 200 for a screenshot, 404 for unknown.
    let resp = send(
        &app,
        "GET",
        "/api/desktop/video/create?recordingMode=desktopMP4",
        Some(&auth),
        None,
        Body::empty(),
    )
    .await;
    let video = json_body(resp).await["id"].as_str().unwrap().to_string();
    let resp = send(
        &app,
        "GET",
        "/api/desktop/video/create?recordingMode=desktopMP4&isScreenshot=true",
        Some(&auth),
        None,
        Body::empty(),
    )
    .await;
    let shot = json_body(resp).await["id"].as_str().unwrap().to_string();
    for (id, expected) in [
        (video.as_str(), StatusCode::BAD_REQUEST),
        (shot.as_str(), StatusCode::OK),
        ("zzzzzzzzzzzzzzz", StatusCode::NOT_FOUND),
    ] {
        let resp = send(
            &app,
            "POST",
            "/api/desktop/screenshot/replaced",
            Some(&auth),
            Some("application/json"),
            Body::from(serde_json::json!({"videoId": id}).to_string()),
        )
        .await;
        assert_eq!(resp.status(), expected, "{id}");
    }

    let resp = send(
        &app,
        "GET",
        "/api/desktop/meetings/capabilities",
        Some(&auth),
        None,
        Body::empty(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v = json_body(resp).await;
    assert_eq!(v["transcription"], false);
    assert_eq!(v["notes"], false);

    let resp = send(
        &app,
        "GET",
        "/api/desktop/storage/integrations",
        Some(&auth),
        None,
        Body::empty(),
    )
    .await;
    assert!(json_body(resp).await["managedByOrganization"]["name"].is_string());
    let resp = send(
        &app,
        "POST",
        "/api/desktop/s3/config",
        Some(&auth),
        Some("application/json"),
        Body::from("{}"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let resp = send(
        &app,
        "POST",
        "/api/desktop/storage/google-drive/connect",
        Some(&auth),
        None,
        Body::empty(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
#[ignore]
async fn desktop_sign_in_state_round_trip() {
    let app = app().await;
    // Cap Desktop's probe: malformed state is 400, well-formed is not.
    let resp = send(
        &app,
        "GET",
        "/api/desktop/session/request?type=api_key&state=x",
        None,
        None,
        Body::empty(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let state = "abcdefghijklmnopqrstuvwxyz012345";
    let resp = send(
        &app,
        "GET",
        &format!(
            "/api/desktop/session/request?type=api_key&port=4280&platform=desktop&state={state}"
        ),
        None,
        None,
        Body::empty(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        body_text(resp)
            .await
            .contains(&format!("name=\"state\" value=\"{state}\""))
    );

    let username = format!("st-{}", &uuid::Uuid::new_v4().to_string()[..8]);
    let resp = send(
        &app,
        "POST",
        "/api/desktop/session/request",
        None,
        Some("application/x-www-form-urlencoded"),
        Body::from(format!(
            "action=register&username={username}&password=test1234&port=4280&state={state}"
        )),
    )
    .await;
    let loc = resp
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        loc.starts_with("http://127.0.0.1:4280/?type=api_key&api_key="),
        "{loc}"
    );
    assert!(loc.ends_with(&format!("&state={state}")), "{loc}");
}
