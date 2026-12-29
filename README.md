# Sluice

System-wide audio effects with a shader-first interface. A sluice is a gate that
controls the flow of water; this one is for sound.

**Status: early UI prototype.** It animates a made-up signal. It does not read or
change your audio yet.

![Sluice prototype](docs/prototype.png)

## Try it

Needs Rust 1.89 or newer.

```sh
cargo run --release
```

- Drag a handle to set frequency and gain.
- Scroll over a handle to change its Q.
- Right-click a handle to reset its gain.
- Shut the gate to calm the water.

`cargo run --release -- --screenshot out.png` runs for a few seconds, saves the
window as an image, prints frame times and exits.

## Plan

1. **UI prototype** (now): is `iced` + `wgpu` good enough to build on?
2. **Audio engine:** a separate process, so closing the UI never stops sound.
   Linux (PipeWire) first.
3. **Built-in effects**, then VST3 and CLAP hosting.
4. macOS and Windows, once Linux works well.

## Licence

[GPL-3.0-or-later](LICENSE)
