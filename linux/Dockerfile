# Karst host for Linux: no screen, services only. Static binaries (musl), for the
# architecture Docker runs on.
#
#   Image:     docker build -f linux/Dockerfile -t karst .
#   Binaries:  docker build -f linux/Dockerfile --target bin --output type=local,dest=out .

FROM rust:1-alpine AS build
RUN apk add --no-cache build-base cmake perl linux-headers
WORKDIR /src
COPY host/ .
RUN cargo build --release --bin karstd --bin karst \
 && strip target/release/karstd target/release/karst

FROM scratch AS bin
COPY --from=build /src/target/release/karstd /src/target/release/karst /

FROM scratch
COPY --from=build /src/target/release/karstd /src/target/release/karst /usr/local/bin/
ENV KARST_DATA=/data/karst KARST_OPTIONS=/data/options.json
VOLUME /data
ENTRYPOINT ["/usr/local/bin/karstd"]
