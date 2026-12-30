# Karst host for Linux: no screen, services only. Static binaries (musl), for the
# architecture Docker runs on.
#
#   Image:     docker build -f linux/Dockerfile -t karst .
#   Binaries:  docker build -f linux/Dockerfile --target bin --output type=local,dest=out .
#   Home Assistant image:
#              docker build -f linux/Dockerfile --target homeassistant \
#                --build-arg VERSION=0.0.0 --build-arg ARCH=aarch64 -t karst-homeassistant .

FROM rust:1-alpine AS build
RUN apk add --no-cache build-base cmake perl linux-headers
WORKDIR /src
COPY host/ .
RUN cargo build --release --bin karstd --bin karst \
 && strip target/release/karstd target/release/karst

FROM scratch AS bin
COPY --from=build /src/target/release/karstd /src/target/release/karst /

# The Home Assistant image: the same two programs, with the pairing page on the Supervisor's
# internal network (ingress). Same settings as homeassistant/karst/Dockerfile.
FROM scratch AS homeassistant
ARG VERSION
ARG ARCH
COPY --from=build /src/target/release/karstd /src/target/release/karst /usr/local/bin/
ENV KARST_DATA=/data/karst \
    KARST_OPTIONS=/data/options.json \
    KARST_PAGE=172.30.32.1:47823 \
    KARST_PAGE_FROM=172.30.32.2
LABEL io.hass.type="addon" \
      io.hass.version="${VERSION}" \
      io.hass.arch="${ARCH}" \
      org.opencontainers.image.title="Karst" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.source="https://github.com/cvandend/karst" \
      org.opencontainers.image.licenses="Apache-2.0"
ENTRYPOINT ["/usr/local/bin/karstd"]

FROM scratch
COPY --from=build /src/target/release/karstd /src/target/release/karst /usr/local/bin/
ENV KARST_DATA=/data/karst KARST_OPTIONS=/data/options.json
VOLUME /data
ENTRYPOINT ["/usr/local/bin/karstd"]
