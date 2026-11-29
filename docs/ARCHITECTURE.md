# Architektura

Sampler, sekwencer i looper do grania na żywo, z wybranymi funkcjami studyjnymi.
Tylko Linux (PipeWire przez API JACK), Rust. Gotowe biblioteki DSP zamiast własnych.

## Założenia

- **Na żywo najpierw.** Sterowanie z kontrolera MIDI i pedału, minimum patrzenia w ekran.
- **Studio „po fakcie”.** Autotune, harmonie i dociąganie do siatki przetwarzają już
  nagrane pętle w tle; wynik podmienia pętlę na najbliższej jej granicy.
- **Pierwsza pętla wyznacza tempo.** Kolejne nagrania są kwantowane do taktu.
- **Każdy głos nagrywany osobno** (bas, wokal, chórki) na kolejne ścieżki (auto-advance).

## Dwa światy

```
┌────────────── UI (egui) / konsola ─────────┐
└───────┬──────────────────────▲─────────────┘
        │ Command              │ Event
┌───────▼──────────────────────┴─────────────┐
│ Model projektu, undo, workery analizy      │
└───────┬────────────────────────────────────┘
        │ kolejki lock-free (rtrb), gotowe dane
┌───────▼──────── Silnik (wątek JACK) ───────┐
│ Transport → Metronom, Sekwencer, Perkusja  │
│ Looper / nagrywanie → FX → Mixer           │
└────────────────────────────────────────────┘
```

**Wątek audio** (`Engine::process`) jest właścicielem swojego stanu. Nie alokuje, nie
blokuje, nie robi I/O. W buildzie debug `assert_no_alloc` przerywa program przy każdej
alokacji w callbacku. Wszystko, co wymaga pamięci, jest przygotowywane poza nim
i przekazywane gotowe; stare dane wracają do zwolnienia poza wątkiem audio.

**MIDI z kontrolerów nie przechodzi przez UI**: JACK MIDI → `MidiMap` → akcja, w tym
samym callbacku, z dokładnością do próbki (blok jest dzielony w miejscach zdarzeń).

## Crate'y

| Crate | Rola | Stan |
|---|---|---|
| `crates/engine` (`looper-engine`) | silnik czasu rzeczywistego, bez zależności od JACK | transport, metronom, perkusja, mapowanie MIDI |
| `crates/app` (`looper`) | klient JACK, konfiguracja, GUI (egui) i konsola `--headless` | działa |
| `midi-map`, `fx`, `analysis`, `model` | wydzielane, gdy urosną | planowane |

## Protokół

- `Command` (→ silnik): `Play`, `Stop`, `SetBpm`, `SetMetronome`, `SetParam`, `TriggerPad`,
  `Pedal` (wirtualny pedał z GUI - silnik traktuje go jak sprzętowy);
  później akcje ścieżek, `ReplaceLoop { at: NextLoopBoundary }`, podmiana kitu i mapy MIDI.
- `Event` (silnik →): `Beat`, `Pad`, `Pedal { clock }`, `Param`, `Bpm`, `Playing`,
  `UnmappedMidi`; później stany ścieżek, `TempoDetected`, `LoopRecorded` (przekazanie bufora).
- `clock` to licznik próbek silnika, niezależny od transportu - służy do mierzenia gestów
  pedału i momentu zamknięcia pierwszej pętli.

## Looper (planowany)

Stany ścieżki: `Empty → Recording → Playing ⇄ Overdubbing`, `Muted`, undo warstw, clear.

- Akcje są *oczekujące* i wykonywane na granicy taktu/pętli (poza zamknięciem pierwszej pętli).
- Pierwsza pętla: długość L z dokładnością do próbki; liczba taktów zgadywana tak, by tempo
  wypadło w 70-150 BPM (4/4, preferowane 1/2/4/8 taktów), z korektą ×2/÷2.
- Nagrywanie wsteczne: wejście stale trafia do bufora pierścieniowego, więc spóźnione
  wciśnięcie i przedtakt nie gubią materiału.
- Bufory nagrań alokowane z góry (pula); overdub jako osobne warstwy (darmowe undo).
- Kompensacja opóźnienia z kalibracji pętlą zwrotną; przenikanie 2-5 ms na granicach pętli.

## Funkcje studyjne (planowane)

`LoopRecorded` → worker: detekcja wysokości (`pitch-detection`) → korekta / harmonia /
warp (Signalsmith Stretch lub Rubber Band) → `ReplaceLoop` na granicy pętli.
Efekty: najpierw proste wbudowane, potem hosting LV2 (m.in. x42-autotune na żywo).

## Etapy

1. ✅ Klient JACK, transport, metronom.
2. ✅ Perkusja z LPD8: velocity, choke group hi-hatu, dokładność co do próbki. Odczyt pedału.
3. Sekwencer: nagrywanie z padów do patternu, kwantyzacja, swing.
4. Looper audio: wejścia, pierwsza pętla = tempo, overdub, auto-advance, kompensacja opóźnienia.
5. UI live (egui) - ✅ wersja wstępna: wirtualne pady i pedał (dotyk, klawiatura), transport,
   głośności, log MIDI. Do zrobienia: widok ścieżek loopera, MIDI learn.
6. Zapis/odczyt projektu i scen.
7. Efekty, potem LV2.
8. Autotune, harmonie, warp „po fakcie”.
