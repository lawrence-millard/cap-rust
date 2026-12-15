//! Setup checks shared by `cap-server check` and the server's home page.
//! Each check says what it found and, when something is wrong, how to fix it.

use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use crate::config::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Fail,
}

#[derive(Debug, Clone)]
pub struct Check {
    pub name: &'static str,
    pub level: Level,
    /// Short public summary, safe to show on the home page.
    pub summary: String,
    /// Extra detail for the terminal (versions, paths).
    pub detail: Option<String>,
    pub fix: Option<String>,
}

impl Check {
    fn ok(name: &'static str, summary: impl Into<String>) -> Self {
        Self {
            name,
            level: Level::Ok,
            summary: summary.into(),
            detail: None,
            fix: None,
        }
    }

    fn warn(name: &'static str, summary: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            name,
            level: Level::Warn,
            summary: summary.into(),
            detail: None,
            fix: Some(fix.into()),
        }
    }

    fn fail(name: &'static str, summary: impl Into<String>, fix: impl Into<String>) -> Self {
        Self {
            name,
            level: Level::Fail,
            summary: summary.into(),
            detail: None,
            fix: Some(fix.into()),
        }
    }

    fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

fn is_local_host(web_url: &str) -> bool {
    url::Url::parse(web_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .is_some_and(|h| {
            h == "localhost" || h == "127.0.0.1" || h == "[::1]" || h.ends_with(".local")
        })
}

pub fn web_url(config: &Config) -> Check {
    let https = config.web_url.starts_with("https://");
    if https || is_local_host(&config.web_url) {
        Check::ok("Public URL", if https { "HTTPS" } else { "local only" })
            .with_detail(config.web_url.clone())
    } else {
        Check::warn(
            "Public URL",
            "plain HTTP",
            "Cap Desktop sends sign-in keys to this address. Put HTTPS in front (see the Caddyfile) and set WEB_URL to the https:// address.",
        )
        .with_detail(config.web_url.clone())
    }
}

pub fn signups(config: &Config) -> Check {
    match (config.cap_signups, is_local_host(&config.web_url)) {
        (false, _) => Check::ok("Sign-ups", "closed").with_detail(
            "New accounts: `cap-server user add <name>`, or set CAP_SIGNUPS=true for a while",
        ),
        (true, true) => Check::ok("Sign-ups", "open"),
        (true, false) => Check::warn(
            "Sign-ups",
            "open",
            "Anyone who can reach this server can create an account. Create yours, then set CAP_SIGNUPS=false.",
        ),
    }
}

pub async fn storage(config: &Config) -> Check {
    if config.storage_backend_name() == "s3" {
        return Check::warn(
            "Storage",
            "S3 (experimental)",
            "S3 handles direct MP4 uploads only. Use STORAGE_BACKEND=local for Instant Mode, screenshots and multipart uploads.",
        );
    }
    let dir = &config.storage_dir;
    let probe = dir.join(format!(".cap-write-check-{}", uuid::Uuid::new_v4()));
    let result = async {
        tokio::fs::create_dir_all(dir).await?;
        tokio::fs::write(&probe, b"ok").await?;
        tokio::fs::remove_file(&probe).await
    }
    .await;
    match result {
        Ok(()) => Check::ok("Storage", "writable").with_detail(dir.display().to_string()),
        Err(error) => Check::fail(
            "Storage",
            "not writable",
            format!(
                "cap-server cannot write to STORAGE_DIR ({}): {error}. Create it and give the server user write access.",
                dir.display()
            ),
        ),
    }
}

pub async fn database(db: &sqlx::PgPool) -> Check {
    match sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(db).await {
        Ok(_) => Check::ok("Database", "connected"),
        Err(error) => Check::fail(
            "Database",
            "unreachable",
            "Check DATABASE_URL and that Postgres is running.",
        )
        .with_detail(error.to_string()),
    }
}

pub async fn connect_database(config: &Config) -> Result<sqlx::PgPool, Check> {
    let options = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(5));
    match tokio::time::timeout(Duration::from_secs(8), options.connect(&config.database_url)).await
    {
        Ok(Ok(pool)) => Ok(pool),
        Ok(Err(error)) => Err(Check::fail(
            "Database",
            "unreachable",
            "Check DATABASE_URL (user, password, host, database name) and that Postgres is running.",
        )
        .with_detail(error.to_string())),
        Err(_) => Err(Check::fail(
            "Database",
            "timed out",
            "Postgres did not answer within 8 seconds. Check the host and port in DATABASE_URL.",
        )),
    }
}

async fn tool_version(path: &str) -> Result<String, String> {
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(path)
            .arg("-version")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output(),
    )
    .await
    .map_err(|_| "timed out".to_string())?
    .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!("exited with {}", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or_default()
        .split(" Copyright")
        .next()
        .unwrap_or_default()
        .chars()
        .take(80)
        .collect())
}

async fn tool(name: &'static str, path: &str, env: &str, needed_for: &str) -> Check {
    match tool_version(path).await {
        Ok(version) => Check::ok(name, "found").with_detail(version),
        Err(error) => Check::fail(
            name,
            "missing",
            format!(
                "Install ffmpeg{} or set {env} to its full path. Needed for {needed_for}.",
                if name == "ffprobe" {
                    " (ffprobe comes with it)"
                } else {
                    ""
                }
            ),
        )
        .with_detail(format!("{path}: {error}")),
    }
}

static TOOLS: OnceLock<Vec<Check>> = OnceLock::new();

/// ffmpeg and ffprobe, probed once per process (the home page calls this).
pub async fn tools(config: &Config) -> Vec<Check> {
    if let Some(cached) = TOOLS.get() {
        return cached.clone();
    }
    let checks = vec![
        tool(
            "ffmpeg",
            &config.ffmpeg_path,
            "FFMPEG_PATH",
            "Instant Mode recordings and upload checks",
        )
        .await,
        tool(
            "ffprobe",
            &config.ffprobe_path,
            "FFPROBE_PATH",
            "upload checks before Cap Desktop deletes its local copy",
        )
        .await,
    ];
    TOOLS.get_or_init(|| checks).clone()
}

pub async fn pending_migrations(db: &sqlx::PgPool) -> Check {
    let embedded = sqlx::migrate!("./migrations").iter().count() as i64;
    let applied =
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM _sqlx_migrations WHERE success")
            .fetch_one(db)
            .await
            .unwrap_or(0);
    if applied >= embedded {
        Check::ok("Migrations", "up to date").with_detail(format!("{applied} applied"))
    } else {
        Check::ok(
            "Migrations",
            format!("{} to apply on next start", embedded - applied),
        )
    }
}

/// Everything `cap-server check` reports, in order.
pub async fn run(config: &Config) -> Vec<Check> {
    let mut checks = vec![web_url(config), signups(config)];
    match connect_database(config).await {
        Ok(db) => {
            checks.push(database(&db).await);
            checks.push(pending_migrations(&db).await);
        }
        Err(check) => checks.push(check),
    }
    checks.push(storage(config).await);
    checks.extend(tools(config).await);
    checks
}

pub fn print(checks: &[Check]) -> bool {
    let mut ok = true;
    for check in checks {
        let mark = match check.level {
            Level::Ok => "\u{2713}",
            Level::Warn => "!",
            Level::Fail => {
                ok = false;
                "\u{2717}"
            }
        };
        let detail = check
            .detail
            .as_deref()
            .map(|d| format!("  ({d})"))
            .unwrap_or_default();
        println!("  {mark} {:<11} {}{detail}", check.name, check.summary);
        if let Some(fix) = &check.fix {
            println!("      \u{2192} {fix}");
        }
    }
    ok
}
