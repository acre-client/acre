// Terrain: block-local vertices, each carrying its landblock's row in the
// per-frame block-delta table (camera.md §3.13.1 item 15: DrawBlock pushes
// `Position{block_id, IDENTITY}`, so the world offset is the block delta plus
// a zero origin), then the view-projection built at the AC->device boundary in
// convert.rs. Unlit by the device — `lighting.md` §3.7: `landPolyDraw` turns
// FF lighting OFF — and coloured by the vertex DIFFUSE, which is
// `curLandBlockVertexLighting` (§3.7.1's `calc_lighting`, packed ×255
// truncated); stage 0 is MODULATE(texture, diffuse) (`material.md` §3.4).
// Fogged: lighting.md §3.8 — the device's LINEAR VERTEX RANGE fog, which the
// landscape takes like every fixed-function triangle (§3.8.4).

struct Globals {
    view_proj: mat4x4<f32>,
    // pipeline.md §3.7.1: BeginScene's per-frame mip LOD bias (x).
    lod_bias: vec4<f32>,
    // lighting.md §3.8 (`ac_render::fog::FogFrame::uniform`): the eye in the
    // render space and FOGENABLE (w), FOGSTART/FOGEND (x/y), FOGCOLOR (rgb).
    fog_eye: vec4<f32>,
    fog_range: vec4<f32>,
    fog_color: vec4<f32>,
};

@group(0) @binding(0) var<uniform> globals: Globals;
@group(0) @binding(1) var<storage, read> deltas: array<vec4<f32>>;

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    // lighting.md §3.8.1's per-vertex fog factor.
    @location(1) fog: f32,
    // lighting.md §3.7.1: the vertex diffuse (the landscape's light).
    @location(2) color: vec3<f32>,
};

// lighting.md §3.8.1: f = clamp((end − d) / (end − start), 0, 1) on the radial
// distance d (RANGEFOGENABLE); the max() guards only a zero span.
fn fog_factor(d: f32) -> f32 {
    let span = max(globals.fog_range.y - globals.fog_range.x, 1.0e-6);
    return clamp((globals.fog_range.y - d) / span, 0.0, 1.0);
}

@vertex
fn vs_main(
    @location(0) pos: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) block: u32,
    @location(3) color: vec4<f32>,
) -> VsOut {
    var out: VsOut;
    // `off = delta + 0` (the identity frame's origin), then the vertex added:
    // pipeline.md §3.2's row 4 over the block-local vertex.
    let off = deltas[block].xyz;
    let w = pos + off;
    out.clip = globals.view_proj * vec4<f32>(w, 1.0);
    out.uv = uv;
    out.color = color.rgb;
    // lighting.md §3.8.1: LINEAR VERTEX fog with RANGE fog on — the radial
    // distance from the eye, per vertex, interpolated across the triangle.
    out.fog = fog_factor(distance(w, globals.fog_eye.xyz));
    return out;
}

@group(1) @binding(0) var t_color: texture_2d<f32>;
// Item GS3: the sampler its own group — the cell's draw binds WRAP (a uniform cell, its
// `stippling` bit 0 set) or CLAMP (every other cell): `world/cells.md` §3.5.1, A·R463.
@group(2) @binding(0) var s_color: sampler;

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let t = textureSampleBias(t_color, s_color, in.uv, globals.lod_bias.x);
    // Stage 0: MODULATE(texture, diffuse) — the diffuse is the vertex light.
    let c = vec4<f32>(t.rgb * in.color, t.a);
    // `colour = f · shaded + (1 − f) · fog` when FOGENABLE (§3.8.1).
    if globals.fog_eye.w > 0.5 {
        return vec4<f32>(mix(globals.fog_color.rgb, c.rgb, in.fog), c.a);
    }
    return c;
}
