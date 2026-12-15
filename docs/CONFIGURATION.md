# Configuration

cap-server reads its settings from environment variables. With Docker Compose
they come from `.env` (start from [`.env.example`](../.env.example)). When a
required setting is missing or invalid the server lists every problem with its
fix and exits; `cap-server check` reports the same plus database, storage and
ffmpeg health.

## Settings

| Variable | Required | Default | What it does |
| --- | --- | --- | --- |
| `WEB_URL` | yes | `http://localhost:8080` | The address people and Cap use, e.g. `https://cap.example.com`. Share links and signed URLs are built from it. A trailing slash is removed. |
| `SIGN_SECRET` | yes | none | Signs logins and upload/media links. At least 16 characters; known placeholders are refused. `openssl rand -hex 32` |
| `DATABASE_URL` | yes (binary) | Compose: bundled Postgres | Postgres connection string. Neon `channel_binding` parameters are stripped (sqlx does not support them). |
| `POSTGRES_PASSWORD` | Compose | none | Password for the bundled Postgres container. |
| `CAP_SIGNUPS` | no | `true` (Compose and `.env.example`: `false`) | Lets anyone who can reach the server create an account on the sign-in page. `false`, `0`, `no`, `off` disable it. |
| `CAP_PLAN_UPGRADED` | no | `true` | Reports a Pro plan to Cap Desktop, which removes the recording length limit. |
| `VIDEO_DEFAULT_PUBLIC` | no | `true` | New recordings are public so share links work at once. `false` makes them private. |
| `CORS_ORIGINS` | no | none | Extra browser origins allowed to call the API, comma-separated. `WEB_URL` is always allowed. |
| `JWT_TTL` | no | `2592000` | Lifetime in seconds of account JWTs and Cap CLI logins. |
| `DB_MAX_CONNECTIONS` | no | `5` | Postgres pool size (minimum 1). |
| `STORAGE_BACKEND` | no | `local` | `local` or `s3` (experimental, see below). |
| `STORAGE_DIR` | no | `./data` (Compose: `/data` volume) | Recordings and multipart staging. |
| `PORT` | no | `8080` | Listen port inside the container or for the binary. |
| `CAP_BIND`, `CAP_PORT` | Compose | `127.0.0.1`, `8080` | Host address and port Compose publishes. `0.0.0.0` exposes it to the network. |
| `FFMPEG_PATH` | no | `ffmpeg` | Instant Mode muxing and upload verification. |
| `FFPROBE_PATH` | no | `ffprobe` beside `FFMPEG_PATH` | Upload verification. |
| `RUST_LOG` | no | `info` | Log filter, e.g. `debug` or `cap_server=debug`. |

## Limits

- Upload body or completed multipart object: 20 GiB. Multipart: up to 10,000
  contiguous parts, 5 GiB each. Signed batch: 10,000 paths.
- Upload URLs last 1 hour; media and caption read URLs 24 hours; CLI download
  links 1 hour.
- Instant Mode: 8 MiB manifest, 100,000 segments, 30-minute mux timeout; one
  mux or verification job runs at a time.
- Video and comment pages: 1-100 items (default 50); CLI `caps` pages 1-100
  (default 25).
- Video names: 1-200 bytes. Metadata: JSON object up to 64 KiB.
- Comments: 1-2,000 bytes, timestamps 0-86,400,000 ms, replies one level deep.
- Captions: language 2-35 of `[A-Za-z0-9-]`, label 1-100 bytes, one enabled
  default per video.
- Usernames: 3-32 bytes, case-sensitive. Passwords: 8-1024 bytes.
- Media serves one byte range per request.

## S3 storage (experimental)

`STORAGE_BACKEND=s3` stores direct single-part MP4 uploads in an S3-compatible
bucket through SigV4 presigned URLs. It is outside the 1.0 stability promise.
Screenshots, Instant Mode segments, multipart uploads, captions and deletion
do not work on S3; use local storage for full support.

| Variable | Description |
| --- | --- |
| `S3_ENDPOINT` | HTTP(S) endpoint, e.g. `https://s3.us-east-1.amazonaws.com` |
| `S3_REGION` | SigV4 region |
| `S3_BUCKET` | Bucket name |
| `S3_ACCESS_KEY`, `S3_SECRET_KEY` | Static credentials (no session tokens) |
| `S3_PATH_STYLE` | `true` for providers that need path-style URLs |

Upload verification answers `unverifiable` on S3, so Cap Desktop keeps its
local copies.
