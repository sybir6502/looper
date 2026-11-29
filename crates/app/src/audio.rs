//! JACK client: hosts the engine in the audio callback and wires up ports.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use engine::midi::PADS;
use engine::{Controller, Engine, EngineConfig};

use crate::config::Config;

/// Facts about the running audio session that the front-ends display.
pub struct Session {
    pub sample_rate: u32,
    pub buffer_size: u32,
    pub pad_names: [&'static str; PADS],
    pub bpm: f32,
    pub beats_per_bar: u32,
    pub metronome: bool,
    pub xruns: Arc<AtomicU64>,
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
    Session,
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
    let mut out_l = client.register_port("out_l", jack::AudioOut::default())?;
    let mut out_r = client.register_port("out_r", jack::AudioOut::default())?;
    let own_midi = midi_in.name()?;
    let own_out = [out_l.name()?, out_r.name()?];

    let (mut engine, ctl) = Engine::new(EngineConfig {
        sample_rate,
        bpm,
        beats_per_bar: cfg.transport.beats_per_bar,
        midi_map: cfg.midi.to_map()?,
    });
    let pad_names = engine.pad_names();

    let process = jack::contrib::ClosureProcessHandler::new(
        move |_: &jack::Client, ps: &jack::ProcessScope| {
            let midi = midi_in.iter(ps).map(|m| (m.time, m.bytes));
            let l = out_l.as_mut_slice(ps);
            let r = out_r.as_mut_slice(ps);
            assert_no_alloc::assert_no_alloc(|| engine.process(midi, l, r));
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

    let connections = if connect && cfg.jack.auto_connect {
        connect_ports(active.as_client(), cfg, &own_midi, &own_out)
    } else {
        vec!["automatyczne łączenie portów wyłączone".into()]
    };

    let session = Session {
        sample_rate,
        buffer_size,
        pad_names,
        bpm,
        beats_per_bar: cfg.transport.beats_per_bar,
        metronome: cfg.transport.metronome,
        xruns,
        connections,
    };
    Ok((active, ctl, session))
}

fn connect_ports(
    client: &jack::Client,
    cfg: &Config,
    own_midi: &str,
    own_out: &[String; 2],
) -> Vec<String> {
    let matches = |name: &str, pat: &str| name.to_lowercase().contains(&pat.to_lowercase());
    let mut report = Vec::new();

    // Audio outputs.
    let playback: Vec<String> = client
        .ports(
            None,
            Some("audio"),
            jack::PortFlags::IS_INPUT | jack::PortFlags::IS_PHYSICAL,
        )
        .into_iter()
        .filter(|p| cfg.jack.playback.is_empty() || matches(p, &cfg.jack.playback))
        .take(2)
        .collect();
    if playback.is_empty() {
        report
            .push("! brak pasujących portów wyjściowych audio - podłącz ręcznie (qpwgraph)".into());
    }
    for (src, dst) in own_out.iter().zip(playback.iter().cycle()) {
        report.push(connect(client, src, dst));
    }

    // MIDI sources: JACK merges all connections into our single input port, sorted by time.
    let sources: Vec<String> = if cfg.jack.midi_inputs.is_empty() {
        client.ports(
            None,
            Some("midi"),
            jack::PortFlags::IS_OUTPUT | jack::PortFlags::IS_PHYSICAL,
        )
    } else {
        client
            .ports(None, Some("midi"), jack::PortFlags::IS_OUTPUT)
            .into_iter()
            .filter(|p| cfg.jack.midi_inputs.iter().any(|pat| matches(p, pat)))
            .collect()
    };
    if sources.is_empty() {
        report.push("! nie znaleziono źródeł MIDI (LPD8, pedał) - sprawdź podłączenie".into());
    }
    for src in sources {
        report.push(connect(client, &src, own_midi));
    }
    report
}

fn connect(client: &jack::Client, src: &str, dst: &str) -> String {
    match client.connect_ports_by_name(src, dst) {
        Ok(()) | Err(jack::Error::PortAlreadyConnected(..)) => format!("{src} → {dst}"),
        Err(e) => format!("! {src} → {dst}: {e}"),
    }
}
