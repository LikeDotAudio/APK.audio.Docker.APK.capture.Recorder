// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! 📼 apkaudio-capture-recorder — the bench's DATA recorder, in its own container (ROAD-3532).
//!
//! It used to be a thread inside WEB.OsApi (capture_recorder.py and four
//! sibling modules), so every OS or INSTRUMENTS rebuild stopped the recording
//! and a slow HTTP handler stalled it. Now it is this one process on the
//! broker, and OsApi only reads the file it writes.
//!
//!   config.rs     every tunable (`config.ini [captures]`, `APKOS_CAPTURES_<KEY>`)
//!   topic.rs      which device a topic belongs to; where commands and slots go
//!   rig.rs        a rig, and its stored form: contracts/proto/capture_rig.proto, zlib'd
//!   store.rs      the SQLite file (the tables OsApi reads)
//!   slots.rs      the contracts' capture-slot rule and state vocabulary, from the SDK tag
//!   library.rs    the instrument library — every command comes from a model's file
//!   recorder.rs   the recorder itself: reads, rigs, attention, screens, slots
//!   repeats.rs    repeating readings: the suggestion, a person's mutes, the gate on storing
//!   askers/       NAB ALL, READ ALWAYS, ROUND ROBIN, traces, screens
//!   bench.rs      all of it as one thing, with the one-exchange-per-unit gate
//!   main.rs       the broker session and the loop

pub mod askers;
pub mod bench;
pub mod config;
pub mod library;
pub mod recorder;
pub mod repeats;
pub mod rig;
pub mod slots;
pub mod store;
pub mod topic;
