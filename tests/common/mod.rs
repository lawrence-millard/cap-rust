//! Shared harness for the Postgres-backed integration tests.
#![allow(dead_code)]

pub use axum::body::Body;
pub use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
pub use axum::http::{Request, StatusCode, header};
pub use cap_server::config::Config;
pub use cap_server::routes::router;
pub use cap_server::state::AppState;
pub use http_body_util::BodyExt;
pub use serde_json::Value;
pub use std::sync::Arc;
pub use tower::ServiceExt;

pub fn test_config() -> Config {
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

pub async fn app() -> axum::Router {
    app_with_config(test_config()).await
}

pub async fn app_with_config(config: Config) -> axum::Router {
    let state = Arc::new(AppState::new(config).await.expect("init app state"));
    sqlx::migrate!("./migrations")
        .run(&state.db)
        .await
        .expect("migrations");
    router(state)
}

pub async fn upload_result_mp4(app: &axum::Router, auth: &str, video_id: &str) {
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

pub async fn body_text(resp: axum::response::Response) -> String {
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    String::from_utf8_lossy(&bytes).to_string()
}

pub async fn json_body(resp: axum::response::Response) -> Value {
    serde_json::from_str(&body_text(resp).await).expect("valid json")
}

/// Register a fresh user, return (api_key, user_id, username).
pub async fn register(app: &axum::Router, username: &str) -> (String, String, String) {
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

pub async fn call(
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
