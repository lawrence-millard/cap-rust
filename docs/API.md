# HTTP API

cap-server speaks the API Cap's own clients use, plus a small owner API. Routes
are grouped by client in [`src/routes/mod.rs`](../src/routes/mod.rs).

## Authentication

- **Account JWT**: `POST /api/auth/register` or `/api/auth/login` returns one.
- **Desktop API key**: minted by the Desktop sign-in page and stored hashed.
- **Cap CLI token** (`cap_cli_…`): from `/cli/authorize` + `POST /api/v1/auth/token`,
  scoped and expiring, stored hashed. Accepted only on `/api/v1`.

Send any of them as `Authorization: Bearer <token>`. Account, sign-in, oEmbed,
playlist, changelog and `/api/public/*` routes need none. `/api/v1` also
accepts Desktop keys and JWTs, reported as `tokenKind: "legacy"`.

## Password access

Account passwords work for registration and login. Owners can set recording
access to public, private, or password through `PATCH /api/videos/{videoId}/access`.
Password share pages unlock through
`POST /api/public/videos/{videoId}/access/unlock`; a signed HttpOnly cookie grants
share, embed, playlist, and collaboration access for 15 minutes. Changing or
clearing the recording password invalidates existing unlock cookies. Generated
media URLs remain bearer URLs until they expire.

## Desktop, owner and collaboration routes

| Method | Route | Purpose |
| --- | --- | --- |
| `GET` | `/` | Home page: connect steps and setup checks |
| `GET` | `/health` | Liveness and Postgres reachability |
| `GET`, `POST` | `/cli/authorize` | Cap CLI browser sign-in (OAuth code + PKCE) |
| `GET` | `/s/{videoId}`, `/embed/{videoId}` | Public share and embed pages |
| `GET` | `/media/{key}` | Signed local-media read with single-range support |
| `PUT`, `POST` | `/up/{key}` | Signed local-media upload |
| `GET`, `POST` | `/api/desktop/session/request` | Desktop browser sign-in/account creation and API-key redirect |
| `POST` | `/api/auth/register`, `/api/auth/login` | JWT registration and login |
| `GET` | `/api/oembed` | Public oEmbed response for local public share/embed URLs |
| `GET` | `/api/videos`, `/api/videos/{videoId}` | Owner video list/detail |
| `PATCH`, `DELETE` | `/api/videos/{videoId}` | Owner metadata/visibility update or deletion |
| `GET` | `/api/videos/{videoId}/status`, `/download` | Owner upload/mux status and signed download |
| `GET`, `POST` | `/api/videos/{videoId}/captions` | Owner caption list/create |
| `PUT`, `PATCH`, `DELETE` | `/api/videos/{videoId}/captions/{captionId}` | Owner caption update/delete |
| `GET`, `POST` | `/api/videos/{videoId}/comments` | Visible-video comment list/create |
| `GET`, `PATCH`, `DELETE` | `/api/videos/{videoId}/comments/{commentId}` | Comment detail/update/delete |
| `GET`, `PUT` | `/api/videos/{videoId}/reactions` | Authenticated reaction aggregates/toggle |
| `GET` | `/api/videos/{videoId}/views` | Owner view totals |
| `GET`, `PATCH` | `/api/videos/{videoId}/collaboration` | Owner download-preference metadata |
| `GET` | `/api/public/videos/{videoId}/captions`, `/reactions`, `/collaboration` | Public collaboration data |
| `POST` | `/api/public/videos/{videoId}/views` | Record public view |
| `PATCH` | `/api/videos/{videoId}/access` | Set public, private, or password recording access |
| `POST` | `/api/public/videos/{videoId}/access/unlock` | Unlock password recording for 15 minutes |
| `GET`, `DELETE` | `/api/api-keys`, `/api/api-keys/{keyId}` | List and revoke caller's API keys |
| `GET` | `/api/desktop/user/profile`, `/plan`, `/organizations`, `/s3/config/get`, `/storage/integrations` | Desktop compatibility data; organizations are empty and storage config points Desktop at this server |
| `GET`, `DELETE`, `POST` | `/api/desktop/video/new-id`, `/video/create`, `/video/status`, `/video/delete`, `/video/progress` | Desktop video lifecycle (reserved ids, `createWithId`, `requireExisting`) |
| `POST` | `/api/desktop/feedback`, `/logs` | Compatibility sinks (logs: multipart, auth optional); payloads are not retained |
| `POST` | `/api/desktop/screenshot/replaced` | Screenshot re-upload notice |
| `GET` | `/api/desktop/meetings/capabilities` | Reports cloud meeting AI as unavailable |
| `POST`, `DELETE` | `/api/desktop/s3/config`, `/s3/config/test`, `/s3/config/delete`, `/storage/set-active`, `/storage/google-drive/*` | Refused: storage is configured on the server |
| `POST` | `/api/upload/signed`, `/signed/batch` | Signed local upload URLs |
| `POST` | `/api/upload/multipart/initiate`, `/presign-part`, `/complete`, `/abort` | Local multipart lifecycle |
| `POST` | `/api/upload/recording-complete` | Queue Instant Mode mux; with `verification`, verify the upload and return the receipt Cap Desktop needs before deleting its local copy |
| `GET` | `/api/playlist` | Public MP4 redirect or generated segment playlist |
| `GET` | `/api/changelog`, `/changelog/status` | Empty/no-update Desktop compatibility responses |

## Cap CLI routes (`/api/v1`)

Wire format follows upstream `packages/web-domain/src/Agent.ts`. Errors are
JSON with `code`, `message`, `retryable`, `retryAfterMs` and `requestId`.

| Method | Route | Scope | Purpose |
| --- | --- | --- | --- |
| `POST` | `/api/v1/auth/token` | none | Exchange a `/cli/authorize` code (single use, 5 minutes, PKCE S256) for a CLI token |
| `GET` | `/api/v1/auth/status` | any | Token kind, scopes and expiry |
| `POST` | `/api/v1/auth/revoke` | any | Revoke the calling CLI token |
| `GET` | `/api/v1/me` | `profile:read` | The signed-in account |
| `GET` | `/api/v1/organizations` | any | One synthetic personal organization (`personal`) |
| `GET` | `/api/v1/caps` | `caps:read` | List recordings: `limit`, `cursor`, `search`, `updatedAfter`, `scope` |
| `GET` | `/api/v1/caps/{id}`, `/status` | `caps:read` | One recording and its processing state |
| `PATCH` | `/api/v1/caps/{id}` | `caps:write` | Rename (`title`) or change visibility (`public`) |
| `DELETE` | `/api/v1/caps/{id}` | `caps:delete` | Delete; returns a finished `delete_cap` operation |
| `GET` | `/api/v1/caps/{id}/download` | `caps:read` | Signed MP4 link (1 hour) |
| `GET` | `/api/v1/operations/{id}` | any | State of a delete operation |
| `POST` | `/api/v1/uploads` | `caps:upload` | Create a recording and a signed PUT target for its MP4 |
| `POST` | `/api/v1/uploads/{id}/complete` | `caps:upload` | Confirm the file landed (size checked) |

Scopes cap-server grants: `caps:read`, `library:read`, `caps:upload`,
`caps:write`, `caps:delete`, `caps:comment`, `profile:read`. Others the CLI
asks for are dropped from the grant.

## Contract tests

Against a running server:

```bash
DATABASE_URL=... WEB_URL=http://127.0.0.1:8080 SIGN_SECRET=... CAP_SIGNUPS=true STORAGE_DIR=./data ./target/debug/cap-server &
bash scripts/contract-test.sh
```
