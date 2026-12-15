//! `/api/v1/me`, `/organizations`, `/caps/*` and `/operations/*`.

use axum::extract::{Path, Query, State};
use axum::response::Json;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

use super::{AgentCaller, PERSONAL_ORG_ID, V1Error, V1Json, db_error, with_request_id};
use crate::routes::videos::delete_owned_video;
use crate::state::AppState;
use crate::storage;

const MAX_PAGE: i64 = 100;
const DEFAULT_PAGE: i64 = 25;
const DOWNLOAD_TTL: i64 = 3600;

fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// GET /api/v1/me
pub async fn me(
    State(state): State<Arc<AppState>>,
    caller: AgentCaller,
) -> Result<Json<Value>, V1Error> {
    caller.require("profile:read")?;
    let created_at =
        sqlx::query_scalar::<_, DateTime<Utc>>("SELECT created_at FROM users WHERE id = $1")
            .bind(caller.user_id())
            .fetch_one(&state.db)
            .await
            .map_err(db_error)?;
    let user = &caller.user;
    Ok(with_request_id(json!({
        "id": user.id,
        "email": user.email.clone().or_else(|| user.username.clone()).unwrap_or_default(),
        "name": user.name.clone().or_else(|| user.username.clone()),
        "lastName": null,
        "image": null,
        "activeOrganizationId": PERSONAL_ORG_ID,
        "defaultOrganizationId": PERSONAL_ORG_ID,
        "createdAt": ts(created_at),
        "capabilities": {},
    })))
}

/// GET /api/v1/organizations: one synthetic personal organization.
pub async fn organizations(State(state): State<Arc<AppState>>, caller: AgentCaller) -> Json<Value> {
    let name = url::Url::parse(&state.config.web_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| "cap-server".into());
    with_request_id(json!({
        "organizations": [{
            "id": PERSONAL_ORG_ID,
            "name": name,
            "ownerId": caller.user_id(),
            "role": "owner",
            "hasProSeat": state.config.plan_upgraded,
            "allowedEmailDomain": null,
            "customDomain": null,
            "domainVerifiedAt": null,
            "icon": null,
            "shareableLinkIcon": null,
            "settings": {},
            "billing": { "status": null, "plan": if state.config.plan_upgraded { "pro" } else { "free" } },
            "createdAt": ts(Utc::now()),
            "updatedAt": ts(Utc::now()),
            "capabilities": {},
        }],
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListParams {
    cursor: Option<String>,
    limit: Option<String>,
    scope: Option<String>,
    search: Option<String>,
    updated_after: Option<String>,
}

const CAP_COLUMNS: &str = "v.id, v.name, v.created_at, v.updated_at, v.duration, v.public, v.access_mode, \
     v.owner_id, u.name AS owner_name, u.username AS owner_username, v.is_screenshot, v.storage_backend, \
     v.mux_status, v.mux_error, \
     (SELECT count(*) FROM video_comments c WHERE c.video_id = v.id) AS comment_count, \
     (SELECT count(*) FROM video_reactions r WHERE r.video_id = v.id) AS reaction_count, \
     (up.video_id IS NOT NULL) AS upload_pending";

#[derive(sqlx::FromRow)]
struct CapRow {
    id: String,
    name: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    duration: Option<f64>,
    public: bool,
    access_mode: String,
    owner_id: String,
    owner_name: Option<String>,
    owner_username: Option<String>,
    is_screenshot: bool,
    storage_backend: String,
    mux_status: Option<String>,
    mux_error: Option<String>,
    comment_count: i64,
    reaction_count: i64,
    upload_pending: bool,
}

fn process(status: &str, reason: Option<&str>) -> Value {
    json!({ "status": status, "reason": reason, "retryable": status == "error" })
}

fn capability(allowed: bool, reason: Option<&str>) -> Value {
    json!({ "allowed": allowed, "reason": if allowed { None } else { reason } })
}

fn cap_status(state: &AppState, row: &CapRow) -> Value {
    let (id, owner, backend, mux_status, mux_error, upload_pending) = (
        &row.id,
        &row.owner_id,
        &row.storage_backend,
        row.mux_status.as_deref(),
        row.mux_error.as_deref(),
        row.upload_pending,
    );
    let has_file = backend == "s3" && !upload_pending
        || storage::exists(state, &format!("{owner}/{id}/result.mp4"))
        || storage::exists(state, &format!("{owner}/{id}/raw-upload.mp4"))
        || (row.is_screenshot && !upload_pending);
    let (overall, upload) = match mux_status {
        Some("error") => ("error", process("error", mux_error)),
        Some("processing") | Some("queued") => ("processing", process("processing", None)),
        _ if has_file => ("ready", process("complete", None)),
        _ if upload_pending => ("processing", process("processing", None)),
        _ => ("processing", process("not_started", None)),
    };
    let unsupported = process(
        "unavailable",
        Some("Not available on self-hosted cap-server"),
    );
    json!({
        "id": id,
        "overall": overall,
        "upload": upload,
        "transcript": unsupported,
        "ai": unsupported,
        "updatedAt": ts(row.updated_at),
    })
}

fn cap_json(state: &AppState, caller: &AgentCaller, row: &CapRow) -> Value {
    let scope = |s: &str| caller.has_scope(s);
    let disabled = capability(false, Some("CONTENT_DISABLED"));
    let scoped = |s: &str| capability(scope(s), Some("SCOPE_REQUIRED"));
    json!({
        "id": row.id,
        "shareUrl": format!("{}/s/{}", state.config.web_url, row.id),
        "title": row.name.clone().unwrap_or_else(|| "Cap Recording".into()),
        "aiTitle": null,
        "createdAt": ts(row.created_at),
        "updatedAt": ts(row.updated_at),
        "durationMs": row.duration.map(|secs| (secs * 1000.0).round()),
        "owner": { "id": row.owner_id, "name": row.owner_name.clone().or_else(|| row.owner_username.clone()) },
        "organizationId": PERSONAL_ORG_ID,
        "folderId": null,
        "access": "owned",
        "sharing": { "public": row.public, "protected": row.access_mode == "password" },
        "counts": { "comments": row.comment_count, "reactions": row.reaction_count },
        "status": cap_status(state, row),
        "capabilities": {
            "view": scoped("caps:read"),
            "summary": disabled,
            "chapters": disabled,
            "transcript": disabled,
            "comments": scoped("caps:read"),
            "reactions": scoped("caps:read"),
            "download": scoped("caps:read"),
            "comment": disabled,
            "react": disabled,
            "editTitle": scoped("caps:write"),
            "editVisibility": scoped("caps:write"),
            "processTranscript": disabled,
            "processAi": disabled,
            "editTranscript": disabled,
            "editPassword": disabled,
            "duplicate": disabled,
            "delete": scoped("caps:delete"),
        },
    })
}

async fn load_cap(state: &AppState, caller: &AgentCaller, id: &str) -> Result<CapRow, V1Error> {
    let sql = format!(
        "SELECT {CAP_COLUMNS} FROM videos v JOIN users u ON u.id = v.owner_id \
         LEFT JOIN video_uploads up ON up.video_id = v.id \
         WHERE v.id = $1 AND v.owner_id = $2"
    );
    sqlx::query_as::<_, CapRow>(&sql)
        .bind(id)
        .bind(caller.user_id())
        .fetch_optional(&state.db)
        .await
        .map_err(db_error)?
        .ok_or_else(|| V1Error::not_found("Cap not found"))
}

/// Opaque cursor: the next row offset.
fn parse_cursor(cursor: Option<&str>) -> Result<i64, V1Error> {
    match cursor.filter(|c| !c.is_empty()) {
        None => Ok(0),
        Some(c) => c
            .strip_prefix("o")
            .and_then(|n| n.parse::<i64>().ok())
            .filter(|n| (0..=1_000_000).contains(n))
            .ok_or_else(|| V1Error::bad_request("cursor is invalid")),
    }
}

fn parse_limit(limit: Option<&str>) -> Result<i64, V1Error> {
    match limit {
        None => Ok(DEFAULT_PAGE),
        Some(l) => l
            .parse::<i64>()
            .ok()
            .filter(|n| (1..=MAX_PAGE).contains(n))
            .ok_or_else(|| V1Error::bad_request("limit must be 1-100")),
    }
}

/// GET /api/v1/caps
pub async fn list(
    State(state): State<Arc<AppState>>,
    caller: AgentCaller,
    Query(params): Query<ListParams>,
) -> Result<Json<Value>, V1Error> {
    caller.require("caps:read")?;
    let offset = parse_cursor(params.cursor.as_deref())?;
    let limit = parse_limit(params.limit.as_deref())?;
    let updated_after = params
        .updated_after
        .as_deref()
        .map(|s| {
            DateTime::parse_from_rfc3339(s)
                .map(|t| t.with_timezone(&Utc))
                .map_err(|_| V1Error::bad_request("updatedAfter must be an RFC 3339 timestamp"))
        })
        .transpose()?;
    // No sharing between accounts here, so "shared" is always empty.
    if params.scope.as_deref() == Some("shared") {
        return Ok(with_request_id(json!({ "caps": [], "nextCursor": null })));
    }
    let search = params
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| {
            format!(
                "%{}%",
                s.replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            )
        });

    let sql = format!(
        "SELECT {CAP_COLUMNS} FROM videos v JOIN users u ON u.id = v.owner_id \
         LEFT JOIN video_uploads up ON up.video_id = v.id \
         WHERE v.owner_id = $1 \
           AND ($2::text IS NULL OR v.name ILIKE $2) \
           AND ($3::timestamptz IS NULL OR v.updated_at > $3) \
         ORDER BY v.created_at DESC, v.id DESC LIMIT $4 OFFSET $5"
    );
    let rows = sqlx::query_as::<_, CapRow>(&sql)
        .bind(caller.user_id())
        .bind(&search)
        .bind(updated_after)
        .bind(limit + 1)
        .bind(offset)
        .fetch_all(&state.db)
        .await
        .map_err(db_error)?;
    let has_more = rows.len() as i64 > limit;
    let caps: Vec<Value> = rows
        .iter()
        .take(limit as usize)
        .map(|row| cap_json(&state, &caller, row))
        .collect();
    Ok(with_request_id(json!({
        "caps": caps,
        "nextCursor": has_more.then(|| format!("o{}", offset + limit)),
    })))
}

/// GET /api/v1/caps/{id}
pub async fn get(
    State(state): State<Arc<AppState>>,
    caller: AgentCaller,
    Path(id): Path<String>,
) -> Result<Json<Value>, V1Error> {
    caller.require("caps:read")?;
    let row = load_cap(&state, &caller, &id).await?;
    Ok(Json(cap_json(&state, &caller, &row)))
}

/// GET /api/v1/caps/{id}/status
pub async fn status(
    State(state): State<Arc<AppState>>,
    caller: AgentCaller,
    Path(id): Path<String>,
) -> Result<Json<Value>, V1Error> {
    caller.require("caps:read")?;
    let row = load_cap(&state, &caller, &id).await?;
    Ok(Json(cap_status(&state, &row)))
}

#[derive(Deserialize)]
pub struct UpdateCap {
    title: Option<String>,
    public: Option<bool>,
}

/// PATCH /api/v1/caps/{id}
pub async fn update(
    State(state): State<Arc<AppState>>,
    caller: AgentCaller,
    Path(id): Path<String>,
    V1Json(body): V1Json<UpdateCap>,
) -> Result<Json<Value>, V1Error> {
    caller.require("caps:write")?;
    let title = body.title.as_deref().map(str::trim);
    if title.is_some_and(|t| t.is_empty() || t.len() > 200) {
        return Err(V1Error::bad_request("title must be 1-200 bytes"));
    }
    if title.is_none() && body.public.is_none() {
        return Err(V1Error::bad_request(
            "nothing to update: send title or public",
        ));
    }
    load_cap(&state, &caller, &id).await?;
    // Only touch `public` when asked so password protection survives renames.
    let updated = if let Some(public) = body.public {
        sqlx::query_as::<_, (String, Option<String>, bool, DateTime<Utc>)>(
            "UPDATE videos SET name = COALESCE($3, name), public = $4, updated_at = now() \
             WHERE id = $1 AND owner_id = $2 RETURNING id, name, public, updated_at",
        )
        .bind(&id)
        .bind(caller.user_id())
        .bind(title)
        .bind(public)
        .fetch_one(&state.db)
        .await
    } else {
        sqlx::query_as::<_, (String, Option<String>, bool, DateTime<Utc>)>(
            "UPDATE videos SET name = COALESCE($3, name), updated_at = now() \
             WHERE id = $1 AND owner_id = $2 RETURNING id, name, public, updated_at",
        )
        .bind(&id)
        .bind(caller.user_id())
        .bind(title)
        .fetch_one(&state.db)
        .await
    }
    .map_err(db_error)?;
    Ok(with_request_id(json!({
        "id": updated.0,
        "title": updated.1.unwrap_or_default(),
        "public": updated.2,
        "updatedAt": ts(updated.3),
    })))
}

const DELETE_OP_PREFIX: &str = "op_delete_";

fn delete_operation(video_id: &str) -> Value {
    let now = ts(Utc::now());
    json!({
        "id": format!("{DELETE_OP_PREFIX}{video_id}"),
        "kind": "delete_cap",
        "state": "succeeded",
        "resourceId": video_id,
        "resultResourceId": null,
        "result": null,
        "error": null,
        "createdAt": now,
        "updatedAt": now,
        "completedAt": now,
    })
}

/// DELETE /api/v1/caps/{id}: deletes right away and reports a finished operation.
pub async fn delete(
    State(state): State<Arc<AppState>>,
    caller: AgentCaller,
    Path(id): Path<String>,
) -> Result<Json<Value>, V1Error> {
    caller.require("caps:delete")?;
    if !delete_owned_video(&state, caller.user_id(), &id).await? {
        return Err(V1Error::not_found("Cap not found"));
    }
    Ok(with_request_id(delete_operation(&id)))
}

/// GET /api/v1/operations/{id}
pub async fn operation(
    State(state): State<Arc<AppState>>,
    caller: AgentCaller,
    Path(id): Path<String>,
) -> Result<Json<Value>, V1Error> {
    let video_id = id
        .strip_prefix(DELETE_OP_PREFIX)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| V1Error::not_found("Operation not found"))?;
    let still_there =
        sqlx::query_scalar::<_, String>("SELECT id FROM videos WHERE id = $1 AND owner_id = $2")
            .bind(video_id)
            .bind(caller.user_id())
            .fetch_optional(&state.db)
            .await
            .map_err(db_error)?;
    if still_there.is_some() {
        return Err(V1Error::not_found("Operation not found"));
    }
    Ok(with_request_id(delete_operation(video_id)))
}

/// GET /api/v1/caps/{id}/download
pub async fn download(
    State(state): State<Arc<AppState>>,
    caller: AgentCaller,
    Path(id): Path<String>,
) -> Result<Json<Value>, V1Error> {
    caller.require("caps:read")?;
    let row = load_cap(&state, &caller, &id).await?;
    let owner = &row.owner_id;
    let url = if row.storage_backend == "s3" {
        if row.upload_pending {
            return Err(V1Error::not_ready("This Cap is still uploading"));
        }
        state
            .config
            .s3
            .as_ref()
            .ok_or_else(|| V1Error::unavailable("S3 storage is not configured"))?
            .presign_get_now(
                &format!("{owner}/{id}/result.mp4"),
                Duration::from_secs(DOWNLOAD_TTL as u64),
            )
            .map_err(|e| V1Error::from(crate::error::ApiError::Internal(e.to_string())))?
    } else {
        let key = ["result.mp4", "raw-upload.mp4"]
            .into_iter()
            .map(|name| format!("{owner}/{id}/{name}"))
            .find(|key| storage::exists(&state, key))
            .ok_or_else(|| V1Error::not_ready("This Cap has no finished MP4 yet"))?;
        state
            .signer
            .get_url(&state.config.web_url, &key, DOWNLOAD_TTL)
    };
    let stem: String = row
        .name
        .clone()
        .unwrap_or_else(|| id.clone())
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || " -_".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    Ok(with_request_id(json!({
        "fileName": format!("{}.mp4", stem.trim()),
        "url": url,
        "expiresAt": ts(Utc::now() + chrono::Duration::seconds(DOWNLOAD_TTL)),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_roundtrip_and_validation() {
        assert_eq!(parse_cursor(None).unwrap(), 0);
        assert_eq!(parse_cursor(Some("")).unwrap(), 0);
        assert_eq!(parse_cursor(Some("o50")).unwrap(), 50);
        assert!(parse_cursor(Some("50")).is_err());
        assert!(parse_cursor(Some("o-1")).is_err());
    }

    #[test]
    fn limit_bounds() {
        assert_eq!(parse_limit(None).unwrap(), DEFAULT_PAGE);
        assert_eq!(parse_limit(Some("100")).unwrap(), 100);
        assert!(parse_limit(Some("0")).is_err());
        assert!(parse_limit(Some("101")).is_err());
        assert!(parse_limit(Some("x")).is_err());
    }
}
