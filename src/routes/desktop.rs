use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Json;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::auth::{CurrentUser, OptionalUser};
use crate::error::ApiError;
use crate::routes::upload::{self, get_now};
use crate::routes::videos::delete_owned_video;
use crate::state::AppState;

const VIDEO_CREATE_SQL: &str =
    "INSERT INTO videos (id, owner_id, name, source, public, is_screenshot, duration, width, height, fps, created_at, storage_backend)
     VALUES ($1, $2, COALESCE($13, $3), $4, $12, $5, $6, $7, $8, $9, to_timestamp($10), $11)
     ON CONFLICT (id) DO UPDATE
     SET name = COALESCE($13, videos.name), source = $4, is_screenshot = $5,
         duration = COALESCE($6, videos.duration), width = COALESCE($7, videos.width),
         height = COALESCE($8, videos.height), fps = COALESCE($9, videos.fps)
     WHERE videos.owner_id = EXCLUDED.owner_id
     RETURNING id";

/// Cap's video id alphabet (lowercase, no i/l/o/u) and length.
const VIDEO_ID_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";
const VIDEO_ID_LEN: usize = 15;

/// A Cap-style 15-character video id.
pub fn new_video_id() -> String {
    use argon2::password_hash::rand_core::{OsRng, RngCore};
    let mut bytes = [0u8; VIDEO_ID_LEN];
    OsRng.fill_bytes(&mut bytes);
    bytes
        .iter()
        .map(|b| VIDEO_ID_ALPHABET[(b & 31) as usize] as char)
        .collect()
}

pub fn is_cap_video_id(id: &str) -> bool {
    id.len() == VIDEO_ID_LEN && id.bytes().all(|b| VIDEO_ID_ALPHABET.contains(&b))
}

fn flag(value: Option<&str>) -> bool {
    matches!(value, Some("true") | Some("1"))
}

const STORAGE_MANAGER_NAME: &str = "your Cap server";

fn default_video_name(is_screenshot: bool) -> String {
    let kind = if is_screenshot {
        "Screenshot"
    } else {
        "Recording"
    };
    format!("Cap {kind} - {}", chrono::Utc::now().format("%-d %B %Y"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct VideoCreateQuery {
    pub recording_mode: Option<String>,
    pub video_id: Option<String>,
    pub is_screenshot: Option<String>,
    pub create_with_id: Option<String>,
    pub require_existing: Option<String>,
    pub name: Option<String>,
    pub duration_in_secs: Option<f64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub fps: Option<f64>,
    pub org_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct VideoProgressBody {
    pub video_id: String,
    pub uploaded: i64,
    pub total: i64,
    pub updated_at: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoDeleteQuery {
    pub video_id: String,
}

pub async fn user_profile(user: CurrentUser) -> Json<Value> {
    Json(json!({
        "name": user.0.name,
        "email": user.0.email,
        "username": user.0.username,
        "imageUrl": null,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanQuery {
    pub video_id: Option<String>,
}

pub async fn plan(
    _user: CurrentUser,
    State(state): State<Arc<AppState>>,
    Query(query): Query<PlanQuery>,
) -> Json<Value> {
    let upgraded = state.config.plan_upgraded;
    let mut body = json!({
        "upgraded": upgraded,
        "stripeSubscriptionStatus": if upgraded { Some("active") } else { None },
    });
    if query.video_id.is_some_and(|id| !id.is_empty()) {
        body["recording_limit_applies"] = json!(!upgraded);
    }
    Json(body)
}

pub async fn organizations(_user: CurrentUser) -> Json<Value> {
    Json(json!([]))
}

pub async fn s3_config_get(state: State<Arc<AppState>>, _user: CurrentUser) -> Json<Value> {
    Json(json!({
        "config": {
            "provider": "s3",
            "accessKeyId": "",
            "secretAccessKey": "",
            "endpoint": state.config.web_url,
            "bucketName": "cap",
            "region": "auto",
        },
        "source": "default",
        "managedByOrganization": { "name": STORAGE_MANAGER_NAME },
    }))
}

pub async fn storage_integrations(_user: CurrentUser) -> Json<Value> {
    Json(json!({
        "activeProvider": "s3",
        "managedByOrganization": { "name": STORAGE_MANAGER_NAME },
        "googleDrive": {
            "id": null,
            "connected": false,
            "active": false,
            "status": null,
            "displayName": null,
            "storageQuota": null,
        },
    }))
}

/// A recording row to create (or refresh, for the same owner).
pub(crate) struct NewVideo<'a> {
    pub id: &'a str,
    pub recording_mode: &'a str,
    pub is_screenshot: bool,
    pub name: Option<&'a str>,
    pub duration_secs: Option<f64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub fps: Option<f64>,
}

/// Insert a recording, or refresh it when the caller already owns that id.
/// Returns `false` when the id belongs to someone else.
pub(crate) async fn upsert_video(
    state: &AppState,
    owner_id: &str,
    video: NewVideo<'_>,
) -> Result<bool, ApiError> {
    let source = json!({ "type": video.recording_mode });
    let created_id = sqlx::query_scalar::<_, String>(VIDEO_CREATE_SQL)
        .bind(video.id)
        .bind(owner_id)
        .bind(default_video_name(video.is_screenshot))
        .bind(&source)
        .bind(video.is_screenshot)
        .bind(video.duration_secs)
        .bind(video.width)
        .bind(video.height)
        .bind(video.fps)
        .bind(get_now())
        .bind(state.config.storage_backend_name())
        .bind(state.config.video_default_public)
        .bind(video.name)
        .fetch_optional(&state.db)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(created_id.is_some())
}

pub async fn video_create(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Query(query): Query<VideoCreateQuery>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;

    let video_id = if let Some(ref vid) = query.video_id {
        upload::validate_component(vid, "videoId")?;
        vid.clone()
    } else {
        new_video_id()
    };

    let recording_mode = query.recording_mode.as_deref().unwrap_or("desktopMP4");
    let is_screenshot = query.is_screenshot.as_deref() == Some("true");
    if state.config.storage_backend_name() == "s3" {
        if is_screenshot {
            return Err(ApiError::BadRequest(
                "S3 screenshot creation is not supported".into(),
            ));
        }
        if recording_mode != "desktopMP4" {
            return Err(ApiError::BadRequest(
                "S3 supports only desktopMP4 recording creation".into(),
            ));
        }
    }

    if query.video_id.is_some() {
        let exists = sqlx::query_scalar::<_, String>("SELECT owner_id FROM videos WHERE id = $1")
            .bind(&video_id)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        match exists {
            None if flag(query.require_existing.as_deref()) => {
                return Err(ApiError::VideoNotFound);
            }
            Some(owner) if owner != user.user_id() => return Err(ApiError::Forbidden),
            Some(_) => {}
            // Existing videos may still have legacy UUID ids.
            None if flag(query.create_with_id.as_deref()) && !is_cap_video_id(&video_id) => {
                return Err(ApiError::BadRequest("invalid_video_id".into()));
            }
            None => {}
        }
    }

    let explicit_name = query
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    if explicit_name.as_ref().is_some_and(|n| n.len() > 200) {
        return Err(ApiError::BadRequest("name must be 1-200 bytes".into()));
    }
    let created = upsert_video(
        &state,
        user.user_id(),
        NewVideo {
            id: &video_id,
            recording_mode,
            is_screenshot,
            name: explicit_name.as_deref(),
            duration_secs: query.duration_in_secs,
            width: query.width,
            height: query.height,
            fps: query.fps,
        },
    )
    .await?;
    if !created {
        return Err(ApiError::Forbidden);
    }

    if !is_screenshot {
        sqlx::query(
            "INSERT INTO video_uploads (video_id, mode) VALUES ($1, 'singlepart') ON CONFLICT (video_id) DO NOTHING",
        )
        .bind(&video_id)
        .execute(&state.db)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    }

    Ok(Json(json!({
        "id": video_id,
        "share_url": format!("{}/s/{}", state.config.web_url, video_id),
        "user_id": user.user_id(),
        "aws_region": "n/a",
        "aws_bucket": "n/a",
    }))
    .into_response())
}

/// GET /api/desktop/video/new-id — reserve an id before the record exists
/// (Cap Desktop creates it later with `createWithId=true`).
pub async fn video_new_id(_user: CurrentUser) -> Json<Value> {
    Json(json!({ "id": new_video_id() }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotReplacedBody {
    pub video_id: String,
}

/// POST /api/desktop/screenshot/replaced — Cap Desktop re-uploaded a
/// screenshot under the same id. Signed media URLs change on every render and
/// there is no CDN in front of local storage, so nothing needs purging.
pub async fn screenshot_replaced(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    axum::extract::Json(body): axum::extract::Json<ScreenshotReplacedBody>,
) -> Result<Json<Value>, ApiError> {
    let is_screenshot = sqlx::query_scalar::<_, bool>(
        "SELECT is_screenshot FROM videos WHERE id = $1 AND owner_id = $2",
    )
    .bind(&body.video_id)
    .bind(user.user_id())
    .fetch_optional(&state.db)
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .ok_or(ApiError::VideoNotFound)?;
    if !is_screenshot {
        return Err(ApiError::BadRequest("video is not a screenshot".into()));
    }
    Ok(Json(json!({ "invalidated": false })))
}

pub async fn video_progress(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    axum::extract::Json(body): axum::extract::Json<VideoProgressBody>,
) -> Result<Json<Value>, ApiError> {
    let video_id = &body.video_id;
    if body.uploaded < 0 || body.total <= 0 {
        return Err(ApiError::BadRequest(
            "uploaded must be non-negative and total must be positive".into(),
        ));
    }
    let uploaded = body.uploaded.min(body.total);
    let total = body.total;

    let video: Option<(String, String)> =
        sqlx::query_as("SELECT owner_id, storage_backend FROM videos WHERE id = $1")
            .bind(video_id)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))?;

    let (owner, backend) = video.ok_or(ApiError::NotFound)?;
    if owner != user.user_id() {
        return Err(ApiError::Forbidden);
    }

    sqlx::query(
        "INSERT INTO video_uploads (video_id, uploaded, total, updated_at)
         VALUES ($1, $2, $3, now())
         ON CONFLICT (video_id) DO UPDATE
         SET uploaded = GREATEST(video_uploads.uploaded, EXCLUDED.uploaded),
             total = EXCLUDED.total,
             updated_at = now()
         WHERE EXCLUDED.uploaded > video_uploads.uploaded
            OR EXCLUDED.total IS DISTINCT FROM video_uploads.total",
    )
    .bind(video_id)
    .bind(uploaded)
    .bind(total)
    .execute(&state.db)
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?;

    if uploaded >= total && backend != "s3" {
        sqlx::query(
            "DELETE FROM video_uploads
             WHERE video_id = $1 AND mode = 'singlepart' AND uploaded >= total",
        )
        .bind(video_id)
        .execute(&state.db)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    }

    Ok(Json(json!(true)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoStatusQuery {
    pub video_id: String,
}

/// GET /api/desktop/video/status?videoId=... — poll the background ffmpeg
/// muxing state for Instant Mode (desktopSegments) recordings.
/// Returns muxStatus: null (not segments), "processing", "complete", or "error".
pub async fn video_status(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Query(query): Query<VideoStatusQuery>,
) -> Result<Json<Value>, ApiError> {
    let row = sqlx::query_as::<_, (Option<String>, Option<String>)>(
        "SELECT mux_status, mux_error FROM videos WHERE id = $1 AND owner_id = $2",
    )
    .bind(&query.video_id)
    .bind(user.user_id())
    .fetch_optional(&state.db)
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .ok_or(ApiError::NotFound)?;

    Ok(Json(json!({
        "muxStatus": row.0,
        "muxError": row.1,
    })))
}

pub async fn video_delete(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    Query(query): Query<VideoDeleteQuery>,
) -> Result<Json<Value>, ApiError> {
    let video_id = &query.video_id;

    if !delete_owned_video(&state, user.user_id(), video_id).await? {
        return Err(ApiError::NotFound);
    }

    Ok(Json(json!(true)))
}

pub async fn feedback(
    _user: CurrentUser,
    axum::extract::Form(_form): axum::extract::Form<serde_json::Value>,
) -> Json<Value> {
    Json(json!({"success": true}))
}

/// Desktop sends multipart logs, including when signed out. Do not retain them.
pub async fn logs(_user: OptionalUser) -> Json<Value> {
    Json(json!({"success": true, "message": "Logs uploaded successfully"}))
}

/// Desktop storage is configured on the server, not in the client.
pub async fn storage_managed(_user: CurrentUser) -> (StatusCode, Json<Value>) {
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "error": "storage_managed_by_server",
            "message": "Storage is configured on this Cap server (STORAGE_BACKEND), not from Cap Desktop.",
        })),
    )
}

pub async fn meetings_capabilities(_user: CurrentUser) -> Json<Value> {
    Json(json!({
        "transcription": false,
        "notes": false,
        "noteSharing": false,
        "limits": {
            "maxClipSeconds": 120,
            "maxClipBytes": 4_000_000,
            "maxTranscriptChars": 400_000,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::VIDEO_CREATE_SQL;

    #[test]
    fn video_create_upsert_requires_same_owner_and_returns_row() {
        assert!(VIDEO_CREATE_SQL.contains("WHERE videos.owner_id = EXCLUDED.owner_id"));
        assert!(VIDEO_CREATE_SQL.contains("RETURNING id"));
    }

    #[test]
    fn video_create_keeps_existing_name_without_explicit_one() {
        assert!(VIDEO_CREATE_SQL.contains("name = COALESCE($13, videos.name)"));
    }

    #[test]
    fn new_video_ids_match_cap_format() {
        for _ in 0..200 {
            let id = super::new_video_id();
            assert_eq!(id.len(), 15);
            assert!(id.bytes().all(|b| super::VIDEO_ID_ALPHABET.contains(&b)));
        }
        assert_ne!(super::new_video_id(), super::new_video_id());
    }

    #[test]
    fn cap_video_id_rejects_other_shapes() {
        assert!(!super::is_cap_video_id("0123456789abcdi"));
        assert!(!super::is_cap_video_id("0123456789abcd"));
        assert!(!super::is_cap_video_id(
            "6f1b2c4e-0000-4000-8000-000000000000"
        ));
    }
}
