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
| `crates/app` (`looper`) | klient JACK, konfiguracja, sesje, pliki WAV, GUI (egui) i konsola `--headless`; wspólna logika w `control.rs` | działa |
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

Każda ścieżka ma własną głośność (suwak w kafelku, gałki LPD8 w programie 2).

**Źródła nagrywania**: `IN1`, `IN2` albo `PAD` - wewnętrzna szyna perkusji (pady po głośności
perkusji, bez metronomu). Pady nie przechodzą przez interfejs, więc dla `PAD` kompensacja
opóźnienia wynosi 0; historia źródeł obejmuje też szynę padów (spóźniony start działa tak samo).

**Długość ścieżki** to wielokrotność pętli bazowej (`TrackAction::SetLength`, 1-8, tylko na
pustej ścieżce): faza ścieżki = (czas od początku pętli) mod (pętla × długość), więc długa
partia może zacząć się od dowolnego taktu. Pula buforów trzyma bufory różnych długości;
`Event::NeedBuffers` prosi kontroler o zapas dla nowej długości, `BufferUsed { len }` o
uzupełnienie. Pierwsza pętla zawsze ma długość 1 (definiuje jednostkę).

**Korekta taktów** (`Command::SetLoopBars`): ta sama pętla jako ×2/÷2 taktów - zmienia się
tylko tempo i siatka metronomu.

**Bramka szumów** (`gate.rs`) na każdym wejściu, przed looperem i nagrywaniem padów
(kalibracja dostaje surowy sygnał): otwarcie powyżej progu (1 ms), podtrzymanie 150 ms,
wyciszenie 80 ms, zamknięcie 6 dB poniżej progu (histereza). Stan bramki jedzie w `Meter`.

Do zrobienia: przenikanie na granicach pętli, monitoring programowy z efektami.

## Kalibracja opóźnienia

`calibration.rs`: 6 impulsów co 0,4 s na wyjście (reszta wyciszona), na każdym wejściu szukany
jest największy próbkowy szczyt w oknie po impulsie. Pozycja szczytu = opóźnienie (filtry
przetworników mają liniową fazę, więc szczyt odpowiedzi impulsowej leży w ich opóźnieniu).
Wynik ważny, gdy wszystkie impulsy słychać (> -34 dBFS) i zgadzają się co do 4 próbek;
liczona jest mediana. Aplikacja zapisuje wynik w `~/.config/looper/calibration.toml`
dla pary (częstotliwość, bufor). Kolejność źródeł: `looper.toml` > kalibracja > JACK.

## Sesje

Katalog sesji (`~/.local/share/looper/sessions/<nazwa>/`): `session.toml` (tempo, pętla,
głośności, ustawienia ścieżek, pady) oraz WAV 32-bit float mono: `t<ścieżka>-l<warstwa>.wav`
i `pad<n>.wav`. Warstwy zostają osobno, więc cofanie działa też po wczytaniu.

- **Zapis**: aplikacja wysyła `Command::Export` z przygotowanymi buforami; silnik kopiuje pętle
  porcjami po 32k próbek na blok (żeby nie przekroczyć budżetu czasu), zwraca zadanie kolejką;
  pliki pisze osobny wątek - najpierw do katalogu tymczasowego, potem podmiana.
- **Odczyt**: wątek czyta pliki (z przeliczeniem częstotliwości, jeśli sesja powstała przy innej),
  `Command::LoadSession` instaluje pętle w silniku, transport czeka zatrzymany.

## Sample padów

`padrec.rs`: nagranie z wejścia startuje samo, gdy sygnał przekroczy -34 dBFS (z 10 ms
zapasu z historii wejścia), kończy się po 1,5 s ciszy, ręcznie albo po 10 s. Surowe nagranie
wraca do aplikacji, która obcina ciszę, dodaje wyciszenie końca i instaluje sampel
(`Command::SetPadSample`; stary bufor wraca do zwolnienia). Pliki WAV z katalogu sampli
są miksowane do mono i przeliczane na częstotliwość silnika (rubato).


## Funkcje studyjne (planowane)

`LoopRecorded` → worker: detekcja wysokości (`pitch-detection`) → korekta / harmonia /
warp (Signalsmith Stretch lub Rubber Band) → `ReplaceLoop` na granicy pętli.
Efekty: najpierw proste wbudowane, potem hosting LV2 (m.in. x42-autotune na żywo).

## Etapy

1. ✅ Klient JACK, transport, metronom.
2. ✅ Perkusja z LPD8: velocity, choke group hi-hatu, dokładność co do próbki. Odczyt pedału.
3. Sekwencer: nagrywanie z padów do patternu, kwantyzacja, swing.
4. ✅ Looper audio: wejścia, pierwsza pętla = tempo, overdub warstwami, undo, auto-advance,
   kompensacja opóźnienia, kalibracja, głośność ścieżek, spóźnione wciśnięcie.
   ✅ Ścieżki dłuższe od pętli bazowej, korekta taktów, bramka szumów.
   Do zrobienia: przenikanie na granicach.
5. UI live (egui) - ✅ wersja wstępna: ścieżki loopera, wirtualne pady i pedał (dotyk,
   klawiatura), transport, głośności, wskaźniki wejść, log. Do zrobienia: przebiegi, MIDI learn.
6. ✅ Zapis/odczyt sesji (pętle z warstwami, sample padów, miks). Do zrobienia: sceny.
   ✅ Sample padów z plików WAV i nagrywane z wejścia.
7. Efekty, potem LV2.
8. Autotune, harmonie, warp „po fakcie”.
