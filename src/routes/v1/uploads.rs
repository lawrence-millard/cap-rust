//! `/api/v1/uploads`: what `cap upload <file.mp4>` uses with a CLI login.
//! Create returns a signed PUT target for `result.mp4`; complete checks the
//! file landed and finishes the upload.

use axum::extract::{Path, State};
use axum::response::Json;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

use super::{AgentCaller, V1Error, V1Json, db_error, with_request_id};
use crate::routes::desktop::{NewVideo, new_video_id, upsert_video};
use crate::routes::upload::{MAX_UPLOAD_SIZE, PUT_TTL, put_url};
use crate::state::AppState;
use crate::storage;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateUpload {
    file_name: String,
    content_type: String,
    content_length: Option<f64>,
    duration_seconds: Option<f64>,
    width: Option<f64>,
    height: Option<f64>,
    fps: Option<f64>,
    title: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteUpload {
    raw_file_key: String,
    content_length: Option<f64>,
}

fn whole(value: Option<f64>, field: &str, max: f64) -> Result<Option<i64>, V1Error> {
    match value {
        None => Ok(None),
        Some(v) if v.fract() == 0.0 && v >= 0.0 && v <= max => Ok(Some(v as i64)),
        Some(_) => Err(V1Error::bad_request(&format!("{field} is out of range"))),
    }
}

fn title_from_file_name(file_name: &str) -> String {
    let stem = file_name
        .rsplit_once('.')
        .map_or(file_name, |(stem, _)| stem);
    let stem = stem.trim();
    if stem.is_empty() {
        "Cap Upload".into()
    } else {
        stem.chars().take(200).collect()
    }
}

fn result_key(owner: &str, video_id: &str) -> String {
    format!("{owner}/{video_id}/result.mp4")
}

/// POST /api/v1/uploads
pub async fn create(
    State(state): State<Arc<AppState>>,
    caller: AgentCaller,
    V1Json(body): V1Json<CreateUpload>,
) -> Result<Json<Value>, V1Error> {
    caller.require("caps:upload")?;
    if body.content_type != "video/mp4" {
        return Err(V1Error::bad_request("contentType must be video/mp4"));
    }
    let content_length = whole(body.content_length, "contentLength", MAX_UPLOAD_SIZE as f64)?;
    let width = whole(body.width, "width", 32_768.0)?.map(|v| v as i32);
    let height = whole(body.height, "height", 32_768.0)?.map(|v| v as i32);
    let title = body
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| title_from_file_name(&body.file_name));
    if title.len() > 200 {
        return Err(V1Error::bad_request("title must be at most 200 bytes"));
    }

    let video_id = new_video_id();
    let created = upsert_video(
        &state,
        caller.user_id(),
        NewVideo {
            id: &video_id,
            recording_mode: "desktopMP4",
            is_screenshot: false,
            name: Some(&title),
            duration_secs: body.duration_seconds.filter(|d| d.is_finite() && *d >= 0.0),
            width,
            height,
            fps: body.fps.filter(|f| f.is_finite() && *f > 0.0),
        },
    )
    .await?;
    if !created {
        return Err(V1Error::unavailable(
            "Could not reserve a recording id; try again",
        ));
    }
    let key = result_key(caller.user_id(), &video_id);
    sqlx::query(
        "INSERT INTO video_uploads (video_id, mode, phase, total, raw_file_key) \
         VALUES ($1, 'singlepart', 'uploading', $2, $3) ON CONFLICT (video_id) DO NOTHING",
    )
    .bind(&video_id)
    .bind(content_length.unwrap_or(0))
    .bind(&key)
    .execute(&state.db)
    .await
    .map_err(db_error)?;

    let url = put_url(&state, state.config.storage_backend_name(), &key, PUT_TTL)?;
    Ok(with_request_id(json!({
        "id": video_id,
        "shareUrl": format!("{}/s/{}", state.config.web_url, video_id),
        "rawFileKey": key,
        "upload": { "type": "put", "url": url, "headers": {} },
    })))
}

/// POST /api/v1/uploads/{id}/complete
pub async fn complete(
    State(state): State<Arc<AppState>>,
    caller: AgentCaller,
    Path(video_id): Path<String>,
    V1Json(body): V1Json<CompleteUpload>,
) -> Result<Json<Value>, V1Error> {
    caller.require("caps:upload")?;
    let row = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT v.storage_backend, up.raw_file_key FROM videos v \
         LEFT JOIN video_uploads up ON up.video_id = v.id \
         WHERE v.id = $1 AND v.owner_id = $2",
    )
    .bind(&video_id)
    .bind(caller.user_id())
    .fetch_optional(&state.db)
    .await
    .map_err(db_error)?
    .ok_or_else(|| V1Error::not_found("Upload not found"))?;
    let expected = result_key(caller.user_id(), &video_id);
    if body.raw_file_key != expected {
        return Err(V1Error::bad_request(
            "rawFileKey does not belong to this upload",
        ));
    }
    let Some(_) = row.1 else {
        return Ok(with_request_id(
            json!({ "id": video_id, "processing": "already-complete" }),
        ));
    };

    if row.0 == "local" {
        let path = storage::resolve(&state, &expected)?;
        let size = tokio::fs::metadata(&path)
            .await
            .map_err(|_| V1Error::not_ready("The file has not been uploaded yet"))?
            .len();
        if let Some(expected_len) =
            whole(body.content_length, "contentLength", MAX_UPLOAD_SIZE as f64)?
            && size != expected_len as u64
        {
            return Err(V1Error::not_ready(&format!(
                "Uploaded {size} bytes but expected {expected_len}; upload again"
            )));
        }
    }
    sqlx::query("DELETE FROM video_uploads WHERE video_id = $1")
        .bind(&video_id)
        .execute(&state.db)
        .await
        .map_err(db_error)?;
    Ok(with_request_id(
        json!({ "id": video_id, "processing": "started" }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_come_from_file_names() {
        assert_eq!(title_from_file_name("Demo take 2.mp4"), "Demo take 2");
        assert_eq!(title_from_file_name(".mp4"), "Cap Upload");
        assert_eq!(title_from_file_name("noext"), "noext");
    }

    #[test]
    fn whole_numbers_only() {
        assert_eq!(whole(Some(10.0), "x", 100.0).unwrap(), Some(10));
        assert!(whole(Some(1.5), "x", 100.0).is_err());
        assert!(whole(Some(-1.0), "x", 100.0).is_err());
        assert!(whole(Some(101.0), "x", 100.0).is_err());
        assert_eq!(whole(None, "x", 100.0).unwrap(), None);
    }
}
