//! The lighting model — `specs/render/lighting.md`.
//!
//! What is spec-backed here: the static-list insertion law (§3.2 —
//! player-distance sort, the cap with silent tail drop, DISTANT lights
//! sorting first), and the **static vertex burn-in** (§3.4 —
//! `SetStaticLightingVertexColors` + `calc_point_light`): per vertex,
//! accumulate every static light in the *mesh-local* frame (distant =
//! uncapped Lambert; point = wrap-diffuse × linear-range-falloff ×
//! inverse-square-beyond-1m, per-channel capped at the light's own colour),
//! clamp to [0, 1], scale by 255, **truncate**, and pack with alpha 0xFF.
//! Constants: `LIGHT_POINT_RANGE` = 0.75 (.rdata), `static_light_factor`
//! default 1.3 (config — scales reach, not intensity).
//!
//! **The TRIGGER is now spec-backed too, and it moved (§3.4, A·R81).** The
//! burn-in has exactly ONE call site in the image —
//! `RenderDeviceD3D::DrawEnvCell`, on an indoor cell's own `constructed_mesh`
//! (built with detail factor 3.0, which is what picks FVF 0x252) — and a
//! GfxObj's mesh reaches `DrawMeshInternal`, which never burns it; the
//! landscape never burns either. So the FVF test at the top of the burn-in is
//! a **guard, not the selector**: retail burns indoor cell geometry only. This
//! client burned every static mesh a block light reached, which was a stated
//! ASSUMPTION under what was then §5's open question; `statics.rs` no longer
//! does. **Still UNKNOWN, and still §5's**: HOW a static GfxObj takes its
//! static light — the SetSurface path, a separate RE item. An object part
//! carries [`UNBURNED_DIFFUSE`], which §3.6.8 (A·R91) now pins as **opaque
//! white**, and takes light through §3.6's hardware slots plus the ambient
//! and sun terms.
//!
//! **The sun and the ambient are the region's (WL5b, A·R147).** `sky.md` §3.7's
//! light tick hands `LScape::set_landscape_lighting` four values; [`WorldLights`]
//! is what that and `SmartBox::SetWorldAmbientLight` write into
//! `Render::world_lights` — the sun's `D3DLIGHT9` for hardware slot 0 and the
//! `D3DRS_AMBIENT` byte colour (§3.6.7) — and [`calc_lighting`] is the
//! landscape's per-vertex colour (§3.7.1). A tool that runs no `LScape` clock
//! still draws with `statics::SkyParams::default()`, a harness value.

use ac_dat::setup::Frame;
use ac_types::frame::F_EPSILON;
use ac_types::position::{get_block_offset, Position};
use ac_world::block::BlockLight;
use ac_world::sky::{Lighting, SUN_AMBIENT_SHARE};
use ac_world::terrain::TerrainMesh;
use glam::{Quat, Vec3};

/// §3.4: the wrap constant `LIGHT_POINT_RANGE` (.rdata, both builds).
pub const LIGHT_POINT_RANGE: f32 = 0.75;
/// §3.4: `static_light_factor` config default — multiplies every light's
/// falloff before the reach gate (lights reach 30% past their authoring).
pub const STATIC_LIGHT_FACTOR_DEFAULT: f32 = 1.3;
/// §3.2: `max_static_lights` config default (array capacity 60).
pub const MAX_STATIC_LIGHTS_DEFAULT: usize = 40;

fn quat(f: &Frame) -> Quat {
    // ac-dat frames store (w, x, y, z).
    Quat::from_xyzw(f.quat[1], f.quat[2], f.quat[3], f.quat[0])
}

/// §3.2 `insert_light`: ascending squared distance from the player to the
/// light's world origin (0 for DISTANT, so they sort first); when the list
/// is full the farthest tail drops silently.
pub fn select_static_lights(
    lights: &[BlockLight],
    player: &Position,
    cap: usize,
) -> Vec<BlockLight> {
    let mut keyed: Vec<(f32, BlockLight)> = lights
        .iter()
        .map(|l| {
            let d2 = if l.light_type == 1 {
                0.0
            } else {
                // `Position::get_offset`: the block delta, the light's block-local
                // origin, the player's block-local origin (`camera.md` §3.13.6).
                (get_block_offset(player.objcell.raw(), l.cell) + Vec3::from(l.frame.origin)
                    - player.frame.origin)
                    .length_squared()
            };
            (d2, *l)
        })
        .collect();
    keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
    keyed.truncate(cap);
    keyed.into_iter().map(|(_, l)| l).collect()
}

/// **Item HH12c — the lights a burn actually READS.** [`burn_static_lights`]
/// sums every light of `lights`, in list order, into every vertex — and
/// `calc_point_light`'s gate (a) makes a point light beyond `falloff · factor`
/// of a vertex contribute an exact zero, which leaves the f32 accumulator
/// untouched. So a mesh's burn bytes are a function of the ORDERED
/// subsequence of the list whose lights reach at least one of its vertices
/// (a distant light always does; a SPOT never contributes). Two lists with
/// the same reaching subsequence burn the same bytes; a compose worker's
/// fragment is the crossing frame's fresh compose iff this holds per cell.
///
/// The test is the burn's own — the same local-frame delta, the same
/// `d >= reach` rejection with its NaN arms — with one exact shortcut: a light
/// farther from the mesh's bounding centre than `radius + reach` cannot be
/// within `reach` of any vertex (`|v − L| ≥ |c − L| − |v − c|`).
pub fn lights_reaching(
    lights: &[BlockLight],
    vertices: &[[f32; 3]],
    mesh_cell: u32,
    mesh_frame: &Frame,
    factor: f32,
) -> Vec<BlockLight> {
    let mq = quat(mesh_frame);
    let inv = mq.conjugate();
    let morigin = Vec3::from(mesh_frame.origin);
    let n = vertices.len().max(1) as f32;
    let centre = vertices.iter().fold(Vec3::ZERO, |a, v| a + Vec3::from(*v)) / n;
    let radius = vertices
        .iter()
        .map(|v| (Vec3::from(*v) - centre).length())
        .fold(0.0f32, f32::max);
    lights
        .iter()
        .filter(|l| match l.light_type {
            0 => {
                let reach = l.falloff * factor;
                if reach.is_nan() {
                    return false;
                }
                let origin: Vec3 = inv
                    * (get_block_offset(mesh_cell, l.cell) + Vec3::from(l.frame.origin) - morigin);
                let dc = (origin - centre).length();
                if dc.is_nan() || dc - radius >= reach {
                    return false;
                }
                vertices.iter().any(|v| {
                    let d = (origin - Vec3::from(*v)).length();
                    !(d.is_nan() || d >= reach)
                })
            }
            1 => true,
            _ => false,
        })
        .copied()
        .collect()
}

/// §3.4 `calc_point_light`, transcribed: the contribution of one point
/// light (already in the mesh-local frame) to one vertex, per-channel
/// capped at the light's own colour. Zero when gated (out of reach, or the
/// wrap term non-positive).
///
/// With `R = LIGHT_POINT_RANGE` the wrap term is
/// `t = (n·Δ + (2R − 1)·d) / (2R)` on the **unnormalised** dot — a plain
/// Lambert here breaks the up-to-120° back-face grazing (§4).
pub fn calc_point_light(
    vertex_pos: [f32; 3],
    normal: [f32; 3],
    light_origin_local: [f32; 3],
    color: [f32; 3],
    intensity: f32,
    falloff: f32,
    factor: f32,
) -> [f32; 3] {
    let delta = Vec3::from(light_origin_local) - Vec3::from(vertex_pos);
    let d = delta.length();
    let reach = falloff * factor;
    // §3.4.1 gate (a), literally: the x87 form is an `FCOMP` that rejects on
    // **PF**, so an *unordered* comparison rejects too — a NaN `d` (or a NaN
    // `falloff`; one retail record carries `FLT_MAX`) contributes nothing.
    // Rust's `d >= reach` is `false` for NaN and would have let the light
    // through, which is the one place this body was not the spec.
    if d.is_nan() || reach.is_nan() || d >= reach {
        return [0.0; 3];
    }
    let r2 = 2.0 * LIGHT_POINT_RANGE;
    let t = (Vec3::from(normal).dot(delta) + (r2 - 1.0) * d) / r2;
    if t <= 0.0 {
        return [0.0; 3];
    }
    let d2 = d * d;
    let denom = if d2 <= 1.0 { d } else { d2 * d };
    let s = (1.0 - d / reach) * intensity * (t / denom);
    [
        (s * color[0]).min(color[0]),
        (s * color[1]).min(color[1]),
        (s * color[2]).min(color[2]),
    ]
}

/// §3.6.7: `rangeAdjust` (.data, default 1.5) — the D3D light `Range` is
/// `LIGHTINFO.falloff · rangeAdjust`, so the hardware cut-off sits **50 % past**
/// the authored falloff while [`accepts_object_light`]'s *selection* test uses the
/// raw falloff. The two are deliberately different numbers and a client that uses
/// one value for both is wrong in one direction or the other.
pub const RANGE_ADJUST_DEFAULT: f32 = 1.5;

/// §3.6.7: `ambientBoostFactor` (.data, default 1.0) — `D3DRS_AMBIENT` is
/// `quantise8(world_lights.ambient_color · ambientBoostFactor)`.
pub const AMBIENT_BOOST_DEFAULT: f32 = 1.0;

/// §3.6.3: the hardware-light cap. It is 8 in three independent places in the
/// image — both selection loops reject on `>= 8`, `enable_active_lights` walks a
/// table of exactly 8 `HWLightUsage`, and `SetDefaultDeviceStates` disables slots
/// 0…7. It is NOT [`MAX_STATIC_LIGHTS_DEFAULT`] (40) or the dynamic cap (7):
/// those bound the *lists*, this bounds what any one mesh gets.
pub const MAX_HARDWARE_LIGHTS: usize = 8;

/// §3.6.4: whether one candidate light may take a hardware slot for an object
/// whose bounding sphere is `(center, radius)`.
///
/// ```text
/// accept(L)  <=>  L.type != POINT
///                 OR  (|L.pos - C|^2 - (L.falloff + R)^2)  <  F_EPSILON
/// ```
///
/// Four things §3.6.4 insists on, each of which a plausible reading gets wrong:
///
/// 1. **the falloff is RAW.** `static_light_factor` (1.3) scales reach in the
///    *burn-in* and appears nowhere in either copy of this test — the object path
///    and the cell burn-in disagree about how far a light reaches, deliberately;
/// 2. the comparison is a strict `<` **on the difference against a positive
///    epsilon**, not `<= 0` on the difference and not `<` on the distances;
/// 3. **a non-POINT light is taken with no distance test at all** — a DISTANT
///    light has no position to test;
/// 4. the radius is **ADDED** to the falloff (`FADD`, not `FSUB`): the test is
///    sphere-vs-sphere, not point-vs-sphere.
///
/// **Frame note.** §3.6.4 writes both operands in the VIEWER-local frame
/// (`LIGHTINFO::viewerspace_location` against `Render::local_object_center`, which
/// §3.6.2 says is written in that same frame). The quantity measured is a distance
/// between two points expressed in one common frame, and the viewer transform is
/// rigid, so evaluating it in the object's BLOCK is the identical number: `center`
/// is block-local to `center_cell` and the light is taken into that block by one
/// `get_block_offset` (`camera.md` §3.13.6 — `insert_light` is that caller).
pub fn accepts_object_light(
    l: &BlockLight,
    center_cell: u32,
    center: [f32; 3],
    radius: f32,
) -> bool {
    // §3.6.4 item 3: LightType 0 is POINT; DISTANT and SPOT skip the test.
    if l.light_type != 0 {
        return true;
    }
    let lp = get_block_offset(center_cell, l.cell) + Vec3::from(l.frame.origin);
    let d2 = (lp - Vec3::from(center)).length_squared();
    let reach = l.falloff + radius;
    // Item 2: strict `<` on the difference, against +F_EPSILON. The x87 form
    // rejects on PF=1, which folds the unordered (NaN) case into reject; `<` on
    // f32 in Rust does the same for NaN.
    d2 - reach * reach < ac_types::frame::F_EPSILON
}

/// §3.6.3 `minimize_object_lighting`: choose up to [`MAX_HARDWARE_LIGHTS`] lights
/// for one mesh, **dynamic first**, each list already in its §3.2 nearest-first
/// order, each candidate gated by [`accepts_object_light`].
///
/// This runs **per mesh, per frame, and only indoors**: `DrawMeshInternal` calls
/// it exactly when `Render::useSunlight == 0` (§3.6.1), and that is a property of
/// the *pass*, not of the object. Outdoors nothing re-selects and an object gets
/// the sun alone — so a torch beside a crate in Holtburg contributes nothing to
/// that crate, which is counter-intuitive and is the spec's own example.
///
/// A rejected light is skipped, not stopped on: the loops clear `*_used[i]` and
/// carry on, so a near light that fails the sphere test does not shadow a farther
/// one that passes.
pub fn select_object_lights(
    dynamic: &[BlockLight],
    statics: &[BlockLight],
    center_cell: u32,
    center: [f32; 3],
    radius: f32,
) -> Vec<BlockLight> {
    let mut out = Vec::with_capacity(MAX_HARDWARE_LIGHTS);
    for l in dynamic.iter().chain(statics.iter()) {
        if out.len() >= MAX_HARDWARE_LIGHTS {
            break;
        }
        if accepts_object_light(l, center_cell, center, radius) {
            out.push(*l);
        }
    }
    out
}

/// §3.6.5 `minimize_envcell_lighting`, the CELL pass's own slot fill: it
/// "resets the table, marks every dynamic light used, adds **all** of them as
/// class 2 with no cap test (so anything past the 8th is dropped by
/// `add_active_light`), and enables. It adds **no static lights** — indoors the
/// statics are in the cell's burned vertices (§3.4), and the hardware slots
/// carry only the dynamic ones."
///
/// So, unlike [`select_object_lights`], there is **no acceptance test at all**
/// here: the body ignores both of its arguments (the cell's Position and its
/// drawing-BSP radius), which is why its signature is vestigial. The only bound
/// is the eight-slot table itself.
pub fn select_envcell_lights(dynamic: &[BlockLight]) -> Vec<BlockLight> {
    dynamic.iter().take(MAX_HARDWARE_LIGHTS).copied().collect()
}

/// What a vertex carries when nothing burned it — which after A·R81 is **every
/// GfxObj vertex**, since the burn-in's one call site is `DrawEnvCell` on an
/// indoor cell's own built mesh and nothing burns object meshes or the
/// landscape.
///
/// **`lighting.md` §3.6.8 (A·R91): it is opaque WHITE, not black.** Every
/// vertex of every mesh is filled by `copyVert`, whose diffuse write is
/// `(alpha << 24) | 0x00FFFFFF` with `alpha = trunc((1 − translucency) · 255)`
/// — an unconditional literal `0x00FFFFFF` in the RGB, no material colour, no
/// authored vertex colour, no branch. So `C_D = C_A = (1, 1, 1)` and §3.6.7's
/// multiply is literal.
///
/// This mattered because the value used to be black (`0xFF000000`, §3.4's
/// accumulators-at-zero), which is what forced `shader_statics.wgsl` to ADD
/// the vertex channel where §3.6.7 MULTIPLIES it: a literal transcription over
/// a black `C_D` renders every indoor prop black. B.1b filed the gap rather
/// than guessing a white; A·R91 answered it and the shader is now literal.
///
/// The **alpha** byte is `copyVert`'s translucency alpha and this client does
/// not read it here: the same `CSurface` translucency reaches the draw
/// per-subset as `Material::draw_alpha` (§3.4's `curr_alpha`), which is the
/// `params.y` the shader multiplies into the output alpha. One source, carried
/// on the subset rather than duplicated per vertex; `0xFF` is `copyVert`'s own
/// value for the opaque surfaces that are the only ones whose vertices this
/// constant reaches.
pub const UNBURNED_DIFFUSE: u32 = 0xFFFF_FFFF;

/// §3.4 `SetStaticLightingVertexColors`'s per-vertex loop over one mesh:
/// bring each light into the mesh-local frame (`LIGHTINFO::convert_to_local`
/// — origin for point, heading vector for distant; spot contributes
/// nothing), accumulate, clamp [0, 1], ×255 truncate, pack `0xFF` alpha.
/// Returns one packed D3DCOLOR word (`0xFFRRGGBB`) per vertex.
pub fn burn_static_lights(
    vertices: &[([f32; 3], [f32; 3])],
    mesh_cell: u32,
    mesh_frame: &Frame,
    lights: &[BlockLight],
    factor: f32,
) -> Vec<u32> {
    let mq = quat(mesh_frame);
    let inv = mq.conjugate();
    let morigin = Vec3::from(mesh_frame.origin);
    // Pre-convert each light to the mesh-local frame.
    enum Local {
        Point {
            origin: [f32; 3],
            color: [f32; 3],
            intensity: f32,
            falloff: f32,
        },
        Distant {
            dir: Vec3,
            color: [f32; 3],
            intensity: f32,
        },
    }
    let locals: Vec<Local> = lights
        .iter()
        .filter_map(|l| match l.light_type {
            // The light taken into the mesh's block by one block delta, then into
            // the mesh's frame — `Position::localtolocal`.
            0 => Some(Local::Point {
                origin: (inv
                    * (get_block_offset(mesh_cell, l.cell) + Vec3::from(l.frame.origin) - morigin))
                    .into(),
                color: l.color,
                intensity: l.intensity,
                falloff: l.falloff,
            }),
            1 => {
                // get_vector_heading: the light frame's +Y heading, into the
                // mesh-local frame (globaltolocalvec). Retail DATs carry no
                // distant lights (setup.md §3.6); this branch is law-only.
                let heading = quat(&l.frame) * Vec3::Y;
                Some(Local::Distant {
                    dir: inv * heading,
                    color: l.color,
                    intensity: l.intensity,
                })
            }
            _ => None, // §3.4: SPOT contributes nothing in the burn-in.
        })
        .collect();

    vertices
        .iter()
        .map(|&(pos, normal)| {
            let mut acc = [0.0f32; 3];
            for l in &locals {
                match l {
                    Local::Point {
                        origin,
                        color,
                        intensity,
                        falloff,
                    } => {
                        let c = calc_point_light(
                            pos, normal, *origin, *color, *intensity, *falloff, factor,
                        );
                        for k in 0..3 {
                            acc[k] += c[k];
                        }
                    }
                    Local::Distant {
                        dir,
                        color,
                        intensity,
                    } => {
                        let dot = dir.dot(Vec3::from(normal));
                        if dot > 0.0 {
                            for k in 0..3 {
                                acc[k] += dot * intensity * color[k];
                            }
                        }
                    }
                }
            }
            let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u32;
            0xFF00_0000 | (q(acc[0]) << 16) | (q(acc[1]) << 8) | q(acc[2])
        })
        .collect()
}

// ---- the sun feed and the landscape's colour (§3.6.7, §3.7.1; sky.md §3.7) ----

/// **§3.4.4 (A·R195): the composition an EnvCell's own geometry takes**, per
/// vertex per channel:
///
/// ```text
/// colour = saturate( 1.0 · AMBIENT
///                  + Σ_dynamic ( 1.0 · L.Diffuse · max(0, N·L̂) · Atten )
///                  + burn )
/// ```
///
/// `RenderMeshSubset` reads the burned flag at `MeshBuffer+0x14` — the byte §3.4
/// step 4 stamps — and on its sign bit binds `EMISSIVEMATERIALSOURCE =
/// D3DMCS_COLOR1` over a material whose Diffuse and Ambient are `(v, v, v, 1)`
/// with `DIFFUSE`/`AMBIENTMATERIALSOURCE = D3DMCS_MATERIAL`; `v` is a `.data`
/// float with exactly one reference image-wide, initialised **1.0** in both
/// builds. So the burn is **ADDED**, never multiplied, and **every cell vertex
/// has a base level equal to `D3DRS_AMBIENT` whatever the burn did**.
///
/// §3.6.7's `C_A = C_D = FromVertex` baseline is an **object-path** statement
/// (§3.6's SCOPE note) and must not be applied here — item HL1 did, and a
/// Holtburg house interior came out almost entirely black.
///
/// **The production path is `shader_statics.wgsl`'s fragment body**, which
/// computes this on the GPU over the same three terms; this function is the same
/// six lines in Rust so the gate can assert §6's row [Q] numbers. The two are
/// tied together by a gate row that reads the shader source for the burned arm's
/// bind, so they cannot silently diverge.
pub fn compose_cell_vertex(ambient: [f32; 3], dynamic: [f32; 3], burn: [f32; 3]) -> [u8; 3] {
    let mut out = [0u8; 3];
    for k in 0..3 {
        out[k] = quantise8(ambient[k] + dynamic[k] + burn[k]);
    }
    out
}

/// **§3.6.7's per-light hardware term**, for ONE light at ONE point:
/// `L.Diffuse · max(0, N·L̂) · Atten`, with `Attenuation = (0, 1, 0)` — pure
/// linear `1/d` — hard-cut at the light's `Range` (`falloff · rangeAdjust`).
///
/// **The stage this is evaluated at is the whole of item LT1.** §3.6.7 is
/// titled *"What the **fixed-function pipeline** then computes"*, and a
/// fixed-function T&L stage evaluates every light term **once per VERTEX** and
/// Gouraud-interpolates the result across the triangle. Evaluating the same
/// expression per FRAGMENT is not the same picture: `max(0, N·L̂)/d` is
/// non-linear in the surface position, so a per-fragment reading puts a radial
/// hotspot on the nearest point of a flat surface where the per-vertex reading
/// gives a broad linear ramp. That hotspot is the bright OVAL captured
/// on a door leaf, a wall and a step (item HL1c).
///
/// The production path is `shader_statics.wgsl`'s `shade()`, called from
/// `vs_main`; this is the same expression in Rust so the gate can state the
/// interpolation invariant in numbers, and an `envcell-draw` row asserts
/// structurally that `shade()` is called from the VERTEX stage and that no
/// light input survives into `fs_main`.
pub fn hardware_light_term(
    light_world: [f32; 3],
    range: f32,
    diffuse: [f32; 3],
    vertex: [f32; 3],
    normal: [f32; 3],
) -> [f32; 3] {
    let delta = Vec3::from(light_world) - Vec3::from(vertex);
    let d = delta.length();
    // The shader's own test, character for character (`d >= lp.w`): §3.6.7's
    // hard cut at the D3D `Range`. §3.4.1's PF/NaN rejection is the BURN's reach
    // gate and is not stated for this one, so this does not borrow it.
    if d >= range {
        return [0.0; 3];
    }
    let ndotl = Vec3::from(normal)
        .normalize_or_zero()
        .dot(delta.normalize_or_zero())
        .max(0.0);
    let atten = ndotl / d.max(1.0e-4);
    [diffuse[0] * atten, diffuse[1] * atten, diffuse[2] * atten]
}

/// §3.6.7: `quantise8(v) = trunc(clamp(v, 0, 1) · 255)`.
pub fn quantise8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0) as u8
}

/// `SmartBox::SetWorldAmbientLight`'s argument (`sky.md` §3.7):
/// `|sun_vec| · 0.2f + ambient_level`.
pub fn world_ambient_level(l: &Lighting) -> f32 {
    l.sun_brightness() * SUN_AMBIENT_SHARE + l.amb_level
}

/// `world_lights.m_Sunlight`'s two fields that ever change (§3.6.7's table):
/// `Diffuse = sunlight_color · |sunlight|` (alpha 1.0) and `Direction =
/// (−x, −z, −y)` of `world_lights.sunlight` — un-normalised, device axes.
/// `Type` DIRECTIONAL, `Ambient` (0, 0, 0, 1) and `Specular` (1, 1, 1, 1) are
/// `InitializeLights`' once-only writes; the specular never shows because
/// `SetFFSpecularEnable(false)` is in the baseline.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SunLight {
    pub diffuse: [f32; 3],
    pub direction: [f32; 3],
}

impl SunLight {
    /// The direction TO the sun in AC axes — the device direction negated,
    /// with the Y↔Z swap undone. Its length is `|sunlight|`; D3D normalises it.
    pub fn to_sun_ac(&self) -> [f32; 3] {
        [-self.direction[0], -self.direction[2], -self.direction[1]]
    }
}

/// `Render::world_lights` as `LScape::set_landscape_lighting` and
/// `SmartBox::SetWorldAmbientLight` leave it (§3.6.7), plus the lazily
/// recomputed sun (`PrimD3DRender::UpdateLightsInternal`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WorldLights {
    /// `world_lights.sunlight` — the region's sun VECTOR, AC axes; its length
    /// is the brightness.
    pub sunlight: [f32; 3],
    /// `world_lights.sunlight_color` — `RGBColor::SetColor32`: byte / 255.
    pub sunlight_color: [f32; 3],
    /// `world_lights.ambient_color` — unclamped float RGB.
    pub ambient_color: [f32; 3],
    /// `m_Sunlight` as last computed.
    pub sun: SunLight,
    /// `world_lights.m_bSunlightValid`.
    sun_valid: bool,
}

impl WorldLights {
    /// `LScape::set_landscape_lighting`'s writes (§3.6.7): the sun vector and
    /// `RGBColor::SetColor32(sun colour)` into `world_lights`,
    /// `m_bSunlightValid` cleared, then `SetWorldAmbientLight(|sun|·0.2 +
    /// level, colour32)` — whose `world_lights.ambient_color = RGB(colour32) ·
    /// level` is written only when `creature_mode == 0`.
    pub fn set_landscape_lighting(&mut self, l: &Lighting, creature_mode: bool) {
        self.sunlight = l.sun_vec;
        self.sunlight_color = l.sun_color.map(|c| f32::from(c) / 255.0);
        self.sun_valid = false;
        if !creature_mode {
            let level = world_ambient_level(l);
            self.ambient_color = l.amb_color.map(|c| f32::from(c) / 255.0 * level);
        }
        self.update_sun();
    }

    /// `UpdateLightsInternal`'s lazy sun (§3.6.7): recomputed only while
    /// `m_bSunlightValid` is false and some component of `sunlight` exceeds
    /// `F_EPSILON` in magnitude; otherwise the last `m_Sunlight` stands.
    pub fn update_sun(&mut self) -> SunLight {
        let s = self.sunlight;
        if !self.sun_valid && s.iter().any(|c| c.abs() > F_EPSILON) {
            let len = (s[0] * s[0] + s[1] * s[1] + s[2] * s[2]).sqrt();
            self.sun = SunLight {
                diffuse: self.sunlight_color.map(|c| c * len),
                direction: [-s[0], -s[2], -s[1]],
            };
            self.sun_valid = true;
        }
        self.sun
    }

    /// `D3DRS_AMBIENT` (§3.6.7): `quantise8(ambient_color ·
    /// ambientBoostFactor)` per channel, alpha forced 0xFF — the round trip
    /// through `RGBAUnion` is idempotent, so it is done once.
    pub fn d3d_ambient(&self) -> [u8; 3] {
        self.ambient_color
            .map(|c| quantise8(c * AMBIENT_BOOST_DEFAULT))
    }
}

/// `CLandBlockStruct::calc_lighting` (§3.7.1) over one landblock's terrain:
/// every triangle's PLANE normal summed into its three vertices (unweighted,
/// unnormalised), each sum normalised — `(0, 0, 1)` when shorter than
/// `F_EPSILON` — then per channel `min(1, sunc · max(0, S·N) + amb)` with
/// `amb = ambient_color / 255 · ambient_level`, `sunc = sunlight_color / 255`
/// and `S` the sun VECTOR (its length is the brightness). Float RGB, one entry
/// per land vertex, in the mesh's vertex order.
///
/// The normals are the planes of the triangles this client builds (`cells.md`
/// §3.3's hash-chosen diagonal, stored winding — every face upward on both
/// diagonals), through `CPolygon::make_plane`'s one reading in this client
/// (`ac_world::envcoll::EnvPoly::from_verts`, its own ledger row); flat ground
/// is exactly `+z`.
pub fn calc_lighting(mesh: &TerrainMesh, l: &Lighting) -> Vec<[f32; 3]> {
    let mut acc = vec![Vec3::ZERO; mesh.verts.len()];
    for tri in &mesh.tris {
        // `p.plane.N` — the plane `CPolygon::make_plane` derives at load, the
        // client's one reading of which is `EnvPoly::from_verts`.
        let verts = tri.idx.map(|i| mesh.verts[i as usize]).to_vec();
        let Some(p) = ac_world::envcoll::EnvPoly::from_verts(verts) else {
            continue;
        };
        for i in tri.idx {
            acc[i as usize] += Vec3::from(p.normal);
        }
    }
    let amb = l.amb_color.map(|c| f32::from(c) / 255.0 * l.amb_level);
    let sunc = l.sun_color.map(|c| f32::from(c) / 255.0);
    let s = Vec3::from(l.sun_vec);
    acc.iter()
        .map(|a| {
            let len = a.length();
            let n = if len < F_EPSILON {
                Vec3::Z
            } else {
                *a * (1.0 / len)
            };
            let d = s.dot(n).max(0.0);
            [
                (sunc[0] * d + amb[0]).min(1.0),
                (sunc[1] * d + amb[1]).min(1.0),
                (sunc[2] * d + amb[2]).min(1.0),
            ]
        })
        .collect()
}

/// `ACRender::landPolyDraw`'s pack of one `curLandBlockVertexLighting` entry
/// (§3.7.1 point 3): `channel × 255.0f` through `__ftol2` — a truncation, no
/// rounding bias. The alpha byte is the detail fade (§3.7), which retail's
/// landscape never uses (`material.md` §3.7(c)); it is left opaque.
pub fn pack_land_color(c: [f32; 3]) -> [u8; 4] {
    [
        (c[0] * 255.0) as u8,
        (c[1] * 255.0) as u8,
        (c[2] * 255.0) as u8,
        0xFF,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One block for every fixture: the deltas are all zero and the numbers
    /// are the block-local ones the assertions were written against.
    const CELL: u32 = 0xA9B4_0001;

    fn light(origin: [f32; 3], ty: u32, intensity: f32, falloff: f32) -> BlockLight {
        BlockLight {
            light_type: ty,
            cell: CELL,
            frame: Frame {
                origin,
                quat: [1.0, 0.0, 0.0, 0.0],
            },
            color: [1.0, 0.5, 0.25],
            intensity,
            falloff,
        }
    }

    /// §3.4: the reach gate (falloff × factor), the within-1m linear denom
    /// vs the beyond-1m inverse-cube-of-d (= inverse-square of the
    /// unnormalised wrap), and the per-channel colour cap.
    #[test]
    fn point_light_formula() {
        let n = [0.0, 0.0, 1.0];
        // Straight above at 0.5 m: d ≤ 1 ⇒ denom = d; t = (0.5 + 0.5·0.5)/1.5.
        let c = calc_point_light(
            [0.0; 3],
            n,
            [0.0, 0.0, 0.5],
            [1.0, 1.0, 1.0],
            0.5,
            10.0,
            1.3,
        );
        let d: f32 = 0.5;
        let t = (d + 0.5 * d) / 1.5;
        let s = (1.0 - d / 13.0) * 0.5 * (t / d);
        assert!((c[0] - s.min(1.0)).abs() < 1e-6);

        // Beyond reach: nothing.
        let far = calc_point_light([0.0; 3], n, [0.0, 0.0, 14.0], [1.0; 3], 1.0, 10.0, 1.3);
        assert_eq!(far, [0.0; 3]);
        // Just inside the factor-scaled reach: something.
        let inside = calc_point_light([0.0; 3], n, [0.0, 0.0, 12.9], [1.0; 3], 1.0, 10.0, 1.3);
        assert!(inside[0] > 0.0, "factor 1.3 extends reach past falloff");

        // The wrap lights past 90°: a light at the horizon (dot = 0) still
        // contributes ((2R−1)·d term), unlike plain Lambert.
        let graze = calc_point_light([0.0; 3], n, [2.0, 0.0, 0.0], [1.0; 3], 1.0, 10.0, 1.3);
        assert!(graze[0] > 0.0);

        // The per-channel cap: a huge intensity cannot push a channel past
        // the light's own colour.
        let hot = calc_point_light(
            [0.0; 3],
            n,
            [0.0, 0.0, 0.5],
            [0.25, 0.5, 1.0],
            1000.0,
            10.0,
            1.3,
        );
        assert_eq!(hot, [0.25, 0.5, 1.0]);
    }

    /// §3.4: the burn packs 0xFF alpha, truncates the ×255 scale, and works
    /// in the mesh-local frame (a rotated mesh sees the light rotated back).
    #[test]
    fn burn_pack_and_local_frame() {
        // Unlit vertex: black with alpha FF.
        let v = [([0.0f32; 3], [0.0f32, 0.0, 1.0])];
        let out = burn_static_lights(
            &v,
            CELL,
            &Frame {
                origin: [0.0; 3],
                quat: [1.0, 0.0, 0.0, 0.0],
            },
            &[],
            1.3,
        );
        assert_eq!(out, vec![0xFF00_0000]);

        // A mesh rotated 90° about +Z, light world-east of it: in mesh-local
        // space the light lands south (−Y), same distance — the packed word
        // must equal the unrotated equivalent.
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let rot = Frame {
            origin: [10.0, 0.0, 0.0],
            quat: [s, 0.0, 0.0, s],
        };
        let l_east = light([12.0, 0.0, 0.0], 0, 1.0, 10.0);
        let up = [([0.0f32; 3], [0.0f32, 0.0, 1.0])];
        let a = burn_static_lights(&up, CELL, &rot, &[l_east], 1.3);
        let ident = Frame {
            origin: [0.0; 3],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        let l_south = light([0.0, -2.0, 0.0], 0, 1.0, 10.0);
        let b = burn_static_lights(&up, CELL, &ident, &[l_south], 1.3);
        assert_eq!(a, b);
        assert_eq!(a[0] >> 24, 0xFF);
    }

    /// §3.4: a distant light is an uncapped Lambert on the heading; SPOT
    /// contributes nothing.
    #[test]
    fn distant_and_spot() {
        // Distant light heading +Y; a normal along +Y sees full dot.
        let v = [([0.0f32; 3], [0.0f32, 1.0, 0.0])];
        let ident = Frame {
            origin: [0.0; 3],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        let d = light([0.0; 3], 1, 0.5, f32::MAX);
        let out = burn_static_lights(&v, CELL, &ident, &[d], 1.3);
        // 0.5 · (1.0, 0.5, 0.25) → (0.5, 0.25, 0.125) → (127, 63, 31).
        assert_eq!(out[0], 0xFF00_0000 | (127 << 16) | (63 << 8) | 31);

        let spot = light([0.0, 0.0, 0.5], 2, 1.0, 10.0);
        let none = burn_static_lights(&v, CELL, &ident, &[spot], 1.3);
        assert_eq!(none[0], 0xFF00_0000);
    }

    /// §3.2: ascending player distance, DISTANT first, the tail dropped at
    /// the cap.
    #[test]
    fn selection_sorts_and_caps() {
        let ls = [
            light([100.0, 0.0, 0.0], 0, 1.0, 5.0),
            light([1.0, 0.0, 0.0], 0, 1.0, 5.0),
            light([0.0; 3], 1, 1.0, 5.0),
            light([50.0, 0.0, 0.0], 0, 1.0, 5.0),
        ];
        let eye = Position::new(
            ac_types::LandcellId(CELL),
            ac_types::frame::Frame::from_origin(Vec3::ZERO),
        );
        let sel = select_static_lights(&ls, &eye, 3);
        assert_eq!(sel.len(), 3);
        assert_eq!(sel[0].light_type, 1, "DISTANT sorts first (distancesq 0)");
        assert_eq!(sel[1].frame.origin, [1.0, 0.0, 0.0]);
        assert_eq!(sel[2].frame.origin, [50.0, 0.0, 0.0]);
    }

    fn night() -> Lighting {
        // `render/sky.md` §3.11's night column (t = 0.05).
        Lighting {
            amb_level: 0.45,
            amb_color: [200, 117, 255],
            sun_vec: [0.282_108, 0.0, 0.004_432],
            sun_color: [220, 220, 220],
        }
    }

    fn midday() -> Lighting {
        Lighting {
            amb_level: 0.35,
            amb_color: [230, 230, 255],
            sun_vec: [0.295_585, 0.0, 0.708_457],
            sun_color: [250, 215, 151],
        }
    }

    /// A flat 9×9 land block, every cell split SW-NE in stored winding.
    fn flat_block() -> TerrainMesh {
        use ac_world::terrain::TerrainTri;
        let mut verts = Vec::new();
        for x in 0..9 {
            for y in 0..9 {
                verts.push([x as f32 * 24.0, y as f32 * 24.0, 33.0]);
            }
        }
        let mut tris = Vec::new();
        for cx in 0..8u16 {
            for cy in 0..8u16 {
                let c00 = cx * 9 + cy;
                let (c10, c01, c11) = (c00 + 9, c00 + 1, c00 + 10);
                for idx in [[c00, c10, c11], [c00, c11, c01]] {
                    tris.push(TerrainTri {
                        idx,
                        cell: (cx as u8, cy as u8),
                        uv: [0, 1, 2],
                        sw_ne: true,
                    });
                }
            }
        }
        TerrainMesh {
            verts,
            tris,
            cells: Vec::new(),
        }
    }

    /// §3.6.7's `quantise8`: clamp, ×255, TRUNCATE.
    #[test]
    fn quantise8_clamps_and_truncates() {
        assert_eq!(quantise8(-0.5), 0);
        assert_eq!(quantise8(1.5), 255);
        assert_eq!(quantise8(0.397_199), 101);
    }

    /// `render/sky.md` §3.11.1's night and midday columns: the
    /// `SetWorldAmbientLight` argument, `D3DRS_AMBIENT`, the sun's `Diffuse`
    /// and its un-normalised `(−x, −z, −y)` `Direction`.
    #[test]
    fn world_lights_reproduce_the_worked_device_values() {
        let mut w = WorldLights::default();
        w.set_landscape_lighting(&night(), false);
        assert!((world_ambient_level(&night()) - 0.506_429).abs() < 1e-6);
        assert_eq!(w.d3d_ambient(), [0x65, 0x3B, 0x81]);
        for c in w.sun.diffuse {
            assert!((c - 0.243_417).abs() < 1e-6, "{c}");
        }
        assert!((w.sun.direction[0] + 0.282_108).abs() < 1e-6);
        assert!((w.sun.direction[1] + 0.004_432).abs() < 1e-6);
        assert_eq!(w.sun.direction[2], -0.0);
        w.set_landscape_lighting(&midday(), false);
        assert!((world_ambient_level(&midday()) - 0.503_529).abs() < 1e-6);
        assert_eq!(w.d3d_ambient(), [0x73, 0x73, 0x80]);
        let want = [0.752_595, 0.647_232, 0.454_567];
        for (c, d) in w.sun.diffuse.iter().zip(want) {
            assert!((c - d).abs() < 1e-6, "{c} vs {d}");
        }
        // `SetWorldAmbientLight` writes `world_lights` only out of creature mode.
        let before = w.ambient_color;
        w.set_landscape_lighting(&night(), true);
        assert_eq!(w.ambient_color, before);
    }

    /// §3.7.1 on flat ground: `N` is `+z` from the unweighted plane-normal
    /// sum, so the packed colour is §3.11.1's worked vertex.
    #[test]
    fn calc_lighting_on_flat_ground_is_the_worked_vertex() {
        let m = flat_block();
        let px = pack_land_color(calc_lighting(&m, &night())[2 * 9 + 6]);
        assert_eq!(px, [90, 53, 115, 0xFF]);
        let px = pack_land_color(calc_lighting(&m, &midday())[2 * 9 + 6]);
        assert_eq!(
            px,
            [255, 232, 196, 0xFF],
            "the red channel saturates at 1.0"
        );
    }

    /// §3.7.1 (2): a vertex no triangle reaches has a zero sum and takes
    /// `(0, 0, 1)`.
    #[test]
    fn a_lonely_vertex_takes_straight_up() {
        let mut m = flat_block();
        m.tris.clear();
        let l = night();
        let lit = calc_lighting(&m, &l);
        let flat = calc_lighting(&flat_block(), &l);
        assert_eq!(lit[40], flat[40]);
    }
}
