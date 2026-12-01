//! Looper prototype: JACK client hosting the engine, with a touch-friendly GUI
//! (default) or a text console (`--headless`).

mod audio;
mod audiofile;
mod config;
mod console;
mod control;
mod events;
mod gui;
mod pads;
mod sessions;
mod state;

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use config::Config;
use engine::Command;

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
    /// Text console instead of the GUI.
    #[arg(long)]
    headless: bool,
    /// Open a saved session at start: a name from the sessions directory or a path.
    #[arg(short, long)]
    session: Option<String>,
    /// Quit after this many seconds (headless only; for tests).
    #[arg(long)]
    duration: Option<f64>,
    /// Log every beat, not only bar starts.
    #[arg(short, long)]
    verbose: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let cfg = Config::load(args.config.as_deref())?;

    let bpm = args.bpm.unwrap_or(cfg.transport.bpm);
    let (client, mut ctl, session) = audio::start(&cfg, bpm, !args.no_connect)?;
    println!(
        "JACK: {} Hz, bufor {} próbek ({:.2} ms)",
        session.sample_rate,
        session.buffer_size,
        session.buffer_size as f64 * 1000.0 / session.sample_rate as f64
    );

    let _ = ctl.send(Command::SetMetronome(cfg.transport.metronome));
    if args.play {
        let _ = ctl.send(Command::Play);
    }

    for (input, (&enabled, &threshold_db)) in cfg
        .gate
        .enabled
        .iter()
        .zip(&cfg.gate.threshold_db)
        .enumerate()
    {
        let settings = engine::gate::GateSettings {
            enabled,
            threshold_db,
        };
        let _ = ctl.send(Command::SetGate { input, settings });
    }

    let mut app = control::App::new(ctl, session, &cfg, args.verbose);
    if let Some(name) = &args.session {
        app.load_session(name);
    }
    if args.headless {
        console::run(&mut app, args.duration);
    } else {
        gui::run(app)?;
    }

    // Dropping the client stops audio and closes the JACK connection.
    drop(client);
    Ok(())
}
