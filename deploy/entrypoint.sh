#!/bin/sh
# Non-mutating permissions preflight. No chown, chmod, SQLite open, or path disclosure.
set -eu
if [ "$#" -gt 0 ]; then exec /usr/local/bin/gateway "$@"; fi
die() { printf '%s\n' "storage preflight failed: $1; refusing to start; check the approved mount/ACL" >&2; exit 78; }
[ "$(id -u)" != 0 ] || die 'gateway must not run as root'
check_dir() {
  p=$1; key=$2
  while [ ! -e "$p" ]; do
    [ ! -L "$p" ] || die "$key"
    q=$(dirname -- "$p"); [ "$q" != "$p" ] || die "$key"; p=$q
  done
  [ ! -L "$p" ] && [ -d "$p" ] && [ -r "$p" ] && [ -w "$p" ] && [ -x "$p" ] || die "$key"
}
check_file() {
  [ ! -L "$1" ] || die "$2"
  if [ -e "$1" ]; then
    [ -f "$1" ] && [ -r "$1" ] && [ -w "$1" ] || die "$2"
  fi
}
trim() { printf '%s' "$1" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//'; }
h=${CHAT_HISTORY_DIR:-chat-history}
if [ -z "$(trim "$h")" ]; then h=chat-history; fi
b=$(trim "${BANNER_CACHE_DIR:-}"); [ -n "$b" ] || b="$(dirname -- "$(trim "$h")")/banner-cache"
check_dir "$h" CHAT_HISTORY_DIR
check_dir "$b" BANNER_CACHE_DIR
for f in "$h"/*.jsonl; do check_file "$f" CHAT_HISTORY_DIR; done
for f in "$b"/*.banner; do check_file "$f" BANNER_CACHE_DIR; done
db=$(trim "${AUTH_DB_PATH:-}")
if [ -z "$db" ] && [ -n "$(trim "${AUTH_ENCRYPTION_KEY:-}")" ] && { [ -n "$(trim "${GITHUB_CLIENT_ID:-}")" ] || [ -n "$(trim "${MAPAY_APPID:-}")" ]; }; then db=/opt/huixiang/data/auth.db; fi
if [ -n "$db" ]; then
  check_dir "$(dirname -- "$db")" AUTH_DB_PATH
  for f in "$db" "$db-wal" "$db-shm" "$db-journal"; do check_file "$f" AUTH_DB_PATH; done
fi
exec /usr/local/bin/gateway
