# syntax=docker/dockerfile:1
FROM rust:1.100.1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml LICENSE NOTICE.md ./
COPY crates/ ./crates/
COPY deploy/license-inventory.py ./deploy/
RUN cargo build --release -p gateway --bins --locked
RUN if ! command -v python3 >/dev/null; then apt-get update && apt-get install -y --no-install-recommends python3 && rm -rf /var/lib/apt/lists/*; fi \
 && python3 deploy/license-inventory.py /notices \
 && std="$(rustc --print sysroot)/share/doc/rust" \
 && install -d /notices/rust-standard-library \
 && install -m 0644 "$std/COPYRIGHT-library.html" /notices/rust-standard-library/ \
 && cp -R "$std/licenses" /notices/rust-standard-library/licenses

# Separate fixture target only: never installed in the distributable runtime below.
FROM build AS fixture-build
COPY crates/gateway/tests/storage_compat.rs crates/gateway/tests/storage_compat.rs
RUN cargo test --release --locked --no-run -p gateway --test storage_compat --message-format=json > /tmp/test.jsonl \
 && python3 -c "import json,shutil; r=[json.loads(l) for l in open('/tmp/test.jsonl')]; [exe]=[m['executable'] for m in r if m.get('target',{}).get('name')=='storage_compat' and m.get('executable')]; shutil.copy(exe,'/tmp/storage-fixture')"

FROM debian:bookworm-slim AS rollback-fixture
COPY --from=fixture-build /tmp/storage-fixture /storage-fixture
USER 10001:10001
ENTRYPOINT ["/storage-fixture"]

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
RUN groupadd --gid 10001 gateway && useradd --no-log-init --uid 10001 --gid 10001 --no-create-home gateway
WORKDIR /app
RUN install -d -o 10001 -g 10001 -m 0750 /app/chat-history /app/banner-cache /opt/huixiang/data
COPY --from=build /src/target/release/gateway /usr/local/bin/gateway
COPY --from=build /src/target/release/healthcheck /usr/local/bin/healthcheck
COPY --from=build /notices/ /usr/share/doc/huixiang-gateway/
COPY --chmod=0555 deploy/entrypoint.sh /usr/local/bin/gateway-entrypoint
ENV HOST=0.0.0.0 PORT=8080 LOG_LEVEL=INFO
EXPOSE 8080
USER 10001:10001
HEALTHCHECK --interval=30s --timeout=10s --start-period=30s --retries=3 CMD ["/usr/local/bin/healthcheck"]
ENTRYPOINT ["/usr/local/bin/gateway-entrypoint"]
