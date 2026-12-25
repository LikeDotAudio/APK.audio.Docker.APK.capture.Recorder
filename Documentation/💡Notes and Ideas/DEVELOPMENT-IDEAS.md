# Design ideas and directions — CAPTURE.Recorder

← [Wiki home](../README.md)

Ideas that the code, its comments and its history show. Roadmap items live only in the root `Documentation/🛣Roadmap/roadmap.htm`.

- **Spend bus time on measurements.** A setting that holds is settled and leaves the NAB stack; READ ALWAYS and ROUND ROBIN get the time.
- **The bench helps the recorder be quiet.** Repeating values are suggested for mute, never muted by the program.
- **Zoom shots of a signal.** The trace ladder "forest, brush, tree, branch, leaf, pore" keeps coarse and fine views, then gives the scope its own range back.
- **History on disk, present on the bus.** Every kept kind also fills a retained `Captures/<kind>/<device>` slot.
- **One gate for all askers.** Other programs send their writes through the relay (ROAD-3553). The certificate runner, instrument page and browser panels still write directly (the principles page records this).
- **Shared rules from the SDK, not copies** (ROAD-3554).
