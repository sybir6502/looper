# looper

Sampler, sekwencer i looper do grania na żywo - Rust, Linux, PipeWire/JACK.
Perkusja z kontrolera MIDI (AKAI LPD8 MK2), pętle sterowane pedałem MIDI,
nagrywanie basu i wokali, a „po fakcie” autotune, harmonie i dociąganie do siatki.

Status: **prototyp** - looper (8 ścieżek, pierwsza pętla wyznacza tempo, overdub, undo,
głośność ścieżek), perkusja i sample z padów (LPD8, ekran dotykowy, klawiatura; pliki WAV
lub nagrania z wejścia), sesje, kalibracja opóźnienia, pedał MIDI, metronom, GUI.
Szczegóły: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/HARDWARE.md](docs/HARDWARE.md).

## Uruchomienie

Wymagania: Rust (stable), nagłówki JACK i `pipewire-jack` - pakiety dla dystrybucji i rozwiązywanie problemów w [docs/HARDWARE.md](docs/HARDWARE.md#linux).

```bash
cargo run --release -- --play
```

Opcje: `--config plik.toml`, `--session nazwa`, `--bpm 100`, `--play`, `--no-connect`,
`--headless`, `--verbose`.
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
| `Enter` | pedał 1: nagraj / dogrywaj (przytrzymanie = cofnij, długie = wyczyść) |
| `N` | pedał 2: następna ścieżka (przytrzymanie = start/stop) |
| `1`-`8` | wybór ścieżki |
| `Backspace` / `Delete` | cofnij warstwę / wyczyść wybraną ścieżkę |

### Looper w skrócie

1. Wybierz źródło ścieżki przyciskiem w rogu kafelka: `IN1` (np. bas), `IN2` (mikrofon)
   albo `PAD` - perkusja i sample grane na padach (LPD8, ekran, klawiatura).
2. Pedał 1 (lub `Enter`): start nagrywania, pedał 1 ponownie: koniec - ta pętla wyznacza
   tempo i rusza metronom. Zaznaczenie przechodzi na następną pustą ścieżkę.
3. Pedał 1 na kolejnej ścieżce: nagranie zaczyna się od najbliższego taktu i trwa jedną pętlę.
4. Pedał 1 na grającej ścieżce: dogrywka (overdub) do następnego wciśnięcia.

Bez prawdziwego wejścia możesz nagrać np. metronom lub pady, jeśli podłączysz wyjście
programu do jego wejścia w qpwgraph. Słyszenie siebie podczas nagrywania zapewnia gałka
Direct Monitor w UMC202HD.

### Kalibracja, sample, sesje

- **Kalibracja opóźnienia** (raz, potem po zmianie bufora): kabel z wyjścia OUT L do wejścia,
  „Kalibracja opóźnienia…” → Start. Dzięki niej nagrania trafiają w rytm.
- **Sample pod padami**: „Edytuj pady…”, dotknij pada - okno pozwala nagrać dźwięk z IN1/IN2
  (startuje sam, gdy zagrasz), wybrać plik WAV z katalogu sampli albo wrócić do dźwięku
  wbudowanego. Katalog sampli: `~/.local/share/looper/samples` (lub `[paths]` w `looper.toml`).
- **Sesje**: przyciski „Zapisz sesję…” / „Otwórz sesję…” w prawym panelu (Ctrl+S / Ctrl+O),
  przy starcie `--session <nazwa lub ścieżka>`. Sesja zawiera pętle z warstwami, długości
  ścieżek, sample padów, głośności, bramki i tempo; po wczytaniu naciśnij Start. Sesję spoza
  katalogu sesji otworzysz, podając pełną ścieżkę do jej katalogu.
- **Bramka szumów** (panel „Wejścia”): „bramka” + próg w dB dla IN1/IN2. Poniżej progu wejście
  jest wyciszane w nagraniach - biała kreska na wskaźniku pokazuje próg, „(bramka)” znaczy,
  że bramka jest teraz zamknięta. Ustaw próg nad szumem otoczenia, a pod cichym śpiewem.
- **Długość ścieżki**: przycisk „2t”/„4t”… obok `IN1` na pustej ścieżce - wielokrotność pętli
  bazowej (×1, 2, 3, 4, 6, 8), np. 8-taktowa partia wokalu nad 2-taktowym bitem.
  `÷2` / `×2` przy opisie pętli na górnym pasku poprawia zgadniętą liczbę taktów (i tempo).

Pady i pedał z GUI mają kilka ms większe opóźnienie niż MIDI - do testów wystarczy,
do grania lepszy jest LPD8.

### Konsola (`--headless`)

Komendy: `play`, `stop`, `bpm 100`, `metro on|off`, `pad 1 [vel]`, `pedal [1|2]`,
`tap <ś>`, `undo <ś>`, `clear <ś>|all`, `mute <ś>`, `in <ś> <1|2>`, `sel <ś>`, `vol <ś> <0-100>`,
`len <ś> <1-8>`, `bars <n>`, `gate <1|2> on|off|<dB>`, `calibrate`, `save [nazwa]`, `load <nazwa>`, `sessions`, `samples`, `padfile <n> <plik>`,
`padrec <n> <1|2>`, `padstop`, `padreset <n>`, `help`, `quit`.

## Testy

```bash
cargo test
```

Build debug przerywa program, gdy callback audio cokolwiek zaalokuje (`assert_no_alloc`).
