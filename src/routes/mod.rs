//! HTTP surface. Each `*_routes` function below owns one client's routes, so
//! the full map reads top to bottom: pages, account, owner video API,
//! collaboration, Cap Desktop, uploads, and the Cap CLI (`/api/v1`).

use axum::Router;
use axum::routing::{delete, get, patch, post, put};
use std::sync::Arc;

use crate::state::AppState;

pub mod access;
pub mod auth;
pub mod changelog;
pub mod collaboration;
pub mod desktop;
pub mod embed;
pub mod health;
pub mod home;
pub mod media;
pub mod playlist;
pub mod session;
pub mod share;
pub mod ui;
pub mod upload;
pub mod v1;
pub mod videos;

type Routes = Router<Arc<AppState>>;

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .merge(page_routes())
        .nest(
            "/api",
            Router::new()
                .merge(account_routes())
                .merge(video_routes())
                .merge(collaboration_routes())
                .merge(desktop_routes())
                .merge(upload_routes()),
        )
        .nest("/api/v1", v1::router())
        .with_state(state)
}

/// Browser pages and signed media.
fn page_routes() -> Routes {
    Router::new()
        .route("/", get(home::page))
        .route("/health", get(health::health))
        .route("/s/{video_id}", get(share::video))
        .route("/embed/{video_id}", get(embed::embed))
        .route(
            "/cli/authorize",
            get(v1::authorize::page).post(v1::authorize::submit),
        )
        .route("/media/{*key}", get(media::get))
        .route("/up/{*key}", put(media::put).post(media::put))
}

/// Sign-in, accounts and API keys.
fn account_routes() -> Routes {
    Router::new()
        .route(
            "/desktop/session/request",
            get(session::request).post(session::request_post),
        )
        .route("/auth/register", post(auth::register))
        .route("/auth/login", post(auth::login))
        .route("/api-keys", get(videos::list_api_keys))
        .route("/api-keys/{key_id}", delete(videos::revoke_api_key))
}

/// Owner video API and public playback helpers.
fn video_routes() -> Routes {
    Router::new()
        .route("/videos", get(videos::list))
        .route(
            "/videos/{video_id}",
            get(videos::get)
                .patch(videos::patch)
                .delete(videos::delete_video),
        )
        .route("/videos/{video_id}/status", get(videos::status))
        .route("/videos/{video_id}/download", get(videos::download))
        .route("/videos/{video_id}/access", patch(access::set_access))
        .route(
            "/public/videos/{video_id}/access/unlock",
            post(access::unlock),
        )
        .route("/oembed", get(embed::oembed))
        .route("/playlist", get(playlist::get))
}

/// Captions, comments, reactions, views and download preference.
fn collaboration_routes() -> Routes {
    Router::new()
        .route(
            "/videos/{video_id}/captions",
            get(collaboration::owner_captions).post(collaboration::create_caption),
        )
        .route(
            "/videos/{video_id}/captions/{caption_id}",
            put(collaboration::patch_caption)
                .patch(collaboration::patch_caption)
                .delete(collaboration::delete_caption),
        )
        .route(
            "/videos/{video_id}/comments",
            get(collaboration::list_comments).post(collaboration::create_comment),
        )
        .route(
            "/videos/{video_id}/comments/{comment_id}",
            get(collaboration::get_comment)
                .patch(collaboration::patch_comment)
                .delete(collaboration::delete_comment),
        )
        .route(
            "/videos/{video_id}/reactions",
            get(collaboration::list_reactions).put(collaboration::toggle_reaction),
        )
        .route("/videos/{video_id}/views", get(collaboration::view_totals))
        .route(
            "/videos/{video_id}/collaboration",
            get(collaboration::owner_settings).patch(collaboration::patch_settings),
        )
        .route(
            "/public/videos/{video_id}/captions",
            get(collaboration::public_captions),
        )
        .route(
            "/public/videos/{video_id}/reactions",
            get(collaboration::public_reactions),
        )
        .route(
            "/public/videos/{video_id}/views",
            post(collaboration::record_view),
        )
        .route(
            "/public/videos/{video_id}/collaboration",
            get(collaboration::public_settings),
        )
}

/// What Cap Desktop calls besides uploads.
fn desktop_routes() -> Routes {
    Router::new()
        .route("/desktop/user/profile", get(desktop::user_profile))
        .route("/desktop/plan", get(desktop::plan))
        .route("/desktop/organizations", get(desktop::organizations))
        .route("/desktop/s3/config/get", get(desktop::s3_config_get))
        .route(
            "/desktop/storage/integrations",
            get(desktop::storage_integrations),
        )
        .route("/desktop/s3/config", post(desktop::storage_managed))
        .route("/desktop/s3/config/test", post(desktop::storage_managed))
        .route(
            "/desktop/s3/config/delete",
            delete(desktop::storage_managed),
        )
        .route(
            "/desktop/storage/set-active",
            post(desktop::storage_managed),
        )
        .route(
            "/desktop/storage/google-drive/{action}",
            post(desktop::storage_managed).delete(desktop::storage_managed),
        )
        .route("/desktop/video/new-id", get(desktop::video_new_id))
        .route("/desktop/video/create", get(desktop::video_create))
        .route(
            "/desktop/screenshot/replaced",
            post(desktop::screenshot_replaced),
        )
        .route("/desktop/video/status", get(desktop::video_status))
        .route(
            "/desktop/video/delete",
            get(desktop::video_delete).delete(desktop::video_delete),
        )
        .route("/desktop/video/progress", post(desktop::video_progress))
        .route("/desktop/feedback", post(desktop::feedback))
        .route("/desktop/logs", post(desktop::logs))
        .route(
            "/desktop/meetings/capabilities",
            get(desktop::meetings_capabilities),
        )
        .route("/changelog", get(changelog::posts))
        .route("/changelog/status", get(changelog::status))
}

/// Signed, multipart and completion uploads (Desktop and legacy CLI).
fn upload_routes() -> Routes {
    Router::new()
        .route("/upload/signed", post(upload::signed))
        .route("/upload/signed/batch", post(upload::signed_batch))
        .route(
            "/upload/multipart/initiate",
            post(upload::multipart_initiate),
        )
        .route(
            "/upload/multipart/presign-part",
            post(upload::multipart_presign_part),
        )
        .route(
            "/upload/multipart/complete",
            post(upload::multipart_complete),
        )
        .route("/upload/multipart/abort", post(upload::multipart_abort))
        .route(
            "/upload/recording-complete",
            post(upload::recording_complete),
        )
}
