# cap-server

[![CI](https://github.com/lawrence-millard/cap-rust/actions/workflows/ci.yml/badge.svg)](https://github.com/lawrence-millard/cap-rust/actions/workflows/ci.yml)
[![Docker](https://github.com/lawrence-millard/cap-rust/actions/workflows/docker.yml/badge.svg)](https://github.com/lawrence-millard/cap-rust/actions/workflows/docker.yml)
[![License: AGPL v3](https://img.shields.io/badge/License-AGPL_v3-blue.svg)](LICENSE)

Self-hosted backend for [Cap](https://cap.so), the open-source screen recorder.
Point Cap Desktop or the Cap CLI at your own server and your recordings upload,
play and share from your machine instead of cap.so. One Rust binary, Postgres,
and a folder on disk.

<p align="center"><img src="docs/images/home.png" alt="The cap-server home page: connect steps for Cap Desktop and the CLI, and live setup checks" width="720"></p>

## Quick start

```bash
git clone https://github.com/lawrence-millard/cap-rust && cd cap-rust
./scripts/setup.sh
```

The script writes `.env` with fresh secrets, starts cap-server and Postgres
with Docker Compose, creates your account and runs the setup check. Then open
the address you gave it: the page above shows exactly what to paste into Cap.

Prefer to do it by hand, run the binary without Docker, or put it on the
internet with HTTPS? **[The setup guide](docs/SETUP.md)** walks through each,
with screenshots.

## What works

| | |
| --- | --- |
| **Cap Desktop** (current GPUI app) | Sign in, Studio and Instant Mode recording, uploads with the verification receipts Cap needs before deleting local copies, screenshots, deletes, plan and storage checks |
| **Cap CLI** | `cap auth login` (browser sign-in with PKCE), `cap upload`, `cap caps list/get/status/download/delete`, `cap auth logout` |
| **Sharing** | Share and embed pages, HLS for Instant Mode, oEmbed, public / private / password access, download control |
| **Collaboration** | Timestamped comments and replies, reactions, captions (WebVTT), view counts |
| **Operations** | `cap-server check` setup doctor, `cap-server user add`, automatic migrations, graceful shutdown, multi-arch Docker image |

Not here: Cap's hosted extras (AI notes and summaries, transcription, billing,
organizations and spaces, Google Drive). Endpoint-by-endpoint status:
[docs/CAP-COMPAT.md](docs/CAP-COMPAT.md).

<p align="center">
  <img src="docs/images/share-page.png" alt="A shared recording" width="430">
  <img src="docs/images/cli-authorize.png" alt="Authorizing the Cap CLI" width="300">
</p>

## Documentation

- [Setup guide](docs/SETUP.md): install, HTTPS, connect Desktop and the CLI, add people, upgrade, back up, troubleshoot
- [Configuration](docs/CONFIGURATION.md): every environment variable, limits, S3 (experimental)
- [HTTP API](docs/API.md): routes, authentication and access rules
- [Cap compatibility](docs/CAP-COMPAT.md) and [upstream parity](docs/UPSTREAM_PARITY.md)
- [Changelog](CHANGELOG.md)

## Development

```bash
cargo test                                   # unit tests
DATABASE_URL=postgres://... cargo test -- --ignored --test-threads=1   # Postgres-backed tests
bash scripts/contract-test.sh                # against a running server (see docs/API.md)
```

Code map: `src/routes/mod.rs` lists every route grouped by client (pages,
account, videos, collaboration, Desktop, uploads, CLI `v1`). Uploads live in
`src/routes/upload/` (signed, multipart, completion, Instant Mode mux), the CLI
API in `src/routes/v1/`, setup checks in `src/doctor.rs`.

## Security

Use HTTPS for anything beyond your own machine: logins, API keys and signed
media URLs are bearer credentials. Keep `CAP_SIGNUPS=false` on the internet and
add people with `cap-server user add`. More in [docs/SETUP.md](docs/SETUP.md#security-checklist).

## License

[AGPL-3.0](LICENSE)
