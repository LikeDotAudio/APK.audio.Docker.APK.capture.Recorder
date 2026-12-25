# Character — CAPTURE.Recorder

← [Wiki home](../README.md)

A careful archivist that would rather write an honest blank than a flattering number.

## What it cares about

**Truth of a reading.** The config quotes the owner, then states the rule:

> "A VISA unit's data is recorded only while a real answer proved it alive within trust_s. A tombstone … writes ONE NULL per value (the gap starts) and nothing more" (`SRC/config.ini`)

**Off is safe.** Unreadable control payloads mean stop and release: "Anything unreadable is STOP: off is safe." (`src/topic.rs` `record_on`).

**The bus of one unit.** "THE GOLDEN RULE OF GPIB (owner, 2026-11-04): one exchange in flight per unit" (`src/bench.rs`).

## Its voice

Practical notes with the incident attached:

> "A serial 34401A's Get_Math_Stats came back +0.00000000E+00 every five seconds, all day" (`src/repeats.rs`)

> "max_packet is raised on purpose — rumqttc's ~10 KB default drops a larger message silently in both directions" (`src/main.rs`)

Start-up lines carry a tape emoji: `📼 [capture-recorder] …`.

## Odd choices, and their scars

- **It was a thread.** Every rebuild of the OS stopped the recording; now it is its own container.
- **It starts stopped.** The owner asked "how is that still looping? I don't recall hitting record" (`topic.rs` `RECORD_TOPIC`).
- **No beep checks.** `:MEAS:(CONT|DIOD)` is skipped: a 34401A beeps on an open input.
- **The round robin changes the front panel on purpose.**
- **A retained mute is ignored**, so a stale copy cannot re-mute a unit.
- **A late answer is still the unit's** (commit `fe2cfe4`): a shared GPIB gateway answered scopes minutes late.
- **Screen dumps are off**: "the BMP extract from the scopes is a little much". Traces keep the data to redraw the screen.
