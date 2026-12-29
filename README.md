# Sluice

System-wide audio effects with a shader-first interface. A sluice is a gate that
controls the flow of water; this one is for sound.

**Status: early prototype, Linux only.** It processes real sound through
PipeWire with three built-in effects. It has been tested in private PipeWire
sessions with pretend devices, and hardly at all on everyday desktops, so expect
rough edges. On macOS and Windows there is only a demo that shows the effects on
a test tune and plays nothing.

![The whole chain at once](docs/prototype.png)
![The compressor, open for editing](docs/compressor.png)

## Try it

Needs Rust 1.90 or newer. On Linux it also needs PipeWire 1.0 or newer with
WirePlumber, and to build it, the PipeWire headers and libclang:

```sh
sudo apt install libpipewire-0.3-dev libclang-dev pkg-config  # Debian, Ubuntu
sudo pacman -S pipewire clang pkgconf                         # Arch
cargo run --release
```

This opens the interface and starts the engine, which appears to other programs
as an output named *Sluice*. Nothing passes through it until you say so:

- **All system sound** makes Sluice the default output, so that everything that
  follows the default plays through it. Turn it off to go back to the device
  that was the default before.
- Or leave that off, and choose *Sluice* as the output of a single app.

Next to it, choose the device that Sluice plays on. By default that is the
system's own. If the chosen device is unplugged, sound moves to the system's
default until it comes back.

**The engine keeps running when you close the window.** To stop it, choose
*Engine*, then *Stop engine*. It remembers its settings, including the switch.

`cargo run --release -- --demo` shows the effects on a test tune instead,
without touching any sound.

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

`cargo run --release -- --demo --screenshot out.png compressor` runs for a few
seconds, saves the window as an image, prints frame times and exits.

## The engine

The engine is the same program, started as `sluice engine`. It has no window,
and ends on SIGTERM or Ctrl+C. There is one per user.

- **Delay:** Sluice runs within PipeWire's own cycle and adds no buffer. The
  effects add their own delay: 2 ms for each limiter, none for the others.
- **When it ends:** it first makes the previous device the default again, and
  gives programs a moment to move there.
- **If it crashes:** PipeWire removes its output, and WirePlumber moves programs
  back to the device that was the default before. Media players may pause, as
  they do when headphones are unplugged. The engine is not restarted by itself.
- **If you pick another default** in the system's settings, *All system sound*
  turns itself off.
- **Settings** are in `~/.config/sluice/engine.json`. A file that cannot be read
  is kept beside it as `engine.json.broken`.
- **Messages** from an engine that the interface started are in
  `~/.local/state/sluice/engine.log`.

Known limits: stereo only; other session managers than WirePlumber are untested;
PipeWire before 1.6 does not tell other programs about the delay of the effects.

## Layout

- `crates/dsp`: the effects, and the chain that runs them. No audio I/O.
- `crates/protocol`: what the interface and the engine say to each other.
- `crates/platform`: what the engine needs from a system's sound server.
- `crates/pipewire`: that, for PipeWire. The only crate that knows about it.
- `crates/engine`: the engine process, its settings and its socket.
- `src`: the interface.

## Tests

`cargo test --workspace` needs no sound. To run the engine with a real PipeWire:

```sh
cargo test -p sluice-engine -- --ignored --skip a_minute
```

Each of these tests starts its own PipeWire and WirePlumber with pretend
devices, through `scripts/private-pipewire.sh`. They do not touch your sound. The
script also runs anything else that way:
`scripts/private-pipewire.sh cargo run --release`.

## Plan

1. **Interface and first effects** (done): equaliser, compressor, limiter.
2. **Audio engine** (now): a separate process, so closing the UI never stops
   sound. Linux (PipeWire) first.
3. **More built-in effects**, then VST3 and CLAP hosting.
4. macOS and Windows, once Linux works well.

## Licence

[GPL-3.0-or-later](LICENSE)
