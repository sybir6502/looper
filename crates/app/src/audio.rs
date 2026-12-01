//! JACK client: hosts the engine in the audio callback and wires up ports.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use engine::looper::INPUTS;
use engine::midi::PADS;
use engine::{Command, Controller, Engine, EngineConfig};

use crate::config::Config;

/// Facts about the running audio session that the front-ends display.
pub struct AudioInfo {
    pub sample_rate: u32,
    pub buffer_size: u32,
    pub pad_names: [&'static str; PADS],
    pub bpm: f32,
    pub beats_per_bar: u32,
    pub metronome: bool,
    pub xruns: Arc<AtomicU64>,
    /// Round-trip latency compensated when recording, in samples.
    pub latency: u32,
    /// Human-readable results of automatic port connection.
    pub connections: Vec<String>,
}

pub struct Notifications {
    xruns: Arc<AtomicU64>,
}

impl jack::NotificationHandler for Notifications {
    fn xrun(&mut self, _: &jack::Client) -> jack::Control {
        self.xruns.fetch_add(1, Ordering::Relaxed);
        jack::Control::Continue
    }
}

/// Starts the JACK client. Audio runs until the returned client is dropped.
pub fn start(
    cfg: &Config,
    bpm: f32,
    connect: bool,
) -> Result<(
    jack::AsyncClient<Notifications, impl jack::ProcessHandler>,
    Controller,
    AudioInfo,
)> {
    let (client, _status) =
        jack::Client::new(&cfg.jack.client_name, jack::ClientOptions::NO_START_SERVER).context(
            "nie można połączyć się z serwerem JACK/PipeWire.\n\
             Najczęściej program ładuje libjack z jackd2 zamiast z PipeWire. Spróbuj:\n  \
             pw-jack looper ...        (pakiet pipewire-jack)\n\
             albo na stałe (Debian/Ubuntu):\n  \
             sudo cp /usr/share/doc/pipewire/examples/ld.so.conf.d/pipewire-jack-*.conf /etc/ld.so.conf.d/ && sudo ldconfig\n\
             Szczegóły: docs/HARDWARE.md, sekcja Linux",
        )?;
    let sample_rate = client.sample_rate();
    let buffer_size = client.buffer_size();

    let midi_in = client.register_port("midi_in", jack::MidiIn::default())?;
    let in_1 = client.register_port("in_1", jack::AudioIn::default())?;
    let in_2 = client.register_port("in_2", jack::AudioIn::default())?;
    let own_in = [in_1.name()?, in_2.name()?];
    let mut out_l = client.register_port("out_l", jack::AudioOut::default())?;
    let mut out_r = client.register_port("out_r", jack::AudioOut::default())?;
    let own_midi = midi_in.name()?;
    let own_out = [out_l.name()?, out_r.name()?];

    let (mut engine, mut ctl) = Engine::new(EngineConfig {
        sample_rate,
        bpm,
        beats_per_bar: cfg.transport.beats_per_bar,
        midi_map: cfg.midi.to_map()?,
        looper: cfg.looper.to_engine(),
    });
    let pad_names = engine.pad_names();

    let process = jack::contrib::ClosureProcessHandler::new(
        move |_: &jack::Client, ps: &jack::ProcessScope| {
            let midi = midi_in.iter(ps).map(|m| (m.time, m.bytes));
            let inputs = [in_1.as_slice(ps), in_2.as_slice(ps)];
            let l = out_l.as_mut_slice(ps);
            let r = out_r.as_mut_slice(ps);
            assert_no_alloc::assert_no_alloc(|| engine.process(midi, inputs, l, r));
            jack::Control::Continue
        },
    );
    let xruns = Arc::new(AtomicU64::new(0));
    let active = client.activate_async(
        Notifications {
            xruns: xruns.clone(),
        },
        process,
    )?;

    let own = OwnPorts {
        midi: own_midi,
        inputs: own_in,
        outputs: own_out,
    };
    let mut connections = Vec::new();
    let mut hardware = (None, None);
    if connect && cfg.jack.auto_connect {
        hardware = connect_ports(active.as_client(), cfg, &own, &mut connections);
    } else {
        connections.push("automatyczne łączenie portów wyłączone".into());
    }

    let ms = |l: u32| l as f64 * 1000.0 / sample_rate as f64;
    let saved = crate::config::saved_latency(sample_rate, buffer_size);
    let latency = match (cfg.looper.latency_samples, saved) {
        (Some(l), _) => {
            connections.push(format!(
                "opóźnienie nagrywania: {l} próbek (z konfiguracji)"
            ));
            l
        }
        (None, Some(l)) => {
            connections.push(format!(
                "opóźnienie nagrywania: {l} próbek ({:.1} ms, z kalibracji)",
                ms(l)
            ));
            l
        }
        (None, None) => {
            let l = round_trip_latency(active.as_client(), &hardware);
            connections.push(format!(
                "opóźnienie nagrywania: {l} próbek ({:.1} ms, wg JACK - zalecana kalibracja)",
                ms(l)
            ));
            l
        }
    };
    let _ = ctl.send(Command::SetLatency(latency));

    let session = AudioInfo {
        sample_rate,
        buffer_size,
        pad_names,
        bpm,
        beats_per_bar: cfg.transport.beats_per_bar,
        metronome: cfg.transport.metronome,
        xruns,
        latency,
        connections,
    };
    Ok((active, ctl, session))
}

struct OwnPorts {
    midi: String,
    inputs: [String; INPUTS],
    outputs: [String; 2],
}

/// Connects hardware ports to ours. Returns the first hardware capture and playback port
/// used, for latency measurement.
fn connect_ports(
    client: &jack::Client,
    cfg: &Config,
    own: &OwnPorts,
    report: &mut Vec<String>,
) -> (Option<String>, Option<String>) {
    let physical = |kind: &str, flag: jack::PortFlags| {
        client.ports(None, Some(kind), flag | jack::PortFlags::IS_PHYSICAL)
    };

    // Audio outputs.
    let playback = choose(
        physical("audio", jack::PortFlags::IS_INPUT),
        None,
        std::slice::from_ref(&cfg.jack.playback),
        "jack.playback",
        report,
    );
    if playback.is_empty() {
        report.push("! brak wyjść audio - podłącz ręcznie (qpwgraph)".into());
    }
    for (src, dst) in own.outputs.iter().zip(playback.iter().take(2).cycle()) {
        report.push(connect(client, src, dst));
    }

    // Audio inputs: IN 1 -> in_1, IN 2 -> in_2.
    let capture = choose(
        physical("audio", jack::PortFlags::IS_OUTPUT),
        None,
        std::slice::from_ref(&cfg.jack.capture),
        "jack.capture",
        report,
    );
    if capture.is_empty() {
        report.push("! brak wejść audio - nagrywanie nie usłyszy instrumentów".into());
    }
    for (src, dst) in capture.iter().zip(own.inputs.iter()) {
        report.push(connect(client, src, dst));
    }

    // MIDI sources: JACK merges all connections into our single input port, sorted by time.
    // Patterns may also name software ports; without them, hardware ports are used.
    let sources = choose(
        physical("midi", jack::PortFlags::IS_OUTPUT),
        Some(client.ports(None, Some("midi"), jack::PortFlags::IS_OUTPUT)),
        &cfg.jack.midi_inputs,
        "jack.midi_inputs",
        report,
    );
    if sources.is_empty() {
        report.push("! nie znaleziono źródeł MIDI (LPD8, pedał) - sprawdź podłączenie".into());
    }
    for src in &sources {
        report.push(connect(client, src, &own.midi));
    }
    (capture.into_iter().next(), playback.into_iter().next())
}

/// Picks ports by name fragments (case-insensitive) from `candidates` (default:
/// `defaults`). Empty patterns mean "the defaults". If patterns match nothing, the defaults
/// are used anyway and the log lists what exists, so a wrong name never leaves the
/// program silent.
fn choose(
    defaults: Vec<String>,
    candidates: Option<Vec<String>>,
    patterns: &[String],
    setting: &str,
    report: &mut Vec<String>,
) -> Vec<String> {
    let patterns: Vec<String> = patterns
        .iter()
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    if patterns.is_empty() {
        return defaults;
    }
    let candidates = candidates.unwrap_or_else(|| defaults.clone());
    let chosen: Vec<String> = candidates
        .iter()
        .filter(|name| {
            let name = name.to_lowercase();
            patterns.iter().any(|p| name.contains(p))
        })
        .cloned()
        .collect();
    if chosen.is_empty() {
        report.push(format!(
            "! {setting}: żaden port nie pasuje do {patterns:?} - używam domyślnych. Dostępne: {}",
            if candidates.is_empty() {
                "(brak)".to_string()
            } else {
                candidates.join(", ")
            }
        ));
        return defaults;
    }
    chosen
}

/// Hardware capture latency + playback latency as reported by JACK. A loopback
/// calibration (planned) will measure it exactly; the USB part is usually underreported.
fn round_trip_latency(client: &jack::Client, hardware: &(Option<String>, Option<String>)) -> u32 {
    let latency = |name: &Option<String>, kind: jack::LatencyType| {
        name.as_deref()
            .and_then(|n| client.port_by_name(n))
            .and_then(|p| p.get_latency_range(kind).ok())
            .map_or(0, |(_, max)| max)
    };
    latency(&hardware.0, jack::LatencyType::Capture)
        + latency(&hardware.1, jack::LatencyType::Playback)
}

fn connect(client: &jack::Client, src: &str, dst: &str) -> String {
    match client.connect_ports_by_name(src, dst) {
        Ok(()) | Err(jack::Error::PortAlreadyConnected(..)) => format!("{src} → {dst}"),
        Err(e) => format!("! {src} → {dst}: {e}"),
    }
}
