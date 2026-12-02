FROM rust:1-alpine AS builder

RUN apk add --no-cache gcc musl-dev

WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY benches ./benches

RUN TARGET="$(rustc -vV | sed -n 's/^host: //p')" \
    && RUSTFLAGS="-C target-feature=+crt-static" \
       cargo build --release --locked --target "$TARGET" --bin akari-forwarder \
    && strip "target/$TARGET/release/akari-forwarder" \
    && cp "target/$TARGET/release/akari-forwarder" /akari-forwarder

FROM gcr.io/distroless/static-debian13:latest
COPY --from=builder /akari-forwarder /usr/local/bin/akari-forwarder
ENTRYPOINT ["akari-forwarder"]
