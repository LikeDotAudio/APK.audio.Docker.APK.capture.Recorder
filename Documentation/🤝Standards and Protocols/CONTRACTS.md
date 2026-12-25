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
