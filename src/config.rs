use std::env;
use std::path::PathBuf;

use crate::s3::S3Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageBackend {
    Local,
    S3,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub database_url: String,
    pub web_url: String,
    pub cap_signups: bool,
    pub jwt_ttl_secs: i64,
    pub storage_dir: PathBuf,
    pub port: u16,
    pub sign_secret: String,
    pub ffmpeg_path: String,
    pub ffprobe_path: String,
    pub plan_upgraded: bool,
    pub db_max_connections: u32,
    pub storage_backend: StorageBackend,
    pub s3: Option<S3Config>,
    pub cors_origins: Vec<String>,
    /// Whether newly created recordings are world-readable. Cap Desktop expects
    /// `true` so share links work immediately after upload.
    pub video_default_public: bool,
}

/// `ffprobe` next to a custom `FFMPEG_PATH` (e.g. `/opt/ff/bin/ffmpeg` ->
/// `/opt/ff/bin/ffprobe`), otherwise `ffprobe` on `PATH`.
pub fn default_ffprobe_path(ffmpeg_path: &str) -> String {
    match ffmpeg_path.strip_suffix("ffmpeg") {
        Some(prefix) if prefix.is_empty() || prefix.ends_with('/') || prefix.ends_with('\\') => {
            format!("{prefix}ffprobe")
        }
        _ => "ffprobe".into(),
    }
}

const WEAK_SIGN_SECRETS: &[&str] = &[
    "change-me-to-a-long-random-string",
    "changeme",
    "secret",
    "password",
    "test-secret-test-secret",
];

impl Config {
    pub fn from_env() -> Self {
        let database_url = env::var("DATABASE_URL").expect("DATABASE_URL is required");
        // strip Neon channel_binding param sqlx doesn't support
        let database_url = strip_db_params(&database_url);

        let web_url = env::var("WEB_URL").unwrap_or_else(|_| "http://localhost:8080".into());
        let port = env::var("PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(8080);
        let storage_dir = env::var("STORAGE_DIR").unwrap_or_else(|_| "./data".into());
        let ffmpeg_path = env::var("FFMPEG_PATH").unwrap_or_else(|_| "ffmpeg".into());
        let ffprobe_path =
            env::var("FFPROBE_PATH").unwrap_or_else(|_| default_ffprobe_path(&ffmpeg_path));

        let sign_secret = env::var("SIGN_SECRET").expect(
            "SIGN_SECRET is required: set it to a long random string, e.g. `openssl rand -hex 32`",
        );
        assert!(
            sign_secret.len() >= 16,
            "SIGN_SECRET must be at least 16 characters; use `openssl rand -hex 32`"
        );
        assert!(
            !WEAK_SIGN_SECRETS.contains(&sign_secret.as_str()),
            "SIGN_SECRET looks like a placeholder; use `openssl rand -hex 32`"
        );

        let cap_signups = env::var("CAP_SIGNUPS")
            .map(|v| v != "0" && v.to_lowercase() != "false")
            .unwrap_or(true);

        let jwt_ttl_secs = env::var("JWT_TTL")
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(30 * 86400);

        let plan_upgraded = env::var("CAP_PLAN_UPGRADED")
            .map(|v| v != "0" && v.to_lowercase() != "false")
            .unwrap_or(true);

        let db_max_connections = env::var("DB_MAX_CONNECTIONS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(5);

        let storage_backend = match env::var("STORAGE_BACKEND").as_deref() {
            Ok("s3") => StorageBackend::S3,
            Ok("local") | Err(_) => StorageBackend::Local,
            Ok(value) => panic!("STORAGE_BACKEND must be `local` or `s3`, got `{value}`"),
        };
        let s3 = (storage_backend == StorageBackend::S3)
            .then(|| S3Config::from_env().expect("invalid S3 configuration"));

        let cors_origins = env::var("CORS_ORIGINS")
            .ok()
            .map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let video_default_public = env::var("VIDEO_DEFAULT_PUBLIC")
            .map(|v| v != "0" && v.to_lowercase() != "false")
            .unwrap_or(true);

        Config {
            database_url,
            web_url,
            cap_signups,
            jwt_ttl_secs,
            storage_dir: PathBuf::from(storage_dir),
            port,
            sign_secret,
            ffmpeg_path,
            ffprobe_path,
            plan_upgraded,
            db_max_connections,
            storage_backend,
            s3,
            cors_origins,
            video_default_public,
        }
    }

    pub fn storage_backend_name(&self) -> &'static str {
        match self.storage_backend {
            StorageBackend::Local => "local",
            StorageBackend::S3 => "s3",
        }
    }
}

fn strip_db_params(url: &str) -> String {
    let s = url.to_string();
    if let Some(qpos) = s.find('?') {
        let base = &s[..qpos];
        let params = &s[qpos + 1..];
        let cleaned: Vec<&str> = params
            .split('&')
            .filter(|p| !p.starts_with("channel_binding"))
            .collect();
        if cleaned.is_empty() {
            base.to_string()
        } else {
            format!("{}?{}", base, cleaned.join("&"))
        }
    } else {
        s
    }
}

#[cfg(test)]
mod ffprobe_tests {
    use super::default_ffprobe_path;

    #[test]
    fn ffprobe_follows_custom_ffmpeg_directory() {
        assert_eq!(default_ffprobe_path("ffmpeg"), "ffprobe");
        assert_eq!(
            default_ffprobe_path("/opt/ff/bin/ffmpeg"),
            "/opt/ff/bin/ffprobe"
        );
        assert_eq!(default_ffprobe_path("/usr/bin/ffmpeg-7"), "ffprobe");
        assert_eq!(default_ffprobe_path("/usr/bin/myffmpeg"), "ffprobe");
    }
}
