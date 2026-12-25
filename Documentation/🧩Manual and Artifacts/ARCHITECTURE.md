# Architecture — CAPTURE.Recorder

← [Wiki home](../README.md)

One process, one thread owning everything (`main.rs`): the runner's MQTT session drains on a
thread of its own and hands each message over a channel; the main loop feeds it to the bench,
ticks every asker once a second, flushes rigs every `rig_every_s`, writes its status row every
`status_every_s`, and beats on `System/Agents/capture-recorder`.

```
broker ─► Bench::feed ─► tracer.claims? ─► Recorder::picture ─► nabber / reader / round robin .reply?
                                                               └► Recorder::ingest (reads, rig, attention) ─► shooter.reply
tick ─► shooter, nabber, reader, round robin, tracer .tick(busy = units every OTHER asker has in flight)
flush ─► rigs (changed, due) ─► Captures/Rig ; restate Rig/Qualified/Setup on reconnect ; prune hourly
```

| File | What |
|---|---|
| `recorder.rs` | the tables and slots; `nabbed` / `landed` / `rounded` / `traced` write a rig at the moment an asker lands |
| `askers/nabber.rs` | NAB ALL — settings, learned alone, then stacked (indefinite answers last) |
| `askers/reader.rs` | READ ALWAYS — declared readback stacks, qualified per model, active/idle cadence, LOCAL → go-remote |
| `askers/round_robin.rs` | ROUND ROBIN — every MEASure query in front-panel order |
| `askers/tracer.rs` | scope traces — shown channels, preamble + BYTE points |
| `askers/shooter.rs` | screen dumps on a ladder (off by default) |
| `repeats.rs` | repeating readings, a person's mutes, the gate on storing |
| `askers/relay.rs` | other programs' writes, behind the same gate |
| `topic.rs`, `library.rs`, `config.rs`, `bench.rs` | bus names, instrument library, tunables, the one-exchange gate over all askers |
| `rig.rs` | `RigSnapshot` (prost derive by hand), `pack`/`unpack` (also reads the Python era's JSON rows) |
| `store.rs` | SQLite: `reads`, `rigs`, `attention`, `screens`, `blobs`, `nab_known`, `agent`, `selftests`, `sessions`, `muted` |
| `slots.rs` | the capture-slot rule and state words, from the SDK's contracts (sdk-v2.5) |

Ported from WEB.OsApi's `capture_recorder.py`, `capture_reader.py`, `capture_round_robin.py`,
`capture_trace.py` (ROAD-3532) behaviour for behaviour; the tests came with it (`cargo test`).
One change on purpose: the trace asker now waits behind the per-unit gate like the others.
