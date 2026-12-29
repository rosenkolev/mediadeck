# syntax=docker/dockerfile:1
# Build and run on the same Alpine release so the musl and library versions match.
ARG ALPINE=3.22

FROM rust:1-alpine${ALPINE} AS build
RUN apk add --no-cache musl-dev alsa-lib-dev sbc-dev pkgconf gstreamer-dev gst-plugins-base-dev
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
    cargo build --release --locked --features video \
    && cp target/release/mediadeck target/release/mediadeck-player /usr/local/bin/

FROM alpine:${ALPINE}
ARG APP_VERSION=dev
LABEL org.opencontainers.image.title="MediaDeck" \
      org.opencontainers.image.description="Sound, screen and TV for a Linux board: Bluetooth and DLNA speaker, photos and video on HDMI, HDMI-CEC control" \
      org.opencontainers.image.source="https://github.com/rosenkolev/mediadeck" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.version="${APP_VERSION}"
# GStreamer for the video player: kmssink, VA-API and the V4L2 stateless decoders are in -bad,
# the stateful ones in -good, software decoding in gst-libav. "Share with other programs"
# (ALSA dmix): programs of any user on the host may join a card that MediaDeck shares. The
# base image's own packages are upgraded first, so security fixes since its release are in.
RUN apk upgrade --no-cache \
    && apk add --no-cache alsa-lib sbc libgcc ca-certificates \
    gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-libav \
    && echo 'defaults.pcm.ipc_perm 0666' > /etc/asound.conf
COPY --from=build /usr/local/bin/mediadeck /usr/local/bin/mediadeck-player /usr/local/bin/
ENV DATA_DIR=/data
VOLUME /data
# The web page, its API and the DLNA players.
EXPOSE 8780
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD wget -q -O /dev/null "http://127.0.0.1:${HTTP_PORT:-8780}/" || exit 1
ENTRYPOINT ["/usr/local/bin/mediadeck"]
