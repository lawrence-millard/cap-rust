//! Cap Desktop upload verification (`/api/upload/recording-complete` with a
//! `verification` body).
//!
//! The desktop only deletes a local recording after the server returns a
//! receipt proving the uploaded artifact is complete: the exact object it
//! uploaded (MP4) or the exact manifest it finalized (Instant Mode segments),
//! a full decode, and audio when the recording had audio. Verification runs in
//! the background; until it finishes the endpoint answers `verifying`, which
//! the desktop treats as pending and re-checks.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tokio::io::AsyncReadExt;

use crate::error::ApiError;
use crate::state::AppState;
use crate::storage;

const DECODE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);
const STALE_VERIFYING_SECS: i64 = 2 * 60 * 60;
const MAX_MANIFEST_SIZE: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Artifact {
    Segments {
        #[serde(rename = "manifestSha256")]
        manifest_sha256: String,
    },
    Mp4 {
        #[serde(rename = "fileSize")]
        file_size: u64,
        duration: f64,
        #[serde(rename = "objectIdentity")]
        object_identity: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Verification {
    pub version: u32,
    pub artifact: Artifact,
    pub required_audio: bool,
}

impl Verification {
    pub fn parse(value: &Value) -> Result<Self, ApiError> {
        let request: Verification = serde_json::from_value(value.clone())
            .map_err(|e| ApiError::BadRequest(format!("invalid verification: {e}")))?;
        if request.version != 1 {
            return Err(ApiError::BadRequest(
                "unsupported verification version".into(),
            ));
        }
        match &request.artifact {
            Artifact::Segments { manifest_sha256 } => {
                if !is_sha256_hex(manifest_sha256) {
                    return Err(ApiError::BadRequest("invalid manifestSha256".into()));
                }
            }
            Artifact::Mp4 {
                file_size,
                duration,
                object_identity,
            } => {
                if *file_size == 0 || !duration.is_finite() || *duration <= 0.0 {
                    return Err(ApiError::BadRequest(
                        "fileSize and duration must be positive".into(),
                    ));
                }
                if !is_object_identity(object_identity) {
                    return Err(ApiError::BadRequest("invalid objectIdentity".into()));
                }
            }
        }
        Ok(request)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Verifying,
    Verified,
    Failed,
}

/// What `videos.upload_verification` holds.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stored {
    pub request: Verification,
    pub phase: Phase,
    pub started_at: i64,
    #[serde(default)]
    pub receipt: Option<Value>,
    #[serde(default)]
    pub file_size: Option<u64>,
    #[serde(default)]
    pub modified_nanos: Option<i64>,
    #[serde(default)]
    pub error: Option<String>,
}

pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Same shape Cap Desktop accepts: a quoted, strong ETag-like token.
pub fn is_object_identity(value: &str) -> bool {
    value.len() >= 3
        && value.len() <= 1024
        && value.starts_with('"')
        && value.ends_with('"')
        && value[1..value.len() - 1]
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

pub fn duration_matches(actual: f64, expected: f64) -> bool {
    expected.is_finite()
        && expected > 0.0
        && (actual - expected).abs() <= (expected * 0.01).clamp(0.5, 5.0)
}

/// Content identity of a stored object: `"sha256-<hex>"`. Stateless, so a
/// later verification can prove the object is still the one uploaded.
pub async fn file_identity(path: &Path) -> std::io::Result<String> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("\"sha256-{}\"", hex(&hasher.finalize())))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub duration: f64,
    pub has_video: bool,
    pub has_audio: bool,
}

pub fn parse_probe(output: &[u8]) -> Result<Probe, String> {
    let value: Value =
        serde_json::from_slice(output).map_err(|e| format!("invalid ffprobe output: {e}"))?;
    let duration = value
        .pointer("/format/duration")
        .and_then(|d| match d {
            Value::String(s) => s.parse::<f64>().ok(),
            Value::Number(n) => n.as_f64(),
            _ => None,
        })
        .filter(|d| d.is_finite() && *d > 0.0)
        .ok_or("recording has no duration")?;
    let streams = value
        .get("streams")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let kind = |k: &str| {
        streams
            .iter()
            .any(|s| s.get("codec_type").and_then(Value::as_str) == Some(k))
    };
    Ok(Probe {
        duration,
        has_video: kind("video"),
        has_audio: kind("audio"),
    })
}

async fn probe(ffprobe: &str, path: &Path) -> Result<Probe, String> {
    let mut cmd = tokio::process::Command::new(ffprobe);
    cmd.kill_on_drop(true)
        .arg("-v")
        .arg("error")
        .arg("-show_entries")
        .arg("format=duration:stream=codec_type")
        .arg("-of")
        .arg("json")
        .arg(path)
        .stdin(std::process::Stdio::null());
    let output = tokio::time::timeout(PROBE_TIMEOUT, cmd.output())
        .await
        .map_err(|_| "ffprobe timed out".to_string())?
        .map_err(|e| format!("ffprobe failed to start: {e}"))?;
    if !output.status.success() {
        return Err("ffprobe could not read the recording".into());
    }
    parse_probe(&output.stdout)
}

async fn full_decode(ffmpeg: &str, path: &Path) -> Result<(), String> {
    let mut cmd = tokio::process::Command::new(ffmpeg);
    cmd.kill_on_drop(true)
        .arg("-nostdin")
        .arg("-v")
        .arg("error")
        .arg("-xerror")
        .arg("-i")
        .arg(path)
        .arg("-map")
        .arg("0")
        .arg("-f")
        .arg("null")
        .arg("-")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let status = tokio::time::timeout(DECODE_TIMEOUT, cmd.status())
        .await
        .map_err(|_| "full decode timed out".to_string())?
        .map_err(|e| format!("ffmpeg failed to start: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("recording failed a full decode".into())
    }
}

fn modified_nanos(meta: &std::fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
}

/// Verify the stored output against the desktop's request and build the
/// receipt the desktop checks before deleting its local copy.
pub async fn verify_output(
    state: &AppState,
    user_id: &str,
    video_id: &str,
    request: &Verification,
) -> Result<(Value, u64, Option<i64>), String> {
    let output = storage::resolve(state, &format!("{user_id}/{video_id}/result.mp4"))
        .map_err(|_| "invalid recording path".to_string())?;
    let before = tokio::fs::metadata(&output)
        .await
        .map_err(|_| "result.mp4 is missing".to_string())?;
    let mut audio_expected = request.required_audio;

    match &request.artifact {
        Artifact::Mp4 {
            file_size,
            object_identity,
            ..
        } => {
            if before.len() != *file_size {
                return Err("uploaded size does not match".into());
            }
            let identity = file_identity(&output)
                .await
                .map_err(|e| format!("could not read upload: {e}"))?;
            if &identity != object_identity {
                return Err("uploaded object changed".into());
            }
        }
        Artifact::Segments { manifest_sha256 } => {
            let manifest_path = storage::resolve(
                state,
                &format!("{user_id}/{video_id}/segments/manifest.json"),
            )
            .map_err(|_| "invalid manifest path".to_string())?;
            let mut bytes = Vec::new();
            tokio::fs::File::open(&manifest_path)
                .await
                .map_err(|_| "final manifest is missing".to_string())?
                .take(MAX_MANIFEST_SIZE + 1)
                .read_to_end(&mut bytes)
                .await
                .map_err(|e| format!("could not read manifest: {e}"))?;
            if bytes.len() as u64 > MAX_MANIFEST_SIZE {
                return Err("manifest too large".into());
            }
            if &hex(&Sha256::digest(&bytes)) != manifest_sha256 {
                return Err("final manifest does not match the upload".into());
            }
            let manifest: Value = serde_json::from_slice(&bytes)
                .map_err(|_| "final manifest is not valid JSON".to_string())?;
            if manifest.get("is_complete").and_then(Value::as_bool) != Some(true) {
                return Err("manifest is not marked complete".into());
            }
            let manifest_audio = manifest
                .get("audio_segments")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
            audio_expected |= manifest_audio;
        }
    }

    let probed = probe(&state.config.ffprobe_path, &output).await?;
    if !probed.has_video {
        return Err("recording has no video stream".into());
    }
    if let Artifact::Mp4 { duration, .. } = &request.artifact
        && !duration_matches(probed.duration, *duration)
    {
        return Err("uploaded duration does not match".into());
    }
    if audio_expected && !probed.has_audio {
        return Err("recording is missing its audio".into());
    }
    full_decode(&state.config.ffmpeg_path, &output).await?;

    let after = tokio::fs::metadata(&output)
        .await
        .map_err(|_| "result.mp4 disappeared during verification".to_string())?;
    if after.len() != before.len() || modified_nanos(&after) != modified_nanos(&before) {
        return Err("recording changed during verification".into());
    }

    let receipt = json!({
        "version": 1,
        "videoId": video_id,
        "artifact": request.artifact,
        "fileSize": after.len(),
        "duration": probed.duration,
        "hasAudio": probed.has_audio,
        "fullDecode": true,
        "requiredAudioVerified": probed.has_audio,
    });
    Ok((receipt, after.len(), modified_nanos(&after)))
}

async fn store(
    state: &AppState,
    video_id: &str,
    stored: &Stored,
    only_if: Option<&Value>,
) -> Result<bool, ApiError> {
    let value = serde_json::to_value(stored).map_err(|e| ApiError::Internal(e.to_string()))?;
    let updated = match only_if {
        Some(previous) => {
            sqlx::query(
                "UPDATE videos SET upload_verification = $1 \
             WHERE id = $2 AND upload_verification IS NOT DISTINCT FROM $3",
            )
            .bind(&value)
            .bind(video_id)
            .bind(previous)
            .execute(&state.db)
            .await
        }
        None => {
            sqlx::query(
                "UPDATE videos SET upload_verification = $1 \
             WHERE id = $2 AND upload_verification IS NULL",
            )
            .bind(&value)
            .bind(video_id)
            .execute(&state.db)
            .await
        }
    }
    .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(updated.rows_affected() == 1)
}

async fn run_job(state: Arc<AppState>, user_id: String, video_id: String, claimed: Stored) {
    let claimed_value = match serde_json::to_value(&claimed) {
        Ok(v) => v,
        Err(_) => return,
    };
    let mut finished = claimed.clone();
    match verify_output(&state, &user_id, &video_id, &claimed.request).await {
        Ok((receipt, file_size, modified)) => {
            finished.phase = Phase::Verified;
            finished.receipt = Some(receipt);
            finished.file_size = Some(file_size);
            finished.modified_nanos = modified;
        }
        Err(error) => {
            tracing::warn!("upload verification failed for {video_id}: {error}");
            finished.phase = Phase::Failed;
            finished.error = Some(error);
        }
    }
    if let Err(e) = store(&state, &video_id, &finished, Some(&claimed_value)).await {
        tracing::error!("upload verification: could not save result for {video_id}: {e}");
    }
}

fn verifying() -> Value {
    json!({ "success": true, "status": "verifying" })
}

fn reupload_required(error: &str) -> Value {
    json!({ "success": false, "status": "reupload-required", "error": error })
}

pub enum Outcome {
    /// 200 with this body.
    Ok(Value),
    /// 409 with this body.
    Conflict(Value),
}

/// Answer a verification request for an MP4 output that is already in place
/// (a `desktopMP4` upload, or an Instant Mode recording whose mux finished).
pub async fn confirm(
    state: &Arc<AppState>,
    user_id: &str,
    video_id: &str,
    request: Verification,
) -> Result<Outcome, ApiError> {
    let previous = sqlx::query_scalar::<_, Option<Value>>(
        "SELECT upload_verification FROM videos WHERE id = $1 AND owner_id = $2",
    )
    .bind(video_id)
    .bind(user_id)
    .fetch_optional(&state.db)
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .ok_or(ApiError::VideoNotFound)?;

    let now = crate::sign::now();
    if let Some(stored) = previous
        .as_ref()
        .and_then(|v| serde_json::from_value::<Stored>(v.clone()).ok())
        && stored.request == request
    {
        match stored.phase {
            Phase::Verified => {
                if still_unchanged(state, user_id, video_id, &stored).await
                    && let Some(receipt) = stored.receipt
                {
                    return Ok(Outcome::Ok(json!({
                        "success": true,
                        "status": "verified",
                        "verification": receipt,
                    })));
                }
            }
            Phase::Failed => {
                return Ok(Outcome::Conflict(reupload_required(
                    stored.error.as_deref().unwrap_or("verification failed"),
                )));
            }
            Phase::Verifying if now - stored.started_at < STALE_VERIFYING_SECS => {
                return Ok(Outcome::Ok(verifying()));
            }
            Phase::Verifying => {}
        }
    }

    let claimed = Stored {
        request,
        phase: Phase::Verifying,
        started_at: now,
        receipt: None,
        file_size: None,
        modified_nanos: None,
        error: None,
    };
    if !store(state, video_id, &claimed, previous.as_ref()).await? {
        return Ok(Outcome::Ok(verifying()));
    }
    let job_state = state.clone();
    let (user, video) = (user_id.to_string(), video_id.to_string());
    if !state.mux_jobs.try_spawn(
        format!("verify:{video_id}"),
        run_job(job_state, user, video, claimed),
    ) {
        return Err(ApiError::Internal("server shutting down".into()));
    }
    Ok(Outcome::Ok(verifying()))
}

async fn still_unchanged(state: &AppState, user_id: &str, video_id: &str, stored: &Stored) -> bool {
    let Ok(path) = storage::resolve(state, &format!("{user_id}/{video_id}/result.mp4")) else {
        return false;
    };
    match tokio::fs::metadata(&path).await {
        Ok(meta) => {
            Some(meta.len()) == stored.file_size && modified_nanos(&meta) == stored.modified_nanos
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desktop_requests() {
        let mp4 = json!({
            "version": 1,
            "artifact": {"kind": "mp4", "fileSize": 4096, "duration": 10.0, "objectIdentity": "\"sha256-abc\""},
            "requiredAudio": true
        });
        let parsed = Verification::parse(&mp4).unwrap();
        assert!(parsed.required_audio);
        let segments = json!({
            "version": 1,
            "artifact": {"kind": "segments", "manifestSha256": "a".repeat(64)},
            "requiredAudio": false
        });
        assert!(Verification::parse(&segments).is_ok());
    }

    #[test]
    fn rejects_malformed_requests() {
        for bad in [
            json!({"version": 2, "artifact": {"kind": "segments", "manifestSha256": "a".repeat(64)}, "requiredAudio": false}),
            json!({"version": 1, "artifact": {"kind": "segments", "manifestSha256": "A".repeat(64)}, "requiredAudio": false}),
            json!({"version": 1, "artifact": {"kind": "mp4", "fileSize": 0, "duration": 1.0, "objectIdentity": "\"x\""}, "requiredAudio": false}),
            json!({"version": 1, "artifact": {"kind": "mp4", "fileSize": 1, "duration": 1.0, "objectIdentity": "unquoted"}, "requiredAudio": false}),
            json!({"version": 1, "artifact": {"kind": "other"}, "requiredAudio": false}),
        ] {
            assert!(Verification::parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn object_identity_shape_matches_desktop() {
        assert!(is_object_identity("\"sha256-00ff\""));
        for bad in ["", "\"\"", "W/\"weak\"", "\"a\"b\"", "\"bad\nline\""] {
            assert!(!is_object_identity(bad), "{bad:?}");
        }
    }

    #[test]
    fn duration_tolerance_matches_desktop() {
        assert!(duration_matches(10.4, 10.0));
        assert!(!duration_matches(10.6, 10.0));
        assert!(duration_matches(1004.0, 1000.0));
        assert!(!duration_matches(1006.0, 1000.0));
        assert!(!duration_matches(1.0, 0.0));
    }

    #[test]
    fn probe_output_reports_streams_and_duration() {
        let out = br#"{"streams":[{"codec_type":"video"},{"codec_type":"audio"}],"format":{"duration":"12.5"}}"#;
        assert_eq!(
            parse_probe(out).unwrap(),
            Probe {
                duration: 12.5,
                has_video: true,
                has_audio: true
            }
        );
        assert!(parse_probe(br#"{"streams":[],"format":{}}"#).is_err());
    }

    #[tokio::test]
    async fn identity_is_quoted_sha256() {
        let dir = std::env::temp_dir().join(format!("cap-ident-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let file = dir.join("x");
        tokio::fs::write(&file, b"abc").await.unwrap();
        assert_eq!(
            file_identity(&file).await.unwrap(),
            "\"sha256-ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\""
        );
        tokio::fs::remove_dir_all(&dir).await.ok();
    }
}
