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

## Delivered 2026-11-11 – 2026-11-12

From this repository's own commits (the commit message is the record):

- Relay: a request's asker id goes to the unit and only its own answer frees it (ROAD-3616) (`ea77ede`)
- Relay: a request's "trace": true rides its id's envelope to the unit (🐞 Retry with debug) (`6a5ae48`)
- NAB ALL asks a setting once: an answer that holds (nab_settle_after = 2 rounds) is settled and leaves the stack; asked again only after anybody's set on that unit, its return from quiet, or nab_settled_every_s (0 = never) (`08325db`)
- pin sdk-v2.4 (ROAD-3731: contracts 2.4.0 published) (`86f40cc`)
- F (FOCUS) and K (KILL) per unit, retained on capture-recorder/incoming/{focus,kill}/<capture> (`a966a3a`)
- TRUST: a tombstoned unit is a gap — one NULL per value, then nothing kept and no rigs until it answers (`d9280b2`)
- TRUST: a unit never proven within trust_s of the start is offline too (`a5b71e4`)
- RECORD sessions: every RECORD / STOP edge kept with its time in `sessions`; a run that ended recording is closed at its last status (ROAD-3744) (`11a885a`)
