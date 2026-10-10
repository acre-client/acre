// Statics with the real material layer (material.md §3.4) and the burned
// static lighting channel (lighting.md §3.4). The base colour is the
// sampled texture × terms.color (white for textured materials; the solid
// colour — its stored alpha byte dead — for solids over a 1×1 white
// texture). The lighting composition — base × clamp(ambient + sun·N·L +
// burn + luminosity) × diffuse — is a stated reading of the fixed-function
// modulate stage; the sun and ambient are the region's `world_lights`
// (lighting.md §3.6.7) — see statics.rs module docs and the ledger row.
//
// §3.6.7 IS NOW LITERAL ON THE OBJECT PATH (A·R91). The D3D FF equation is
// `saturate(C_A·AMBIENT + Σ C_D·L.Diffuse·max(0,N·L̂)·Atten + C_E)` with
// C_A = C_D = the per-vertex diffuse for an ordinary object mesh. That value
// used to be BLACK here — §3.4's accumulators-at-zero — so a literal
// transcription would have multiplied every indoor object's light by zero, and
// B.1b ADDED the terms and filed the gap rather than guessing a white.
// `lighting.md` §3.6.8 answered it: `copyVert` writes `(alpha << 24) |
// 0x00FFFFFF` into every unburned vertex, unconditionally, so C_D = (1,1,1)
// and the multiply is what the spec says. `terms.mode.x == 0` is that arm.
//
// THE CELL'S ROOM MESH IS ITS OWN PATH (item HL1d, A·R195, 2026-09-18), and
// this arm has now been wrong in BOTH directions. It began as a stated
// divergence (the burn as an ADDEND over a flat `1 · AMBIENT`); item HL1 read
// §3.6.7's `C_A = C_D = FromVertex` onto the cell pass and made the burn a
// MULTIPLIER, which blacked out every vertex no light reached and turned a
// Holtburg house interior almost entirely black — the user, on the pair
// `ScreenShot00199` vs `acre-1789712088567`: *"this change has made the game
// look like AC to looking like garbage, if it was wrong before it sure looked
// good."* He was right, and the first form was closer to right for the wrong
// reason.
//
// A·R195 settled it with a SCOPE note on §3.6 — §3.6 and every §3.6.x below it
// are statements about the OBJECT path — and a new §3.4.4 for the cell path:
// `RenderMeshSubset` reads the burned flag at `MeshBuffer+0x14` (the byte §3.4
// step 4 stamps) and, on its sign bit, binds EMISSIVE from COLOR1 over a flat
// white material (`v` = 1.0, a .data float with one reference image-wide) with
// DIFFUSE and AMBIENT from MATERIAL. So the burn is ADDED, never multiplied,
// and every cell vertex has a base level equal to `D3DRS_AMBIENT` whatever the
// burn did. The earlier readings were all consistent with the bytes and all
// wrong about the picture because every worked example in the chain came from a
// DUNGEON, where that base level is the flat 0.2 and the difference hides.
//
//   object: C_D · (AMBIENT + Σ lights) + C_E(luminosity)   — §3.6.7
//   cell:   1.0 · AMBIENT + 1.0 · Σ dynamic + burn        — §3.4.4
//
// and the cell arm takes NO SUN whatever the frame's sky is: §3.6.1 makes the
// regime a property of the PASS, and `PView::DrawCells` runs the cell pass
// under `useSunlightSet(0)` even in the middle of an outdoor frame (which is
// how a building interior seen through a doorway is drawn).
//
// What is transcribed on both arms: which lights are armed (§3.6.3), the
// sphere test that admits them (§3.6.4), L.Diffuse = colour·intensity, and the
// linear 1/d attenuation with Range = falloff·1.5 (§3.6.7).
//
// AND THE STAGE, which is the whole of item LT1 (2026-09-18). §3.6.7 is titled
// "What the FIXED-FUNCTION PIPELINE then computes", and a fixed-function T&L
// stage evaluates its lights ONCE PER VERTEX and Gouraud-interpolates. This
// shader evaluated the whole sum PER FRAGMENT — an undeclared divergence that
// lived in a code comment and never in `04-DERIVED.md` — which puts a radial
// hotspot on the nearest point of any flat surface. That is the bright OVAL
// the user photographed on a door leaf, a wall and a step. `shade()` now runs in
// `vs_main` for BOTH arms and the fragment stage only modulates the texture.
//
// terms.params = (alpha_test_ref in 0..1 or -1 = off, draw_alpha in 0..1,
// luminosity, diffuse scalar). The alpha test is §3.4's GREATEREQUAL:
// discard when alpha < ref. draw_alpha is curr_alpha/255 — the
// translucency-derived surface alpha.

struct Globals {
    view_proj: mat4x4<f32>,
    sun_dir: vec4<f32>,    // direction TO the sun, AC world axes (Z-up)
    sun_color: vec4<f32>,
    ambient: vec4<f32>,
    // pipeline.md §3.7.1: BeginScene's per-frame mip LOD bias (x).
    lod_bias: vec4<f32>,
    // Item DOOR2 (lighting.md §3.6.1): the sun `useSunlightSet(1)` arms for a LAND-pass
    // draw (rgb) -- the region's, in a seen-outside indoor frame too (portals.md §4.2(b)).
    land_sun: vec4<f32>,
    // lighting.md §3.8 (`ac_render::fog::FogFrame::uniform`): the eye in the
    // render space and FOGENABLE (w), FOGSTART/FOGEND (x/y), FOGCOLOR (rgb).
    fog_eye: vec4<f32>,
    fog_range: vec4<f32>,
    fog_color: vec4<f32>,
};

// Item DW1 (render/pipeline.md §3.10.9.1 CLIENT (1)): ONE draw's word, 64 bytes -- the
// part's world matrix, column-major (camera.md §3.13.2: the block delta already summed
// into its translation on the CPU, delta then origin). The matrix is affine: its fourth
// row is the constant (0, 0, 0, 1), never read, and its words carry the two indices --
// cols[0].w the draw's override terms (0 = the material's own, group 2), cols[1].w its
// light set (0 = none), cols[2].w its pass (item DOOR2). Read as u32 so the indices pass
// untouched; the twelve matrix words are bitcast back to f32.
struct Item {
    cols: array<vec4<u32>, 4>,
};

// Item DW1 (§3.10.9.1 CLIENT (2) / (3)): a surface's terms -- the material's own in its
// bind group, an overridden part's in the frame's override table.
struct Terms {
    color: vec4<f32>,
    params: vec4<f32>,
    // x = 1.0 when the vertex diffuse channel is §3.4's BURNED cell lighting,
    // 0.0 when it is §3.6.8's `copyVert` seed and therefore C_A = C_D. See the
    // header: the two are indistinguishable from the bytes.
    // y = 1.0 when the surface is ADDITIVE (type 0x10000): `SetSurface` turns
    // fog off for that draw (lighting.md §3.8.4).
    mode: vec4<f32>,
    // render/sky.md §3.6.1/§3.6.2 (a sky-pass renderer; [0, 1, 0, 0]
    // elsewhere): x = 1.0 while the part holds a private CMaterial, so BOTH
    // colour sources are FromMaterial: C_D = y (its Diffuse.rgb), C_A = its
    // Ambient (1, 1, 1), which no setter writes (A·R166);
    // zw = stage 0's texture translation m_vUVDelta — D3DTS_TEXTURE0 with
    // COUNT3 turns (s, t) into (s + dU, t + dV).
    sky: vec4<f32>,
};

// Item DW1 (§3.10.9.1 CLIENT (4); lighting.md §3.6.3): one draw's eight hardware slots,
// chosen per mesh per frame and only INDOORS (§3.6.1: `minimize_object_lighting` runs iff
// useSunlight==0). pos.xyz = the light's block delta + its block-local origin
// (`Render::insert_light`, §3.13.6: the delta, then the origin -- summed on the CPU in that
// order), pos.w = D3D Range = falloff · rangeAdjust (1.5); w == 0 is an empty slot.
// color = L.Diffuse = LIGHTINFO.color · intensity (§3.6.7). Ambient/specular zero.
// Item DW2: the set's layout in the chunk's rows, read a row at a time (`set_row`).
struct LightSet {
    pos: array<vec4<f32>, 8>,
    color: array<vec4<f32>, 8>,
};

@group(0) @binding(0) var<uniform> globals: Globals;
// Item DE2 / MM6 / DW1: this frame's per-draw words (world/memory.md S11.1: the transform
// is a per-draw upload, nothing kept) and the two tables they name. Item DW2: all of it is
// ONE chunk buffer of 16-byte rows -- row 0 the head (x = the override table's first row,
// y = the light-set table's), then the words (four rows each), then the two tables (an
// override entry four rows, a light set sixteen). A draw's own word is word `instance`,
// copied into `item` (and its terms into `terms`) at the top of each stage.
@group(1) @binding(0) var<storage, read> frame: array<vec4<u32>>;
var<private> item: Item;
var<private> terms: Terms;
// Item DW1: the word unpacked -- the matrix's columns (xyz) and its two indices; item
// DOOR2: z = the PASS the draw was recorded in (lighting.md §3.6.1): 0 the slot's own
// regime, 1 a land pass (`useSunlight == 1`: the sun, no selection), 2 a cell pass
// (`useSunlight == 0`: the selection, no sun).
var<private> model_c: array<vec3<f32>, 4>;
var<private> refs: vec3<u32>;
@group(2) @binding(0) var base_tex: texture_2d<f32>;
// Item DW1: the material's own terms, beside its texture.
@group(2) @binding(1) var<uniform> mat_terms: Terms;
// Item MM3: the sampler in its own group (WRAP or CLAMP, bound per draw).
@group(3) @binding(0) var base_samp: sampler;

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    // **lighting.md §3.6.7 is titled "What the FIXED-FUNCTION PIPELINE then
    // computes", and a fixed-function T&L stage evaluates every light term ONCE
    // PER VERTEX and Gouraud-interpolates the result across the triangle.** This
    // is that result: `saturate(C_A * AMBIENT + SUM C_D * L.Diffuse *
    // max(0, N·L̂) * Atten + C_E)`, computed in `shade()` below at each corner,
    // and the interpolation over the triangle is the rasteriser's.
    @location(1) lit: vec3<f32>,
    // lighting.md §3.8.1's per-vertex fog factor.
    @location(2) fog: f32,
    // Item DE2: the draw's item index, for the fragment stage.
    @location(3) @interpolate(flat) inst: u32,
};

// Item DW1: the draw's word and its terms -- the override entry it names, else its
// material's.
fn load_item(inst: u32) {
    let w = 1u + inst * 4u;
    for (var c = 0u; c < 4u; c = c + 1u) {
        item.cols[c] = frame[w + c];
        model_c[c] = bitcast<vec3<f32>>(item.cols[c].xyz);
    }
    refs = vec3<u32>(item.cols[0].w, item.cols[1].w, item.cols[2].w);
    if refs.x == 0u {
        terms = mat_terms;
    } else {
        // Item DW2: the override entry's four rows, from the table's row the head names.
        let t = frame[0].x + (refs.x - 1u) * 4u;
        terms = Terms(
            bitcast<vec4<f32>>(frame[t]),
            bitcast<vec4<f32>>(frame[t + 1u]),
            bitcast<vec4<f32>>(frame[t + 2u]),
            bitcast<vec4<f32>>(frame[t + 3u]),
        );
    }
}

// Item DW2: slot `i`'s position (`pos[i]`) and colour (`color[i]`, eight rows on) in the
// draw's light set -- set `refs.y`, from the table's row the head names.
fn set_row(i: u32) -> u32 {
    return frame[0].y + (refs.y - 1u) * 16u + i;
}

// Item DW1: a column of the world matrix at unit length (zero for a zero column).
fn unit(c: vec3<f32>) -> vec3<f32> {
    let l = length(c);
    return select(vec3<f32>(0.0), c / l, l > 0.0);
}

// Item DW1: the normal's rotation, from the WORLD matrix itself -- its three columns at
// unit length (the rotation `model_to_world_ac` composed before the scale; every pose
// writer's `rot` was that rotation of the same frame).
fn rotate_normal(n: vec3<f32>) -> vec3<f32> {
    return unit(model_c[0]) * n.x + unit(model_c[1]) * n.y + unit(model_c[2]) * n.z;
}

// lighting.md §3.8.1: f = clamp((end - d) / (end - start), 0, 1) on the radial
// distance d (RANGEFOGENABLE); the max() guards only a zero span.
fn fog_factor(d: f32) -> f32 {
    let span = max(globals.fog_range.y - globals.fog_range.x, 1.0e-6);
    return clamp((globals.fog_range.y - d) / span, 0.0, 1.0);
}

// **lighting.md §3.6.7 / §3.4.4: ONE VERTEX's light.** Everything this function
// reads is a per-vertex quantity, and it is called from the VERTEX stage only.
//
// It used to be called from the fragment stage ("§3.6.7's N·L̂ and its
// attenuation are per-PIXEL here where retail's FF T&L is per-vertex. Stated
// divergence, same inputs" -- and it was never a `04-DERIVED.md` row, so it was
// an UNDECLARED divergence). The inputs were the same; the picture was not.
// Evaluating `max(0, N·L̂) / d` per fragment puts a radial hotspot on the nearest
// point of a flat surface -- the bright OVAL the user photographed on a door leaf,
// a wall and a step (`acre-1789747546211` vs retail `ScreenShot00202`, where the
// same leaf is evenly lit and there is no oval anywhere). Per vertex, a coarse
// door leaf gets a broad linear ramp with no circle in it, because the only
// thing between the corners is the rasteriser's linear interpolation.
fn shade(nrm: vec3<f32>, world: vec3<f32>, vdiffuse: vec3<f32>) -> vec3<f32> {
    let n = normalize(nrm);
    let sun = globals.sun_color.rgb * max(dot(n, globals.sun_dir.xyz), 0.0);
    // lighting.md §3.6.7's per-light term: L.Diffuse * max(0, N·L̂) * Atten, with
    // Attenuation = (0, 1, 0) -- pure LINEAR, 1/d -- hard-cut at the light's
    // Range. Indoors only; outdoors every slot is empty by §3.6.1.
    var hw = vec3<f32>(0.0);
    for (var i = 0u; i < 8u; i = i + 1u) {
        // Item DW1: no set -- every slot empty.
        if refs.y == 0u {
            break;
        }
        let lp = bitcast<vec4<f32>>(frame[set_row(i)]);
        if lp.w <= 0.0 {
            continue;
        }
        // `Render::insert_light`: the light's block delta, then its own
        // block-local origin (§3.13.6) -- summed into `lp.xyz` (item MM6).
        let lpos = lp.xyz;
        let d = distance(lpos, world);
        if d >= lp.w {
            continue;
        }
        let ndotl = max(dot(n, normalize(lpos - world)), 0.0);
        // 1/d as written. D3D does not clamp attenuation either; the saturate
        // below is what bounds a light you are standing inside.
        hw = hw + bitcast<vec4<f32>>(frame[set_row(i + 8u)]).rgb * ndotl / max(d, 1.0e-4);
    }
    // TWO material-source arms, and `lighting.md` §3.6's SCOPE note (A·R195) says
    // which is which: §3.6.7's `C_A = C_D = FromVertex` baseline is an
    // **object-path** statement, and a mesh the burn has stamped does not take it.
    // `burned` is 1.0 for a cell's room mesh and 0.0 for an object mesh.
    let burned = terms.mode.x;
    // A bound CMaterial (sky.md §3.6.1 as CORRECTED by A·R166): C_D = its
    // Diffuse.rgb, the diffusion percentage; C_A = its Ambient, which
    // `SetDiffuseSimple` never writes and the default ctor leaves (1, 1, 1) --
    // "a sky object at 11 % diffusion still takes full D3DRS_AMBIENT".
    let sky_mat = terms.sky.x > 0.5;
    let c_d0 = select(vdiffuse, vec3<f32>(terms.sky.y), sky_mat);
    let c_a0 = select(vdiffuse, vec3<f32>(1.0), sky_mat);
    // lighting.md §3.6.10: a part's private CMaterial from `CPhysicsPart::SetLighting`
    // (mode.z = 1): C_D = its Diffuse.rgb (mode.w) and C_A = its Ambient, which neither
    // setter writes -- (1, 1, 1). C_E arrives in params.z (statics.rs keeps a subset's own
    // surface luminosity over it). Without one, the sources above.
    let part_mat = terms.mode.z > 0.5;
    let c_d1 = select(c_d0, vec3<f32>(terms.mode.w), part_mat);
    let c_a1 = select(c_a0, vec3<f32>(1.0), part_mat);
    // **lighting.md §3.4.4 (A·R195): what a BURNED mesh binds.**
    // `RenderMeshSubset` reads the burned flag at `MeshBuffer+0x14` -- the byte
    // §3.4 step 4 stamps -- and on its sign bit binds `EMI§IVEMATERIALSOURCE =
    // D3DMCS_COLOR1` over a material whose Diffuse and Ambient are `(v, v, v, 1)`
    // with `DIFFUSE`/`AMBIENTMATERIALSOURCE = D3DMCS_MATERIAL`; `v` is a .data
    // float with exactly one reference image-wide and its initialised value is
    // **1.0** in both builds. So a cell vertex is a flat white material with the
    // burn in EMI§IVE: **the burn is ADDED to the ambient, not multiplied by it.**
    //
    // This is the term item HL1 removed. Under the withdrawn `C_A = C_D` reading a
    // vertex no light reached renders BLACK whatever the ambient, and the user's
    // Holtburg house came out almost entirely black against retail's evenly lit
    // room (`ScreenShot00199` vs `acre-1789712088567`). Every cell vertex has a
    // base level equal to `D3DRS_AMBIENT` whatever the burn did, and the burn
    // saturates on top.
    let c_d = select(c_d1, vec3<f32>(1.0), burned > 0.5);
    let c_a = select(c_a1, vec3<f32>(1.0), burned > 0.5);
    // §3.4.4's mutual exclusion -- and this closes HL1's `C_E` STOP: the burned
    // arm jumps **over** the luminosity arm, so a burned subset that also carries
    // `CSurface.luminosity > 0` can never run both, and the vertex colour wins.
    let c_e = select(vec3<f32>(terms.params.z), vdiffuse, burned > 0.5);
    // §3.6.1: the cell pass runs under `useSunlightSet(0)`, in an outdoor frame
    // too -- a room never takes the sun. Item DOOR2: an object takes the sun of the PASS
    // that drew it -- `land_sun` in a land pass, none in a cell pass -- and a slot-regime
    // draw (refs.z == 0) the frame's, as before.
    let land = globals.land_sun.rgb * max(dot(n, globals.sun_dir.xyz), 0.0);
    var pass_sun = sun;
    if refs.z == 1u {
        pass_sun = land;
    } else if refs.z == 2u {
        pass_sun = vec3<f32>(0.0);
    }
    // Item DOOR5 (material.md §3.6, A·R494): a room's deferred subset is drawn at a world
    // flush under the sun alone -- the burned bind's flat white Diffuse takes slot 0 -- so
    // the land regime lights a burned mesh too; only the cell / slot regimes keep it sun-less.
    let sun_here = select(pass_sun, vec3<f32>(0.0), burned > 0.5 && refs.z != 1u);
    // The saturate is the FF vertex-lighting stage's own, so it happens PER
    // VERTEX and the rasteriser interpolates the already-clamped corners.
    return clamp(
        c_a * globals.ambient.rgb + c_d * (sun_here + hw) + c_e,
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
}

@vertex
fn vs_main(
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) diffuse: vec4<f32>,
    @builtin(instance_index) inst: u32,
) -> VsOut {
    var out: VsOut;
    load_item(inst);
    out.inst = inst;
    // camera.md §3.13.2, points 4 and 5: `off = (obj_block - viewer_block)*192
    // + obj_frame_origin`, formed in THAT order with one add per component
    // (item DW1: on the CPU, into the matrix's translation), then the
    // rotated/scaled vertex added to it -- pipeline.md §3.2's row 4.
    // Never `model * pos` on an absolute and never the block term hoisted out.
    let m3 = mat3x3<f32>(model_c[0], model_c[1], model_c[2]);
    let off = model_c[3];
    let world = vec4<f32>(m3 * pos + off, 1.0);
    out.clip = globals.view_proj * world;
    out.uv = uv + terms.sky.zw;
    // §3.6.7: the light, at this VERTEX. Both arms -- cell and object -- come
    // through here, so the two can never drift apart on the stage question.
    out.lit = shade(rotate_normal(normal), world.xyz, diffuse.rgb);
    // lighting.md §3.8.1: per VERTEX, on the radial distance from the eye.
    out.fog = fog_factor(distance(world.xyz, globals.fog_eye.xyz));
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    load_item(in.inst);
    // What is left per fragment is the TEXTURE and the modulate stage
    // (`material.md` §3.4), which is where they belong: the light arrives
    // already interpolated in `in.lit`.
    let base = textureSampleBias(base_tex, base_samp, in.uv, globals.lod_bias.x) * terms.color;
    let alpha = base.a * terms.params.y;
    if terms.params.x >= 0.0 && alpha < terms.params.x {
        discard;
    }
    var rgb = base.rgb * in.lit * terms.params.w;
    // lighting.md §3.8.1/§3.8.4: fog blends the shaded colour toward FOGCOLOR,
    // before the blend stage, unless the surface is additive.
    if globals.fog_eye.w > 0.5 && terms.mode.y < 0.5 {
        rgb = mix(globals.fog_color.rgb, rgb, in.fog);
    }
    return vec4<f32>(rgb, alpha);
}
