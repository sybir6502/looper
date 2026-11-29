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
| `crates/engine` (`looper-engine`) | silnik czasu rzeczywistego, bez zależności od JACK | transport, metronom, perkusja, looper, mapowanie MIDI |
| `crates/app` (`looper`) | klient JACK, konfiguracja, GUI (egui) i konsola `--headless` | działa |
| `midi-map`, `fx`, `analysis`, `model` | wydzielane, gdy urosną | planowane |

## Protokół

- `Command` (→ silnik): `Play`, `Stop`, `SetBpm`, `SetMetronome`, `SetParam`, `TriggerPad`,
  `Pedal` (wirtualny pedał z GUI - silnik traktuje go jak sprzętowy), `Track { track, action }`
  (`Tap`, `Undo`, `Clear`, `ToggleMute`, `SetInput`), `SelectTrack`, `ClearAll`, `SetLatency`,
  `ProvideBuffer`; później `ReplaceLoop { at: NextLoopBoundary }`, podmiana kitu i mapy MIDI.
- `Event` (silnik →): `Beat`, `Pad`, `Pedal { clock }`, `Param`, `Bpm`, `Playing`,
  `UnmappedMidi`, `Track { info }`, `Selected`, `Loop { len, bars, bpm }`, `LoopReset`,
  `BufferUsed`, `Meter { input, loop_phase }`, `Warning`.
- `clock` to licznik próbek silnika (czas wyjścia), niezależny od transportu.
- `Controller::poll` sam dba o bufory loopera: po `Loop` wysyła pulę wyzerowanych buforów
  o długości pętli, po `BufferUsed` dosyła następny i zwalnia bufory zwrócone kolejką „garbage”.

## Looper

Moduł `crates/engine/src/looper.rs`. 8 ścieżek, do 8 warstw na ścieżkę (nagranie + overdub).

Stany ścieżki: `Empty → Armed → Recording → Playing ⇄ Overdubbing`, plus mute, undo, clear.

- **Pierwsza pętla wyznacza tempo.** Tap: start (od razu), tap: koniec - długość z dokładnością
  do próbki. Liczba taktów zgadywana tak, by tempo wypadło w 70-150 BPM (4/4, preferowane
  1/2/4/8/16 taktów); siatka transportu dostaje dokładnie `pętla / liczba miar`.
  Jeśli metronom już gra, początek i koniec pierwszej pętli są kwantowane do taktów.
- **Kolejne ścieżki** mają długość pętli: nagranie czeka na najbliższy takt (`Armed`), trwa
  jedną pętlę i samo przechodzi w odtwarzanie. Zaznaczenie przeskakuje na następną pustą ścieżkę.
- **Spóźnione wciśnięcie** (do `late_start_ms` = 150 ms po „raz”) nagrywa od początku taktu;
  brakujący fragment pochodzi z 1-sekundowej historii wejścia.
- **Overdub** zaczyna się i kończy natychmiast (bez kwantyzacji), każda dogrywka to osobna
  warstwa - undo usuwa ostatnią.
- **Tempo jest zablokowane**, dopóki istnieje pętla; wyczyszczenie wszystkich ścieżek wraca do
  stanu początkowego (następna pętla wyznaczy tempo od nowa).
- **Stop** porzuca niedokończone nagrania i zamyka dogrywki; **Start** gra pętle od początku.

**Model czasu.** Zegar silnika to czas wyjścia. Dźwięk złapany w chwili `t` muzyk zagrał
w `t - latency`, więc okna nagrywania („gate”) są w czasie muzyka i porównywane z
`t - latency`; nagrywanie trwa jeszcze `latency` próbek po przejściu ścieżki w odtwarzanie.
Opóźnienie na razie z JACK (`capture` + `playback` portów sprzętowych) lub z konfiguracji;
kalibracja pętlą zwrotną - do zrobienia.

**Pamięć.** Pierwsza pętla nagrywa się do jednego dużego bufora (`max_loop_seconds`)
zaalokowanego na starcie. Pozostałe warstwy biorą bufory z puli dostarczanej przez
`Controller`; usuwane warstwy wracają kolejką do zwolnienia poza wątkiem audio. Testy silnika
uruchamiają `process` wewnątrz `assert_no_alloc`, więc każda alokacja lub zwolnienie pamięci
w wątku audio przerywa testy.

**Pedał** (gesty rozpoznaje silnik, akcje dzieją się w chwili wciśnięcia):

| Przycisk | Tap | Przytrzymanie (800 ms) | Długie (2 s) |
|---|---|---|---|
| 1 | nagraj / zamknij pętlę / dogrywaj / koniec dogrywki | cofnij warstwę (lub anuluj nagranie) | wyczyść ścieżkę |
| 2 | następna ścieżka | start / stop transportu | - |

Do zrobienia: pętle 2×/4× dłuższe od bazowej, korekta liczby taktów (×2/÷2), przenikanie
na granicach pętli, kalibracja opóźnienia, monitoring programowy z efektami.

## Funkcje studyjne (planowane)

`LoopRecorded` → worker: detekcja wysokości (`pitch-detection`) → korekta / harmonia /
warp (Signalsmith Stretch lub Rubber Band) → `ReplaceLoop` na granicy pętli.
Efekty: najpierw proste wbudowane, potem hosting LV2 (m.in. x42-autotune na żywo).

## Etapy

1. ✅ Klient JACK, transport, metronom.
2. ✅ Perkusja z LPD8: velocity, choke group hi-hatu, dokładność co do próbki. Odczyt pedału.
3. Sekwencer: nagrywanie z padów do patternu, kwantyzacja, swing.
4. ✅ Looper audio: wejścia, pierwsza pętla = tempo, overdub warstwami, undo, auto-advance,
   kompensacja opóźnienia (z JACK), spóźnione wciśnięcie. Do zrobienia: kalibracja, pętle 2×/4×.
5. UI live (egui) - ✅ wersja wstępna: ścieżki loopera, wirtualne pady i pedał (dotyk,
   klawiatura), transport, głośności, wskaźniki wejść, log. Do zrobienia: przebiegi, MIDI learn.
6. Zapis/odczyt projektu i scen.
7. Efekty, potem LV2.
8. Autotune, harmonie, warp „po fakcie”.
