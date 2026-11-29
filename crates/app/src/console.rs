//! Text console front-end (`--headless`): for testing without a display.

use std::io::BufRead;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use engine::looper::{INPUTS, TRACKS, TrackAction};
use engine::{Command, Controller};

use crate::audio::Session;
use crate::events::EventDescriber;

pub fn run(ctl: &mut Controller, session: &Session, duration: Option<f64>, verbose: bool) {
    for line in &session.connections {
        println!("  {line}");
    }
    print_help(&session.pad_names);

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
    let mut describer = EventDescriber::new(session.sample_rate, &session.pad_names);
    let mut last_xruns = 0;
    loop {
        while let Some(ev) = ctl.poll() {
            if let Some(line) = describer.describe(&ev, verbose) {
                println!("{line}");
            }
        }

        let x = session.xruns.load(Ordering::Relaxed);
        if x != last_xruns {
            println!("! xrun (razem {x}) - rozważ większy bufor");
            last_xruns = x;
        }

        while let Ok(line) = line_rx.try_recv() {
            if !handle_line(ctl, line.trim(), &session.pad_names) {
                return;
            }
        }
        if duration.is_some_and(|d| started.elapsed().as_secs_f64() >= d) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn print_help(pad_names: &[&str]) {
    println!(
        "\nKomendy: play | stop | bpm <n> | metro on|off | pad <1-8> [vel] | help | quit\n\
         Looper:  pedal [1|2] | tap <ścieżka> | undo <ś> | clear <ś>|all | mute <ś> | in <ś> <1|2> | sel <ś>\n\
         Pady: {}\n",
        pad_names
            .iter()
            .enumerate()
            .map(|(i, n)| format!("{}={n}", i + 1))
            .collect::<Vec<_>>()
            .join(" ")
    );
}

/// Returns false when the user asked to quit.
fn handle_line(ctl: &mut Controller, line: &str, pad_names: &[&str]) -> bool {
    let mut words = line.split_whitespace();
    let cmds: Vec<Command> = match (words.next(), words.next(), words.next()) {
        (None, ..) => return true,
        (Some("quit" | "q" | "exit"), ..) => return false,
        (Some("help" | "h" | "?"), ..) => {
            print_help(pad_names);
            return true;
        }
        (Some("play" | "p"), ..) => vec![Command::Play],
        (Some("stop" | "s"), ..) => vec![Command::Stop],
        (Some("bpm"), Some(v), _) => match v.parse() {
            Ok(bpm) => vec![Command::SetBpm(bpm)],
            Err(_) => return complain(line),
        },
        (Some("metro" | "m"), Some("on"), _) => vec![Command::SetMetronome(true)],
        (Some("metro" | "m"), Some("off"), _) => vec![Command::SetMetronome(false)],
        (Some("pad"), Some(p), vel) => {
            let pad = p
                .parse::<usize>()
                .ok()
                .filter(|p| (1..=pad_names.len()).contains(p));
            let vel = vel.map_or(Ok(100), str::parse::<u8>);
            match (pad, vel) {
                (Some(pad), Ok(velocity)) => vec![Command::TriggerPad {
                    pad: pad - 1,
                    velocity,
                }],
                _ => return complain(line),
            }
        }
        // Press and release in one go (a tap).
        (Some("pedal"), b, _) => {
            let button = match b.map(str::parse::<usize>) {
                None => 0,
                Some(Ok(b @ 1..=2)) => b - 1,
                _ => return complain(line),
            };
            vec![
                Command::Pedal {
                    button,
                    pressed: true,
                },
                Command::Pedal {
                    button,
                    pressed: false,
                },
            ]
        }
        (Some("clear"), Some("all"), _) => vec![Command::ClearAll],
        (Some(cmd @ ("tap" | "undo" | "clear" | "mute" | "sel" | "in")), Some(t), arg) => {
            let Some(track) = t.parse::<usize>().ok().filter(|t| (1..=TRACKS).contains(t)) else {
                return complain(line);
            };
            let track = track - 1;
            let action = match (cmd, arg.map(str::parse::<u8>)) {
                ("sel", _) => return send(ctl, vec![Command::SelectTrack(track)]),
                ("tap", _) => TrackAction::Tap,
                ("undo", _) => TrackAction::Undo,
                ("clear", _) => TrackAction::Clear,
                ("mute", _) => TrackAction::ToggleMute,
                ("in", Some(Ok(i))) if (1..=INPUTS as u8).contains(&i) => {
                    TrackAction::SetInput(i - 1)
                }
                _ => return complain(line),
            };
            vec![Command::Track { track, action }]
        }
        _ => return complain(line),
    };
    send(ctl, cmds)
}

fn send(ctl: &mut Controller, cmds: Vec<Command>) -> bool {
    for cmd in cmds {
        if ctl.send(cmd).is_err() {
            println!("! kolejka poleceń pełna");
        }
    }
    true
}

fn complain(line: &str) -> bool {
    println!("? nieznana komenda: {line} (wpisz help)");
    true
}
