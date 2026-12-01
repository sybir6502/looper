# Sprzęt

## AKAI LPD8 MK2

Cztery programy kontrolera = cztery warstwy, rozróżniane po **kanale MIDI**
(ustaw w edytorze Akai: program 1 → kanał 1, program 2 → kanał 2 itd.).

| Program | Kanał | Pady | Gałki |
|---|---|---|---|
| 1 Perkusja | 1 (`drum_channel`) | 8 brzmień zestawu | K1–K8 = głośności ścieżek 1–8 (zmienisz w `midi.knobs`) |
| 2 Ścieżki | 2 | wybór ścieżek 1-8 | głośności ścieżek 1-8 |
| 3 Sample | 3 | one-shoty i frazy | głośności, filtry |
| 4 Efekty | 4 | włącz/wyłącz efekty | parametry efektów |

Gałki programu 1 można przypisać inaczej w `looper.toml` (`[midi] knobs`, np. `"master"`).
Zaimplementowane są programy 1 i 2 (program 2 używa tych samych nut i CC co program 1,
tylko na kanale 2 - ustaw tak w edytorze Akai). Domyślne nuty padów 36-43 i CC gałek 70-77 trzeba
potwierdzić na sprzęcie - program wypisuje każdy nieprzypisany komunikat
(`MIDI (nieprzypisane) kanał N: [..]`), a wartości ustawia się w `looper.toml`.
Sterowanie diodami padów - później, do sprawdzenia, czy kontroler na to pozwala.

## Pedał (własna konstrukcja, USB MIDI)

UMC202HD nie ma portów MIDI, więc pedał musi być **USB MIDI class-compliant**
(np. Pi Pico / Arduino z natywnym USB).

| Parametr | Wartość |
|---|---|
| Kanał | 16 |
| Przycisk główny | nuta 60 (C4) |
| Drugi przycisk | nuta 62 (D4) |
| Wciśnięcie | Note On, velocity 127 |
| Puszczenie | Note Off (lub Note On z velocity 0) - **obowiązkowe** |

- Gesty rozpoznaje program na podstawie czasów wciśnięcia i puszczenia; pedał wysyła
  tylko surowe zdarzenia. Przycisk 1: tap = nagraj/zamknij/dogrywaj, przytrzymanie 0,8 s =
  cofnij warstwę, 2 s = wyczyść ścieżkę. Przycisk 2: tap = następna ścieżka, przytrzymanie =
  start/stop. Progi w `looper.toml` (`[looper]`).
- **Debounce bez opóźnienia**: wyślij komunikat na pierwszym zboczu, potem ignoruj
  przełącznik przez 20-30 ms. Moment wciśnięcia zamyka pierwszą pętlę i wyznacza tempo.
- Prototyp wypisuje `pedał 1 ▼` / `pedał 1 ▲ (trzymany N ms)` - wygodne do testów firmware'u.

## Behringer UMC202HD

Class-compliant (`snd-usb-audio`), 2 wejścia / 2 wyjścia.

- **IN 1**: bas, przełącznik INST (Hi-Z). **IN 2**: mikrofon (+48V dla pojemnościowego).
- Start: 48 kHz, bufor 128; jeśli bez xrunów - spróbuj 64.
- **Direct Monitor**: w stronę INPUT = monitoring sprzętowy bez opóźnienia (sucho);
  na PLAYBACK, gdy monitorujemy przez program (z efektami). Nie oba naraz - słychać
  podwójny sygnał z przesunięciem.
- **Kalibracja opóźnienia** (GUI: „Kalibracja opóźnienia…”, konsola: `calibrate`): kabel
  OUT L → IN 1 (lub IN 2), gałka wejścia nisko, Direct Monitor na PLAYBACK. Wynik jest
  zapamiętywany dla danej częstotliwości i bufora; po zmianie bufora skalibruj ponownie.

## Linux

Pakiety do budowania i uruchamiania:

| Dystrybucja | Polecenie |
|---|---|
| Debian / Ubuntu | `sudo apt install pipewire-jack qpwgraph libjack-jackd2-dev` |
| Fedora | `sudo dnf install pipewire-jack-audio-connection-kit-devel qpwgraph` |
| Arch | `sudo pacman -S pipewire-jack qpwgraph` |

**Błąd `SERVER_FAILED` / „nie można połączyć się z serwerem”**: program załadował libjack
z jackd2 zamiast z PipeWire. Uruchom przez `pw-jack target/release/looper --play`, albo
na stałe (Debian/Ubuntu):

```bash
sudo cp /usr/share/doc/pipewire/examples/ld.so.conf.d/pipewire-jack-*.conf /etc/ld.so.conf.d/
sudo ldconfig
```

- Użytkownik z uprawnieniami czasu rzeczywistego (rtkit lub grupa `audio`/`pipewire`).
- Mały bufor PipeWire na czas sesji: `pw-metadata -n settings 0 clock.force-quantum 128`.
- Program uruchamiany przez `pw-jack` tylko wtedy, gdy system nie podmienia libjack sam.
