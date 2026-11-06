# APK.audio — the capture recorder image: apkaudio-capture-recorder and its config.ini.
#   docker compose -f 'PODS/POD.THICK/CAPTURE.Recorder/Docker/docker-compose.yml' build
#   docker build -f PODS/POD.THICK/CAPTURE.Recorder/Docker/Dockerfile PODS/POD.THICK/CAPTURE.Recorder/SRC
# THE BUILD CONTEXT IS THIS STACK'S SRC/ AND NOTHING ELSE (`context: ../SRC`):
# apkaudio-contracts and apk-plugin-runner come from the APK.plugin.SDK git tag
# named in SRC/Cargo.toml, and the two contract files the tag does not ship yet
# (the capture-slot rule, the state words) and the rig schema are copies in
# SRC/contracts/ that `cargo test` holds equal to the checkout's contracts/.
#
# NO INSTRUMENTS IN THE IMAGE, ON PURPOSE. The library is bind-mounted read-only
# (docker-compose.yml) so an edit to a model's api.json reaches the next unit
# the recorder meets without a rebuild — the OsApi image bakes its copy, and
# every INSTRUMENTS edit had to rebuild it (which is how recording used to stop).

# ---------- build ----------
FROM rust:1.94-slim-bookworm AS build
WORKDIR /src
# Not under a colon: cargo prepends <target-dir>/*/deps to LD_LIBRARY_PATH.
ENV CARGO_TARGET_DIR=/src/target
COPY . ./
# rusqlite's `bundled` SQLite compiles with the toolchain's cc; --locked builds
# the resolution SRC/Cargo.lock names, the one `cargo test --locked` passed.
RUN cargo build --release --locked \
    && strip /src/target/release/apkaudio-capture-recorder

# ---------- runtime ----------
FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/apkaudio-capture-recorder /usr/local/bin/apkaudio-capture-recorder
COPY config.ini /app/config.ini
ENV APK_RECORDER_CONFIG=/app/config.ini \
    APKOS_KOMAND_LIBRARY=/library
# 10001:999 is WEB.OsApi's apkos user: the captures volume and the SQLite file
# in it were created by OsApi while the recorder lived there, and they stay
# one file with one owner — this agent writes it, OsApi reads it.
USER 10001:999
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
    CMD ["apkaudio-capture-recorder", "--health"]
CMD ["apkaudio-capture-recorder"]
