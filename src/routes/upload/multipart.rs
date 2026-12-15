use axum::extract::State;
use axum::response::Json;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::fs;
use tokio::io::{AsyncWriteExt, BufWriter};

use super::{
    GET_TTL, MAX_PART_SIZE, MAX_PARTS, MAX_UPLOAD_SIZE, PUT_TTL, TempFileGuard, file_key, get_url,
    verify_video_owned, video_id_from_key,
};
use crate::auth::CurrentUser;
use crate::error::ApiError;
use crate::state::AppState;
use crate::storage;
use crate::verification;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
pub struct MultipartInitiateRequest {
    pub video_id: Option<String>,
    pub subpath: Option<String>,
    pub content_type: Option<String>,
    pub file_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MultipartPresignPartRequest {
    pub video_id: Option<String>,
    pub subpath: Option<String>,
    pub file_key: Option<String>,
    pub upload_id: String,
    pub part_number: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub part_number: i32,
    pub etag: String,
    pub size: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MultipartCompleteRequest {
    pub video_id: Option<String>,
    pub subpath: Option<String>,
    pub file_key: Option<String>,
    pub upload_id: String,
    pub parts: Vec<Part>,
    pub duration_in_secs: Option<f64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub fps: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MultipartAbortRequest {
    pub video_id: Option<String>,
    pub subpath: Option<String>,
    pub file_key: Option<String>,
    pub upload_id: String,
}

fn validate_parts(parts: &[Part]) -> Result<u64, ApiError> {
    if parts.is_empty() || parts.len() > MAX_PARTS {
        return Err(ApiError::BadRequest("invalid part count".into()));
    }
    let mut seen = vec![false; parts.len()];
    let mut total = 0_u64;
    for part in parts {
        let number = usize::try_from(part.part_number)
            .ok()
            .filter(|number| (1..=parts.len()).contains(number))
            .ok_or_else(|| ApiError::BadRequest("parts must be contiguous from 1".into()))?;
        if std::mem::replace(&mut seen[number - 1], true) {
            return Err(ApiError::BadRequest("duplicate part number".into()));
        }
        let size = u64::try_from(part.size)
            .ok()
            .filter(|size| *size > 0 && *size <= MAX_PART_SIZE)
            .ok_or_else(|| ApiError::BadRequest("invalid part size".into()))?;
        if part.etag.trim().is_empty() {
            return Err(ApiError::BadRequest("invalid part etag".into()));
        }
        total = total
            .checked_add(size)
            .filter(|total| *total <= MAX_UPLOAD_SIZE)
            .ok_or_else(|| ApiError::BadRequest("upload exceeds 20 GiB".into()))?;
    }
    Ok(total)
}

async fn assemble_multipart(
    state: &AppState,
    upload_id: &str,
    key: &str,
    parts: &[Part],
) -> Result<(), ApiError> {
    let dest = storage::resolve(state, key)?;
    storage::ensure_parent(state, key).await?;
    let temp = dest.with_file_name(format!(
        ".multipart-{upload_id}-{}.tmp",
        uuid::Uuid::new_v4()
    ));
    let mut guard = TempFileGuard::new(temp);
    let result = async {
        let mut out = BufWriter::new(
            fs::File::create(guard.path())
                .await
                .map_err(|e| ApiError::Internal(e.to_string()))?,
        );
        for part in parts {
            let part_key = format!("staging/{upload_id}/{}", part.part_number);
            let part_path = storage::resolve(state, &part_key)?;
            let mut file = fs::File::open(&part_path)
                .await
                .map_err(|e| ApiError::Internal(format!("open part: {e}")))?;
            let metadata = file
                .metadata()
                .await
                .map_err(|e| ApiError::Internal(format!("stat part: {e}")))?;
            if !metadata.is_file() || metadata.len() != part.size as u64 {
                return Err(ApiError::BadRequest(format!(
                    "part {} size mismatch",
                    part.part_number
                )));
            }
            tokio::io::copy(&mut file, &mut out)
                .await
                .map_err(|e| ApiError::Internal(e.to_string()))?;
        }
        out.flush()
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        out.get_ref()
            .sync_all()
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        drop(out);
        fs::rename(guard.path(), &dest)
            .await
            .map_err(|e| ApiError::Internal(format!("publish upload: {e}")))
    }
    .await;
    if result.is_ok() {
        guard.disarm();
    } else {
        guard.cleanup().await;
    }
    result
}

async fn verify_upload_association(
    state: &AppState,
    upload_id: &str,
    user_id: &str,
    video_id: &str,
    destination: &str,
) -> Result<String, ApiError> {
    let row = sqlx::query_as::<_, (String, String, String, String)>(
        "SELECT owner_id, video_id, destination, status FROM multipart_uploads WHERE upload_id = $1",
    )
    .bind(upload_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .ok_or(ApiError::NotFound)?;
    if row.0 != user_id || row.1 != video_id || row.2 != destination {
        return Err(ApiError::Forbidden);
    }
    Ok(row.3)
}

/// POST /api/upload/multipart/initiate
pub async fn multipart_initiate(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    axum::extract::Json(body): axum::extract::Json<MultipartInitiateRequest>,
) -> Result<Json<Value>, ApiError> {
    let key = file_key(
        user.user_id(),
        body.video_id.as_deref(),
        body.subpath.as_deref(),
        body.file_key.as_deref(),
    )?;
    let video_id = video_id_from_key(&key).to_string();
    let backend = verify_video_owned(&state, user.user_id(), &video_id).await?;
    if backend == "s3" {
        return Err(ApiError::BadRequest(
            "S3 multipart uploads are not supported".into(),
        ));
    }

    let upload_id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO multipart_uploads (upload_id, owner_id, video_id, destination) VALUES ($1, $2, $3, $4)",
    )
    .bind(&upload_id)
    .bind(user.user_id())
    .bind(&video_id)
    .bind(&key)
    .execute(&state.db)
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?;
    storage::touch_staging_activity(&state, &upload_id).await?;

    // mark video_uploads as multipart
    sqlx::query(
        "INSERT INTO video_uploads (video_id, mode, phase) VALUES ($1, 'multipart', 'uploading')
         ON CONFLICT (video_id) DO UPDATE SET mode = 'multipart', phase = 'uploading'",
    )
    .bind(&video_id)
    .execute(&state.db)
    .await
    .ok();

    Ok(Json(json!({ "uploadId": upload_id, "provider": "s3" })))
}

/// POST /api/upload/multipart/presign-part
pub async fn multipart_presign_part(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    axum::extract::Json(body): axum::extract::Json<MultipartPresignPartRequest>,
) -> Result<Json<Value>, ApiError> {
    let key = file_key(
        user.user_id(),
        body.video_id.as_deref(),
        body.subpath.as_deref(),
        body.file_key.as_deref(),
    )?;

    // derive video_id for ownership check
    let video_id = video_id_from_key(&key);
    let backend = verify_video_owned(&state, user.user_id(), video_id).await?;
    if backend == "s3" {
        return Err(ApiError::BadRequest(
            "S3 multipart uploads are not supported".into(),
        ));
    }
    if !(1..=MAX_PARTS as u32).contains(&body.part_number) {
        return Err(ApiError::BadRequest("invalid part number".into()));
    }
    let status =
        verify_upload_association(&state, &body.upload_id, user.user_id(), video_id, &key).await?;
    if status != "uploading" {
        return Err(ApiError::BadRequest("upload is not active".into()));
    }

    storage::touch_staging_activity(&state, &body.upload_id).await?;

    let part_key = format!("staging/{}/{}", body.upload_id, body.part_number);
    let url = state
        .signer
        .put_url(&state.config.web_url, &part_key, PUT_TTL);
    Ok(Json(json!({ "presignedUrl": url, "provider": "s3" })))
}

/// POST /api/upload/multipart/complete
pub async fn multipart_complete(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    axum::extract::Json(body): axum::extract::Json<MultipartCompleteRequest>,
) -> Result<Json<Value>, ApiError> {
    let key = file_key(
        user.user_id(),
        body.video_id.as_deref(),
        body.subpath.as_deref(),
        body.file_key.as_deref(),
    )?;

    let video_id = video_id_from_key(&key).to_string();
    let backend = verify_video_owned(&state, user.user_id(), &video_id).await?;
    if backend == "s3" {
        return Err(ApiError::BadRequest(
            "S3 multipart uploads are not supported".into(),
        ));
    }
    validate_parts(&body.parts)?;
    let mut parts = body.parts;
    parts.sort_by_key(|p| p.part_number);

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    let claimed = sqlx::query_scalar::<_, String>(
        "UPDATE multipart_uploads SET status = 'finalizing', updated_at = now() \
         WHERE upload_id = $1 AND owner_id = $2 AND video_id = $3 AND destination = $4 \
           AND (status = 'uploading' OR (status = 'finalizing' AND updated_at < now() - interval '6 hours')) \
         RETURNING upload_id",
    )
    .bind(&body.upload_id)
    .bind(user.user_id())
    .bind(&video_id)
    .bind(&key)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?;
    let status = if claimed.is_none() {
        let row = sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT owner_id, video_id, destination, status FROM multipart_uploads WHERE upload_id = $1",
        )
        .bind(&body.upload_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .ok_or(ApiError::NotFound)?;
        if row.0 != user.user_id() || row.1 != video_id || row.2 != key {
            return Err(ApiError::Forbidden);
        }
        Some(row.3)
    } else {
        None
    };
    tx.commit()
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    if let Some(status) = status {
        if status == "completed" {
            let location = get_url(&state, &backend, &key, GET_TTL)?;
            let identity = local_object_identity(&state, &key).await?;
            return Ok(Json(json!({
                "location": location,
                "success": true,
                "fileKey": key,
                "objectIdentity": identity,
            })));
        }
        if status == "finalizing" {
            return Err(ApiError::BadRequest("upload is finalizing".into()));
        }
        return Err(ApiError::BadRequest("upload is not active".into()));
    }

    if let Err(error) = async {
        storage::touch_staging_activity(&state, &body.upload_id).await?;
        assemble_multipart(&state, &body.upload_id, &key, &parts).await
    }
    .await
    {
        sqlx::query(
            "UPDATE multipart_uploads SET status = 'uploading', updated_at = now() \
             WHERE upload_id = $1 AND status = 'finalizing'",
        )
        .bind(&body.upload_id)
        .execute(&state.db)
        .await
        .ok();
        return Err(error);
    }

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    sqlx::query("UPDATE multipart_uploads SET status = 'completed', updated_at = now() WHERE upload_id = $1")
        .bind(&body.upload_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    sqlx::query("UPDATE videos SET duration = $1, width = $2, height = $3, fps = $4 WHERE id = $5")
        .bind(body.duration_in_secs)
        .bind(body.width)
        .bind(body.height)
        .bind(body.fps)
        .bind(&video_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    sqlx::query("DELETE FROM video_uploads WHERE video_id = $1")
        .bind(&video_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    tx.commit()
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    // clean up staging dir for this upload
    let _ = storage::remove_dir_all(&state, &format!("staging/{}", body.upload_id)).await;

    let location = get_url(&state, &backend, &key, GET_TTL)?;
    let identity = local_object_identity(&state, &key).await?;
    Ok(Json(json!({
        "location": location,
        "success": true,
        "fileKey": key,
        "objectIdentity": identity,
    })))
}

/// Content identity Cap Desktop records for upload verification.
async fn local_object_identity(state: &AppState, key: &str) -> Result<String, ApiError> {
    let path = storage::resolve(state, key)?;
    verification::file_identity(&path)
        .await
        .map_err(|e| ApiError::Internal(format!("could not hash completed upload: {e}")))
}

/// POST /api/upload/multipart/abort
pub async fn multipart_abort(
    State(state): State<Arc<AppState>>,
    user: CurrentUser,
    axum::extract::Json(body): axum::extract::Json<MultipartAbortRequest>,
) -> Result<Json<Value>, ApiError> {
    let key = file_key(
        user.user_id(),
        body.video_id.as_deref(),
        body.subpath.as_deref(),
        body.file_key.as_deref(),
    )?;
    let video_id = video_id_from_key(&key).to_string();
    verify_video_owned(&state, user.user_id(), &video_id).await?;

    let mut tx = state
        .db
        .begin()
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    let row = sqlx::query_as::<_, (String, String, String, String)>(
        "SELECT owner_id, video_id, destination, status FROM multipart_uploads WHERE upload_id = $1 FOR UPDATE",
    )
    .bind(&body.upload_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .ok_or(ApiError::NotFound)?;
    if row.0 != user.user_id() || row.1 != video_id || row.2 != key {
        return Err(ApiError::Forbidden);
    }
    if row.3 == "completed" {
        return Err(ApiError::BadRequest("upload already completed".into()));
    }
    if row.3 == "finalizing" {
        return Err(ApiError::BadRequest("upload is finalizing".into()));
    }
    sqlx::query(
        "UPDATE multipart_uploads SET status = 'aborted', updated_at = now() WHERE upload_id = $1",
    )
    .bind(&body.upload_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?;
    sqlx::query("DELETE FROM video_uploads WHERE video_id = $1")
        .bind(&video_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    tx.commit()
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    let parts_dir = format!("staging/{}", body.upload_id);
    let _ = storage::remove_dir_all(&state, &parts_dir).await;

    Ok(Json(
        json!({ "success": true, "fileKey": key, "uploadId": body.upload_id }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(number: i32, size: i64) -> Part {
        Part {
            part_number: number,
            etag: "etag".into(),
            size,
        }
    }

    #[test]
    fn file_key_binds_owner_and_validates_structure() {
        assert_eq!(
            file_key("user", None, None, Some("user/video/path/file.mp4")).unwrap(),
            "user/video/path/file.mp4"
        );
        assert!(file_key("user", None, None, Some("other/video/file.mp4")).is_err());
        assert!(file_key("user", None, None, Some("user/video")).is_err());
        assert!(file_key("user", None, None, Some("user/video/../secret")).is_err());
        assert!(file_key("user", None, None, Some("user/video/bad\nname")).is_err());
        assert!(file_key("user", Some("../video"), Some("file.mp4"), None).is_err());
        assert!(file_key("user", Some("video"), Some("dir//file.mp4"), None).is_err());
    }

    #[test]
    fn parts_must_be_positive_contiguous_unique_and_bounded() {
        assert_eq!(validate_parts(&[part(2, 2), part(1, 3)]).unwrap(), 5);
        assert!(validate_parts(&[]).is_err());
        assert!(validate_parts(&[part(0, 1)]).is_err());
        assert!(validate_parts(&[part(1, 1), part(1, 1)]).is_err());
        assert!(validate_parts(&[part(1, 0)]).is_err());
        assert!(validate_parts(&[part(1, MAX_PART_SIZE as i64 + 1)]).is_err());
        assert!(validate_parts(&[part(1, MAX_UPLOAD_SIZE as i64), part(2, 1)]).is_err());
    }
}
