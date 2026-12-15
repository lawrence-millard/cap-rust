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
        ffprobe_path: "ffprobe".into(),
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

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    auth: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(auth) = auth {
        request = request.header(AUTHORIZATION, auth);
    }
    let request = match body {
        Some(body) => request
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    let resp = app.clone().oneshot(request).await.unwrap();
    let status = resp.status();
    let text = body_text(resp).await;
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

#[tokio::test]
#[ignore]
async fn gpui_desktop_reserves_ids_and_requires_existing() {
    let app = app().await;
    let (api_key, _, _) = register(&app, "gpui").await;
    let auth = format!("Bearer {api_key}");

    let (status, reserved) =
        call(&app, "GET", "/api/desktop/video/new-id", Some(&auth), None).await;
    assert_eq!(status, StatusCode::OK);
    let id = reserved["id"].as_str().unwrap().to_string();
    assert_eq!(id.len(), 15);
    assert!(cap_server::routes::desktop::is_cap_video_id(&id));

    let (status, body) = call(
        &app,
        "GET",
        &format!("/api/desktop/video/create?recordingMode=desktopMP4&videoId={id}&createWithId=true&requireExisting=true"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Video not found");

    let (status, created) = call(
        &app,
        "GET",
        &format!("/api/desktop/video/create?recordingMode=desktopMP4&videoId={id}&createWithId=true&name=Demo%20take&durationInSecs=12.5&width=1920&height=1080&fps=30"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(created["id"], id.as_str());
    assert_eq!(
        created["share_url"],
        format!("http://test.local/s/{id}").as_str()
    );

    let (status, _) = call(
        &app,
        "GET",
        &format!("/api/desktop/video/create?recordingMode=desktopMP4&videoId={id}&createWithId=true&requireExisting=true"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, video) = call(&app, "GET", &format!("/api/videos/{id}"), Some(&auth), None).await;
    assert_eq!(
        video["name"], "Demo take",
        "re-create must keep the name: {video}"
    );
    assert_eq!(video["duration"], 12.5);
    assert_eq!(video["width"], 1920);
    assert_eq!(video["height"], 1080);
    assert_eq!(video["fps"], 30.0);

    let (status, body) = call(
        &app,
        "GET",
        "/api/desktop/video/create?recordingMode=desktopMP4&videoId=not-a-cap-id&createWithId=true",
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "invalid_video_id");

    // Legacy UUID ids still work on a retry, even with createWithId.
    let legacy = uuid::Uuid::new_v4().to_string();
    for suffix in ["", "&createWithId=true&requireExisting=true"] {
        let (status, _) = call(
            &app,
            "GET",
            &format!("/api/desktop/video/create?recordingMode=desktopMP4&videoId={legacy}{suffix}"),
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    let (other_key, _, _) = register(&app, "other-gpui").await;
    let (status, _) = call(
        &app,
        "GET",
        &format!("/api/desktop/video/create?videoId={id}&createWithId=true"),
        Some(&format!("Bearer {other_key}")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = call(
        &app,
        "POST",
        "/api/desktop/screenshot/replaced",
        Some(&auth),
        Some(serde_json::json!({ "videoId": id })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = call(
        &app,
        "POST",
        "/api/desktop/screenshot/replaced",
        Some(&auth),
        Some(serde_json::json!({ "videoId": "missing" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Video not found");
}

#[tokio::test]
#[ignore]
async fn gpui_sign_in_state_is_validated_and_echoed() {
    let app = app().await;
    let (status, _) = call(
        &app,
        "GET",
        "/api/desktop/session/request?type=api_key&state=x",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let state = "abcdefghijklmnopqrstuvwxyz012345";
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/desktop/session/request?type=api_key&port=4280&platform=web&state={state}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let page = body_text(resp).await;
    assert!(page.contains(&format!(r#"name="state" value="{state}""#)));

    let username = format!("st-{}", &uuid::Uuid::new_v4().to_string()[..8]);
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/desktop/session/request")
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "action=register&username={username}&password=test1234&port=4280&state={state}"
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    let location = resp
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(location.starts_with("http://127.0.0.1:4280/?type=api_key&api_key="));
    assert!(location.ends_with(&format!("&state={state}")), "{location}");

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/desktop/session/request")
                .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!(
                    "action=login&username={username}&password=test1234&port=0"
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    let location = resp.headers().get("location").unwrap().to_str().unwrap();
    assert!(location.starts_with("cap-desktop://signin?"), "{location}");
}

#[tokio::test]
#[ignore]
async fn gpui_desktop_side_endpoints() {
    let app = app().await;
    let (api_key, _, _) = register(&app, "gpuiside").await;
    let auth = format!("Bearer {api_key}");
    let boundary = "capboundary";
    let multipart = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"log\"\r\n\r\nhello\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"os\"\r\n\r\nmacos\r\n--{boundary}--\r\n"
    );
    for token in [None, Some(auth.as_str())] {
        let mut request = Request::builder()
            .method("POST")
            .uri("/api/desktop/logs")
            .header(
                CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            );
        if let Some(token) = token {
            request = request.header(AUTHORIZATION, token);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::from(multipart.clone())).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
    let (status, shot) = call(
        &app,
        "GET",
        "/api/desktop/video/create?isScreenshot=true",
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, result) = call(
        &app,
        "POST",
        "/api/desktop/screenshot/replaced",
        Some(&auth),
        Some(serde_json::json!({"videoId": shot["id"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["invalidated"], false);
    let (status, capabilities) = call(
        &app,
        "GET",
        "/api/desktop/meetings/capabilities",
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for feature in ["transcription", "notes", "noteSharing"] {
        assert_eq!(capabilities[feature], false);
    }
    for uri in [
        "/api/desktop/storage/integrations",
        "/api/desktop/s3/config/get",
    ] {
        let (status, result) = call(&app, "GET", uri, Some(&auth), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(result["managedByOrganization"]["name"].is_string());
    }
    for (method, uri) in [
        ("POST", "/api/desktop/s3/config"),
        ("POST", "/api/desktop/s3/config/test"),
        ("DELETE", "/api/desktop/s3/config/delete"),
        ("POST", "/api/desktop/storage/set-active"),
        ("POST", "/api/desktop/storage/google-drive/connect"),
        ("DELETE", "/api/desktop/storage/google-drive/disconnect"),
    ] {
        let (status, result) =
            call(&app, method, uri, Some(&auth), Some(serde_json::json!({}))).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
        assert_eq!(result["error"], "storage_managed_by_server");
        let (status, _) = call(&app, method, uri, None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
    }
}

#[tokio::test]
#[ignore]
async fn gpui_plan_reports_recording_limit_for_both_plans() {
    for upgraded in [true, false] {
        let mut config = test_config();
        config.plan_upgraded = upgraded;
        let app = app_with_config(config).await;
        let (key, _, _) = register(&app, "gpuiplan").await;
        let auth = format!("Bearer {key}");
        let (status, plan) = call(
            &app,
            "GET",
            "/api/desktop/plan?videoId=0123456789abcdf",
            Some(&auth),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(plan["upgraded"], upgraded);
        assert_eq!(plan["recording_limit_applies"], !upgraded);
        for uri in ["/api/desktop/plan", "/api/desktop/plan?videoId="] {
            let (status, plan) = call(&app, "GET", uri, Some(&auth), None).await;
            assert_eq!(status, StatusCode::OK);
            assert!(plan.get("recording_limit_applies").is_none());
        }
    }
}

fn ffmpeg_available() -> bool {
    ["ffmpeg", "ffprobe"].iter().all(|tool| {
        std::process::Command::new(tool)
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

async fn wait_for_verification(
    app: &axum::Router,
    auth: &str,
    body: &Value,
) -> (StatusCode, Value) {
    for _ in 0..300 {
        let (status, response) = call(
            app,
            "POST",
            "/api/upload/recording-complete",
            Some(auth),
            Some(body.clone()),
        )
        .await;
        if response["status"] != "verifying" {
            return (status, response);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("verification did not finish");
}

#[tokio::test]
#[ignore]
async fn gpui_mp4_upload_is_verified_before_desktop_deletes_it() {
    if !ffmpeg_available() {
        eprintln!("skipping: ffmpeg/ffprobe not installed");
        return;
    }
    let app = app().await;
    let (api_key, _, _) = register(&app, "verify").await;
    let auth = format!("Bearer {api_key}");

    let (_, reserved) = call(&app, "GET", "/api/desktop/video/new-id", Some(&auth), None).await;
    let id = reserved["id"].as_str().unwrap().to_string();
    let (status, _) = call(
        &app,
        "GET",
        &format!(
            "/api/desktop/video/create?recordingMode=desktopMP4&videoId={id}&createWithId=true"
        ),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let dir = std::env::temp_dir().join(format!("cap-verify-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let mp4 = dir.join("take.mp4");
    let made = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=2:size=160x120:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=2",
            "-shortest",
            "-c:v",
            "mpeg4",
            "-c:a",
            "aac",
        ])
        .arg(&mp4)
        .status()
        .unwrap();
    assert!(made.success());
    let bytes = std::fs::read(&mp4).unwrap();

    let (status, initiated) = call(
        &app,
        "POST",
        "/api/upload/multipart/initiate",
        Some(&auth),
        Some(serde_json::json!({ "videoId": id, "subpath": "result.mp4", "contentType": "video/mp4" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{initiated}");
    let upload_id = initiated["uploadId"].as_str().unwrap().to_string();
    let (status, presigned) = call(
        &app,
        "POST",
        "/api/upload/multipart/presign-part",
        Some(&auth),
        Some(serde_json::json!({ "videoId": id, "subpath": "result.mp4", "uploadId": upload_id, "partNumber": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{presigned}");
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri(presigned["presignedUrl"].as_str().unwrap())
                .header(header::CONTENT_LENGTH, bytes.len().to_string())
                .body(Body::from(bytes.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let etag = resp
        .headers()
        .get(header::ETAG)
        .expect("part upload returns an ETag")
        .to_str()
        .unwrap()
        .trim_matches('"')
        .to_string();
    assert!(!etag.is_empty());

    let (status, completed) = call(
        &app,
        "POST",
        "/api/upload/multipart/complete",
        Some(&auth),
        Some(serde_json::json!({
            "videoId": id, "subpath": "result.mp4", "uploadId": upload_id,
            "parts": [{ "partNumber": 1, "etag": etag, "size": bytes.len() }],
            "durationInSecs": 2.0, "width": 160, "height": 120, "fps": 10.0
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{completed}");
    let identity = completed["objectIdentity"].as_str().unwrap().to_string();
    assert!(identity.starts_with("\"sha256-") && identity.ends_with('"'));

    let request = serde_json::json!({
        "videoId": id,
        "verification": {
            "version": 1,
            "artifact": { "kind": "mp4", "fileSize": bytes.len(), "duration": 2.0, "objectIdentity": identity },
            "requiredAudio": true
        }
    });
    let (status, verified) = wait_for_verification(&app, &auth, &request).await;
    assert_eq!(status, StatusCode::OK, "{verified}");
    assert_eq!(verified["success"], true);
    assert_eq!(verified["status"], "verified");
    let receipt = &verified["verification"];
    assert_eq!(receipt["videoId"], id.as_str());
    assert_eq!(receipt["artifact"], request["verification"]["artifact"]);
    assert_eq!(receipt["fileSize"], bytes.len());
    assert_eq!(receipt["hasAudio"], true);
    assert_eq!(receipt["fullDecode"], true);
    assert_eq!(receipt["requiredAudioVerified"], true);

    let mut wrong = request.clone();
    wrong["verification"]["artifact"]["objectIdentity"] = Value::from("\"sha256-other\"");
    let (status, rejected) = wait_for_verification(&app, &auth, &wrong).await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    assert_eq!(rejected["status"], "reupload-required");

    let (status, missing) = call(
        &app,
        "POST",
        "/api/upload/recording-complete",
        Some(&auth),
        Some(serde_json::json!({ "videoId": "nope" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"], "Video not found");

    std::fs::remove_dir_all(&dir).ok();
}
