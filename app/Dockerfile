# ---- ビルド: musl の静的リンクで、単一バイナリ（静的ファイル込み）を作る
FROM rust:1.100-alpine3.24@sha256:8dff9d92dbf2ec89a5f1dca2cc9f1e8fff245268023e8697a1c219c5c175f31d AS build
RUN apk add --no-cache build-base
WORKDIR /src
# 依存だけ先にビルドしてキャッシュする（ソースを変えても依存の再ビルドを避ける）
COPY Cargo.toml Cargo.lock ./
COPY vendor ./vendor
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked && rm -rf src
COPY src ./src
COPY static ./static
RUN touch src/main.rs && cargo build --release --locked

# ---- 実行
FROM alpine:3.25@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc
RUN apk upgrade --no-cache \
 && apk add --no-cache su-exec \
 && addgroup -S -g 10001 app && adduser -S -u 10001 -G app -H -h /data app \
 && mkdir -p /data
ENV DB_PATH=/data/anime.db
COPY --from=build /src/target/release/ani-cal /usr/local/bin/ani-cal
COPY entrypoint.sh /entrypoint.sh
RUN chmod +x /entrypoint.sh

EXPOSE 8000
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s \
  CMD ["ani-cal", "--healthcheck"]

ENTRYPOINT ["/entrypoint.sh"]
CMD ["ani-cal"]
