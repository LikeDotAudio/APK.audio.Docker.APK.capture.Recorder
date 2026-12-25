# Principles — CAPTURE.Recorder

The rules the data recorder keeps, each with the code that keeps it (in `SRC/src/` unless named).

← [Wiki home](../README.md)

| Principle | Kept by | Where it breaks |
|---|---|---|
| **A data recorder, not an application log.** Only devices that report data are kept (`Reading/…`, a picture, what its askers read); `record_other = true` brings the rest back. | `Recorder::records`, `Recorder::ingest` | — |
| **Its own lifetime.** A recording does not stop because the OS API was rebuilt: its own container, its own stack, on the broker only. | `Docker/docker-compose.yml`; WEB.OsApi `capture_store.py` only reads | — |
| **One exchange in flight per unit, across every asker** (the golden rule of GPIB). | `bench.rs` `Bench::busy`, handed to every asker's `tick`; `one_exchange_in_flight_per_unit_across_every_asker` | the tone stepper and ALL OFF come through the relay (`askers/relay.rs`); the certificate runner, the instrument page and the browser's panels still write directly (roadmap) |
| **Nothing stacked blind.** Every query is learned alone first; a loser is an SCPI command error (-1xx) or no answer three times while the unit answers others, and is never asked again. | `askers::is_loser`, `nabber::plan`, `reader::plan`, `nab_known` in `store.rs` | — |
| **Unreachable rules nothing out.** A silence or a bounce backs off, doubling; a bounced unit waits the longest at once. | `askers::backoff`, `reader::failed` | — |
| **No device lists.** Every command comes from the model's own library file; tunables in `config.ini`. | `library.rs`, `config.rs` | — |
| **A schema, not a guess.** A rig is `contracts/proto/capture_rig.proto`, zlib'd; the SDK ships the schema and the shared vector, and tests hold the encoder to both. | `rig.rs` (`fields_are_numbered_as_the_schema_says`, `the_snapshot_bytes_are_the_contracts_vectors`) | — |
| **The database is history, the slot is the present.** Every kept kind fills its retained `System/Captures/<kind>/<device>`, checked against the contracts' rule, and all are restated on reconnect. | `Recorder::fill`, `slots.rs`, `Recorder::flush` (`restate`) | — |
| **The bus client survives reconnects.** `max_packet` raised (rumqttc drops larger messages silently), subscription renewed on every ConnAck. | `main.rs` | — |
