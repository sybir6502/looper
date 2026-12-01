//! Text console front-end (`--headless`): for testing without a display.

use std::io::BufRead;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use engine::Command;
use engine::looper::{INPUTS, PAD_SOURCE, TRACKS, TrackAction};
use engine::midi::PADS;

use crate::audiofile;
use crate::control::App;
use crate::sessions;

pub fn run(app: &mut App, duration: Option<f64>) {
    print_help(app);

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
    loop {
        app.update(|_| {});
        for line in app.take_log() {
            println!("{line}");
        }
        while let Ok(line) = line_rx.try_recv() {
            if !handle_line(app, line.trim()) {
                return;
            }
        }
        if duration.is_some_and(|d| started.elapsed().as_secs_f64() >= d) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn print_help(app: &App) {
    let pads: Vec<String> = (0..PADS)
        .map(|p| format!("{}={}", p + 1, app.pads.name(p)))
        .collect();
    println!(
        "\nKomendy: play | stop | bpm <n> | metro on|off | pad <1-8> [vel] | help | quit\n\
         Looper:  pedal [1|2] | tap <ś> | undo <ś> | clear <ś>|all | mute <ś> | in <ś> <1|2|pad>\n\
         \x20        sel <ś> | vol <ś> <0-100> | len <ś> <1-8> | bars <n> | calibrate\n\
         Bramka:  gate <1|2> on|off|<próg dB, np. -45>\n\
         Sesje:   save [nazwa] | load <nazwa> | sessions\n\
         Pady:    samples | padfile <n> <plik.wav> | padrec <n> <1|2> | padstop | padreset <n>\n\
         Pady: {}\n",
        pads.join(" ")
    );
}

/// Returns false when the user asked to quit.
fn handle_line(app: &mut App, line: &str) -> bool {
    let mut words = line.split_whitespace();
    let (Some(cmd), arg1, arg2) = (words.next(), words.next(), words.next()) else {
        return true;
    };
    let track = |t: Option<&str>| {
        t.and_then(|t| t.parse::<usize>().ok())
            .filter(|t| (1..=TRACKS).contains(t))
            .map(|t| t - 1)
    };
    let pad = |p: Option<&str>| {
        p.and_then(|p| p.parse::<usize>().ok())
            .filter(|p| (1..=PADS).contains(p))
            .map(|p| p - 1)
    };
    let input = |i: Option<&str>| {
        i.and_then(|i| i.parse::<u8>().ok())
            .filter(|i| (1..=INPUTS as u8).contains(i))
            .map(|i| i - 1)
    };

    let cmds: Vec<Command> = match (cmd, arg1, arg2) {
        ("quit" | "q" | "exit", ..) => return false,
        ("help" | "h" | "?", ..) => {
            print_help(app);
            return true;
        }
        ("play" | "p", ..) => vec![Command::Play],
        ("stop" | "s", ..) => vec![Command::Stop],
        ("bpm", Some(v), _) => match v.parse() {
            Ok(bpm) => vec![Command::SetBpm(bpm)],
            Err(_) => return complain(line),
        },
        ("metro" | "m", Some("on"), _) => vec![Command::SetMetronome(true)],
        ("metro" | "m", Some("off"), _) => vec![Command::SetMetronome(false)],
        ("pad", p, vel) => {
            let vel = vel.map_or(Ok(100), str::parse::<u8>);
            match (pad(p), vel) {
                (Some(pad), Ok(velocity)) => vec![Command::TriggerPad { pad, velocity }],
                _ => return complain(line),
            }
        }
        // Press and release in one go (a tap).
        ("pedal", b, _) => {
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
        ("clear", Some("all"), _) => vec![Command::ClearAll],
        ("sel", t, _) => match track(t) {
            Some(t) => vec![Command::SelectTrack(t)],
            None => return complain(line),
        },
        ("bars", Some(n), _) => match n.parse::<u32>() {
            Ok(n) if n >= 1 => vec![Command::SetLoopBars(n)],
            _ => return complain(line),
        },
        ("gate", i, Some(arg)) => {
            let Some(input) = input(i) else {
                return complain(line);
            };
            let mut settings = app.mirror.gates[input as usize];
            match arg {
                "on" => settings.enabled = true,
                "off" => settings.enabled = false,
                db => match db.parse::<f32>() {
                    Ok(db) => {
                        settings.enabled = true;
                        settings.threshold_db = db;
                    }
                    Err(_) => return complain(line),
                },
            }
            vec![Command::SetGate {
                input: input as usize,
                settings,
            }]
        }
        ("tap" | "undo" | "clear" | "mute" | "in" | "vol" | "len", t, arg) => {
            let Some(t) = track(t) else {
                return complain(line);
            };
            let action = match (cmd, arg) {
                ("tap", _) => TrackAction::Tap,
                ("undo", _) => TrackAction::Undo,
                ("clear", _) => TrackAction::Clear,
                ("mute", _) => TrackAction::ToggleMute,
                ("in", Some("pad")) => TrackAction::SetInput(PAD_SOURCE as u8),
                ("in", i) => match input(i) {
                    Some(i) => TrackAction::SetInput(i),
                    None => return complain(line),
                },
                ("len", Some(n)) => match n.parse::<u32>() {
                    Ok(n) => TrackAction::SetLength(n),
                    Err(_) => return complain(line),
                },
                ("vol", Some(v)) => match v.parse::<f32>() {
                    Ok(v) => TrackAction::SetVolume(v / 100.0),
                    Err(_) => return complain(line),
                },
                _ => return complain(line),
            };
            vec![Command::Track { track: t, action }]
        }
        ("calibrate", ..) => {
            app.calibrate();
            return true;
        }
        ("save", name, _) => {
            let name = name.map_or_else(sessions::default_name, str::to_string);
            app.save_session(&name);
            return true;
        }
        ("load", Some(name), _) => {
            app.load_session(name);
            return true;
        }
        ("sessions", ..) => {
            let list = app.sessions.list();
            println!(
                "sesje w {}: {}",
                app.sessions.dir().display(),
                list.join(", ")
            );
            return true;
        }
        ("samples", ..) => {
            for path in audiofile::list_wavs(&app.samples_dir) {
                println!("  {}", path.display());
            }
            return true;
        }
        ("padfile", p, Some(path)) => match pad(p) {
            Some(p) => {
                app.load_pad_file(p, Path::new(path));
                return true;
            }
            None => return complain(line),
        },
        ("padrec", p, i) => match (pad(p), input(i)) {
            (Some(p), Some(i)) => {
                app.record_pad(p, i);
                return true;
            }
            _ => return complain(line),
        },
        ("padstop", ..) => {
            app.stop_pad_recording();
            return true;
        }
        ("padreset", p, _) => match pad(p) {
            Some(p) => {
                app.reset_pad(p);
                return true;
            }
            None => return complain(line),
        },
        _ => return complain(line),
    };
    for cmd in cmds {
        app.send(cmd);
    }
    true
}

fn complain(line: &str) -> bool {
    println!("? nieznana komenda: {line} (wpisz help)");
    true
}
