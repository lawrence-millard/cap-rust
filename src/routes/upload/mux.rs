use serde_json::{Value, json};
use std::sync::Arc;
use tokio::fs;
use tokio::io::AsyncReadExt;

use super::{FFMPEG_TIMEOUT, MAX_MANIFEST_SIZE, MAX_SEGMENTS, MUX_RECOVERY_BATCH, TempFileGuard};
use crate::state::AppState;
use crate::storage;

/// Reclaims one bounded batch of mux jobs left stale by a stopped process.
pub async fn recover_stale_mux_jobs(state: &Arc<AppState>) -> Result<u64, sqlx::Error> {
    // Ten serial jobs can spend five hours in MuxJobs at the ffmpeg timeout.
    // Six hours keeps this process's queued and running jobs outside recovery.
    let claimed = sqlx::query_as::<_, (String, String)>(
        "WITH candidates AS ( \
             SELECT id FROM videos \
             WHERE source->>'type' = 'desktopSegments' \
               AND storage_backend = 'local' \
               AND mux_status IN ('processing', 'error', 'queued') \
               AND updated_at < now() - interval '6 hours' \
             ORDER BY id \
             LIMIT $1 \
             FOR UPDATE SKIP LOCKED \
         ) \
         UPDATE videos AS v \
         SET mux_status = 'processing', mux_error = NULL, updated_at = now() \
         FROM candidates AS c \
         WHERE v.id = c.id \
         RETURNING v.id, v.owner_id",
    )
    .bind(MUX_RECOVERY_BATCH)
    .fetch_all(&state.db)
    .await?;

    let count = claimed.len() as u64;
    for (video_id, user_id) in claimed {
        let state_bg = state.clone();
        let job_id = video_id.clone();
        let failed_id = video_id.clone();
        if !state.mux_jobs.try_spawn(job_id, async move {
            mux_segments(&state_bg, &user_id, &video_id).await;
        }) {
            set_mux_error(state, &failed_id, "server shutting down").await;
        }
    }
    Ok(count)
}

pub(super) async fn mux_segments(state: &AppState, user_id: &str, video_id: &str) {
    let seg_dir_key = format!("{user_id}/{video_id}/segments");
    let seg_dir = match storage::resolve(state, &seg_dir_key) {
        Ok(d) => d,
        Err(_) => {
            set_mux_error(state, video_id, "missing segments dir").await;
            return;
        }
    };
    let manifest_path = seg_dir.join("manifest.json");
    let manifest = match read_limited(&manifest_path, MAX_MANIFEST_SIZE).await {
        Ok(b) => match serde_json::from_slice::<Value>(&b) {
            Ok(v) => v,
            Err(_) => {
                set_mux_error(state, video_id, "invalid manifest.json").await;
                return;
            }
        },
        Err(_) => {
            set_mux_error(state, video_id, "missing manifest.json").await;
            return;
        }
    };

    let concat_ok = concat_mp4(state, user_id, video_id, &seg_dir, &manifest).await;
    if !concat_ok {
        set_mux_error(state, video_id, "ffmpeg mux failed").await;
        return;
    }

    // update source to desktopMP4 and mark complete
    let src = json!({"type": "desktopMP4"});
    if let Err(e) = sqlx::query(
        "UPDATE videos SET source = $1, mux_status = 'complete', mux_error = NULL, updated_at = now() WHERE id = $2",
    )
    .bind(&src)
    .bind(video_id)
    .execute(&state.db)
    .await
    {
        tracing::error!("mux: failed to mark video {video_id} complete: {e}");
        // Leave the row re-claimable instead of stranding it in 'processing'.
        set_mux_error(state, video_id, "mux completed but status update failed").await;
    }
}

async fn read_limited(path: &std::path::Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .await?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file exceeds size limit",
        ));
    }
    Ok(bytes)
}

pub(super) async fn set_mux_error(state: &AppState, video_id: &str, msg: &str) {
    tracing::warn!("mux failed for video {video_id}: {msg}");
    sqlx::query(
        "UPDATE videos SET mux_status = 'error', mux_error = $1, updated_at = now() WHERE id = $2",
    )
    .bind(msg)
    .bind(video_id)
    .execute(&state.db)
    .await
    .ok();
}

async fn list_segments(
    dir: &std::path::Path,
) -> std::io::Result<(std::path::PathBuf, Vec<String>)> {
    let init = dir.join("init.mp4");
    let mut segs = Vec::new();
    let mut entries = fs::read_dir(dir).await?;
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".m4s") {
            if segs.len() == MAX_SEGMENTS {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "segment count exceeds limit",
                ));
            }
            segs.push(name);
        }
    }
    segs.sort();
    Ok((init, segs))
}

async fn concat_mp4(
    state: &AppState,
    user_id: &str,
    video_id: &str,
    seg_dir: &std::path::Path,
    manifest: &Value,
) -> bool {
    let (video_init, video_segs) = match list_segments(&seg_dir.join("video")).await {
        Ok(segments) => segments,
        Err(e) => {
            tracing::error!("mux: video segment scan failed: {e}");
            return false;
        }
    };
    let (audio_init, audio_segs) = match list_segments(&seg_dir.join("audio")).await {
        Ok(segments) => segments,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            (seg_dir.join("audio/init.mp4"), Vec::new())
        }
        Err(e) => {
            tracing::error!("mux: audio segment scan failed: {e}");
            return false;
        }
    };

    // prefer manifest-declared segment ordering when available
    let video_segs =
        if let Some(entries) = manifest.get("video_segments").and_then(|v| v.as_array()) {
            if !entries.is_empty() && entries[0].is_object() {
                if entries.len() > MAX_SEGMENTS {
                    return false;
                }
                ordered_segments(&seg_dir.join("video"), entries)
            } else {
                video_segs
            }
        } else {
            video_segs
        };

    let has_video = !video_segs.is_empty();
    let has_audio = !audio_segs.is_empty();
    if !has_video || video_segs.len().saturating_add(audio_segs.len()) > MAX_SEGMENTS {
        return false;
    }

    // build m3u8 playlists ffmpeg can consume (EXT-X-MAP handles fMP4 init)
    // write each into its own subdir so relative URIs resolve to the segments
    if has_audio
        && write_m3u8(&seg_dir.join("audio"), "audio", &audio_init, &audio_segs)
            .await
            .is_err()
    {
        return false;
    }
    if write_m3u8(&seg_dir.join("video"), "video", &video_init, &video_segs)
        .await
        .is_err()
    {
        return false;
    }

    let dest_key = format!("{user_id}/{video_id}/result.mp4");
    let dest = match storage::resolve(state, &dest_key) {
        Ok(d) => d,
        Err(_) => return false,
    };
    if let Err(e) = storage::ensure_parent(state, &dest_key).await {
        tracing::error!("mux: mkdir failed {e}");
        return false;
    }
    let temp = dest.with_file_name(format!(".result-{}.tmp.mp4", uuid::Uuid::new_v4()));
    let mut temp_guard = TempFileGuard::new(temp);

    let mut cmd = tokio::process::Command::new(&state.config.ffmpeg_path);
    cmd.kill_on_drop(true)
        .arg("-y")
        .arg("-loglevel")
        .arg("error")
        .arg("-allowed_extensions")
        .arg("ALL")
        .arg("-i")
        .arg(seg_dir.join("video/video.m3u8"));
    if has_audio {
        cmd.arg("-i").arg(seg_dir.join("audio/audio.m3u8"));
    }
    cmd.arg("-map").arg("0:v:0");
    if has_audio {
        cmd.arg("-map").arg("1:a:0");
    }
    cmd.arg("-c")
        .arg("copy")
        .arg("-movflags")
        .arg("+faststart")
        .arg(temp_guard.path());
    cmd.stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            tracing::error!("ffmpeg not found or failed: {e}");
            temp_guard.cleanup().await;
            return false;
        }
    };
    let mut stderr = child.stderr.take().expect("piped ffmpeg stderr");
    let stderr_task = tokio::spawn(async move {
        const RETAIN: usize = 1024 * 1024;
        let mut retained = Vec::new();
        let mut buffer = [0_u8; 8192];
        loop {
            match stderr.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) if retained.len() < RETAIN => {
                    retained.extend_from_slice(&buffer[..read.min(RETAIN - retained.len())]);
                }
                Ok(_) => {}
            }
        }
        retained
    });
    let status = tokio::time::timeout(FFMPEG_TIMEOUT, child.wait()).await;
    match status {
        Ok(Ok(status)) => {
            let stderr = stderr_task.await.unwrap_or_default();
            if status.success() {
                if let Err(e) = fs::rename(temp_guard.path(), &dest).await {
                    tracing::error!("mux: publish failed: {e}");
                    temp_guard.cleanup().await;
                    return false;
                }
                temp_guard.disarm();
                let _ = fs::remove_file(seg_dir.join("video/video.m3u8")).await;
                let _ = fs::remove_file(seg_dir.join("audio/audio.m3u8")).await;
                true
            } else {
                tracing::error!("ffmpeg mux failed: {}", String::from_utf8_lossy(&stderr));
                temp_guard.cleanup().await;
                false
            }
        }
        Ok(Err(e)) => {
            stderr_task.abort();
            tracing::error!("ffmpeg not found or failed: {e}");
            temp_guard.cleanup().await;
            false
        }
        Err(_) => {
            let _ = child.kill().await;
            stderr_task.abort();
            tracing::error!("ffmpeg mux timed out after 30 minutes");
            temp_guard.cleanup().await;
            false
        }
    }
}

fn ordered_segments(dir: &std::path::Path, entries: &[Value]) -> Vec<String> {
    let mut items: Vec<(i64, String)> = entries
        .iter()
        .filter_map(|e| {
            let index = e.get("index")?.as_i64()?;
            Some((index, format!("segment_{:03}.m4s", index)))
        })
        .collect();
    items.sort_by_key(|(i, _)| *i);
    items
        .iter()
        .map(|(_, name)| {
            dir.join(name)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string()
        })
        .collect()
}

async fn write_m3u8(
    seg_dir: &std::path::Path,
    kind: &str,
    init: &std::path::Path,
    segs: &[String],
) -> std::io::Result<()> {
    let init_name = init
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "init.mp4".into());
    let mut content = String::from(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:0\n",
    );
    content.push_str(&format!("#EXT-X-MAP:URI=\"{init_name}\"\n"));
    for s in segs {
        content.push_str("#EXTINF:2.000,\n");
        content.push_str(s);
        content.push('\n');
    }
    content.push_str("#EXT-X-ENDLIST\n");
    fs::write(seg_dir.join(format!("{kind}.m3u8")), content).await
}
