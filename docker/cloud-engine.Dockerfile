# syntax=docker/dockerfile:1.7

FROM rust:1.94-bookworm AS builder
WORKDIR /workspace

RUN sed -i 's|deb.debian.org|mirrors.aliyun.com|g' /etc/apt/sources.list.d/debian.sources 2>/dev/null || true \
    && apt-get update \
    && apt-get install -y --no-install-recommends cmake pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/* \
    && RUSTUP_DIST_SERVER=https://mirrors.tuna.tsinghua.edu.cn/rustup \
       RUSTUP_UPDATE_ROOT=https://mirrors.tuna.tsinghua.edu.cn/rustup/rustup \
       rustup toolchain install stable --profile minimal --no-self-update \
    && rustup default stable \
    && rustc --version

# 配置国内 Cargo 镜像加速依赖下载（构建期，优先使用稳定 USTC Sparse 镜像）
RUN mkdir -p /usr/local/cargo && cat <<'EOF' > /usr/local/cargo/config.toml
[source.crates-io]
replace-with = "ustc-sparse"

[source.ustc-sparse]
registry = "sparse+https://mirrors.ustc.edu.cn/crates.io-index/"

[net]
git-fetch-with-cli = true
retry = 5
EOF

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY apps ./apps
COPY migrations ./migrations

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/workspace/target \
    cargo build --release -p cloud-engine --bin cloud-engine \
    && cp /workspace/target/release/cloud-engine /usr/local/bin/cloud-engine

FROM debian:bookworm-slim AS runtime
WORKDIR /app

RUN sed -i 's|deb.debian.org|mirrors.aliyun.com|g' /etc/apt/sources.list.d/debian.sources 2>/dev/null || true \
    && apt-get update \
    && apt-get install -y --no-install-recommends \
       ca-certificates \
       curl \
       libssl3 \
       nodejs \
       npm \
       chromium \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /usr/local/bin/cloud-engine /usr/local/bin/cloud-engine
COPY migrations /app/migrations
COPY mcp-servers/playwright-web-mcp/package.json mcp-servers/playwright-web-mcp/run-case.mjs /app/mcp-servers/playwright-web-mcp/

RUN cd /app/mcp-servers/playwright-web-mcp \
    && npm install --omit=dev --registry=https://registry.npmmirror.com \
    && useradd -r -m -u 10001 workbench \
    && chown -R workbench:workbench /app

ENV CHROMIUM_EXECUTABLE_PATH=/usr/bin/chromium
ENV RUST_LOG=cloud_engine=info,tower_http=info

USER workbench
EXPOSE 18080 18081

ENTRYPOINT ["/usr/local/bin/cloud-engine"]
CMD ["serve", "--role", "api-orchestrator"]
