// Part of the APK.audio project — http://APK.audio — made by Anthony Kuzub
// MIT Licence. Free, for everyone, for ever. Full text in LICENSE at the root.
//! The broker session and the loop: messages in, a tick a second, a flush
//! every `rig_every_s`, the status into the file every `status_every_s`.
//!
//! THE SESSION is the plugin runner's (`apk_plugin_runner::session::Session`):
//! its client id, credentials and paced reconnects. `max_packet` is raised on
//! purpose — rumqttc's ~10 KB default drops a larger message silently in both
//! directions, and a scope's /Reply or a retained rig is larger — and the
//! subscription is renewed on EVERY ConnAck, because rumqttc reconnects
//! without it (komand and netbox-sync both went deaf until 2026-11-05).
//!
//!   apkaudio-capture-recorder            run
//!   apkaudio-capture-recorder --health   the container's healthcheck (0 = ticking)

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use apk_plugin_runner::session::{paced, Session};
use apkaudio_capture_recorder::bench::Bench;
use apkaudio_capture_recorder::config::{Settings, Source};
use apkaudio_capture_recorder::library::Library;
use apkaudio_capture_recorder::recorder::Recorder;
use apkaudio_capture_recorder::store::Store;
use apkaudio_capture_recorder::topic::{ARM_FILTER, FOCUS_FILTER, KILL_FILTER, MUTE_TOPIC, RECORD_TOPIC, RELAY_TOPIC, SOURCE_FILTER};
use rumqttc::{Event, Packet, QoS};

const AGENT: &str = "capture-recorder";

enum Msg {
    Connected,
    Publish { topic: String, payload: Vec<u8>, retain: bool },
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// config.ini: `APK_RECORDER_CONFIG`, else beside the binary's crate in a checkout, else /app.
fn config_path() -> PathBuf {
    if let Some(p) = env("APK_RECORDER_CONFIG") {
        return PathBuf::from(p);
    }
    let here = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config.ini");
    if here.is_file() { here } else { PathBuf::from("/app/config.ini") }
}

/// The instrument library: `APKOS_KOMAND_LIBRARY` (the name OsApi reads), else the checkout's.
fn library_path() -> Option<PathBuf> {
    env("APKOS_KOMAND_LIBRARY")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../INSTRUMENTS")))
}

fn health_file() -> String {
    env("APK_PLUGIN_HEALTH_FILE").unwrap_or_else(|| "/tmp/apk-plugin.alive".into())
}

fn main() {
    if std::env::args().any(|a| a == "--health") {
        std::process::exit(apk_plugin_runner::health_check());
    }
    if std::env::args().any(|a| a == "--help" || a == "-h") {
        println!("apkaudio-capture-recorder {} — the bench's data recorder (ROAD-3532). --health: the healthcheck.", env!("CARGO_PKG_VERSION"));
        return;
    }

    let settings = Settings::from(&Source::load(&config_path()));
    let fallback = std::env::var("HOME").map(|h| format!("{h}/.cache/apkaudio/captures.sqlite")).unwrap_or_else(|_| "/tmp/captures.sqlite".into());
    let store = match Store::open(&settings.database, &fallback) {
        Ok(st) => Some(st),
        Err(e) => {
            eprintln!("⚠️  [{AGENT}] no database ({e}): broadcasting only");
            None
        }
    };
    let setups = store.as_ref().and_then(|st| PathBuf::from(&st.path).parent().map(|d| d.join(&settings.setups_file)));
    let lib = Library::at(library_path());
    let mut rec = Recorder::new(settings.clone(), store);
    rec.setups = setups;
    rec.online = true;
    rec.note = format!("recording {SOURCE_FILTER}");
    if lib.root.is_none() {
        rec.note.push_str(" (no instrument library: nothing is asked)");
    }
    let started = now();
    let mut bench = Bench::new(rec, lib, started);

    let host = env("APK_MQTT_HOST").or_else(|| env("MQTT_HOST")).unwrap_or_else(|| "127.0.0.1".into());
    let port = env("APK_MQTT_PORT").or_else(|| env("MQTT_PORT")).and_then(|p| p.parse().ok()).unwrap_or(1883u16);
    let max_packet: usize = env("APK_RECORDER_MAX_PACKET").and_then(|p| p.parse().ok()).unwrap_or(8 << 20);

    let iso = apkaudio_contracts::time::iso_from_unix_ms((started * 1000.0) as i64);
    let beat = apkaudio_contracts::heartbeat::heartbeat_lwt(AGENT, &iso, None, Some(env!("CARGO_PKG_VERSION"))).ok();
    let mut session = Session::new(AGENT, "recorder").to(&host, port).capacity(4096).max_packet(max_packet);
    if let Some((topic, will)) = &beat {
        if let Ok(body) = serde_json::to_vec(will) {
            session = session.last_will(topic.clone(), body);
        }
    }
    let label = session.label();
    let (client, mut connection) = session.connect();

    println!("📼 [{AGENT}] {} -> {} (library {})", SOURCE_FILTER,
             bench.rec.store.as_ref().map(|s| s.path.as_str()).unwrap_or("no file"),
             bench.lib.root.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "none".into()));
    println!("   broker {host}:{port}, max packet {max_packet} B, rigs every {}s, kept {} days", settings.rig_every_s, settings.keep_days);

    let (tx, rx) = mpsc::channel::<Msg>();
    {
        let client = client.clone();
        std::thread::Builder::new()
            .name(format!("{label}:mqtt"))
            .spawn(move || {
                for event in paced(&label, &mut connection) {
                    match event {
                        Event::Incoming(Packet::ConnAck(_)) => {
                            // EVERY ConnAck: rumqttc reconnects without the subscription.
                            let _ = client.try_subscribe(SOURCE_FILTER, QoS::AtMostOnce);
                            let _ = client.try_subscribe(RELAY_TOPIC, QoS::AtLeastOnce);
                            let _ = client.try_subscribe(RECORD_TOPIC, QoS::AtLeastOnce);
                            let _ = client.try_subscribe(FOCUS_FILTER, QoS::AtLeastOnce); // F, retained per unit
                            let _ = client.try_subscribe(KILL_FILTER, QoS::AtLeastOnce); // K, retained per unit
                            let _ = client.try_subscribe(ARM_FILTER, QoS::AtLeastOnce); // Ⓡ, retained per unit
                            let _ = client.try_subscribe(MUTE_TOPIC, QoS::AtLeastOnce); // MUTE / UNMUTE one reading
                            let _ = tx.send(Msg::Connected);
                        }
                        Event::Incoming(Packet::Publish(p)) => {
                            let _ = tx.send(Msg::Publish { topic: p.topic, payload: p.payload.to_vec(), retain: p.retain });
                        }
                        _ => {}
                    }
                }
            })
            .expect("the MQTT thread starts");
    }

    let (mut last_tick, mut last_flush, mut last_status, mut last_beat) = (Instant::now(), 0.0f64, 0.0f64, 0.0f64);
    let mut dropped: u64 = 0;
    loop {
        let mut wait = Duration::from_secs(1).saturating_sub(last_tick.elapsed());
        // a FOCUS scaled by its track's thickness: wake for its next read, not only at the tick
        if let Some(due) = bench.next_due(now()) {
            wait = wait.min(Duration::from_secs_f64((due - now()).max(0.0)));
        }
        match rx.recv_timeout(wait) {
            Ok(Msg::Connected) => {
                bench.rec.restate = true; // a broker that restarted lost the slots: say them all again
                bench.rec.repeats.forget_said();
                last_beat = 0.0;
                println!("   connected; subscribed to {SOURCE_FILTER}");
            }
            Ok(Msg::Publish { topic, payload, retain }) => bench.feed(&topic, &payload, retain, now()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                eprintln!("⚠️  [{AGENT}] the MQTT thread ended");
                std::process::exit(1);
            }
        }
        if last_tick.elapsed() < Duration::from_secs(1) {
            bench.pace(now());
        }
        if last_tick.elapsed() >= Duration::from_secs(1) {
            last_tick = Instant::now();
            let t = now();
            bench.tick(t);
            if t - last_flush >= settings.rig_every_s {
                bench.rec.flush(t);
                last_flush = t;
            }
            // a FOCUS / KILL just changed: say so now, so a page sees it honoured within a second
            if t - last_status >= settings.status_every_s || std::mem::take(&mut bench.say_soon) {
                bench.say_status(t);
                last_status = t;
            }
            if t - last_beat >= (apkaudio_contracts::heartbeat::BEAT_INTERVAL_MS as f64) / 1000.0 {
                if let Some((topic, mut b)) = beat.clone() {
                    b.status = apkaudio_contracts::heartbeat::AgentHeartbeatStatus::Online;
                    b.pid = Some(std::process::id() as i64);
                    if let Ok(stamp) = apkaudio_contracts::time::iso_from_unix_ms((t * 1000.0) as i64).parse() {
                        b.last_beat = stamp;
                    }
                    if let Ok(body) = serde_json::to_vec(&b) {
                        let _ = client.try_publish(topic, QoS::AtLeastOnce, true, body);
                    }
                }
                last_beat = t;
            }
            let _ = std::fs::write(health_file(), format!("{}", t as u64));
        }
        for o in bench.rec.out.drain(..) {
            if client.try_publish(o.topic, QoS::AtMostOnce, o.retain, o.payload).is_err() {
                dropped += 1;
                if dropped.is_power_of_two() {
                    eprintln!("⚠️  [{AGENT}] {dropped} messages dropped: the request queue is full");
                }
            }
        }
    }
}
