//! Looper prototype: JACK client hosting the engine, with a small console for control
//! until the egui interface exists.

mod config;

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::Parser;
use config::Config;
use engine::midi::PEDAL_BUTTONS;
use engine::{Command, Controller, Engine, EngineConfig, Event};

// In debug builds any allocation inside the audio callback aborts the program,
// so real-time violations are caught immediately during development.
#[cfg(debug_assertions)]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

#[derive(Parser)]
#[command(about = "Sampler / sequencer / looper (prototype)")]
struct Args {
    /// Config file (default: ./looper.toml if present).
    #[arg(short, long)]
    config: Option<PathBuf>,
    /// Override tempo from config.
    #[arg(long)]
    bpm: Option<f32>,
    /// Start the transport immediately.
    #[arg(long)]
    play: bool,
    /// Do not connect any ports automatically.
    #[arg(long)]
    no_connect: bool,
    /// Quit after this many seconds (for tests).
    #[arg(long)]
    duration: Option<f64>,
    /// Print every beat.
    #[arg(short, long)]
    verbose: bool,
}

struct Notifications {
    xruns: Arc<AtomicU64>,
}

impl jack::NotificationHandler for Notifications {
    fn xrun(&mut self, _: &jack::Client) -> jack::Control {
        self.xruns.fetch_add(1, Ordering::Relaxed);
        jack::Control::Continue
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    let cfg = Config::load(args.config.as_deref())?;

    let (client, _status) =
        jack::Client::new(&cfg.jack.client_name, jack::ClientOptions::NO_START_SERVER)
            .context(
                "nie można połączyć się z serwerem JACK/PipeWire.\n\
                 Najczęściej program ładuje libjack z jackd2 zamiast z PipeWire. Spróbuj:\n  \
                 pw-jack looper ...        (pakiet pipewire-jack)\n\
                 albo na stałe (Debian/Ubuntu):\n  \
                 sudo cp /usr/share/doc/pipewire/examples/ld.so.conf.d/pipewire-jack-*.conf /etc/ld.so.conf.d/ && sudo ldconfig\n\
                 Szczegóły: docs/HARDWARE.md, sekcja Linux",
            )?;
    let sample_rate = client.sample_rate();
    println!(
        "JACK: {} Hz, bufor {} próbek ({:.2} ms)",
        sample_rate,
        client.buffer_size(),
        client.buffer_size() as f64 * 1000.0 / sample_rate as f64
    );

    let midi_in = client.register_port("midi_in", jack::MidiIn::default())?;
    let mut out_l = client.register_port("out_l", jack::AudioOut::default())?;
    let mut out_r = client.register_port("out_r", jack::AudioOut::default())?;
    let own_midi = midi_in.name()?;
    let own_out = [out_l.name()?, out_r.name()?];

    let (mut engine, mut ctl) = Engine::new(EngineConfig {
        sample_rate,
        bpm: args.bpm.unwrap_or(cfg.transport.bpm),
        beats_per_bar: cfg.transport.beats_per_bar,
        midi_map: cfg.midi.to_map()?,
    });
    let pad_names = engine.pad_names();
    let _ = ctl.send(Command::SetMetronome(cfg.transport.metronome));
    if args.play {
        let _ = ctl.send(Command::Play);
    }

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

    if cfg.jack.auto_connect && !args.no_connect {
        connect_ports(active.as_client(), &cfg, &own_midi, &own_out);
    }

    print_help(&pad_names);
    run_console(&mut ctl, &args, sample_rate, &pad_names, &xruns);

    active.deactivate().context("JACK deactivate failed")?;
    Ok(())
}

fn connect_ports(client: &jack::Client, cfg: &Config, own_midi: &str, own_out: &[String; 2]) {
    let matches = |name: &str, pat: &str| name.to_lowercase().contains(&pat.to_lowercase());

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
        println!("! brak pasujących portów wyjściowych audio - podłącz ręcznie (qpwgraph)");
    }
    for (src, dst) in own_out.iter().zip(playback.iter().cycle()) {
        report_connect(client, src, dst);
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
        println!("! nie znaleziono źródeł MIDI (LPD8, pedał) - sprawdź podłączenie");
    }
    for src in sources {
        report_connect(client, &src, own_midi);
    }
}

fn report_connect(client: &jack::Client, src: &str, dst: &str) {
    match client.connect_ports_by_name(src, dst) {
        Ok(()) | Err(jack::Error::PortAlreadyConnected(..)) => println!("  {src} -> {dst}"),
        Err(e) => println!("! {src} -> {dst}: {e}"),
    }
}

fn print_help(pad_names: &[&str]) {
    println!(
        "\nKomendy: play | stop | bpm <n> | metro on|off | pad <1-8> [vel] | help | quit\n\
         Pady: {}\n",
        pad_names
            .iter()
            .enumerate()
            .map(|(i, n)| format!("{}={n}", i + 1))
            .collect::<Vec<_>>()
            .join(" ")
    );
}

fn run_console(
    ctl: &mut Controller,
    args: &Args,
    sample_rate: u32,
    pad_names: &[&str],
    xruns: &AtomicU64,
) {
    // Stdin is read on its own thread so the loop below can keep draining engine events.
    let (line_tx, line_rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if line_tx.send(line).is_err() {
                break;
            }
        }
    });

    let started = Instant::now();
    let mut pedal_down_at: [Option<u64>; PEDAL_BUTTONS] = [None; PEDAL_BUTTONS];
    let mut last_xruns = 0;
    loop {
        while let Some(ev) = ctl.poll() {
            match ev {
                Event::Beat(b) if args.verbose || b.beat == 0 => {
                    println!("  takt {} ♩{}", b.bar + 1, b.beat + 1)
                }
                Event::Beat(_) => {}
                Event::Pad { pad, velocity } => {
                    println!("pad {} ({}) vel {velocity}", pad + 1, pad_names[pad])
                }
                Event::Pedal {
                    button,
                    pressed: true,
                    clock,
                } => {
                    pedal_down_at[button] = Some(clock);
                    println!("pedał {} ▼", button + 1);
                }
                Event::Pedal {
                    button,
                    pressed: false,
                    clock,
                } => {
                    let held = pedal_down_at[button]
                        .take()
                        .map(|t| (clock - t) as f64 * 1000.0 / sample_rate as f64);
                    match held {
                        Some(ms) => println!("pedał {} ▲ (trzymany {ms:.0} ms)", button + 1),
                        None => println!("pedał {} ▲", button + 1),
                    }
                }
                Event::Param(p, v) => println!("{p:?} = {:.0}%", v * 100.0),
                Event::Bpm(bpm) => println!("tempo {bpm:.1} BPM"),
                Event::Playing(on) => println!("{}", if on { "▶ start" } else { "■ stop" }),
                Event::UnmappedMidi { bytes, len } => {
                    let b = &bytes[..len as usize];
                    let ch = b.first().map(|s| (s & 0x0F) + 1).unwrap_or(0);
                    println!("MIDI (nieprzypisane) kanał {ch}: {b:02X?}");
                }
            }
        }

        let x = xruns.load(Ordering::Relaxed);
        if x != last_xruns {
            println!("! xrun (razem {x}) - rozważ większy bufor");
            last_xruns = x;
        }

        while let Ok(line) = line_rx.try_recv() {
            if !handle_line(ctl, line.trim(), pad_names) {
                return;
            }
        }
        if args
            .duration
            .is_some_and(|d| started.elapsed().as_secs_f64() >= d)
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Returns false when the user asked to quit.
fn handle_line(ctl: &mut Controller, line: &str, pad_names: &[&str]) -> bool {
    let mut words = line.split_whitespace();
    let cmd = match (words.next(), words.next(), words.next()) {
        (None, ..) => return true,
        (Some("quit" | "q" | "exit"), ..) => return false,
        (Some("help" | "h" | "?"), ..) => {
            print_help(pad_names);
            return true;
        }
        (Some("play" | "p"), ..) => Command::Play,
        (Some("stop" | "s"), ..) => Command::Stop,
        (Some("bpm"), Some(v), _) => match v.parse() {
            Ok(bpm) => Command::SetBpm(bpm),
            Err(_) => return complain(line),
        },
        (Some("metro" | "m"), Some("on"), _) => Command::SetMetronome(true),
        (Some("metro" | "m"), Some("off"), _) => Command::SetMetronome(false),
        (Some("pad"), Some(p), vel) => {
            let pad = p
                .parse::<usize>()
                .ok()
                .filter(|p| (1..=pad_names.len()).contains(p));
            let vel = vel.map_or(Ok(100), str::parse::<u8>);
            match (pad, vel) {
                (Some(pad), Ok(velocity)) => Command::TriggerPad {
                    pad: pad - 1,
                    velocity,
                },
                _ => return complain(line),
            }
        }
        _ => return complain(line),
    };
    if ctl.send(cmd).is_err() {
        println!("! kolejka poleceń pełna");
    }
    let _ = std::io::stdout().flush();
    true
}

fn complain(line: &str) -> bool {
    println!("? nieznana komenda: {line} (wpisz help)");
    true
}
