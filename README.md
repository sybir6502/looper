# looper

Sampler, sekwencer i looper do grania na żywo - Rust, Linux, PipeWire/JACK.
Perkusja z kontrolera MIDI (AKAI LPD8 MK2), pętle sterowane pedałem MIDI,
nagrywanie basu i wokali, a „po fakcie” autotune, harmonie i dociąganie do siatki.

Status: **prototyp** - transport, metronom, perkusja z padów (LPD8, ekran dotykowy, klawiatura),
odczyt pedału, GUI.
Szczegóły: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/HARDWARE.md](docs/HARDWARE.md).

## Uruchomienie

Wymagania: Rust (stable), nagłówki JACK i `pipewire-jack` - pakiety dla dystrybucji i rozwiązywanie problemów w [docs/HARDWARE.md](docs/HARDWARE.md#linux).

```bash
cargo run --release -- --play
```

Opcje: `--config plik.toml`, `--bpm 100`, `--play`, `--no-connect`, `--headless`, `--verbose`.
Konfiguracja: skopiuj `looper.example.toml` jako `looper.toml`.

### GUI (domyślnie)

Działa też jako wirtualny kontroler na ekranie dotykowym: pady w układzie LPD8
(wielodotyk; góra pada = głośniej, dół = ciszej), wirtualny pedał, tempo, głośności, log MIDI.

| Klawisz | Działanie |
|---|---|
| `A S D F` | pady 1-4 (`Shift` = pełna siła) |
| `Q W E R` | pady 5-8 |
| `Spacja` | start / stop |
| `M` | metronom |
| `+` / `-` | tempo ±1 BPM |
| `Enter` | pedał 1 (przytrzymanie działa) |

Pady i pedał z GUI mają kilka ms większe opóźnienie niż MIDI - do testów wystarczy,
do grania lepszy jest LPD8.

### Konsola (`--headless`)

Komendy: `play`, `stop`, `bpm 100`, `metro on|off`, `pad 1 [vel]`, `pedal`, `help`, `quit`.

## Testy

```bash
cargo test
```

Build debug przerywa program, gdy callback audio cokolwiek zaalokuje (`assert_no_alloc`).
