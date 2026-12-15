use axum::http::{HeaderName, HeaderValue, header};
use cap_server::{auth, config, doctor, routes, state, storage};
use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::sync::Arc;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

const USAGE: &str = "cap-server: self-hosted server for Cap Desktop and the Cap CLI

Usage:
  cap-server                          Start the server (reads config from the environment)
  cap-server check                    Check config, database, storage and ffmpeg, with fixes
  cap-server user add <username>      Create an account (password from CAP_PASSWORD or stdin)
  cap-server user reset-password <username>
                                      Set a new password for an account
  cap-server --version | --help

Setup guide: https://github.com/lawrence-millard/cap-rust/blob/main/docs/SETUP.md";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] | ["serve"] => {}
        ["--version" | "-V" | "version"] => {
            println!("cap-server {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        ["--help" | "-h" | "help"] => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        ["check" | "doctor"] => return check().await,
        ["user", "add", username] => return user_command(username, false).await,
        ["user", "reset-password", username] => return user_command(username, true).await,
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    }

    tracing_subscriber::registry()
        .with(tracing_subscriber::EnvFilter::new(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into()),
        ))
        .with(tracing_subscriber::fmt::layer())
        .init();

    let Some(config) = load_config() else {
        return ExitCode::from(2);
    };
    let state = match state::AppState::new(config).await {
        Ok(state) => Arc::new(state),
        Err(error) => {
            eprintln!(
                "cap-server: could not connect to Postgres: {error}\n  \u{2192} Check DATABASE_URL and that the database is running. `cap-server check` tests this."
            );
            return ExitCode::FAILURE;
        }
    };

    if let Err(error) = sqlx::migrate!("./migrations").run(&state.db).await {
        eprintln!("cap-server: database migration failed: {error}");
        return ExitCode::FAILURE;
    }

    // ensure legacy default user exists (pre-multi-user recordings are owned by it)
    if let Err(error) = sqlx::query(
        "INSERT INTO users (id, name, email) VALUES ('u_single_user', 'Owner', NULL)
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&state.db)
    .await
    {
        eprintln!("cap-server: failed to ensure legacy default user: {error}");
        return ExitCode::FAILURE;
    }

    for check in doctor::tools(&state.config).await {
        if let Some(fix) = &check.fix {
            tracing::warn!("{} {}: {fix}", check.name, check.summary);
        }
    }

    match routes::upload::recover_stale_mux_jobs(&state).await {
        Ok(count) if count > 0 => tracing::info!(count, "reclaimed stale mux jobs"),
        Ok(_) => {}
        Err(e) => tracing::error!("stale mux recovery failed: {e}"),
    }

    // Reclaim one bounded batch of stale mux work every hour.
    {
        let state = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                match routes::upload::recover_stale_mux_jobs(&state).await {
                    Ok(count) if count > 0 => {
                        tracing::info!(count, "reclaimed stale mux jobs")
                    }
                    Ok(_) => {}
                    Err(e) => tracing::error!("stale mux recovery failed: {e}"),
                }
            }
        });
    }

    // background task: sweep abandoned multipart staging dirs every hour
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
            loop {
                interval.tick().await;
                storage::cleanup_staging(&state, 24 * 3600).await;
            }
        });
    }

    let cors = build_cors(&state.config.web_url, &state.config.cors_origins);

    let app = routes::router(state.clone())
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::REFERRER_POLICY,
            HeaderValue::from_static("strict-origin-when-cross-origin"),
        ))
        .layer(TraceLayer::new_for_http())
        .layer(cors);

    let addr = format!("0.0.0.0:{}", state.config.port);
    tracing::info!("listening on {}", addr);
    tracing::info!("web_url: {}", state.config.web_url);
    tracing::info!("storage: {}", state.config.storage_dir.display());

    let listener = match tokio::net::TcpListener::bind(&addr).await {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!(
                "cap-server: cannot listen on {addr}: {error}\n  \u{2192} Another program may be using port {}. Set PORT to a free port.",
                state.config.port
            );
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(
        "open {} in a browser to check the setup",
        state.config.web_url
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("serve failed");

    // Drain in-flight mux jobs (bound the wait, then mark leftovers failed).
    state
        .mux_jobs
        .shutdown(&state.db, std::time::Duration::from_secs(30))
        .await;
    tracing::info!("shutdown complete");
    ExitCode::SUCCESS
}

fn load_config() -> Option<config::Config> {
    match config::Config::load() {
        Ok(config) => Some(config),
        Err(problems) => {
            eprintln!("cap-server can't start: fix these settings first\n");
            for problem in problems {
                eprintln!("  \u{2717} {problem}");
            }
            eprintln!("\nSettings come from environment variables or .env (see .env.example).");
            None
        }
    }
}

async fn check() -> ExitCode {
    println!("cap-server {} setup check\n", env!("CARGO_PKG_VERSION"));
    let Some(config) = load_config() else {
        return ExitCode::from(2);
    };
    let checks = doctor::run(&config).await;
    let ok = doctor::print(&checks);
    if ok {
        println!(
            "\nAll good. Start the server, then set Cap Desktop's Cap Server URL to {}",
            config.web_url
        );
        ExitCode::SUCCESS
    } else {
        println!("\nFix the items marked \u{2717}, then run `cap-server check` again.");
        ExitCode::FAILURE
    }
}

fn read_password() -> Option<String> {
    if let Ok(password) = std::env::var("CAP_PASSWORD")
        && !password.is_empty()
    {
        return Some(password);
    }
    eprint!("Password (8+ characters): ");
    std::io::stderr().flush().ok();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).ok()?;
    let password = line.trim_end_matches(['\r', '\n']).to_string();
    (!password.is_empty()).then_some(password)
}

async fn user_command(username: &str, reset: bool) -> ExitCode {
    let Some(config) = load_config() else {
        return ExitCode::from(2);
    };
    let db = match doctor::connect_database(&config).await {
        Ok(db) => db,
        Err(check) => {
            doctor::print(&[check]);
            return ExitCode::FAILURE;
        }
    };
    if let Err(error) = sqlx::migrate!("./migrations").run(&db).await {
        eprintln!("cap-server: database migration failed: {error}");
        return ExitCode::FAILURE;
    }
    let Some(password) = read_password() else {
        eprintln!("No password given. Set CAP_PASSWORD or type one when asked.");
        return ExitCode::from(2);
    };
    let result = if reset {
        auth::set_password(&db, username, &password).await
    } else {
        auth::register_user(&db, username, &password)
            .await
            .map(|_| ())
    };
    match result {
        Ok(()) if reset => {
            println!("Password updated for {}.", username.trim());
            ExitCode::SUCCESS
        }
        Ok(()) => {
            println!(
                "Created {}. Sign in from Cap Desktop with this username and password.",
                username.trim()
            );
            ExitCode::SUCCESS
        }
        Err(auth_error) => {
            let message = match auth_error {
                cap_server::error::ApiError::BadRequest(message) => message,
                other => other.to_string(),
            };
            eprintln!("cap-server: {message}");
            ExitCode::FAILURE
        }
    }
}

fn build_cors(web_url: &str, extra_origins: &[String]) -> CorsLayer {
    let mut origins = Vec::new();
    if let Ok(origin) = HeaderValue::from_str(web_url.trim_end_matches('/')) {
        origins.push(origin);
    }
    for origin in extra_origins {
        let trimmed = origin.trim().trim_end_matches('/');
        if let Ok(value) = HeaderValue::from_str(trimmed) {
            origins.push(value);
        }
    }
    assert!(
        !origins.is_empty(),
        "no valid CORS origins: set WEB_URL or CORS_ORIGINS to a valid origin"
    );
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(origins))
        .allow_methods(Any)
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::ACCEPT,
            HeaderName::from_static("range"),
        ])
}

/// Wait for SIGINT (Ctrl-C) or SIGTERM, then shut down cleanly so in-flight
/// uploads finish writing before the process exits.
async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};

    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install ctrl_c handler");
    };

    let terminate = async {
        signal(SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutdown signal received, draining connections");
}
