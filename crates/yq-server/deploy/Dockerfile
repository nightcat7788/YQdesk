# yq-server 的容器镜像：多阶段构建 —— rust:1-slim 里 release 构建，运行层
# debian:bookworm-slim 只带二进制。
#
# 未在本机运行过（本机没有 docker）；首次部署按计划末尾《留给正式测量的清单》
# 的"Docker 部署"一项走一遍真实 up 再下结论。
#
# 构建上下文是仓库根（见 docker-compose.yml 的 build 段）：Cargo.lock 与
# vendor/（工作区把 i-slint-renderer-femtovg 钉在 vendor 里）必须一起进去；
# 真实部署前建议配 .dockerignore 排除 docs/、spikes/、tools/ 等无关目录。

FROM rust:1-slim AS build
WORKDIR /src
# rusqlite（bundled 特性）与 reqwest 的 aws-lc-rs 都要 C 工具链。
RUN apt-get update \
    && apt-get install -y --no-install-recommends gcc libc6-dev make perl \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY spikes ./spikes
COPY vendor ./vendor
# --locked：把镜像构建钉在仓库的 Cargo.lock 上（可复现、供应链）。
RUN cargo build --release --locked -p yq-server

FROM debian:bookworm-slim
# curl 仅为 compose 的 healthcheck 打 /health 用。
RUN apt-get update \
    && apt-get install -y --no-install-recommends curl \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/yq-server /usr/local/bin/yq-server
# 非 root 运行，固定 uid/gid 10001；宿主机 bind mount（./data:/data）按它
# 改属主，见 README 的 Docker 一节。
RUN groupadd --system --gid 10001 yq \
    && useradd --system --uid 10001 --gid 10001 --home-dir /data --no-create-home yq \
    && mkdir -p /data \
    && chown 10001:10001 /data
USER yq
# 8710 = 目录 API，8711 = 纯 HTTP 中继。v1 无 QUIC 中继监听：
# --relay-quic 需要 TLS 证书，默认关，TLS 由反代终结。
EXPOSE 8710/tcp 8711/tcp
VOLUME /data
ENTRYPOINT ["/usr/local/bin/yq-server", "--db", "/data/yq.sqlite"]
