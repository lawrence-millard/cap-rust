# Setting up cap-server

This guide takes you from nothing to recording in Cap and sharing links from
your own server. Pick one install path, then follow the rest in order.

- [1. What you need](#1-what-you-need)
- [2. Install](#2-install): [one command](#option-a-one-command), [Docker Compose by hand](#option-b-docker-compose-by-hand), [binary without Docker](#option-c-binary-without-docker)
- [3. Put it behind HTTPS](#3-put-it-behind-https)
- [4. Check the setup](#4-check-the-setup)
- [5. Connect Cap Desktop](#5-connect-cap-desktop)
- [6. Record and share](#6-record-and-share)
- [7. Connect the Cap CLI](#7-connect-the-cap-cli)
- [8. Add people](#8-add-people)
- [9. Upgrade, back up, restore](#9-upgrade-back-up-restore)
- [10. Troubleshooting](#10-troubleshooting)
- [Security checklist](#security-checklist)

## 1. What you need

- A machine that stays on: a home server, a VPS, or your laptop for trying it out.
- **Docker** with Compose v2 (`docker compose version`), or for the binary path:
  Postgres 14+ and ffmpeg.
- For use outside your own network: a domain name pointing at the machine, so
  it can have HTTPS. The Cap CLI refuses plain HTTP except on `localhost`.
- [Cap Desktop](https://cap.so/download) on the computers that record.

## 2. Install

### Option A: one command

```bash
git clone https://github.com/lawrence-millard/cap-rust && cd cap-rust
./scripts/setup.sh
```

It asks two things: the address people will use (for example
`https://cap.example.com`, or `http://localhost:8080` to try it locally) and a
username and password for your account. Then it:

1. writes `.env` with a random `SIGN_SECRET` and Postgres password (re-running
   keeps them),
2. pulls the image and starts cap-server plus a bundled Postgres,
3. waits for the server to answer `/health`,
4. creates your account,
5. runs `cap-server check` and prints what to paste into Cap.

No questions (for provisioning scripts):

```bash
WEB_URL=https://cap.example.com CAP_ADMIN_USER=me CAP_ADMIN_PASSWORD='long password' \
  ./scripts/setup.sh --yes
```

Add `--build` to build the image from your checkout instead of pulling
`ghcr.io/lawrence-millard/cap-rust:latest`.

### Option B: Docker Compose by hand

```bash
cp .env.example .env
```

Edit `.env` and set at least:

```bash
WEB_URL=https://cap.example.com        # or http://localhost:8080
SIGN_SECRET=...                        # openssl rand -hex 32
POSTGRES_PASSWORD=...                  # openssl rand -hex 16
```

Start it and create your account:

```bash
docker compose up -d
docker compose exec cap-server cap-server user add yourname
```

The server listens on `127.0.0.1:8080` by default. Set `CAP_BIND=0.0.0.0` in
`.env` to reach it from other machines on your network without a proxy.

Using a Postgres you already run? Put `DATABASE_URL` in `.env` and start only
the server: `docker compose up -d --no-deps cap-server`.

### Option C: binary without Docker

Download a binary from [Releases](https://github.com/lawrence-millard/cap-rust/releases)
or build one with `cargo build --release`. Install `ffmpeg` (it includes
`ffprobe`). Then:

```bash
cp .env.example .env     # set WEB_URL, SIGN_SECRET and DATABASE_URL
set -a; . ./.env; set +a
./cap-server check       # fix anything marked ✗
./cap-server user add yourname
./cap-server
```

Migrations run on start. To keep it running, a systemd unit like this works:

```ini
[Unit]
Description=cap-server
After=network-online.target postgresql.service

[Service]
EnvironmentFile=/opt/cap-server/.env
WorkingDirectory=/opt/cap-server
ExecStart=/opt/cap-server/cap-server
Restart=on-failure
User=cap

[Install]
WantedBy=multi-user.target
```

## 3. Put it behind HTTPS

Cap Desktop sends its sign-in key to `WEB_URL`, so anything reachable from the
internet needs HTTPS. The simplest proxy is [Caddy](https://caddyserver.com),
which gets certificates automatically. The repo's `Caddyfile`:

```
cap.example.com {
    reverse_proxy localhost:8080
    encode zstd gzip
}
```

Point your domain's DNS at the machine, replace `cap.example.com`, run
`caddy run` (or install it as a service), and set `WEB_URL=https://cap.example.com`
in `.env`. Restart cap-server after changing `.env`
(`docker compose up -d` picks up the change).

nginx works too; allow large bodies (`client_max_body_size 20g;`) and turn off
request buffering for uploads (`proxy_request_buffering off;`).

## 4. Check the setup

Open `WEB_URL` in a browser. The home page confirms the server is running,
shows the exact URL to paste into Cap, and lists the setup checks. Anything
amber or red comes with the fix.

<p align="center"><img src="images/home.png" alt="cap-server home page" width="640"></p>

For more detail run the check on the host:

```bash
docker compose exec cap-server cap-server check   # Docker
./cap-server check                                 # binary
```

<p align="center"><img src="images/check-ok.png" alt="cap-server check with everything passing" width="760"></p>

When something is wrong it says what and how to fix it, and exits non-zero so
scripts can stop:

<p align="center"><img src="images/check-problems.png" alt="cap-server check reporting problems with fixes" width="760"></p>

## 5. Connect Cap Desktop

1. In Cap, open **Settings → General → Self-host**.
2. Paste your `WEB_URL` into **Cap Server URL** and click **Update**.
3. Click **Sign in**. Your browser opens your server's sign-in page:

<p align="center"><img src="images/desktop-sign-in.png" alt="Sign in to Cap page served by cap-server" width="520"></p>

4. Log in with the account from step 2. The browser hands Cap its key and you
   are back in the app, signed in.

If sign-ups are open (`CAP_SIGNUPS=true`) the page also offers **Sign up**.

## 6. Record and share

Record as usual. Studio recordings upload when you click share; Instant Mode
streams segments while you record and the server assembles them with ffmpeg.
Before Cap deletes its local copy it asks the server to verify the upload
(size, content hash, duration, audio, full decode), so a broken upload never
costs you the recording.

The share link opens your server's player:

<p align="center"><img src="images/share-page.png" alt="A shared recording on cap-server" width="720"></p>

Recordings are public by default so links work straight away. Make new ones
private with `VIDEO_DEFAULT_PUBLIC=false`, or set a single recording to private
or password-protected through the API (`PATCH /api/videos/{id}/access`, see
[API.md](API.md)).

## 7. Connect the Cap CLI

The [Cap CLI](https://github.com/CapSoftware/Cap/tree/main/apps/cli) signs in
through your browser, like `gh auth login`:

```bash
export CAP_SERVER_URL=https://cap.example.com
cap auth login
```

Your browser opens the server's authorize page. It lists what the CLI will be
able to do; sign in and click **Sign in & authorize**.

<p align="center"><img src="images/cli-authorize.png" alt="Authorize Cap CLI page" width="520"></p>

Back in the terminal:

```bash
cap upload demo.mp4          # prints the share link
cap caps list
cap caps download <id>
cap caps delete <id>
cap auth logout              # revokes the token on the server
```

CLI logins last `JWT_TTL` (30 days by default). The CLI insists on HTTPS
unless the server is on `localhost`.

## 8. Add people

```bash
docker compose exec cap-server cap-server user add alex
docker compose exec cap-server cap-server user reset-password alex
```

The password is read from the terminal, or from `CAP_PASSWORD` for scripts.
Each person signs in to Cap Desktop with their own account and only sees their
own recordings. To let people create accounts themselves, set
`CAP_SIGNUPS=true` for a while, then turn it off again.

## 9. Upgrade, back up, restore

**Upgrade (Docker):**

```bash
docker compose pull && docker compose up -d
```

Migrations run automatically and only move forward, so back up first.

**Back up:** stop writes (stop the server), then save the database and the
recordings volume:

```bash
docker compose stop cap-server
docker compose exec postgres pg_dump -U cap -Fc cap > cap-db.dump
docker run --rm -v cap-rust_cap-data:/data -v "$PWD":/backup debian tar -C /data -czf /backup/cap-data.tar.gz .
docker compose start cap-server
```

The volume name is `<folder>_cap-data`; `docker volume ls` shows it. With the
binary, back up Postgres with `pg_dump "$DATABASE_URL"` and copy `STORAGE_DIR`.

**Restore** into an empty database and volume with the server stopped:
`pg_restore -U cap -d cap cap-db.dump` and extract the tarball into the volume.

## 10. Troubleshooting

| Symptom | Likely cause and fix |
| --- | --- |
| `cap-server can't start: fix these settings first` | A required setting is missing or invalid. The message lists each one with its fix. |
| Home page shows **Database unreachable** | Postgres is down or `DATABASE_URL` is wrong. `docker compose ps` and `docker compose logs postgres`. |
| Cap Desktop says it can't reach the server | `WEB_URL` doesn't match the address Cap uses, or the port is bound to `127.0.0.1` and Cap runs on another machine. Use HTTPS or set `CAP_BIND=0.0.0.0`. |
| Sign-in page opens but Cap stays signed out | The browser couldn't hand the key back to Cap. Try again with Cap open; check nothing blocks `cap-desktop://` links. |
| Instant Mode recordings never finish | ffmpeg missing or failing. `cap-server check`, then `docker compose logs cap-server` for `mux failed`. |
| Uploads fail at large sizes behind nginx | Raise `client_max_body_size` and set `proxy_request_buffering off`. |
| `cap auth login` says HTTPS is required | The CLI only allows HTTP for `localhost`. Put the server behind HTTPS (section 3). |
| Forgot a password | `cap-server user reset-password <name>`. |

Logs: `docker compose logs -f cap-server`. More detail with `RUST_LOG=debug`.

## Security checklist

- HTTPS in front of anything reachable from the internet.
- A random `SIGN_SECRET` (the server refuses placeholders). Changing it
  invalidates account JWTs, password-page unlocks and every signed upload and
  media link; Desktop API keys and CLI tokens keep working.
- `CAP_SIGNUPS=false` once your accounts exist.
- Keep the published port on `127.0.0.1` when a proxy sits in front.
- Back up Postgres and the recordings volume together.
- API keys and CLI tokens are stored hashed. Revoke Desktop keys with
  `DELETE /api/api-keys/{id}` and CLI tokens with `cap auth logout`.
