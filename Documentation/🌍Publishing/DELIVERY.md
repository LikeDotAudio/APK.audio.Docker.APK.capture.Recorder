# Delivery — CAPTURE.Recorder

← [Wiki home](../README.md)

| | |
|---|---|
| **Image** | `capture-recorder:local`, from `Docker/Dockerfile` with `SRC/` as the context — `cargo build --release --locked`, then `debian:bookworm-slim` with the binary and `/app/config.ini` |
| **Container** | `Agent-CAPTURE_RECORDER`, project `apk-audio`, on `apk-audio_default`, user `10001:999`, `init: true`, healthcheck `apkaudio-capture-recorder --health` |
| **Started by** | the portal broker's compose (`include:`), or `PODS/POD.manager/MANAGER.Docktor/K8/up-stack.sh CAPTURE.Recorder` |
| **Volumes** | `apkaudio_os-captures` at `/data/captures` (shared with WEB.OsApi, which reads it); `PODS/POD.THICK/INSTRUMENTS` read-only at `/library` |
| **Check** | `cd SRC && cargo test --locked` |
| **After an edit** | `up-stack.sh CAPTURE.Recorder`. An INSTRUMENTS edit needs nothing: the library is mounted, and a unit is considered once per process (restart to re-read a model already met) |
