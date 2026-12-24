# syntax=docker/dockerfile:1

FROM rust:1.100.1-alpine3.25 AS builder

RUN apk add --no-cache musl-dev

WORKDIR /src

COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY src ./src
COPY assets ./assets
COPY templates ./templates
COPY static ./static
COPY i18n ./i18n
COPY data_example ./data_example
COPY README.md LICENSE ./

# Scope the cargo target cache per platform so amd64/arm64 builds do not clash.
# PRs pass CARGO_PROFILE=ci (no LTO); publish keeps the default release profile.
ARG TARGETPLATFORM
ARG CARGO_PROFILE=release
RUN --mount=type=cache,id=cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=cargo-target-${TARGETPLATFORM},target=/src/target,sharing=locked \
    case "${CARGO_PROFILE}" in \
      release|ci) ;; \
      *) echo "Unsupported CARGO_PROFILE: ${CARGO_PROFILE}"; exit 1 ;; \
    esac \
    && cargo build --profile "${CARGO_PROFILE}" --locked --all-features \
    && cp "/src/target/${CARGO_PROFILE}/folio-vitae" /folio-vitae

FROM alpine:3.25.1 AS runtime

# Pin Alpine packages past Trivy HIGH findings:
# - OpenSSL 3.5.10-r0: CVE-2026-107494 / CVE-2026-124709 (and earlier 3.5.9-r0 set)
# - busybox 1.38.0-r12: CVE-2026-124747 (busybox, busybox-binsh, ssl_client)
RUN apk upgrade --no-cache \
    && apk add --no-cache \
      ca-certificates \
      "busybox>=1.38.0-r12" \
      "busybox-binsh>=1.38.0-r12" \
      "ssl_client>=1.38.0-r12" \
      "libssl3>=3.5.10-r0" \
      "libcrypto3>=3.5.10-r0" \
    && addgroup -S -g 10001 app \
    && adduser -S -u 10001 -G app -h /app -s /sbin/nologin app

WORKDIR /app

COPY --from=builder /folio-vitae /usr/local/bin/folio-vitae

RUN mkdir -p /app/data \
    && chown -R app:app /app

USER app

ENV APP_ENV=production \
    MAIN_PORT=36546 \
    CV_PORT=36547 \
    DATA_DIR=/app/data

EXPOSE 36546 36547

VOLUME ["/app/data"]

ENTRYPOINT ["folio-vitae"]
CMD ["prod", "--host", "0.0.0.0"]
