# Stage 8 candidate runtime, not production-ready.
FROM rust:1.100.1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release -p gateway --bins --locked
FROM debian:bookworm-slim
RUN groupadd -r gateway && useradd -r -g gateway gateway
WORKDIR /app
RUN mkdir -p /app/chat-history /app/banner-cache && chown gateway:gateway /app/chat-history /app/banner-cache
COPY --from=build /src/target/release/gateway /usr/local/bin/gateway
COPY --from=build /src/target/release/healthcheck /usr/local/bin/healthcheck
ENV HOST=0.0.0.0 PORT=8080 LOG_LEVEL=INFO
EXPOSE 8080
USER gateway
HEALTHCHECK --interval=30s --timeout=10s --start-period=30s --retries=3 CMD ["/usr/local/bin/healthcheck"]
ENTRYPOINT ["/usr/local/bin/gateway"]
