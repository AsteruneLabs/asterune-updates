# updates.asterune.com's image: `docker build -f deploy/Dockerfile .` from the
# repository root (deploy/build.sh does it).
FROM docker.io/library/rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked \
    && cp target/release/asterune-updates /usr/local/bin/ \
    && mkdir -p /data

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /usr/local/bin/asterune-updates /asterune-updates
# The rollups' database (a volume), the server's own to write.
COPY --from=build --chown=65532:65532 /data /data
ENV UPDATES_DATABASE=/data/updates.sqlite
EXPOSE 8080
ENTRYPOINT ["/asterune-updates"]
