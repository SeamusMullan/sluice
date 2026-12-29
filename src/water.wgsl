// The sluice: the spectrum is the surface of a body of lit water.

const BINS: i32 = 96;
const LAYERS: i32 = 4;

struct Uniforms {
    size: vec2<f32>,
    time: f32,
    gate: f32,
    pointer: vec2<f32>,
    loudness: f32,
    srgb_target: f32,
    bins: array<vec4<f32>, 24>,
}

@group(0) @binding(0) var<uniform> u: Uniforms;

struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> VertexOut {
    // One triangle that covers the viewport.
    let corner = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
    var out: VertexOut;
    out.position = vec4<f32>(corner * 2.0 - 1.0, 0.0, 1.0);
    out.uv = corner;
    return out;
}

fn hash(p: vec2<f32>) -> f32 {
    var q = fract(vec3<f32>(p.xyx) * 0.1031);
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}

fn noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let s = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    return mix(
        mix(hash(i), hash(i + vec2(1.0, 0.0)), s.x),
        mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), s.x),
        s.y,
    );
}

fn fbm(start: vec2<f32>) -> f32 {
    var p = start;
    var sum = 0.0;
    var amplitude = 0.5;
    for (var i = 0; i < 5; i++) {
        sum += amplitude * noise(p);
        p = mat2x2<f32>(1.6, 1.2, -1.2, 1.6) * p + 7.3;
        amplitude *= 0.5;
    }
    return sum;
}

fn bin(index: i32) -> f32 {
    let i = clamp(index, 0, BINS - 1);
    return u.bins[i / 4][i % 4];
}

// Catmull-Rom through the bins, so the surface has no visible corners.
fn spectrum(x: f32) -> f32 {
    let position = clamp(x, 0.0, 1.0) * f32(BINS - 1);
    let i = i32(floor(position));
    let t = fract(position);
    let a = bin(i - 1);
    let b = bin(i);
    let c = bin(i + 1);
    let d = bin(i + 2);
    let curve = b + 0.5 * t * (c - a + t * (2.0 * a - 5.0 * b + 4.0 * c - d + t * (3.0 * (b - c) + d - a)));
    return clamp(curve, 0.0, 1.0);
}

fn soft_spectrum(x: f32, spread: f32) -> f32 {
    return 0.4 * spectrum(x)
        + 0.2 * (spectrum(x - spread) + spectrum(x + spread))
        + 0.1 * (spectrum(x - 2.0 * spread) + spectrum(x + 2.0 * spread));
}

// Water height at x. Depth 0 is the nearest sheet, 1 the furthest.
fn surface(x: f32, depth: f32) -> f32 {
    let drift = u.time * (0.35 - 0.2 * depth);
    let swell = 0.012 * sin(x * (11.0 + 9.0 * depth) + drift * 3.0 + depth * 4.0)
        + 0.007 * sin(x * (27.0 - 8.0 * depth) - drift * 5.0);
    let away = (x - u.pointer.x) * 14.0;
    let near = step(0.0, u.pointer.x) * exp(-away * away);
    let ripple = near * 0.012 * sin(abs(away) * 7.0 - u.time * 9.0);
    let open = 0.10 + 0.72 * soft_spectrum(x, 0.006 + 0.03 * depth) + 0.10 * depth;
    let shut = 0.07 + 0.03 * depth;
    return mix(shut, open, u.gate) + swell * (0.35 + 0.65 * u.gate) + ripple;
}

// Bright filaments, like light on a pool floor. Repeatedly bending space with
// sines keeps the lines smooth, with no lattice showing through.
fn caustics(p: vec2<f32>, t: f32) -> f32 {
    var q = p;
    for (var i = 0; i < 4; i++) {
        let k = f32(i);
        q += vec2(
            sin(q.y * 1.7 + t * 0.9 + k * 1.9),
            cos(q.x * 1.5 - t * 0.7 + k * 2.3),
        ) * (0.62 - 0.08 * k);
    }
    let ridges = (1.0 - abs(sin(q.x * 1.3))) * (1.0 - abs(sin(q.y * 1.1 + 0.6)));
    return pow(ridges, 2.2) + 0.35 * pow(1.0 - abs(sin((q.x + q.y) * 0.9)), 9.0);
}

fn iridescence(phase: f32) -> vec3<f32> {
    return 0.5 + 0.5 * cos(6.28318 * (phase + vec3(0.02, 0.34, 0.62)));
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3(2.4)), c / 12.92, c <= vec3(0.04045));
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let uv = in.uv; // origin bottom left
    let aspect = u.size.x / max(u.size.y, 1.0);
    let p = vec2(uv.x * aspect, uv.y);
    let t = u.time;

    // Air: near-black with slow mist lifted by loudness.
    let mist = fbm(p * 2.2 + vec2(t * 0.04, -t * 0.02) + fbm(p * 1.6 - t * 0.03));
    var color = mix(vec3(0.012, 0.022, 0.040), vec3(0.020, 0.052, 0.078), mist);
    color += vec3(0.02, 0.09, 0.11) * mist * u.loudness * (1.0 - uv.y) * u.gate;

    // Water sheets, furthest first.
    for (var layer = LAYERS - 1; layer >= 0; layer--) {
        let depth = f32(layer) / f32(LAYERS - 1);
        let height = surface(uv.x, depth);
        let e = 0.0015;
        let slope = (surface(uv.x + e, depth) - surface(uv.x - e, depth)) / (2.0 * e * aspect);
        // Distance to the surface measured across it, so steep parts keep an even rim.
        let below = (height - uv.y) / sqrt(1.0 + slope * slope);
        let edge = 1.5 / max(u.size.y, 1.0);
        let inside = smoothstep(-edge, edge, below);

        // Depth in the body is vertical. Using `below` here would streak the water.
        let submerged = max(height - uv.y, 0.0);
        let refracted = p + vec2(slope * 0.05, 0.0) * exp(-submerged * 5.0);
        let light = caustics(refracted * (3.2 + 2.0 * depth) + depth * 11.0, t * (0.8 - 0.3 * depth));

        let shallow = mix(vec3(0.06, 0.62, 0.68), vec3(0.10, 0.26, 0.52), depth);
        let deep = mix(vec3(0.010, 0.075, 0.150), vec3(0.012, 0.035, 0.085), depth);
        var water = mix(deep, shallow, exp(-submerged * (5.5 + 3.0 * depth)));
        water += vec3(0.35, 0.95, 0.90) * light * exp(-submerged * 2.6) * (0.75 - 0.5 * depth);

        // Thin-film colour hugging the surface.
        let film = iridescence(uv.x * 1.1 + slope * 0.12 + below * 5.0 - t * 0.05 + depth * 0.3);
        water += film * exp(-max(below, 0.0) * 34.0) * (0.55 - 0.35 * depth) * (0.4 + 0.6 * u.gate);

        color = mix(color, water, inside * (0.90 - 0.45 * depth));

        let rim = exp(-abs(below) * u.size.y * 0.55);
        let glow = exp(-abs(below) * 26.0);
        color += mix(vec3(0.75, 1.0, 0.97), film, 0.45) * rim * (0.85 - 0.65 * depth);
        color += film * glow * (0.13 - 0.09 * depth) * (0.3 + 1.4 * u.loudness) * u.gate;
    }

    // Vignette, tone map, and dither to hide banding in the dark gradients.
    let centred = uv - 0.5;
    color *= 1.0 - 0.55 * dot(centred, centred);
    color = color / (1.0 + 0.32 * color);
    color += (hash(in.position.xy + fract(t) * 61.0) - 0.5) / 255.0;
    color = clamp(color, vec3(0.0), vec3(1.0));

    if u.srgb_target > 0.5 {
        color = to_linear(color);
    }
    return vec4(color, 1.0);
}
