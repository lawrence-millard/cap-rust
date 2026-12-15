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
    /// Read configuration from the environment; panics with every problem
    /// listed. Prefer [`Config::load`] where the caller can print them.
    pub fn from_env() -> Self {
        Self::load().unwrap_or_else(|problems| panic!("{}", problems.join("; ")))
    }

    /// Read configuration from the environment, collecting every problem
    /// (with its fix) instead of stopping at the first.
    pub fn load() -> Result<Self, Vec<String>> {
        let mut problems = Vec::new();
        let database_url = match env::var("DATABASE_URL") {
            Ok(url) if !url.trim().is_empty() => strip_db_params(&url),
            _ => {
                problems.push(
                    "DATABASE_URL is not set: point it at Postgres, e.g. postgres://cap:cap@localhost:5432/cap (docker compose sets it for you)".to_string(),
                );
                String::new()
            }
        };

        let web_url = env::var("WEB_URL")
            .unwrap_or_else(|_| "http://localhost:8080".into())
            .trim()
            .trim_end_matches('/')
            .to_string();
        if let Err(problem) = check_web_url(&web_url) {
            problems.push(problem);
        }
        let port = match env::var("PORT") {
            Err(_) => 8080,
            Ok(p) => p.parse().unwrap_or_else(|_| {
                problems.push(format!("PORT must be a number from 1 to 65535, got `{p}`"));
                8080
            }),
        };
        let storage_dir = env::var("STORAGE_DIR").unwrap_or_else(|_| "./data".into());
        let ffmpeg_path = env::var("FFMPEG_PATH").unwrap_or_else(|_| "ffmpeg".into());
        let ffprobe_path =
            env::var("FFPROBE_PATH").unwrap_or_else(|_| default_ffprobe_path(&ffmpeg_path));

        let sign_secret = env::var("SIGN_SECRET").unwrap_or_default();
        if let Err(problem) = check_sign_secret(&sign_secret) {
            problems.push(problem);
        }

        let cap_signups = env_flag("CAP_SIGNUPS", true);

        let jwt_ttl_secs = env::var("JWT_TTL")
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|ttl| *ttl > 0)
            .unwrap_or(30 * 86400);

        let plan_upgraded = env_flag("CAP_PLAN_UPGRADED", true);

        let db_max_connections = env::var("DB_MAX_CONNECTIONS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(5);

        let storage_backend = match env::var("STORAGE_BACKEND").as_deref() {
            Ok("s3") => StorageBackend::S3,
            Ok("local") | Ok("") | Err(_) => StorageBackend::Local,
            Ok(value) => {
                problems.push(format!(
                    "STORAGE_BACKEND must be `local` or `s3`, got `{value}`"
                ));
                StorageBackend::Local
            }
        };
        let s3 = if storage_backend == StorageBackend::S3 {
            match S3Config::from_env() {
                Ok(s3) => Some(s3),
                Err(error) => {
                    problems.push(format!("S3 configuration is invalid: {error}"));
                    None
                }
            }
        } else {
            None
        };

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

        let video_default_public = env_flag("VIDEO_DEFAULT_PUBLIC", true);

        if !problems.is_empty() {
            return Err(problems);
        }
        Ok(Config {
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
        })
    }

    pub fn storage_backend_name(&self) -> &'static str {
        match self.storage_backend {
            StorageBackend::Local => "local",
            StorageBackend::S3 => "s3",
        }
    }
}

fn env_flag(name: &str, default: bool) -> bool {
    env::var(name)
        .map(|v| {
            let v = v.trim().to_lowercase();
            !(v == "0" || v == "false" || v == "no" || v == "off")
        })
        .unwrap_or(default)
}

/// `WEB_URL` must be an absolute http(s) origin: Cap Desktop builds every
/// request from it.
pub fn check_web_url(web_url: &str) -> Result<(), String> {
    let parsed = url::Url::parse(web_url).map_err(|_| {
        format!("WEB_URL `{web_url}` is not a URL: use the address people open, e.g. https://cap.example.com")
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(format!(
            "WEB_URL `{web_url}` must start with http:// or https:// and name a host"
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(format!("WEB_URL `{web_url}` must not contain ? or #"));
    }
    Ok(())
}

pub fn check_sign_secret(secret: &str) -> Result<(), String> {
    if secret.is_empty() {
        return Err("SIGN_SECRET is not set: generate one with `openssl rand -hex 32` (scripts/setup.sh does this for you)".into());
    }
    if secret.len() < 16 {
        return Err(
            "SIGN_SECRET must be at least 16 characters: use `openssl rand -hex 32`".into(),
        );
    }
    if WEAK_SIGN_SECRETS.contains(&secret) {
        return Err(
            "SIGN_SECRET is a placeholder value: replace it with `openssl rand -hex 32`".into(),
        );
    }
    Ok(())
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
mod tests {
    use super::{check_sign_secret, check_web_url, default_ffprobe_path};

    #[test]
    fn web_url_validation() {
        assert!(check_web_url("http://localhost:8080").is_ok());
        assert!(check_web_url("https://cap.example.com").is_ok());
        assert!(check_web_url("https://example.com/cap").is_ok());
        assert!(check_web_url("cap.example.com").is_err());
        assert!(check_web_url("ftp://cap.example.com").is_err());
        assert!(check_web_url("https://cap.example.com/?x=1").is_err());
    }

    #[test]
    fn sign_secret_validation() {
        assert!(check_sign_secret("").is_err());
        assert!(check_sign_secret("short").is_err());
        assert!(check_sign_secret("changeme").is_err());
        assert!(check_sign_secret("test-secret-test-secret").is_err());
        assert!(check_sign_secret("8f2b3c9d0e1a4b5c6d7e8f9a0b1c2d3e").is_ok());
    }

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
