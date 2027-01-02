#!/usr/bin/env bash
# GitHub-hosted disposable runner only; all mutable storage is generated for this invocation.
# No deploy, SSH, production credentials, host data directories or published ports.
set -Eeuo pipefail
[[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_ENVIRONMENT:-} == github-hosted && ${RUNNER_OS:-} == Linux ]] || { echo 'Disposable hosted Linux runner required'; exit 2; }
: "${RUNNER_TEMP:?}"
root=$(git rev-parse --show-toplevel); cd "$root"
prefix="hx-ci-${GITHUB_RUN_ID:?}-${GITHUB_RUN_ATTEMPT:?}"
tmp=$(mktemp -d "$RUNNER_TEMP/$prefix.XXXXXXXX")
vol="$prefix-data"; original="$prefix-backup"; gw="$prefix-gw"; proxy="$prefix-proxy"
old="$prefix-kotlin:ci"; rust='huixiang-gateway-rust:ci'; probe="$prefix-fixture:ci"
baseline=9e447fa2f55100eec004a2090d67d42b7c90ae9c
# Do not reuse any pre-existing named resources. Cleanup is limited to objects we create.
for n in "$gw" "$proxy"; do if docker container inspect "$n" >/dev/null 2>&1; then exit 3; fi; done
for v in "$vol" "$original"; do if docker volume inspect "$v" >/dev/null 2>&1; then exit 3; fi; done
cleanup() { docker rm -f "$proxy" "$gw" >/dev/null 2>&1 || true; docker volume rm "$vol" "$original" >/dev/null 2>&1 || true; }
trap cleanup EXIT
mkdir "$tmp/old" "$tmp/lib" "$tmp/classes"
git archive "$baseline" | tar -xC "$tmp/old"
docker build -q -t "$old" "$tmp/old" >/dev/null
docker build -q --target rollback-fixture -t "$probe" . >/dev/null
docker pull nginx:stable-alpine >/dev/null
docker volume create "$vol" >/dev/null; docker volume create "$original" >/dev/null
docker create --name "$gw" --network none "$old" >/dev/null
docker cp "$gw:/app/lib/." "$tmp/lib/"; docker rm "$gw" >/dev/null
javac --release 17 -encoding UTF-8 -cp "$tmp/lib/*" -d "$tmp/classes" tests/fixtures/tsproto/KotlinStorageFixture.java
cat >"$tmp/app.env" <<'EOF'
HOST=0.0.0.0
PORT=8080
LOG_LEVEL=WARN
ALLOWED_ORIGINS=https://fixture.invalid
ALLOWED_INTERNAL_HOSTS=server.fixture.invalid
CHAT_HISTORY_DIR=/data/chat-history
AUTH_DB_PATH=/data/auth.db
EOF
chmod 0600 "$tmp/app.env"; envhash=$(sha256sum "$tmp/app.env")
# Like OpenResty, nginx terminates a separate frontend socket and upgrades /ws.
cat >"$tmp/proxy.conf" <<'EOF'
events {}
http { server { listen 18081; location / {
  proxy_pass http://127.0.0.1:8080;
  proxy_http_version 1.1; proxy_set_header Upgrade $http_upgrade; proxy_set_header Connection "upgrade";
  proxy_set_header Host $host; proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
  proxy_buffering off; proxy_read_timeout 3600s; proxy_send_timeout 3600s;
} } }
EOF
mounted=(--network none --mount "type=volume,src=$vol,dst=/data")
service=(--name "$gw" "${mounted[@]}" --env-file "$tmp/app.env" --add-host server.fixture.invalid:127.0.0.1 --health-interval 2s --health-timeout 10s --health-start-period 15s --health-retries 3)
fileop() { docker run --rm "${mounted[@]}" --mount "type=volume,src=$original,dst=/backup" --entrypoint sh "$old" -ceu "$1"; }
jfixture() {
 docker run --rm --network none --mount "type=volume,src=$vol,dst=/stage7-storage-parity" \
   --mount "type=bind,src=$tmp/classes,dst=/fixture,readonly" -e STAGE12_STORAGE_LAYOUT=1 \
   --entrypoint java "$old" -cp '/fixture:/app/lib/*' KotlinStorageFixture "$1" /stage7-storage-parity
}
jfixture create
# Reproduce restrictive legacy ownership only inside a new, disposable volume.
fileop 'chmod 0700 /data; chmod 0600 /data/auth.db; chmod 0755 /data/chat-history /data/banner-cache'
run_service() {
 local image="$1" label="$2" status
 docker run -d "${service[@]}" "$image" >/dev/null
 for _ in {1..40}; do
   status=$(docker inspect -f '{{.State.Health.Status}}' "$gw")
   [[ "$status" == healthy ]] && break
   [[ "$status" != unhealthy && $(docker inspect -f '{{.State.Running}}' "$gw") == true ]] || { echo "$label failed health"; return 1; }; sleep 1
 done
 [[ "$status" == healthy ]] || { echo "$label timed out"; return 1; }
 docker run -d --name "$proxy" --network "container:$gw" --mount "type=bind,src=$tmp/proxy.conf,dst=/etc/nginx/nginx.conf,readonly" nginx:stable-alpine >/dev/null
 for _ in {1..15}; do if docker exec "$proxy" wget -qO- http://127.0.0.1:18081/healthz 2>/dev/null | grep -qx ok; then break; fi; sleep 1; done
 docker exec "$proxy" wget -qO- http://127.0.0.1:18081/healthz | grep -qx ok
 if [[ "$image" == "$rust" ]]; then
   docker exec "$gw" sh -ceu '[ "$(id -u):$(id -g)" = 10001:10001 ]; if command -v java || command -v javac; then exit 1; fi; test -s /usr/share/doc/huixiang-gateway/inventory.json; test -s /usr/share/doc/huixiang-gateway/crates/tsproto-0.1.0/LICENSE; test -s /usr/share/doc/huixiang-gateway/rust-standard-library/COPYRIGHT-library.html; test -s /usr/share/doc/huixiang-gateway/rust-standard-library/licenses/MIT.txt; test -s /etc/ssl/certs/ca-certificates.crt'
   docker exec -e PORT=18081 "$gw" /usr/local/bin/healthcheck
 else docker exec -e PORT=18081 "$gw" java -cp '/app/lib/*' web.HealthCheckKt; fi
 docker rm -f "$proxy" >/dev/null; docker stop --time 15 "$gw" >/dev/null; docker rm "$gw" >/dev/null
 echo "$label: container healthy; HTTP + three WebSocket business ping/pong through isolated reverse proxy"
}
run_service "$old" legacy
fileop 'cd /data; tar --numeric-owner -cpf /backup/precutover.tar .; sha256sum /backup/precutover.tar >/backup/precutover.sha256; find . -type f -exec sha256sum {} + | sort >/backup/before'
# No repair from the regular image: permission failure must be explicit and non-mutating.
set +e
timeout 20s docker run --rm --name "$gw" "${mounted[@]}" --env-file "$tmp/app.env" "$rust" >"$tmp/preflight.log" 2>&1
rc=$?
set -e
[[ "$rc" == 78 ]]; grep -q 'storage preflight failed' "$tmp/preflight.log"
fileop 'cd /data; test "$(stat -c "%a:%u:%g" .)" = 700:0:0; test "$(stat -c "%a:%u:%g" auth.db)" = 600:0:0; find . -type f -exec sha256sum {} + | sort | diff /backup/before -'
# This simulated, explicit preparation operates ONLY on $vol. Never on a host path.
fileop 'cd /data; sha256sum -c /backup/precutover.sha256; chown -R 10001:10001 .; test "$(stat -c "%a" auth.db)" = 600'
run_service "$rust" rust
docker run --rm --network none --mount "type=volume,src=$vol,dst=/stage7-storage-parity" \
 -e STAGE12_STORAGE_LAYOUT=1 -e STAGE7_STORE_FIXTURE=/stage7-storage-parity "$probe" --exact optional_kotlin_storage_roundtrip --nocapture | tee "$tmp/write.log"
grep -q 'RUST_READ_KOTLIN_WRITE_RUST=PASS' "$tmp/write.log"
# Preserve the latest state, including Rust writes; never restore the stale tar on top.
fileop 'tar --numeric-owner -C /data -cpf /backup/pre-rollback.tar .; sha256sum /backup/pre-rollback.tar'
run_service "$old" rolled-back
jfixture verify | tee "$tmp/read.log"; grep -q 'KOTLIN_READ_RUST=PASS' "$tmp/read.log"
[[ "$(sha256sum "$tmp/app.env")" == "$envhash" ]]
echo 'STAGE12_CONTAINER_ROLLBACK=PASS synthetic only; no deployment'
