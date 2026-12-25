# CAPTURE.Recorder

**Read:** [Manual](Documentation/%F0%9F%A7%A9Manual%20and%20Artifacts/MANUAL.md) · [Contracts](Documentation/%F0%9F%A4%9DStandards%20and%20Protocols/CONTRACTS.md) · [Character](Documentation/%F0%9F%8F%9BPhilosophy/CHARACTER.md) · [Ideas](Documentation/%F0%9F%92%A1Notes%20and%20Ideas/DEVELOPMENT-IDEAS.md)

**Wiki:** [Documentation/README.md](Documentation/README.md) — principles, architecture, delivery.

The bench's **data recorder** (`apkaudio-capture-recorder`) as its own container:
`Agent-CAPTURE_RECORDER`, image `capture-recorder:local`. It keeps every reading the bench
makes, per device and timestamped, whether or not anybody has a panel open — and it asks
every instrument on its own what it is set to and what it reads. It is **not** a logger of
the application (owner, 2026-11-04): a NIC's counters, an NMOS label, a console going
unresponsive are not measurements, and are not kept (`record_other = true` brings them back).

Until ROAD-3532 this was a thread inside WEB.OsApi (`capture_recorder.py` and four siblings):
every OS or INSTRUMENTS rebuild stopped the recording, and a slow HTTP handler stalled it.
OsApi now only **reads** the file this writes (`WEB.OsApi/SRC/capture_store.py`), for
`/api/os/captures*` and the OS Recording page.

| | |
|---|---|
| **Recipe** | `Docker/Dockerfile`, `Docker/docker-compose.yml` |
| **Source** | `SRC/` (this repository — https://github.com/LikeDotAudio/APK.audio.Docker.APK.capture.Recorder.git) — the `apkaudio-capture-recorder` crate, its own empty `[workspace]`, `apkaudio-contracts` + `apk-plugin-runner` from the APK.plugin.SDK git tag `sdk-v2.5` |
| **Build context** | this stack's `SRC/` alone (`context: ../SRC`), trimmed by `SRC/.dockerignore`; `cargo build --release --locked` |
| **Talks to** | the broker only (`broker:1883` on `apk-audio_default`; `APK_MQTT_USERNAME` / `APK_MQTT_PASSWORD` passed through) |
| **Reads** | the instrument library, bind-mounted read-only at `/library` from `PODS/POD.THICK/INSTRUMENTS` — every command it sends comes from a model's own `<Model>.api.json` |
| **Writes** | `/data/captures/captures.sqlite` on the volume `apkaudio_os-captures` — the same file and volume the Python recorder kept, so the bench's history carries over. Runs as `10001:999` (OsApi's `apkos`, the file's owner). No ports |
| **Tunables** | `SRC/config.ini [captures]` (baked at `/app/config.ini`); `APKOS_CAPTURES_<KEY>` in the environment wins — the names the OsApi recorder read |

Started with the portal broker (`POD.databus/DATABUS.Broker.MQTT/Docker/docker-compose.portal-broker.yml`
`include:`s this file), or alone with `PODS/POD.manager/MANAGER.Docktor/K8/up-stack.sh CAPTURE.Recorder`.

## What it does

| Part | Source | What |
|---|---|---|
| Recorder | `src/recorder.rs` | `reads` (every live message of a recording device), `rigs` (the whole device at one moment, when it changed — a protobuf `RigSnapshot`), `attention` (a state leaf turning dead), `screens`/`blobs` (a picture in a `/Reply`, kept once by hash) |
| NAB ALL | `src/askers/nabber.rs` | every safe setting query of a unit's model, learned alone once (`nab_known`), then one stacked query every `nab_every_s` → `Nab/<setting>` |
| READ ALWAYS | `src/askers/reader.rs` | every declared readback stack (`returns.fields`), qualified alone per model first → `Reading/<endpoint>/<field>`; +550 sends the model's own go-remote |
| ROUND ROBIN | `src/askers/round_robin.rs` | a DMM / LCR / supply cycled through every MEASure query → `Reading/RoundRobin/<FUNC>` (it switches the meter's function, on purpose) |
| Traces | `src/askers/tracer.rs` | each shown scope channel as preamble + BYTE points → `Trace/CHAN<n>` |
| Screens | `src/askers/shooter.rs` | screen dumps on a climbing ladder — off by default (`screens = false`) |
| Trust | `src/recorder.rs`, `src/bench.rs` | (owner 2026-11-12: "all of these are offline, it could not possibly be getting anything … legitimate") a VISA unit's data is kept only while a real answer proved it alive within `trust_s` (300 s). A **tombstone** — its document reaped (empty retained), `connected`/`reachable` 0 or a dead state on it, a `bounced:`/`held:` Reply, or nothing proven for `trust_s` — starts a **gap**: ONE NULL row per value it was recording (the explicit "no data" every graph breaks its line at) and an `offline` attention; then no reads, no rigs until it answers again. A rig holds only values that arrived live within `trust_s`, never a retained replay. A Write and a bounce are never stored as reads (counted as `attempts` / `bounced`). Status `offline` lists the gaps |
| Repeating readings | `src/repeats.rs` | (owner 2026-11-12: "the recorder should be aware that its values are repeating and suggest muting the record of it … and maybe even shrinks the NAB command") a data leaf whose stored value was the same `repeat_count` (10) times in a row — a NULL counts; "the same" is the reading's `value`, not its envelope's `ts` — is **repeating**: said retained on `…/incoming/repeats`, in the status (`repeats`), and as one `capture_reading_repeating` ProblemRecord per unit (refreshed every 5 min, cleared when it ends, ttl `repeat_problem_ttl_s`). Only a person mutes (Capture Timeline lane, OS Recording page). **Muted**: still read and shown live, stored only on a change plus one row every `mute_proof_every_s` (1 h); it leaves NAB ALL's and READ ALWAYS's stacks (the shorter stack is still only qualified queries) and ROUND ROBIN's cycle, and is asked **alone** every `mute_ask_every_s` (10 min) behind the same gate. Kept in `muted` across restarts |
| The gate | `src/bench.rs` | **one exchange in flight per unit across every asker** (the golden rule of GPIB) |
| Relay | `src/askers/relay.rs` | other programs' writes (WEB.OsApi's tone stepper, ⏻ ALL OFF) as requests on `…/Protocols/capture-recorder/outgoing/write`, sent first in line behind the same gate; one not sendable within its `ttl_s` is dropped, never sent late (ROAD-3553) |

## On the bus

| Topic | Direction | Retained | Payload |
|---|---|---|---|
| `APK.audio/System/Protocols/+/Device/#` | in | both | everything the plugins say about their devices; `…/Reply` answers its askers |
| `APK.audio/System/Protocols/capture-recorder/outgoing/write` | in | no | `{device, command, by, ttl_s}` — a write another program wants sent behind the gate |
| `APK.audio/System/Protocols/capture-recorder/incoming/record` | in | yes | `1` / `0` — RECORD / STOP |
| `APK.audio/System/Protocols/capture-recorder/incoming/arm/<capture>` | in | yes | `{device, on: true, leaves: [...], by, ts}` — **Ⓡ RECORD-ARM**: the unit (its listed items; none = the whole track) asked on its cadence; every unarmed unit only while no armed (or FOCUSed) unit has an exchange in flight — best effort when idle — and still kept. Nothing armed: as before. Empty payload disarms. Status `armed` |
| `APK.audio/System/Protocols/capture-recorder/incoming/focus/<capture>` | in | yes | `{device, on: true, scale?, by, ts}` — **F (FOCUS)**: that unit's READ ALWAYS / ROUND ROBIN every `read_active_every_s / scale` (`scale` = the Capture Timeline track's thickness, 1–10; 10 or none = back to back), one exchange in flight, behind the relay and any asker whose own turn has come; read even while STOPped. Empty payload lets go |
| `APK.audio/System/Protocols/capture-recorder/incoming/kill/<capture>` | in | yes | `{device, on: true, by, ts}` — **K (KILL)**: nothing of the recorder's own asked of the unit, nothing it says kept (no read, rig, attention, slot) until let go; the relay still serves a person's write. Empty payload lets go |
| `APK.audio/System/Protocols/capture-recorder/incoming/mute` | in | **no** | `{device, leaf, on, by, why}` — MUTE / UNMUTE one reading (WEB.OsApi `POST /api/os/captures/mute`); a retained copy is ignored: the `muted` table is the record |
| `APK.audio/System/Protocols/capture-recorder/incoming/repeats` | out | yes | `{ts, repeat_count, proof_every_s, ask_every_s, repeating: [{device, leaf, value, count, since, last}], muted: [{device, leaf, since, why, by, value, stored_at}], skipped}` — said when it changes |
| `APK.audio/System/Problems/capture-recorder/capture_reading_repeating-<hash>` | out | yes | one ProblemRecord per repeating unit (subject = the unit key); empty when it ends. A warn LogLine on `System/Log/capture-recorder/warn` when it starts |
| `APK.audio/System/Protocols/visa/Device/<Family>/<Model>/<Dev>/Write` | out | no | one SCPI query (or stack) at a time per unit |
| `APK.audio/System/Captures/Rig/<device>` | out | yes | `{device, ts, rig: {leaf: text}}` for a device with readings, when its rig changed |
| `APK.audio/System/Captures/Attention/<device>` | out | yes | `{device, leaf, word, was, ts}` |
| `APK.audio/System/Captures/Qualified/<device>` | out | yes | `{device, ts, winners, losers}` from `nab_known` |
| `APK.audio/System/Captures/Setup/<device>` | out | yes | a person's setup (OsApi's `setups.sqlite`), restated on every reconnect |
| `APK.audio/System/Agents/capture-recorder` | out | yes | the contract's `AgentHeartbeat`; last will `offline` |

Every capture slot is checked against the contracts' rule first (`src/slots.rs`, the SDK's
`apkaudio_contracts::capture_rule`). The session is the plugin runner's,
with `max_packet` raised to 8 MiB (`APK_RECORDER_MAX_PACKET`) and the subscription renewed on
every ConnAck.

## The file

Tables `reads`, `rigs`, `attention`, `screens`, `blobs`, `nab_known` as they always were, and
`agent` — this agent's status (every asker's per-unit state) every `status_every_s`, which
OsApi shows as `recorder` at `/api/os/captures`. It lists `focus`, `killed` and `skipped` (why a killed unit is not asked), said within a second of a change — what `/api/os/captures/controls` and the Capture Timeline's F / K buttons read back. `muted` (`device, leaf, since, why, by`) is every reading a person muted, never pruned. `sessions` (ROAD-3744) is every RECORD / STOP edge with its time (`ts, recording, why`), never pruned; a run that ended while recording has its session closed at its last `agent` row on the next start (the last moment it was proven recording), and `/api/os/captures/sessions` serves them to the Capture Timeline's session lane. `rigs.state` is
[`contracts/proto/capture_rig.proto`](../../../contracts/proto/capture_rig.proto) `RigSnapshot`,
zlib-compressed; the SDK tag ships the schema and its vectors (`apkaudio_contracts::capture_rule::RIG_SCHEMA`, `RIG_VECTORS`), which `cargo test` holds the encoder to:

```bash
python3 -c "import sqlite3,zlib,sys; sys.stdout.buffer.write(zlib.decompress(sqlite3.connect('captures.sqlite').execute('SELECT state FROM rigs ORDER BY ts DESC LIMIT 1').fetchone()[0]))" \
  | protoc --proto_path=contracts/proto --decode=apkaudio.capture.RigSnapshot capture_rig.proto
```

## Run and test

```bash
cd SRC
cargo test --locked        # THE check: recorder, every asker, the gate, the relay, the SDK's schema and vectors
cargo run                  # against a broker on 127.0.0.1:1883 (APK_MQTT_HOST / APK_MQTT_PORT), the checkout's INSTRUMENTS
docker build -f ../Docker/Dockerfile .   # the image, from SRC/ alone
```

<!-- wiki:smoke -->
**Smoke test** — ✅ PASS 2/2 since 2026-11-05 21:34 EST — [results](Documentation/%F0%9F%A7%A9Manual%20and%20Artifacts/SMOKE.md)
<!-- /wiki:smoke -->
