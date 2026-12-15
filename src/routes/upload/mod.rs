//! Upload routes Cap Desktop and the CLI use to put recordings on the server.
//!
//! - `signed`: single-object and batch signed PUT URLs
//! - `multipart`: local multipart initiate / part / complete / abort
//! - `complete`: `recording-complete` (Instant Mode mux kick-off, upload receipts)
//! - `mux`: background ffmpeg muxing of Instant Mode segments

use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::fs;

use crate::error::ApiError;
use crate::state::AppState;

mod complete;
mod multipart;
mod mux;
mod signed;

pub use complete::recording_complete;
pub use multipart::{
    multipart_abort, multipart_complete, multipart_initiate, multipart_presign_part,
};
pub use mux::recover_stale_mux_jobs;
pub use signed::{signed, signed_batch};

pub(crate) const PUT_TTL: i64 = 3600;
pub(crate) const GET_TTL: i64 = 86400;
const MAX_BATCH: usize = 10_000;
const MAX_PARTS: usize = 10_000;
const MAX_PART_SIZE: u64 = 5 * 1024 * 1024 * 1024;
pub(crate) const MAX_UPLOAD_SIZE: u64 = 20 * 1024 * 1024 * 1024;
const MAX_MANIFEST_SIZE: u64 = 8 * 1024 * 1024;
const MAX_SEGMENTS: usize = 100_000;
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const MUX_RECOVERY_BATCH: i64 = 10;

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    async fn cleanup(&mut self) {
        match fs::remove_file(&self.path).await {
            Ok(()) => self.disarm(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.disarm(),
            Err(e) => tracing::warn!("failed to remove temp file {}: {e}", self.path.display()),
        }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub fn get_now() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64
}

/// Resolve the user+video file key for a request, handling both videoId/subpath and deprecated fileKey.
fn file_key(
    user_id: &str,
    video_id: Option<&str>,
    subpath: Option<&str>,
    file_key: Option<&str>,
) -> Result<String, ApiError> {
    if let Some(fk) = file_key {
        let mut components = fk.split('/');
        if components.next() != Some(user_id) {
            return Err(ApiError::BadRequest("invalid fileKey owner".into()));
        }
        let video = components
            .next()
            .ok_or_else(|| ApiError::BadRequest("invalid fileKey".into()))?;
        validate_component(video, "fileKey")?;
        let subpath: Vec<_> = components.collect();
        if subpath.is_empty() || subpath.iter().any(|part| !valid_component(part)) {
            return Err(ApiError::BadRequest("invalid fileKey".into()));
        }
        return Ok(fk.to_string());
    }
    let vid = video_id.ok_or(ApiError::BadRequest("videoId required".into()))?;
    validate_component(vid, "videoId")?;
    let sub = subpath
        .map(|s| s.to_string())
        .unwrap_or_else(|| "result.mp4".into());
    validate_subpath(&sub)?;
    Ok(format!("{user_id}/{vid}/{sub}"))
}

fn validate_subpath(sub: &str) -> Result<(), ApiError> {
    if sub.is_empty() || sub.split('/').any(|part| !valid_component(part)) {
        return Err(ApiError::BadRequest("invalid subpath".into()));
    }
    Ok(())
}

pub(crate) fn valid_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains('\\')
        && !value.chars().any(char::is_control)
        && value.len() <= 128
}

pub(crate) fn validate_component(value: &str, field: &str) -> Result<(), ApiError> {
    if !valid_component(value) || value.contains('/') {
        return Err(ApiError::BadRequest(format!("invalid {field}")));
    }
    Ok(())
}

fn video_id_from_key(key: &str) -> &str {
    key.split('/').nth(1).expect("validated file key")
}

async fn verify_video_owned(
    state: &AppState,
    user_id: &str,
    video_id: &str,
) -> Result<String, ApiError> {
    let video: Option<(String, String)> =
        sqlx::query_as("SELECT owner_id, storage_backend FROM videos WHERE id = $1")
            .bind(video_id)
            .fetch_optional(&state.db)
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))?;
    match video {
        Some((owner_id, backend)) if owner_id == user_id => Ok(backend),
        Some(_) => Err(ApiError::Forbidden),
        None => Err(ApiError::VideoNotFound),
    }
}

pub(crate) fn put_url(
    state: &AppState,
    backend: &str,
    key: &str,
    ttl: i64,
) -> Result<String, ApiError> {
    match backend {
        "local" => Ok(state.signer.put_url(&state.config.web_url, key, ttl)),
        "s3" => state
            .config
            .s3
            .as_ref()
            .ok_or_else(|| ApiError::Internal("S3 backend is not configured".into()))?
            .presign_put_now(key, Duration::from_secs(ttl as u64))
            .map_err(|e| ApiError::Internal(e.to_string())),
        _ => Err(ApiError::Internal("invalid video storage backend".into())),
    }
}

fn get_url(state: &AppState, backend: &str, key: &str, ttl: i64) -> Result<String, ApiError> {
    match backend {
        "local" => Ok(state.signer.get_url(&state.config.web_url, key, ttl)),
        "s3" => state
            .config
            .s3
            .as_ref()
            .ok_or_else(|| ApiError::Internal("S3 backend is not configured".into()))?
            .presign_get_now(key, Duration::from_secs(ttl as u64))
            .map_err(|e| ApiError::Internal(e.to_string())),
        _ => Err(ApiError::Internal("invalid video storage backend".into())),
    }
}
