# looper

Sampler, sekwencer i looper do grania na żywo - Rust, Linux, PipeWire/JACK.
Perkusja z kontrolera MIDI (AKAI LPD8 MK2), pętle sterowane pedałem MIDI,
nagrywanie basu i wokali, a „po fakcie” autotune, harmonie i dociąganie do siatki.

Status: **prototyp** - transport, metronom, perkusja z padów, odczyt pedału.
Szczegóły: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/HARDWARE.md](docs/HARDWARE.md).

## Uruchomienie

Wymagania: Rust (stable), `libjack-jackd2-dev` (lub `pipewire-jack`), działający PipeWire lub JACK.

```bash
cargo run --release -- --play
```

Opcje: `--config plik.toml`, `--bpm 100`, `--play`, `--no-connect`, `--verbose`.
Konfiguracja: skopiuj `looper.example.toml` jako `looper.toml`.

Komendy w konsoli: `play`, `stop`, `bpm 100`, `metro on|off`, `pad 1 [vel]`, `help`, `quit`.

## Testy

```bash
cargo test
```

Build debug przerywa program, gdy callback audio cokolwiek zaalokuje (`assert_no_alloc`).
