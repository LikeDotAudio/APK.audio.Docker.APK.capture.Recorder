# Contracts — CAPTURE.Recorder

← [Wiki home](../README.md)

The full topic table with payloads is in the [README](../../README.md#on-the-bus). This page maps each contract to the code that keeps it (all paths under `SRC/`).

## MQTT in

| Topic | Retained | Payload | Kept at |
|---|---|---|---|
| `APK.audio/System/Protocols/+/Device/#` | both | plugin device documents, readings, `/Reply` | `src/topic.rs` `SOURCE_FILTER`, `split_topic` |
| `…/capture-recorder/outgoing/write` | no | `{device, command, by, ttl_s, correlation_id?, trace?}` | `src/askers/relay.rs`; `apkaudio_contracts::capture_rule::UNIT_GATE_TOPIC` |
| `…/capture-recorder/incoming/record` | yes | `1`/`0`/`true`/`on`/`record` or `{"on": bool}`; unreadable means stop | `topic.rs` `record_on` |
| `…/incoming/arm/<capture>` | yes | `{device, on, leaves[], by, ts}` | `topic.rs` `control_of`, `control_device` |
| `…/incoming/focus/<capture>` | yes | `{device, on, scale?, by, ts}` | same |
| `…/incoming/kill/<capture>` | yes | `{device, on, by, ts}` | same |
| `…/incoming/mute` | no (retained ignored) | `{device, leaf, on, by, why}` | `src/repeats.rs` `mute_request` |

A control payload counts only when `on` is true and `device` maps to the topic segment. An empty payload releases.

## MQTT out

| Topic | Retained | Payload |
|---|---|---|
| `…/visa/Device/<Family>/<Model>/<Dev>/Write` | no | SCPI text, or `{command, correlation_id, trace}` for a relayed request |
| `APK.audio/System/Captures/{Rig,Attention,Qualified,Setup}/<device>` | yes | checked by `apkaudio_contracts::capture_rule::problems` (`src/slots.rs`) |
| `…/capture-recorder/incoming/repeats` | yes | `{ts, repeat_count, proof_every_s, ask_every_s, repeating[], muted[]}` |
| `APK.audio/System/Problems/capture-recorder/capture_reading_repeating-<hash>` | yes | ProblemRecord |
| `APK.audio/System/Agents/capture-recorder` | yes | `AgentHeartbeat`; last will |

## Device keys

`<protocol>/<rest>`; a VISA unit is `visa/<Family>/<Model>/<Dev>`. The capture segment is `capture_rule::capture_segment` (`visa/DMM/34401A/DevttyUSB0` becomes `visa-DMM-34401A-DevttyUSB0`). `src/topic.rs`.

## SQLite file (`src/store.rs`)

Tables `reads`, `rigs`, `attention`, `screens`, `blobs`, `nab_known`, `agent`, `selftests`, `sessions`, `muted` (see the picture in the manual). WAL mode. `rigs.state` is a zlib-compressed protobuf `RigSnapshot` (`contracts/proto/capture_rig.proto`; `src/rig.rs` also reads the older JSON rows).

## Instrument library (read only)

`<root>/<family folder>/<Model>/<Model>.api.json`; family folders from `families.json`, else `INSTRUMENT.<Family>` (`src/library.rs`).

## Environment and command line

| Name | Use |
|---|---|
| `APK_RECORDER_CONFIG` | path of `config.ini` |
| `APKOS_KOMAND_LIBRARY` | instrument library root |
| `APK_MQTT_HOST` / `MQTT_HOST`, `APK_MQTT_PORT` / `MQTT_PORT` | broker (default `127.0.0.1:1883`) |
| `APK_MQTT_USERNAME`, `APK_MQTT_PASSWORD` | broker login |
| `APK_RECORDER_MAX_PACKET` | largest MQTT packet, default 8 MiB |
| `APK_PLUGIN_HEALTH_FILE` | health stamp, default `/tmp/apk-plugin.alive` |
| `APKOS_CAPTURES_<KEY>` | replaces a `[captures]` key |
| `--health`, `--help` | healthcheck; usage |

`config.ini` syntax: `#` and `;` comment lines, indented continuation lines, `=` or `:` (`src/config.rs` `parse_ini`).

## Container

Image `capture-recorder:local`, container `Agent-CAPTURE_RECORDER`, user `10001:999`, no ports, `init: true`, volume `apkaudio_os-captures` at `/data/captures`, `INSTRUMENTS` bound read only at `/library`.

## Dependencies

`apkaudio-contracts` and `apk-plugin-runner` from `APK.plugin.SDK` tag `sdk-v2.5`; `rumqttc`, `prost`, `rusqlite` (bundled), `flate2` (`SRC/Cargo.toml`).

## Log and setups

| Contract | Value | Kept at |
|---|---|---|
| Publishes `APK.audio/System/Log/capture-recorder/warn` | one log line when a unit starts to repeat, not retained | `src/repeats.rs:344-346` |
| Reads `setups.sqlite` (`[captures] setups_file`) | table `setups` (`device`, `ts`, `doc`), written by WEB.OsApi; the newest document per device goes out as the `Setup` slot | `src/store.rs` `latest_setups`, lines 296-308 |

## `config.ini` keys, `[captures]` (`src/config.rs`)

| Group | Keys |
|---|---|
| Store | `database`, `keep_days`, `keep_reads_days`, `rig_every_s`, `rig_other_every_s`, `record_other`, `setups_file`, `max_value_bytes`, `max_rig_publish_bytes`, `status_every_s`, `state_leaves`, `trust_s` |
| NAB ALL | `nab_all`, `nab_every_s`, `nab_settle_after`, `nab_settled_every_s`, `nab_timeout_s`, `nab_unverified`, `nab_max_backoff_s`, `nab_max_chars`, `nab_skip`, `nab_devices` |
| Round robin | `round_robin`, `round_robin_families`, `round_robin_every_s`, `round_robin_timeout_s`, `round_robin_max_backoff_s`, `round_robin_skip` |
| Read always | `read_all`, `read_active_every_s`, `read_idle_every_s`, `read_timeout_s` |
| Traces | `traces`, `trace_every_s`, `trace_points`, `trace_timeout_s`, `trace_devices`, `trace_zoom`, `trace_zoom_every_s`, `trace_zoom_factor` |
| Screens | `screens`, `screen_ladder`, `screen_timeout_s`, `screen_max_backoff_s`, `screen_models`, `screen_devices` |
| Repeats and relay | `repeat_count`, `mute_proof_every_s`, `mute_ask_every_s`, `repeat_problem_ttl_s`, `relay_ttl_s`, `relay_timeout_s` |

`APKOS_CAPTURES_<KEY>` replaces one key. The compose file passes `APK_MQTT_HOST=broker` and `APK_MQTT_PORT=1883`.

## Messages read from the device plugins (`src/bench.rs`, `src/recorder.rs`, `src/topic.rs`)

| Item | Fields or values | Kept at |
|---|---|---|
| Topic split | A `Reading/...` tail stays one leaf. A topic with one segment after `Device/` is the leaf `document`. | `src/topic.rs:93-108` |
| `Reply` envelope | `command` (echo), `raw`, `error`, `instrument_errors[]`, `correlation_id`, `block{base64, format, sha}` | `src/recorder.rs:52-85`, `:331-355`; `src/askers/relay.rs:64-71` |
| Bounce | A `Reply` text with `bounced`, `held:` or `no connected resource` is not kept and marks the unit offline. | `src/recorder.rs:152-155`, `src/bench.rs:327-333` |
| Dead document | Empty payload, `connected` 0, `reachable` 0, or a dead word in `status`, `state` or `presence` | `src/bench.rs:303-322` |
| Proof of life | A live `Reply` with `raw` or `instrument_errors`, or a live `Read` or `Reading/...` leaf | `src/bench.rs:324-343` |
| `SelfTest` leaf | `hour` (required), `verdict`, `calibration{last, since_days, count}`; one row per unit and hour | `src/recorder.rs:388-393`, `src/store.rs:103-115` |
| `Write` leaf | Counted only, not kept | `src/recorder.rs:366-369` |

## QoS and session

The subscription to the source filter uses QoS 0. The relay, record, focus, kill, arm and mute subscriptions use QoS 1 (`src/main.rs:124-130`). All queued output uses QoS 0 (`src/main.rs:197`). The agent beat uses QoS 1, retained (`src/main.rs:189`). The session name is `capture-recorder` / `recorder` (`src/main.rs:100`).

## Instrument library fields

| Field | Use | Kept at |
|---|---|---|
| `endpoints.{get,nab,set,do}.<name>.scpi`, `scpi_fast` | The command; `scpi_fast` wins | `src/library.rs:36-44` |
| `args`, `unverified`, `retired` | Exclude a command | `src/askers/nabber.rs:62-63`, `reader.rs:77` |
| `returns.unit`, `returns.fields[{name,unit}]` | Units and leaf names; one field for each query in a stack | `reader.rs:71-95` |
| `nab.UTOPIA.utopia.asks[]`, `returns.readings[{command,fields}]` | One grouped query that round robin uses instead of single measurements | `round_robin.rs:73-118` |
| `channels` | Scope channel count | `library.rs:85-90` |

## Instrument wire (SCPI through the plugin)

The recorder sends only library text, plus these: `:CHAN<n>:DISP?` (`tracer.rs:259`), `:WAV:SOUR <src>;:WAV:FORM BYTE;:WAV:POIN <n>;<preamble query>` (`tracer.rs:383`), the timebase range, `DIGitize` and `RUN` forms that the library declares (zoom ladder, `tracer.rs:116-147`), and the model's own `:SYST:REM` after `+550` or "not allowed in local" (`askers/mod.rs:55-71`; at most once in 60 s). A model has one learner at a time.

## Stored and published value formats

| Value | Format | Kept at |
|---|---|---|
| Reading leaf | `{"value","unit","command"}` as text | `src/rig.rs:37-51` |
| `reads` rows for one answer set | leaf `Read` or `Nab`: `{"command", "leaves"{leaf: text}}`; round robin and traces use the leaf name | `src/recorder.rs:516-519`, `:557-565` |
| Gap | A `NULL` value for each fresh leaf, plus `attention` `presence`/`offline` | `src/recorder.rs:236-250` |
| Leaf names | `Nab/<setting>`, `Reading/<endpoint>/<field>`, `Reading/RoundRobin/<FUNC>` (`:` becomes `_`), `Reading/UTOPIA/<command>/<field>`, `Trace/CHAN<n>`, `Trace/<TRACE<n> or FDATA>`, `Trace/Zoom/<level>/CHAN<n>` | `askers/` |
| Waveform trace | `{source, points[], start, stop, x_increment, y_increment, y_origin, y_reference, preamble{}, zoom?, level?, range?}` | `tracer.rs:95-103`, `:430-443` |
| Spectrum sweep | `{source, points[0..255], start, stop, x_unit:"Hz", x_increment, y_increment, y_origin, y_reference, min, max}` | `askers/sweep.rs:136-156` |
| `RigSnapshot` | `device`=1, `ts`=2, `readings`=3, `leaves`=4; `Leaf{name=1, value=2, unit=3, command=4, kind=5, number=6}`; kind 0 text, 1 scalar; zlib level 6 | `src/rig.rs:54-127` |
| `agent` table document (name `recorder`) | `agent, recording, focus, focus_scale, killed, armed, offline, skipped, repeats, screens, nabs, reading, round_robin, traces, relay, database, library, note, counts, devices, with_readings, rig_every_s, rig_other_every_s, keep_days, keep_reads_days, source` | `src/bench.rs:483-516` |

## SQLite columns

`reads(ts, device, leaf, value)`, `rigs(ts, device, readings, state)`, `attention(ts, device, leaf, word, was)`, `screens(ts, device, sha, format, bytes)`, `blobs(sha, format, data)`, `nab_known(device, command, ok, why, ts)`, `agent(name, ts, doc)`, `selftests(hour, device, ts, verdict, calibrated, since_days, cal_count, doc)`, `sessions(ts, recording, why)`, `muted(device, leaf, since, why, by)` (`src/store.rs:15-35`). `reads` are pruned after `keep_reads_days`; `rigs`, `attention` and `screens` after `keep_days`; prune runs once in 1 hour (`store.rs:211-217`, `recorder.rs:637-642`).

## Defaults and value syntax of `[captures]`

`database=/data/captures/captures.sqlite`, `keep_days=7`, `keep_reads_days=2`, `rig_every_s=10`, `rig_other_every_s=300`, `trust_s=300`, `relay_ttl_s=5`, `relay_timeout_s=10`, `repeat_count=10` (minimum 2), `read_active_every_s=5`, `read_idle_every_s=30`, `trace_zoom_factor=10` (minimum 1.01) (`src/config.rs:183-241`). Booleans: `0/false/no/off` and `1/true/yes/on`. `nab_devices`, `trace_devices`, `screen_devices`, `screen_models` are `key=value;key=value`; the value `off` or `none` switches that unit off. Regex keys are case-insensitive; a bad regex gives the default (`config.rs:92-104`). `setups_file` is in the folder of the database (`src/main.rs:82`).

## Files and process

- If the database path cannot open, the recorder uses `$HOME/.cache/apkaudio/captures.sqlite`, or `/tmp/captures.sqlite` (`src/main.rs:74-75`).
- The health file receives the unix time each second (`src/main.rs:194`). `--health` returns the runner's check (`src/main.rs:65-66`).
- If `APK_RECORDER_CONFIG` is not set, the path is the crate `config.ini`, else `/app/config.ini` (`src/main.rs:45-51`). Library default: `../../INSTRUMENTS` beside the crate (`src/main.rs:54-58`).

## Audit coverage

Read for this audit (comment-only and blank lines and `#[cfg(test)]` modules skipped): `.gitignore`, `README.md`, `Docker/Dockerfile`, `Docker/docker-compose.yml`, `SRC/.dockerignore`, `SRC/Cargo.toml`, `SRC/config.ini` (keys and values), and all of `SRC/src/`.

Not read: `SRC/Cargo.lock`; the test modules; `contracts/proto/capture_rig.proto` and the SDK crates (not in this repository).

## Names in the source that are not contracts

The source holds these names. Each one is not a contract, for the reason given.

| Name | File and line | Why |
|---|---|---|
| `APK.audio/System/Protocols/visa/Device/DMM/34401A/Dev7` | `SRC/src/bench.rs:989` | test value in unit test code: instance of pattern `APK.audio/System/Protocols/<protocol>/Device/<device path>` |
