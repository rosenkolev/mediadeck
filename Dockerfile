# syntax=docker/dockerfile:1
# Build and run on the same Alpine release so the musl and library versions match.
ARG ALPINE=3.22

FROM rust:1-alpine${ALPINE} AS build
RUN apk add --no-cache musl-dev alsa-lib-dev sbc-dev pkgconf
# Link alsa-lib and libsbc dynamically: alsa-lib needs its config files at runtime anyway.
ENV RUSTFLAGS="-C target-feature=-crt-static"
ARG APP_VERSION=""
ENV APP_VERSION=${APP_VERSION}
WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs rustfmt.toml ./
COPY src src
COPY web web
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked \
    && cp target/release/mediadeck /usr/local/bin/

FROM alpine:${ALPINE}
ARG APP_VERSION=dev
LABEL org.opencontainers.image.title="MediaDeck" \
      org.opencontainers.image.description="Sound, screen and TV for a Linux board: Bluetooth and DLNA speaker, HDMI-CEC control" \
      org.opencontainers.image.source="https://github.com/rosenkolev/mediadeck" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.version="${APP_VERSION}"
RUN apk add --no-cache alsa-lib sbc libgcc ca-certificates
COPY --from=build /usr/local/bin/mediadeck /usr/local/bin/mediadeck
ENV DATA_DIR=/data
VOLUME /data
# Web UI and DLNA player; the HDMI-CEC page has its own port until the two pages are one.
EXPOSE 8780 8781
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD wget -q -O /dev/null "http://127.0.0.1:${HTTP_PORT:-8780}/" || exit 1
ENTRYPOINT ["/usr/local/bin/mediadeck"]
