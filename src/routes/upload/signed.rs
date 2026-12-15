use axum::extract::State;
use axum::response::Json;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

use super::{MAX_BATCH, PUT_TTL, file_key, put_url, validate_subpath, verify_video_owned};
use crate::auth::CurrentUser;
use crate::error::ApiError;
use crate::state::AppState;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct SignedRequest {
    pub video_id: String,
    pub subpath: String,
    pub method: Option<String>,
    pub duration_in_secs: Option<f64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub fps: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedBatchRequest {
    pub video_id: String,
    pub subpaths: Vec<String>,
}

/// POST /api/upload/signed
pub async fn signed(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    axum::extract::Json(body): axum::extract::Json<SignedRequest>,
) -> Result<Json<Value>, ApiError> {
    let key = file_key(
        user.user_id(),
        Some(&body.video_id),
        Some(&body.subpath),
        None,
    )?;
    let backend = verify_video_owned(&state, user.user_id(), &body.video_id).await?;

    // update video meta if provided
    if body.duration_in_secs.is_some()
        || body.width.is_some()
        || body.height.is_some()
        || body.fps.is_some()
    {
        sqlx::query(
            "UPDATE videos SET duration = COALESCE($1, duration), width = COALESCE($2, width), height = COALESCE($3, height), fps = COALESCE($4, fps) WHERE id = $5",
        )
        .bind(body.duration_in_secs)
        .bind(body.width)
        .bind(body.height)
        .bind(body.fps)
        .bind(&body.video_id)
        .execute(&state.db)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    }

    let url = put_url(&state, &backend, &key, PUT_TTL)?;
    Ok(Json(json!({
        "presignedPutData": {
            "url": url,
            "fields": {},
            "headers": {},
            "type": "put",
        }
    })))
}

/// POST /api/upload/signed/batch
pub async fn signed_batch(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    axum::extract::Json(body): axum::extract::Json<SignedBatchRequest>,
) -> Result<Json<Value>, ApiError> {
    if body.subpaths.len() > MAX_BATCH {
        return Err(ApiError::BadRequest("batch exceeds 10000 paths".into()));
    }
    for sub in &body.subpaths {
        validate_subpath(sub)?;
    }
    let backend = verify_video_owned(&state, user.user_id(), &body.video_id).await?;
    let mut urls = serde_json::Map::new();
    let mut uploads = serde_json::Map::new();

    for sub in &body.subpaths {
        let key = format!("{}/{}/{}", user.user_id(), body.video_id, sub);
        let url = put_url(&state, &backend, &key, PUT_TTL)?;
        urls.insert(sub.clone(), Value::String(url.clone()));
        uploads.insert(
            sub.clone(),
            json!({"url": url, "headers": {}, "type": "put"}),
        );
    }

    Ok(Json(json!({ "uploads": uploads, "urls": urls })))
}
