FROM rust:1.99.1-alpine AS builder

LABEL authors="krava"

WORKDIR /app

RUN apk add --no-cache musl-dev ca-certificates

# Inside BuildKit, Cargo sees every core of the node rather than the CPU quota it may use.
ARG CARGO_BUILD_JOBS=default

# Dependencies build against a stub, so this layer is reused until the manifests change.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && echo 'fn main() {}' > src/main.rs \
    && cargo build --release --locked \
    && rm -r src

COPY src src
# Copied files keep their own timestamps, which may be older than the stub build.
RUN touch src/main.rs && cargo build --release --locked

FROM scratch

WORKDIR /app

COPY --from=builder /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=builder /app/target/release/raid-composition-discord-bot .

# No shell or users in scratch: run as an unprivileged numeric id.
USER 65532:65532

EXPOSE 8090

CMD ["./raid-composition-discord-bot"]
