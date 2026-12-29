# Sluice

System-wide audio effects with a shader-first interface. A sluice is a gate that
controls the flow of water; this one is for sound.

**Status: early prototype.** The effects are real, but they run on a small tune
the app generates for itself. It does not read or change your audio yet, and it
plays no sound.

![The whole chain at once](docs/prototype.png)
![The compressor, open for editing](docs/compressor.png)

## Try it

Needs Rust 1.89 or newer.

```sh
cargo run --release
```

Sound flows from left to right, through one chamber for each effect.

- **Click** an effect to open it. **Escape** goes back.
- **Drag** an effect to change the order.
- **+** adds an effect, the round switch bypasses it, and the cross removes it.
- **Bypass all** lets you compare with the original sound.
- **Gate** shuts off the sound.

With an effect open:

- **Equaliser:** drag a handle for frequency and gain, scroll over it for Q,
  right-click it to reset its gain.
- **Compressor:** drag the threshold line, drag the end of the curve for ratio,
  scroll for knee.
- **Limiter:** drag the ceiling.

The bright surface is the sound leaving the effect, and the thin pale line is
the sound entering it. Amber hangs from 0 dB and shows how far the sound is
being turned down. The compressor and limiter show the last four seconds.

`cargo run --release -- --screenshot out.png compressor` runs for a few seconds,
saves the window as an image, prints frame times and exits.

## Layout

- `crates/dsp`: the effects. No UI and no audio I/O, so the engine can use it.
- `src`: the interface.

## Plan

1. **Interface and first effects** (now): equaliser, compressor, limiter.
2. **Audio engine:** a separate process, so closing the UI never stops sound.
   Linux (PipeWire) first.
3. **More built-in effects**, then VST3 and CLAP hosting.
4. macOS and Windows, once Linux works well.

## Licence

[GPL-3.0-or-later](LICENSE)
