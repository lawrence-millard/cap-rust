use axum::extract::State;
use axum::response::Json;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

use super::mux::{mux_segments, set_mux_error};
use super::verify_video_owned;
use crate::auth::CurrentUser;
use crate::error::ApiError;
use crate::state::AppState;
use crate::verification;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingCompleteRequest {
    pub video_id: String,
    #[serde(default)]
    pub verification: Option<Value>,
}

/// POST /api/upload/recording-complete
pub async fn recording_complete(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    axum::extract::Json(body): axum::extract::Json<RecordingCompleteRequest>,
) -> Result<axum::response::Response, ApiError> {
    use axum::response::IntoResponse;

    let backend = verify_video_owned(&state, user.user_id(), &body.video_id).await?;
    let verification = body
        .verification
        .as_ref()
        .map(verification::Verification::parse)
        .transpose()?;

    let (source_row, mux_status) = sqlx::query_as::<_, (Option<Value>, Option<String>)>(
        "SELECT source, mux_status FROM videos WHERE id = $1",
    )
    .bind(&body.video_id)
    .fetch_one(&state.db)
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?;

    let source_type = source_row
        .as_ref()
        .and_then(|s| s.get("type"))
        .and_then(|v| v.as_str())
        .unwrap_or("desktopMP4")
        .to_string();

    if let Some(request) = verification {
        if backend == "s3" {
            return Ok(Json(json!({ "success": true, "status": "unverifiable" })).into_response());
        }
        let output_ready = match (&request.artifact, source_type.as_str()) {
            (verification::Artifact::Mp4 { .. }, "desktopMP4") => true,
            (verification::Artifact::Segments { .. }, "desktopMP4") => {
                if mux_status.as_deref() != Some("complete") {
                    return Ok((
                        axum::http::StatusCode::CONFLICT,
                        Json(json!({
                            "success": false,
                            "status": "reupload-required",
                            "error": "recording is not an Instant Mode recording",
                        })),
                    )
                        .into_response());
                }
                true
            }
            (verification::Artifact::Segments { .. }, "desktopSegments") => false,
            _ => {
                return Ok((
                    axum::http::StatusCode::CONFLICT,
                    Json(json!({
                        "success": false,
                        "status": "reupload-required",
                        "error": "upload kind does not match the recording",
                    })),
                )
                    .into_response());
            }
        };
        if output_ready {
            return Ok(
                match verification::confirm(&state, user.user_id(), &body.video_id, request).await?
                {
                    verification::Outcome::Ok(body) => Json(body).into_response(),
                    verification::Outcome::Conflict(body) => {
                        (axum::http::StatusCode::CONFLICT, Json(body)).into_response()
                    }
                },
            );
        }
    }

    if source_type != "desktopSegments" {
        return Ok(Json(json!({ "success": true, "status": "already-complete" })).into_response());
    }

    if backend == "s3" {
        return Err(ApiError::BadRequest(
            "S3 desktopSegments completion is not supported".into(),
        ));
    }

    if state.mux_jobs.is_shutting_down() {
        return Err(ApiError::Internal("server shutting down".into()));
    }

    // Atomically claim the video for muxing so concurrent complete calls
    // cannot start duplicate work.
    let claimed = sqlx::query_scalar::<_, String>(
        "UPDATE videos SET mux_status = 'processing', mux_error = NULL, updated_at = now() \
         WHERE id = $1 \
           AND source->>'type' = 'desktopSegments' \
           AND (mux_status IS NULL OR mux_status IN ('queued', 'error')) \
         RETURNING id",
    )
    .bind(&body.video_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?;

    if claimed.is_none() {
        let status =
            sqlx::query_scalar::<_, Option<String>>("SELECT mux_status FROM videos WHERE id = $1")
                .bind(&body.video_id)
                .fetch_optional(&state.db)
                .await
                .map_err(|e| ApiError::Internal(e.to_string()))?
                .flatten()
                .unwrap_or_else(|| "already-complete".into());
        return Ok(Json(json!({ "success": true, "status": status })).into_response());
    }

    let state_bg = state.clone();
    let user_id = user.user_id().to_string();
    let video_id = body.video_id.clone();
    if !state.mux_jobs.try_spawn(video_id.clone(), async move {
        mux_segments(&state_bg, &user_id, &video_id).await;
    }) {
        set_mux_error(&state, &body.video_id, "server shutting down").await;
        return Err(ApiError::Internal("server shutting down".into()));
    }

    Ok(Json(json!({ "success": true, "status": "queued" })).into_response())
}
