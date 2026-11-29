# Zasady projektu

- Rozmowa i dokumentacja po polsku; kod, komentarze i nazwy w kodzie po angielsku.
- Tylko Linux, audio przez API JACK (w praktyce PipeWire). Bez cpal i bez Windows/macOS.
- Gotowe biblioteki DSP (Signalsmith Stretch, Rubber Band, pitch-detection, LV2) zamiast własnych algorytmów.
- Architektura i plan etapów: `docs/ARCHITECTURE.md`; sprzęt i mapowanie MIDI: `docs/HARDWARE.md`.
  Aktualizuj je, gdy zmienia się projekt.

## Wątek audio (`Engine::process` i wszystko, co wywołuje)

- Zero alokacji, locków, I/O, logowania i panik na danych wejściowych.
  W debug `assert_no_alloc` przerywa program przy alokacji - nie wyłączaj tego.
- Komunikacja tylko przez kolejki `rtrb` (`Command` →, `Event` ←). Duże dane przygotowane
  poza wątkiem audio; stare zwalniane poza nim.
- Zdarzenia MIDI obsługiwane z dokładnością do próbki (blok dzielony w miejscach zdarzeń).
- `crates/engine` nie zależy od JACK ani UI - testuj go offline (`cargo test`).

## Przed commitem

`cargo fmt`, `cargo clippy --all-targets`, `cargo test` bez błędów i ostrzeżeń.
