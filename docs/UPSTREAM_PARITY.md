# Upstream parity: cap-server vs CapSoftware/Cap

Checked against `CapSoftware/Cap` `main` at `6dda0f6` (2026-12-14). Cap Desktop
is now the Rust/GPUI app in `apps/desktop-gpui`; the Tauri app is gone. Routes
below are the ones that app and `apps/cli` call. "Upstream" behaviour comes from
`apps/web/app/api/**`.

Legend: **done** = implemented here, **partial** = works with a documented
difference, **gap** = not implemented (the desktop degrades), **out of scope** =
depends on Cap's hosted services.

## Recording and upload (core path)

| Route | Status | Notes |
| --- | --- | --- |
| `GET /api/desktop/video/new-id` | done (1.1) | 15-char Cap alphabet ids |
| `GET /api/desktop/video/create` | done (1.1) | `createWithId`, `requireExisting`, `share_url`; `orgId` ignored (no orgs) |
| `POST /api/upload/signed`, `/signed/batch` | done | |
| `POST /api/upload/multipart/*` | done (1.1) | part `ETag` + `objectIdentity`; `replaceExisting` accepted as a plain overwrite (see below) |
| `POST /api/upload/recording-complete` | done (1.1) | verification receipts for `mp4` and `segments` |
| `POST /api/recording/prepare` | gap, harmless | Desktop treats 404 as "not supported" and finishes normally; upstream pre-processes Instant segments server-side to speed up finishing |
| `POST /api/desktop/screenshot/replaced` | done (1.1) | nothing to purge locally |
| `DELETE /api/desktop/video/delete` | done | `reason`/`cause` analytics query ignored |
| `POST /api/desktop/video/progress` | done | |
| `GET /api/desktop/video/status` | done | cap-server extension |

### Replacement uploads (`replaceExisting`)

Upstream issues a replacement token (`cap-reupload.` upload ids) and answers 409
`REPLACEMENT_RESTART_REQUIRED` when a replacement complete arrives without one,
so an edited re-upload never half-replaces a recording. cap-server writes
multipart output through an atomic rename, so a replacement either fully lands
or leaves the old file; it does not need the token. Proposed next step: accept
and ignore `replaceExisting` explicitly and add a test that a replacement during
playback never serves a partial file.

## Account and sign-in

| Route | Status | Notes |
| --- | --- | --- |
| `GET/POST /api/desktop/session/request` | done (1.1) | `state` validated and echoed; deep-link page for `platform=desktop` is a plain redirect here |
| `GET /api/desktop/user/profile` | partial | `imageUrl` is always null |
| `GET /api/desktop/user/profile/image` | gap | only fetched when `imageUrl` is set, so unused today |
| `GET /api/desktop/plan` | done | `CAP_PLAN_UPGRADED`; `recording_limit_applies` when `videoId` is supplied |
| `GET /api/desktop/organizations` | partial | always `[]` |
| `POST /api/desktop/subscribe` | out of scope | Stripe checkout |
| `POST /api/desktop/feedback`, `/logs` | done | accepted, not stored; logs accept multipart with optional auth |
| `GET /api/changelog`, `/changelog/status` | done | empty |

## Storage settings in Desktop

| Route | Status | Notes |
| --- | --- | --- |
| `GET /api/desktop/s3/config/get` | done | points Desktop at this server; storage reported as server-managed |
| `POST /api/desktop/s3/config`, `/test`; `DELETE /delete` | compatible stub | 403 `storage_managed_by_server`; use server-wide `STORAGE_BACKEND=s3` |
| `GET /api/desktop/storage/integrations` | done | server-managed; Google Drive reported disconnected |
| `POST /api/desktop/storage/set-active`, `google-drive/*` | compatible stub | 403 `storage_managed_by_server` |

## Cap AI / meetings

`GET /api/desktop/meetings/capabilities` reports all features disabled.
`/api/desktop/meetings/{notes,ask,share,transcribe}` remain gaps.
A self-hosted version would need
a pluggable transcription + LLM backend (e.g. whisper.cpp + an OpenAI-compatible
endpoint); proposed as its own milestone.

## Cap CLI and public API (`apps/cli`)

| Route | Status | Notes |
| --- | --- | --- |
| `/cli/authorize` + `POST /api/v1/auth/token` | done (1.2) | browser sign-in, PKCE S256, single-use 5-minute codes |
| `GET /api/v1/auth/status`, `POST /auth/revoke` | done (1.2) | |
| `GET /api/v1/me`, `/organizations` | done / partial (1.2) | synthetic `personal` org |
| `/api/v1/caps` list, get, status, download, update, delete | done (1.2) | |
| `/api/v1/uploads`, `/uploads/{id}/complete` | done (1.2) | `cap upload` with a CLI login |
| `/api/v1/operations/{id}` | partial (1.2) | delete only |
| comments, reactions, password, transcript, duplicate, settings, shares, folders, spaces, notifications, analytics, developer apps, MCP | gap | JSON 404; comments/reactions/password are the next cheap wins |

## Web app features with no Desktop dependency

Upstream's dashboard (folders, spaces, organizations, invites, notifications,
analytics, AI summaries/chapters, transcripts, custom domains, branding,
billing) is out of scope for a single-process self-host. cap-server keeps its own
minimal share/embed pages plus comments, reactions, captions, views and
password access.

## Verification receipts (how cap-server answers)

- MP4: the file at `{owner}/{video}/result.mp4` must match the request's size and
  `objectIdentity` (`"sha256-<hex>"` of the content), `ffprobe` duration within
  1% (0.5-5 s), audio present when required, and a full `ffmpeg -xerror` decode.
- Segments: mux must be complete, `segments/manifest.json` must hash to
  `manifestSha256` and be `is_complete`, and the muxed output must decode with
  audio when the manifest had audio.
- Work runs in the background (shared with the mux queue, one at a time); until
  then the route answers `200 {"status":"verifying"}`, which Desktop treats as
  pending. Results are stored in `videos.upload_verification` and reused while
  the file's size and mtime are unchanged.
- S3 storage answers `unverifiable` (pending), so Desktop keeps local copies.
