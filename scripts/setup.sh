#!/usr/bin/env bash
# One-command setup for cap-server with Docker Compose.
#
#   ./scripts/setup.sh                 # asks a few questions
#   ./scripts/setup.sh --build         # build the image from this checkout
#   WEB_URL=https://cap.example.com CAP_ADMIN_USER=me CAP_ADMIN_PASSWORD=... \
#     ./scripts/setup.sh --yes         # no questions (CI, provisioning)
#
# Safe to re-run: existing secrets in .env are kept.
set -euo pipefail

cd "$(dirname "$0")/.."

ASSUME_YES=false
BUILD=false
for arg in "$@"; do
  case "$arg" in
    -y|--yes) ASSUME_YES=true ;;
    --build) BUILD=true ;;
    -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
    *) echo "Unknown option: $arg (try --help)" >&2; exit 2 ;;
  esac
done

bold=$'\e[1m'; green=$'\e[32m'; yellow=$'\e[33m'; red=$'\e[31m'; reset=$'\e[0m'
[ -t 1 ] || { bold=; green=; yellow=; red=; reset=; }
step() { printf '\n%s==>%s %s\n' "$bold" "$reset" "$*"; }
ok()   { printf '  %s✓%s %s\n' "$green" "$reset" "$*"; }
warn() { printf '  %s!%s %s\n' "$yellow" "$reset" "$*"; }
die()  { printf '  %s✗%s %s\n' "$red" "$reset" "$*" >&2; exit 1; }

ask() { # ask VAR "Question" default
  local var=$1 question=$2 default=$3 answer
  if [ -n "${!var:-}" ]; then return; fi
  if $ASSUME_YES; then printf -v "$var" '%s' "$default"; return; fi
  read -r -p "  $question [$default]: " answer
  printf -v "$var" '%s' "${answer:-$default}"
}

random_hex() {
  if command -v openssl >/dev/null 2>&1; then openssl rand -hex "$1"
  else head -c "$1" /dev/urandom | od -An -tx1 | tr -d ' \n'; fi
}

env_get() { [ -f .env ] && sed -n "s/^$1=//p" .env | tail -n1 || true; }
env_set() { # env_set KEY VALUE: replace the active line or append one
  local key=$1 value=$2 tmp
  tmp=$(mktemp)
  if grep -q "^$key=" .env; then
    awk -v k="$key" -v v="$value" 'BEGIN{FS=OFS="="} $1==k{print k "=" v; next} {print}' .env >"$tmp"
  else
    cat .env >"$tmp"; printf '%s=%s\n' "$key" "$value" >>"$tmp"
  fi
  mv "$tmp" .env
}

step "Checking Docker"
command -v docker >/dev/null 2>&1 || die "Docker is not installed: https://docs.docker.com/get-docker/"
docker compose version >/dev/null 2>&1 || die "Docker Compose v2 is missing (docker compose ...)."
docker info >/dev/null 2>&1 || die "Docker is installed but not running. Start Docker and run this again."
ok "$(docker compose version | head -n1)"

step "Writing .env"
if [ ! -f .env ]; then cp .env.example .env; ok "created .env from .env.example"; else ok "keeping existing .env"; fi
[ -n "$(env_get SIGN_SECRET)" ] || { env_set SIGN_SECRET "$(random_hex 32)"; ok "generated SIGN_SECRET"; }
[ -n "$(env_get POSTGRES_PASSWORD)" ] || { env_set POSTGRES_PASSWORD "$(random_hex 16)"; ok "generated POSTGRES_PASSWORD"; }

ask WEB_URL "Address people will use to reach this server" "$(env_get WEB_URL || true)"
WEB_URL=${WEB_URL%/}
case "$WEB_URL" in http://*|https://*) ;; *) die "WEB_URL must start with http:// or https:// (got '$WEB_URL')";; esac
env_set WEB_URL "$WEB_URL"
host=$(printf '%s' "$WEB_URL" | sed -E 's#^https?://([^/:]+).*#\1#')
case "$WEB_URL" in
  https://*)
    env_set CAP_BIND 127.0.0.1
    ok "WEB_URL=$WEB_URL (HTTPS: run Caddy or nginx in front, see docs/SETUP.md)" ;;
  http://localhost*|http://127.0.0.1*)
    env_set CAP_BIND 127.0.0.1
    ok "WEB_URL=$WEB_URL (this machine only)" ;;
  *)
    env_set CAP_BIND 0.0.0.0
    warn "WEB_URL=$WEB_URL uses plain HTTP on $host; fine on a home network, use HTTPS on the internet" ;;
esac
port=$(env_get CAP_PORT); port=${port:-8080}

step "Starting cap-server and Postgres"
compose=(docker compose)
$BUILD && compose+=(-f docker-compose.yml -f docker-compose.build.yml)
if $BUILD; then "${compose[@]}" up -d --build; else "${compose[@]}" pull --quiet && "${compose[@]}" up -d; fi

printf '  waiting for http://127.0.0.1:%s/health ' "$port"
for _ in $(seq 1 90); do
  if curl -fsS "http://127.0.0.1:$port/health" >/dev/null 2>&1; then echo; ok "server is up"; break; fi
  printf '.'; sleep 1
done
curl -fsS "http://127.0.0.1:$port/health" >/dev/null 2>&1 || { echo; "${compose[@]}" logs --tail 40 cap-server; die "server did not become healthy (logs above)"; }

step "First account"
ask CAP_ADMIN_USER "Username for your account" "${USER:-admin}"
if [ -z "${CAP_ADMIN_PASSWORD:-}" ]; then
  $ASSUME_YES && die "set CAP_ADMIN_PASSWORD when using --yes"
  read -r -s -p "  Password (8+ characters): " CAP_ADMIN_PASSWORD; echo
fi
if out=$("${compose[@]}" exec -T -e CAP_PASSWORD="$CAP_ADMIN_PASSWORD" cap-server cap-server user add "$CAP_ADMIN_USER" 2>&1); then
  ok "$out"
elif printf '%s' "$out" | grep -q "already taken"; then
  ok "account '$CAP_ADMIN_USER' already exists"
else
  die "$out"
fi

step "Checking the setup"
"${compose[@]}" exec -T cap-server cap-server check || warn "fix the items above, then: docker compose exec cap-server cap-server check"

cat <<DONE

${green}${bold}cap-server is running.${reset}

  Open ${bold}$WEB_URL${reset} in a browser to see the connect steps.

  Cap Desktop: Settings → General → Self-host → Cap Server URL → $WEB_URL → Update,
               then Sign in as ${bold}$CAP_ADMIN_USER${reset}.
  Cap CLI:     CAP_SERVER_URL=$WEB_URL cap auth login

  More people: docker compose exec cap-server cap-server user add <name>
  Logs:        docker compose logs -f cap-server
  Guide:       docs/SETUP.md
DONE
