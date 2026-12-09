# syntax=docker/dockerfile:1

# Stage 1: build the web UI.
FROM node:20-bookworm-slim AS ui
WORKDIR /app/frontend
COPY frontend/package.json frontend/package-lock.json ./
RUN npm ci
COPY frontend/ ./
RUN npm run build

# Stage 2: build the Rust workspace (the rust image ships g++ for the C++17 code in rustdb-server/cpp).
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p rustdb-server -p rustdb-cli -p rustdb-backup

# Stage 3: runtime.
FROM debian:bookworm-slim
RUN groupadd --system --gid 10001 rustdb \
    && useradd --system --uid 10001 --gid 10001 --no-create-home --shell /usr/sbin/nologin rustdb \
    && mkdir -p /var/lib/rustdb /etc/rustdb /usr/share/rustdb/ui \
    && chown rustdb:rustdb /var/lib/rustdb

COPY --from=build /src/target/release/rustdb-server /src/target/release/rustdb /src/target/release/rustdb-backup /usr/local/bin/
COPY --from=ui /app/frontend/dist/ /usr/share/rustdb/ui/
COPY configs/production.toml /etc/rustdb/rustdb.toml

ENV RUSTDB_CONFIG=/etc/rustdb/rustdb.toml
USER rustdb
VOLUME /var/lib/rustdb
EXPOSE 5433
# Graceful shutdown listens for ctrl-c (SIGINT).
STOPSIGNAL SIGINT
# No HEALTHCHECK: the slim image has no curl; orchestrators probe /health.
ENTRYPOINT ["rustdb-server"]
