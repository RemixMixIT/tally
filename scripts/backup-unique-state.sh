#!/usr/bin/env bash
# Nightly Tally unique-state dump → RemixMix OneDrive (rclone remote remixmix:).
# Design: CBC Design pack. Do not print .env contents.
# Data tarball: tally-data-YYYYMMDD.tar.gz (Europe/London).
# Prune keeps 30 daily and 12 monthly dated tarballs. The fixed name is never deleted.
set -euo pipefail

DRY_RUN=0
if [[ "${1:-}" == "--prune-dry-run" ]]; then
  DRY_RUN=1
elif [[ $# -gt 0 ]]; then
  echo "usage: backup-unique-state.sh [--prune-dry-run]" >&2
  exit 2
fi

COMPOSE_DIR="${COMPOSE_DIR:-/home/john/apps/tally}"
VOLUME="${VOLUME:-tally_tally-data}"
REMOTE="${REMOTE:-remixmix:Backups/Speed/tally}"
STAGING="${STAGING:-/tmp/tally-unique-state}"
ENV_FILE="${ENV_FILE:-$HOME/.config/tally-backup.env}"
# Compose still labels the leftover rollback container as service "tally".
# Stop and start the live container by name: the one publishing 127.0.0.1:3001.
LIVE_CONTAINER="${LIVE_CONTAINER:-tally}"
LIVE_PORT="${LIVE_PORT:-127.0.0.1:3001}"
KEEP_DAILY_DAYS=30
KEEP_MONTHLY=12

if [[ -f "$ENV_FILE" ]]; then
  # shellcheck disable=SC1090
  source "$ENV_FILE"
fi

ping_check() {
  local url="${1:-}"
  if [[ -n "$url" ]]; then
    curl -fsS -m 15 "$url" >/dev/null || true
  fi
}

fail_check() {
  local url="${1:-}"
  if [[ -n "$url" ]]; then
    curl -fsS -m 15 "${url%/}/fail" >/dev/null || curl -fsS -m 15 "${url}?fail" >/dev/null || true
  fi
}

# Print dated names that are outside the retention rule, one per line.
# Stdin is a file listing. Names that are not tally-data-YYYYMMDD.tar.gz
# are ignored, so the fixed tally-data.tar.gz is never selected.
list_prune_candidates() {
  local today cutoff line date norm ym i
  local -a dates=()
  local -A name_of=()
  local -A month_newest=()
  local -A keep=()

  today="$(TZ=Europe/London date +%Y%m%d)"
  # 30 daily days, including today.
  cutoff="$(TZ=Europe/London date -d "${today:0:4}-${today:4:2}-${today:6:2} - $((KEEP_DAILY_DAYS - 1)) days" +%Y%m%d)"

  while IFS= read -r line || [[ -n "${line}" ]]; do
    line="${line//$'\r'/}"
    [[ "$line" =~ ^tally-data-([0-9]{8})\.tar\.gz$ ]] || continue
    date="${BASH_REMATCH[1]}"
    norm="$(TZ=Europe/London date -d "${date:0:4}-${date:4:2}-${date:6:2}" +%Y%m%d 2>/dev/null || true)"
    if [[ "$norm" != "$date" ]]; then
      echo "prune: skipped invalid date ${line}" >&2
      continue
    fi
    if [[ -n "${name_of[$date]:-}" ]]; then
      continue
    fi
    name_of["$date"]="$line"
    dates+=("$date")
    ym="${date:0:6}"
    if [[ -z "${month_newest[$ym]:-}" || "$date" > "${month_newest[$ym]}" ]]; then
      month_newest[$ym]="$date"
    fi
  done

  for date in "${dates[@]}"; do
    if [[ "$date" > "$cutoff" || "$date" == "$cutoff" ]]; then
      keep["$date"]=1
    fi
  done

  # Newest dated file in each of the last 12 calendar months, including this month.
  for i in $(seq 0 $((KEEP_MONTHLY - 1))); do
    ym="$(TZ=Europe/London date -d "${today:0:4}-${today:4:2}-01 - ${i} months" +%Y%m)"
    date="${month_newest[$ym]:-}"
    if [[ -n "$date" ]]; then
      keep["$date"]=1
    fi
  done

  for date in "${dates[@]}"; do
    if [[ -z "${keep[$date]:-}" ]]; then
      printf '%s\n' "${name_of[$date]}"
    fi
  done
}

prune_remote() {
  local mode="$1"
  local listing name
  local -a victims=()
  listing="$(rclone lsf "$REMOTE" --files-only)"
  mapfile -t victims < <(printf '%s\n' "$listing" | list_prune_candidates)
  local -a clean=()
  for name in "${victims[@]}"; do
    [[ -n "$name" ]] || continue
    if [[ ! "$name" =~ ^tally-data-[0-9]{8}\.tar\.gz$ ]]; then
      echo "prune: refused unexpected name" >&2
      return 1
    fi
    clean+=("$name")
  done
  if [[ ${#clean[@]} -eq 0 ]]; then
    echo "prune ${mode}: none"
    return 0
  fi
  if [[ "$mode" == "dry-run" ]]; then
    printf '%s\n' "${clean[@]}"
    return 0
  fi
  for name in "${clean[@]}"; do
    rclone deletefile "${REMOTE}/${name}"
    echo "prune apply: removed ${name}"
  done
}

on_err() {
  if [[ "${DRY_RUN:-0}" == "1" ]]; then
    rm -rf "$STAGING"
    return
  fi
  fail_check "${HC_TALLY_COPY_URL:-}"
  if [[ "${WAS_RUNNING:-0}" == "1" ]]; then
    docker start "$LIVE_CONTAINER" || true
  fi
  rm -rf "$STAGING"
}
trap on_err ERR

command -v rclone >/dev/null
rclone listremotes | grep -qx 'remixmix:' || {
  echo "rclone remote remixmix: is missing. Add OneDrive Business (RemixMix) then retry." >&2
  exit 1
}

if [[ "$DRY_RUN" == "1" ]]; then
  prune_remote dry-run
  exit 0
fi

command -v docker >/dev/null

mkdir -p "$STAGING"
chmod 700 "$STAGING"
WAS_RUNNING=0
if docker ps --format '{{.Names}}' | grep -qx "$LIVE_CONTAINER"; then
  published="$(docker port "$LIVE_CONTAINER" 3001 2>/dev/null || true)"
  if [[ "$published" != "$LIVE_PORT" ]]; then
    echo "refusing to stop ${LIVE_CONTAINER}: port 3001 is '${published}', expected ${LIVE_PORT}" >&2
    exit 1
  fi
  WAS_RUNNING=1
  docker stop "$LIVE_CONTAINER"
fi

# receipt-files lives on this volume. Create it if a restore omitted it, and
# keep it owned by the tally user (uid 1000) so the app can store evidence.
docker run --rm \
  -v "${VOLUME}:/data" \
  alpine:3.20 \
  sh -c 'mkdir -p /data/receipt-files && chown 1000:1000 /data/receipt-files'

STAMP="$(TZ=Europe/London date +%Y%m%d)"
DATA_NAME="tally-data-${STAMP}.tar.gz"

docker run --rm \
  -v "${VOLUME}:/data:ro" \
  -v "${STAGING}:/out" \
  alpine:3.20 \
  tar czf "/out/${DATA_NAME}" -C /data .

cp -a "$COMPOSE_DIR/.env" "$STAGING/env"
cp -a "$COMPOSE_DIR/docker-compose.yml" "$STAGING/docker-compose.yml"
if [[ -f "$HOME/.config/rclone/rclone.conf" ]]; then
  cp -a "$HOME/.config/rclone/rclone.conf" "$STAGING/rclone.conf"
fi

if [[ "$WAS_RUNNING" == "1" ]]; then
  docker start "$LIVE_CONTAINER"
  WAS_RUNNING=0
fi

rclone copy "$STAGING" "$REMOTE" --checksum -q
prune_remote apply
ping_check "${HC_TALLY_COPY_URL:-}"
rm -rf "$STAGING"
echo "unique-state copy ok → $REMOTE"
