# Build from the repository root: docker build -f Containerfile -t rustonic .

FROM docker.io/library/rust:1.100.1-alpine3.23 AS build
WORKDIR /src
# The C compiler needs these headers to build the bundled SQLite.
RUN apk add --no-cache musl-dev

# Build the dependencies with an empty program first, so that they are cached.
COPY Cargo.toml Cargo.lock askama.toml ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --release --locked

COPY migrations ./migrations
COPY src ./src
RUN touch src/main.rs && cargo build --release --locked

FROM docker.io/library/alpine:3.23.8
LABEL org.opencontainers.image.title="rustonic" \
      org.opencontainers.image.description="Light, self-hosted OpenSubsonic music server" \
      org.opencontainers.image.version="0.1.0" \
      org.opencontainers.image.licenses="AGPL-3.0-or-later"
RUN apk add --no-cache ca-certificates ffmpeg \
    && mkdir /data /cache \
    && chown 10001:10001 /data /cache
COPY --from=build /src/target/release/Rustonic /usr/local/bin/rustonic
USER 10001:10001
EXPOSE 4533
ENTRYPOINT ["/usr/local/bin/rustonic"]
