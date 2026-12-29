// The river: sound flows left to right through a chamber for each effect.
//
// Positions are in physical pixels from the top left. Inside a chamber, `uv`
// runs from 0 to 1 from its bottom left corner.

const COLUMNS: i32 = 160;
const MAX_CHAMBERS: i32 = 8;
const LAYERS: i32 = 4;

const EQUALISER: f32 = 0.0;
const LIMITER: f32 = 2.0;

// Which curve of a chamber to read.
const BEFORE: i32 = 0;
const AFTER: i32 = 1;
const REDUCTION: i32 = 2;

const AMBER: vec3<f32> = vec3<f32>(1.0, 0.62, 0.24);

struct Chamber {
    rect: vec4<f32>,
    kind: f32,
    alive: f32,
    lift: f32,
    // Level of the limiter's ceiling. Unused by the others.
    ceiling: f32,
    // Position in the curves is `x * span + offset`, which scrolls smoothly.
    span: f32,
    offset: f32,
    // Level of 0 dB.
    zero: f32,
    pad: f32,
    curves: array<array<vec4<f32>, 40>, 3>,
}

struct Uniforms {
    size: vec2<f32>,
    time: f32,
    gate: f32,
    pointer: vec2<f32>,
    scale: f32,
    count: f32,
    level_in: f32,
    level_out: f32,
    srgb_target: f32,
    pad: f32,
    chambers: array<Chamber, 8>,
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

fn column(c: i32, curve: i32, index: i32) -> f32 {
    let i = clamp(index, 0, COLUMNS - 1);
    return u.chambers[c].curves[curve][i / 4][i % 4];
}

// Catmull-Rom through the columns, so the surface has no visible corners. Held
// between its neighbours, so it never shows a level that was not there.
fn level(c: i32, curve: i32, x: f32) -> f32 {
    let position = clamp(x, 0.0, 1.0) * u.chambers[c].span + u.chambers[c].offset;
    let i = i32(floor(position));
    let t = fract(position);
    let a = column(c, curve, i - 1);
    let b = column(c, curve, i);
    let d = column(c, curve, i + 1);
    let e = column(c, curve, i + 2);
    let smooth_level = b + 0.5 * t * (d - a + t * (2.0 * a - 5.0 * b + 4.0 * d - e + t * (3.0 * (b - d) + e - a)));
    return clamp(smooth_level, min(b, d), max(b, d));
}

fn soft_level(c: i32, curve: i32, x: f32, spread: f32) -> f32 {
    return 0.4 * level(c, curve, x)
        + 0.2 * (level(c, curve, x - spread) + level(c, curve, x + spread))
        + 0.1 * (level(c, curve, x - 2.0 * spread) + level(c, curve, x + 2.0 * spread));
}

// Smoothing for a chamber too narrow to show every column. 0 when it is wide.
fn crowding(c: i32) -> f32 {
    return 1.0 - smoothstep(110.0, 260.0, u.chambers[c].rect.z / u.scale);
}

const EQ_SPREAD: f32 = 0.004;

// Height of one of the curves, as the nearest sheet shows it.
fn curve_height(c: i32, curve: i32, x: f32) -> f32 {
    let crowded = crowding(c);
    if u.chambers[c].kind == EQUALISER {
        return spectrum_height(soft_level(c, curve, x, EQ_SPREAD + 0.06 * crowded));
    }
    if crowded > 0.0 {
        return mix(level(c, curve, x), soft_level(c, curve, x, 0.07), crowded);
    }
    return level(c, curve, x);
}

// Distance from y to a curve, given its height here and one pixel to each side.
// Steep parts stay as thin as flat ones, and nothing spreads along the column.
fn from_curve(y: f32, left: f32, here: f32, right: f32) -> f32 {
    let low = min(here, 0.5 * (here + min(left, right)));
    let high = max(here, 0.5 * (here + max(left, right)));
    return max(max(low - y, y - high), 0.0);
}

fn from_named_curve(c: i32, curve: i32, uv: vec2<f32>) -> f32 {
    let e = 1.0 / u.chambers[c].rect.z;
    return from_curve(
        uv.y,
        curve_height(c, curve, uv.x - e),
        curve_height(c, curve, uv.x),
        curve_height(c, curve, uv.x + e),
    );
}

// Spectra leave room at the top; their height is a picture, not a measurement.
fn spectrum_height(value: f32) -> f32 {
    return 0.07 + 0.76 * value;
}

// Water height at x. Depth 0 is the nearest sheet, 1 the furthest.
fn surface(c: i32, x: f32, depth: f32, reach: f32) -> f32 {
    let drift = u.time * (0.35 - 0.2 * depth);
    let along = x * reach;
    let swell = 0.010 * sin(along * (7.0 + 6.0 * depth) + drift * 3.0 + depth * 4.0)
        + 0.006 * sin(along * (17.0 - 5.0 * depth) - drift * 5.0);

    let rect = u.chambers[c].rect;
    let away = (rect.x + x * rect.z - u.pointer.x) / (55.0 * u.scale);
    let inside = step(rect.y, u.pointer.y) * step(u.pointer.y, rect.y + rect.w);
    let ripple = inside * exp(-away * away) * 0.010 * sin(abs(away) * 7.0 - u.time * 9.0);

    if u.chambers[c].kind == EQUALISER {
        return spectrum_height(soft_level(c, AFTER, x, EQ_SPREAD + 0.03 * depth + 0.06 * crowding(c)))
            + 0.08 * depth + swell * (0.3 + 0.7 * u.gate) + ripple;
    }
    // The nearest sheet of a level history is exact. Only those behind it play.
    if depth == 0.0 {
        return curve_height(c, AFTER, x);
    }
    return soft_level(c, AFTER, x, 0.012 + 0.03 * depth + 0.06 * crowding(c)) * (1.0 - 0.10 * depth)
        + 0.05 + 0.05 * depth + 1.6 * swell + ripple;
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

fn grey(color: vec3<f32>) -> vec3<f32> {
    return vec3(dot(color, vec3(0.25, 0.6, 0.15)));
}

fn chamber_color(c: i32, uv: vec2<f32>, mist: f32) -> vec3<f32> {
    let rect = u.chambers[c].rect;
    let kind = u.chambers[c].kind;
    let height_px = rect.w;
    let aspect = rect.z / rect.w;
    // Same texture size in a narrow chamber as in a wide one.
    let p = vec2(uv.x * aspect, uv.y) + vec2(rect.x / rect.w, 0.0);
    let t = u.time;

    var color = mix(vec3(0.010, 0.024, 0.040), vec3(0.022, 0.060, 0.086), mist);
    let last = level(c, AFTER, 1.0);

    for (var layer = LAYERS - 1; layer >= 0; layer--) {
        let depth = f32(layer) / f32(LAYERS - 1);
        let e = 1.0 / rect.z;
        let height = surface(c, uv.x, depth, aspect);
        let left = surface(c, uv.x - e, depth, aspect);
        let right = surface(c, uv.x + e, depth, aspect);
        let slope = (right - left) / (2.0 * e * aspect);
        let away = from_curve(uv.y, left, height, right);
        let edge = 1.0 / height_px;
        let inside = smoothstep(-edge, edge, height - uv.y);

        // Everything in the body goes by vertical depth. Distance measured across a
        // steep surface would streak the water.
        let submerged = max(height - uv.y, 0.0);
        let bend = clamp(slope, -2.0, 2.0);
        let refracted = p + vec2(bend * 0.04, 0.0) * exp(-submerged * 5.0);
        let light = caustics(refracted * (3.2 + 2.0 * depth) + depth * 11.0 - vec2(t * 0.12, 0.0), t * (0.8 - 0.3 * depth));

        let shallow = mix(vec3(0.06, 0.60, 0.66), vec3(0.10, 0.26, 0.52), depth);
        let deep = mix(vec3(0.010, 0.075, 0.150), vec3(0.012, 0.035, 0.085), depth);
        var water = mix(deep, shallow, exp(-submerged * (5.5 + 3.0 * depth)));
        water += vec3(0.35, 0.95, 0.90) * light * exp(-submerged * 2.6) * (0.70 - 0.5 * depth);

        // Thin-film colour hugging the surface.
        let film = iridescence(p.x * 0.8 + bend * 0.10 + submerged * 5.0 - t * 0.05 + depth * 0.3);
        water += film * exp(-submerged * 34.0) * (0.50 - 0.32 * depth) * (0.4 + 0.6 * u.gate);

        color = mix(color, water, inside * (0.90 - 0.45 * depth));

        let rim = exp(-away * height_px / u.scale * 0.6);
        let glow = exp(-away * 26.0);
        color += mix(vec3(0.75, 1.0, 0.97), film, 0.45) * rim * (0.80 - 0.62 * depth);
        color += film * glow * (0.11 - 0.08 * depth) * (0.3 + 1.2 * last) * u.gate;
    }

    // What came in, where the effect took some of it away: fading spray.
    let before = curve_height(c, BEFORE, uv.x);
    let after = curve_height(c, AFTER, uv.x);
    let taken = smoothstep(0.0, 0.004, before - uv.y) * smoothstep(0.0, 0.004, uv.y - after);
    let spray = fbm(p * 14.0 + vec2(-t * 0.5, t * 0.9));
    color += vec3(0.50, 0.72, 0.85) * taken * (0.05 + 0.20 * spray * spray);
    let ghost = from_named_curve(c, BEFORE, uv) * height_px / u.scale;
    let roomy = 1.0 - crowding(c);
    color += vec3(0.62, 0.80, 0.90) * smoothstep(1.4, 0.4, ghost) * 0.42 * roomy * step(0.002, before);

    if kind != EQUALISER {
        // The weight: hangs from 0 dB, and reaches down by the gain it takes off.
        let zero = u.chambers[c].zero;
        let press = curve_height(c, REDUCTION, uv.x);
        let foot = zero - press;
        let shown = smoothstep(0.001, 0.006, press);
        let slab = step(uv.y, zero) * smoothstep(-1.0, 1.0, (uv.y - foot) * height_px);
        let grain = 0.75 + 0.5 * noise(p * vec2(60.0, 9.0) + vec2(0.0, t * 0.6));
        color = mix(color, color * 0.45 + AMBER * 0.24 * grain, slab * shown * 0.8);
        let from_foot = from_named_curve(c, REDUCTION, vec2(uv.x, zero - uv.y)) * height_px / u.scale;
        color += AMBER * shown * (exp(-from_foot * 0.9) * 0.95 + exp(-from_foot * 0.09) * 0.16);

        if kind == LIMITER {
            // A pane of glass that lights up where peaks hit it.
            let ceiling = u.chambers[c].ceiling;
            let up = uv.y - ceiling;
            let pane = step(0.0, up) * exp(-up * 9.0);
            let streaks = 0.5 + 0.5 * noise(vec2(p.x * 3.0 + uv.y * 5.0, 2.0));
            color = mix(color, color * 0.6 + vec3(0.10, 0.17, 0.21) * streaks, pane * 0.75);
            let hit = clamp(press * 26.0, 0.0, 1.0);
            let near = abs(up) * height_px / u.scale;
            color += vec3(0.80, 0.95, 1.0) * exp(-near * 0.8) * 0.45;
            color += mix(AMBER, vec3(1.0), 0.35) * hit * (exp(-near * 0.35) * 1.1 + exp(-near * 0.045) * 0.30);
        }
    }

    // Shade behind the name, so it reads over bright water.
    let from_top = (1.0 - uv.y) * height_px / u.scale;
    color *= 1.0 - 0.62 * smoothstep(74.0, 8.0, from_top);

    let resting = grey(color) * vec3(0.42, 0.50, 0.56) + vec3(0.004, 0.008, 0.012);
    return mix(resting, color, u.chambers[c].alive);
}

// Signed distance to a rounded box, negative inside.
fn rounded_box(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let r = min(radius, min(half_size.x, half_size.y));
    let q = abs(p) - half_size + r;
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3(2.4)), c / 12.92, c <= vec3(0.04045));
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let px = vec2(in.uv.x, 1.0 - in.uv.y) * u.size;
    let q = px / max(u.size.y, 1.0);
    let t = u.time;

    // Night air with slow mist.
    let mist = fbm(q * 2.2 + vec2(-t * 0.04, t * 0.02) + fbm(q * 1.6 - t * 0.03));
    var color = mix(vec3(0.012, 0.022, 0.036), vec3(0.018, 0.044, 0.066), mist);

    // The stream that joins the chambers. Its size follows the sound in it.
    let sound = mix(u.level_in, u.level_out, smoothstep(0.1, 0.9, in.uv.x));
    let along = px.x / u.scale;
    let centre = u.size.y * 0.80 + 3.0 * u.scale * sin(along * 0.03 - t * 2.0);
    let thick = (3.0 + 20.0 * sound) * u.scale;
    let across = abs(px.y - centre) / thick;
    let threads = noise(vec2(along * 0.035 - t * 2.6, (px.y - centre) / u.scale * 0.22));
    let stream = smoothstep(1.0, 0.55, across);
    let water = mix(vec3(0.02, 0.17, 0.24), vec3(0.20, 0.80, 0.80), threads * threads);
    color = mix(color, water, stream * (0.35 + 0.6 * u.gate));
    color += vec3(0.10, 0.45, 0.48) * exp(-across * across * 0.7) * 0.22 * sound;

    for (var c = 0; c < min(i32(u.count), MAX_CHAMBERS); c++) {
        let rect = u.chambers[c].rect;
        let half_size = rect.zw * 0.5;
        let d = rounded_box(px - rect.xy - half_size, half_size, 16.0 * u.scale);
        let lift = u.chambers[c].lift;
        let alive = u.chambers[c].alive;
        // Soft shadow, deeper while carried.
        if d > 0.0 {
            color *= 1.0 - (0.35 + 0.3 * lift) * exp(-d / ((10.0 + 14.0 * lift) * u.scale));
        }
        if d < 1.0 && rect.z > 1.0 {
            let local = (px - rect.xy) / rect.zw;
            let uv = vec2(local.x, 1.0 - local.y);
            var inner = chamber_color(c, uv, mist);
            // Light caught by the edge of the glass, brighter towards the top.
            let rim = smoothstep(-2.0 * u.scale, -0.4 * u.scale, d);
            let sheen = (0.10 + 0.16 * uv.y + 0.35 * lift) * (0.45 + 0.55 * alive);
            inner += vec3(0.55, 0.85, 0.92) * rim * sheen;
            color = mix(color, inner, clamp(0.5 - d, 0.0, 1.0));
        }
    }

    // Tone map, and dither to hide banding in the dark gradients.
    color = color / (1.0 + 0.32 * color);
    color += (hash(in.position.xy + fract(t) * 61.0) - 0.5) / 255.0;
    color = clamp(color, vec3(0.0), vec3(1.0));

    if u.srgb_target > 0.5 {
        color = to_linear(color);
    }
    return vec4(color, 1.0);
}
