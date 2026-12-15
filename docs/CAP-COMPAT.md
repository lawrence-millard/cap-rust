# Cap compatibility spec

What cap-server implements of the API that Cap's clients call, checked against
[CapSoftware/Cap](https://github.com/CapSoftware/Cap) at `6dda0f6` (2026-12-14).
Update the commit and tables when you re-sync.

## What changed upstream since cap-server 1.0.1

- **Cap Desktop is now a GPUI app** (`apps/desktop-gpui`, merged 2026-08-23 in
  Cap #2133). The Tauri app (`apps/desktop/src-tauri`) that 1.0 was built
  against is gone. Every endpoint below was re-read from the GPUI client.
- Studio uploads reserve an id first: `GET /api/desktop/video/new-id`, then
  `GET /api/desktop/video/create?...&videoId=<id>&createWithId=true`. Retries
  add `requireExisting=true` and treat a 404 containing `Video not found` as
  "the owner deleted it".
- Sign-in sends `state` (16-128 of `[A-Za-z0-9_-]`) and expects it echoed on the
  loopback / `cap-desktop://` callback. Before opening the browser it probes a
  custom server: `state=x` must be **400**, a well-formed state must not be.
  Servers that fail the probe still work, without the CSRF check.
- `/api/desktop/logs` is a **multipart** form, sent signed in or not.
- `/api/desktop/plan?videoId=` may answer `recording_limit_applies`.
- New optional calls: screenshot re-upload notice, Instant Mode segment
  preparation, meeting transcription / AI notes / sharing, Google Drive
  storage, `/api/desktop/subscribe`.

## Desktop endpoint matrix

Legend: ✅ implemented, 🟡 compatible stub (desktop degrades cleanly),
⛔ not implemented (desktop handles the 404).

| Endpoint | Status | Notes |
| --- | --- | --- |
| `GET /api/desktop/session/request` (+ form POST) | ✅ | `state` validated and echoed (this sync) |
| `GET /api/desktop/user/profile` | ✅ | `imageUrl` null |
| `GET /api/desktop/user/profile/image` | ⛔ | 404 = no avatar, which is Cap's own answer |
| `GET /api/desktop/plan[?videoId]` | ✅ | `recording_limit_applies = !CAP_PLAN_UPGRADED` (this sync) |
| `GET /api/desktop/organizations` | 🟡 | always `[]` |
| `GET /api/desktop/video/new-id` | ✅ | 15-char Cap id (this sync) |
| `GET /api/desktop/video/create` | ✅ | `createWithId`, `requireExisting`, `share_url` (this sync) |
| `DELETE /api/desktop/video/delete` | ✅ | |
| `POST /api/desktop/video/progress` | ✅ | |
| `POST /api/desktop/feedback` | 🟡 | accepted, not retained |
| `POST /api/desktop/logs` | 🟡 | multipart, auth optional, not retained (this sync) |
| `POST /api/desktop/screenshot/replaced` | ✅ | no CDN to purge; validates owner/screenshot (this sync) |
| `GET /api/desktop/s3/config/get`, `/storage/integrations` | 🟡 | report storage as managed by the server, so settings are read-only (this sync) |
| `POST /api/desktop/s3/config`, `/test`; `DELETE /delete`; `POST /storage/set-active`; `/storage/google-drive/*` | 🟡 | 403 `storage_managed_by_server` (this sync) |
| `GET /api/desktop/meetings/capabilities` | 🟡 | all features off (this sync) |
| `POST /api/desktop/meetings/{transcribe,notes,ask,share}` | ⛔ | desktop shows "not configured" |
| `POST /api/desktop/subscribe` | ⛔ | no billing on self-hosts |
| `POST /api/recording/prepare` | ⛔ | desktop treats 404 as unsupported and uploads segments as before |
| `POST /api/upload/signed`, `/signed/batch` | ✅ | |
| `POST /api/upload/multipart/{initiate,presign-part,complete,abort}` | ✅ | part `ETag` and complete `objectIdentity`; replacement writes are atomic |
| `POST /api/upload/recording-complete` | ✅ | background MP4/segments verification receipts; see [UPSTREAM_PARITY.md](UPSTREAM_PARITY.md) for limits |
| `GET /api/changelog`, `/changelog/status` | 🟡 | empty / no update |

## Other Cap clients (not covered)

- **Cap CLI** (`apps/cli`): `POST /api/v1/auth/token`, `/api/v1/auth/revoke`,
  `GET /api/v1/auth/status`, `/api/v1/caps`. Uploads use the desktop endpoints.
- **Mobile, Chrome extension, Raycast**: own API surfaces (`/api/mobile/*`, ...).
- **Developer platform** (`/api/developer/*`, `/api/v1/developer/*`) and MCP.

## Roadmap, highest value first

1. **CLI auth** (`/api/v1/auth/*`, `/api/v1/caps` list): lets `cap` upload to a
   self-host. Small: reuses API keys.
2. **Organizations**: a single implicit org per user so desktop org pickers and
   `orgId` round-trip. Unblocks shared libraries later.
3. **Instant Mode `recording/prepare`**: the GPUI app can skip re-uploading
   segments the server already has; mainly a bandwidth win on resume.
4. **S3 multipart + segments**: lift the "S3 is desktopMP4 only" limit using
   native S3 multipart (`CreateMultipartUpload` presigning).
5. **Local transcription**: `meetings/transcribe` and video captions through a
   bundled whisper.cpp (`CapSoftware/transcription-models` ships the weights).
6. **Diagnostics sink**: optional retention of `/logs` and `/feedback` to disk or
   a webhook for self-host operators.
