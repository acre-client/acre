//! **The DYNAMIC world-light list — its producers** (`render/lighting.md` §3.2.1,
//! A·R210; item LT2c). §3.2 names the list and §3.6.3/§3.6.5 consume it, but until
//! A·R210 nothing said what PUTS an entry in it — so this client built §3.2 literally,
//! left the list empty, and rendered the floor and the creatures around the player at
//! half retail's brightness (item LT2b). The list has a CLOSED producer set:
//!
//! - **(a) the player's own light, `viewer_light`** — a POINT, pure white, intensity
//!   `2.25`, falloff `10.0` m, cone 360, at the PLAYER's cell and frame with the local
//!   offset `(0, 0, 2.0)`; rebuilt from scratch **every frame, before drawing**, and
//!   inserted FIRST. Its numbers are `SmartBox::s_fViewerLightIntensity` / `…Falloff`
//!   (the spec's old "ships OFF, intensity 0" reading was wrong — a CRT initializer
//!   writes `0.5 × 4.5 = 2.25` before `main`). A player has no UI and no control over it.
//! - **(b) a lit object's Setup light** — one entry per `CSetup` `LIGHTINFO` the moment
//!   `LIGHTING_ON_PS` (0x800) appears in a create or a `0xF74B SetState`, tagged with the
//!   owner's `STATIC_PS` bit; the **dynamic** list takes only the entries whose `STATIC_PS`
//!   is CLEAR (a creature, a wielded lamp). A `STATIC_PS` light is the cell burn's (§3.4.2).
//! - (c) the creature-mode panels (paperdoll / portal space) — a separate regime this
//!   world path never runs.
//!
//! **Nothing else can add a dynamic light** — no spell, effect, particle emitter or
//! script (§3.2.1). A particle flame at a hand is a picture, not a light. `HIDDEN_PS`
//! does NOT put a light out.
//!
//! This module is the producer as pure functions (gateable, no device); the frame plan
//! feeds its output into every `SceneParams.dynamic_lights`, and §3.6.5 (the cell mesh)
//! and §3.6.3 (objects, dynamic-first) — already built — consume it.

use ac_dat::setup::Light;
use ac_inventory::enums::{LIGHTING_ON_PS, STATIC_PS};
use ac_types::Frame;
use ac_world::block::BlockLight;
use glam::Vec3;

/// `SmartBox::s_fViewerLightIntensity` (§3.2.1(a)) — the CRT initializer's `0.5 × 4.5`.
pub const VIEWER_INTENSITY: f32 = 2.25;
/// `SmartBox::s_fViewerLightFalloff` (.data, §3.2.1(a)).
pub const VIEWER_FALLOFF: f32 = 10.0;
/// The player-arm offset origin `set_viewer` writes (§3.2.1(a)): `(0, 0, 2.0)` in the
/// player's own local frame — 2 m above his position origin, moving with him.
pub const VIEWER_OFFSET: Vec3 = Vec3::new(0.0, 0.0, 2.0);
/// `max_dynamic_lights` at degrade bias 0 (§3.2 / §3.2.1) — the dynamic array's cap.
pub const MAX_DYNAMIC_LIGHTS: usize = 7;

/// Rotate a local vector by a frame's orientation into world axes (`R(q) · v`).
fn rotate_local(frame: &Frame, v: Vec3) -> Vec3 {
    let q = frame.quat();
    glam::Quat::from_xyzw(q.x, q.y, q.z, q.w) * v
}

/// **§3.2.1(a): the viewer light at the player's cell + frame.** `insert_light` combines
/// the `(0,0,2)` offset onto the player's frame (§3.2 step 3); this client's consumers
/// read `BlockLight.frame.origin` as the light's world position, so the combine is done
/// once here — `origin = player.origin + player.rotation · (0,0,2)` (world `(0,0,2)` for
/// an upright player). POINT, pure white, intensity 2.25, falloff 10.
pub fn viewer_light(player_cell: u32, player_frame: &Frame) -> BlockLight {
    let origin = player_frame.origin + rotate_local(player_frame, VIEWER_OFFSET);
    BlockLight {
        light_type: 0,
        cell: player_cell,
        frame: ac_dat::setup::Frame {
            origin: origin.to_array(),
            quat: [1.0, 0.0, 0.0, 0.0],
        },
        color: [1.0, 1.0, 1.0],
        intensity: VIEWER_INTENSITY,
        falloff: VIEWER_FALLOFF,
    }
}

/// A dynamic object that may bear lights: its world cell + frame (already the composed
/// child frame for a wielded item — §3.2.1(d), the light follows the animated part), the
/// entries of its `CSetup`'s `LIGHTINFO` array, and its `PhysicsState`.
pub struct LitObject<'a> {
    pub cell: u32,
    pub frame: Frame,
    pub setup_lights: &'a [Light],
    pub state: u32,
}

/// **§3.2.1(b): the DYNAMIC entries a lit object offers.** Empty unless `LIGHTING_ON_PS`
/// is set (the object emits) AND `STATIC_PS` is clear (a static light is the burn's,
/// §3.4.2). One `BlockLight` per `LIGHTINFO`, its DAT `offset` combined ONCE onto the
/// object's world frame (§3.2.1(d): the object frame is written verbatim into the
/// LIGHTLIST, the DAT offset combined later by insert_light — one combine, never two).
/// **`HIDDEN_PS` is NOT tested** — a hidden lit object keeps lighting the room (§3.2.1(b)).
pub fn object_dynamic_lights(obj: &LitObject) -> Vec<BlockLight> {
    if obj.state & LIGHTING_ON_PS == 0 || obj.state & STATIC_PS != 0 {
        return Vec::new();
    }
    obj.setup_lights
        .iter()
        .map(|l| {
            let off = Vec3::from(l.offset.origin);
            let origin = obj.frame.origin + rotate_local(&obj.frame, off);
            BlockLight {
                light_type: l.light_type,
                cell: obj.cell,
                frame: ac_dat::setup::Frame {
                    origin: origin.to_array(),
                    quat: [1.0, 0.0, 0.0, 0.0],
                },
                color: l.rgb(),
                intensity: l.intensity,
                falloff: l.falloff,
            }
        })
        .collect()
}

/// **§3.2.1 checklist 1/4/5: build the frame's dynamic list.** The viewer light first,
/// then every visible lit object's non-STATIC entries; sorted by squared distance from
/// the PLAYER's position (`Render::player_pos`, the frame origin — the viewer light's own
/// origin is 2 m away, so it survives every cap), capped at `max_dynamic_lights`. The
/// caller has already scoped `objects` to the entered cell's visible set (§3.4.2(c)); no
/// reach test here — §3.6.4's is the per-mesh one the consumer applies.
pub fn build_dynamic_list(
    player_cell: u32,
    player_frame: &Frame,
    objects: &[LitObject],
) -> Vec<BlockLight> {
    let mut out = vec![viewer_light(player_cell, player_frame)];
    for obj in objects {
        out.extend(object_dynamic_lights(obj));
    }
    let mut out = sort_and_cap(out, player_frame.origin);
    out.truncate(MAX_DYNAMIC_LIGHTS);
    out
}

/// §3.2 `insert_light` over a whole list: ascending squared distance from the PLAYER's
/// position, the tail dropped past `max_dynamic_lights`. `insert_light` keeps the viewer
/// light at rank 0 by inserting it first; sorting the whole set by the same key yields
/// the same kept set (the viewer at 2 m is always within the first 7).
fn sort_and_cap(mut out: Vec<BlockLight>, player_pos: Vec3) -> Vec<BlockLight> {
    out.sort_by(|a, b| {
        let da = (Vec3::from(a.frame.origin) - player_pos).length_squared();
        let db = (Vec3::from(b.frame.origin) - player_pos).length_squared();
        da.total_cmp(&db)
    });
    // The arrays hold 10 (§3.2); the frame's own cap is applied by the caller.
    out.truncate(MAX_DYNAMIC_LIGHTS_ARRAY);
    out
}

/// §3.2: the dynamic array's size — `max_dynamic_lights` at bias +1.
pub const MAX_DYNAMIC_LIGHTS_ARRAY: usize = 10;

/// **Item TP1e — the frame's dynamic list** (`render/lighting.md` §3.2.1(a) step 3, (b);
/// §3.4.5(a) as corrected by A·R219): rebuilt from scratch every frame by `set_viewer` —
/// the viewer light at the PLAYER's cell and frame, then `CEnvCell::add_dynamic_lights`
/// over the visible cell table: each non-`STATIC_PS` lit object's entries whose owner
/// cell is IN that table (`object_lights` are the registered entries, each carrying its
/// owner's cell). No reach test and no cell compare beyond the table's membership; then
/// `insert_light`'s sort and cap. What every cell room mesh arms, whole (§3.6.5).
pub fn frame_dynamic_list(
    player_cell: u32,
    player_frame: &Frame,
    object_lights: &[BlockLight],
    visible: &std::collections::BTreeSet<u32>,
    max_dynamic_lights: usize,
) -> Vec<BlockLight> {
    let mut out = vec![viewer_light(player_cell, player_frame)];
    out.extend(
        object_lights
            .iter()
            .filter(|l| visible.contains(&l.cell))
            .copied(),
    );
    let mut out = sort_and_cap(out, player_frame.origin);
    out.truncate(max_dynamic_lights);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_inventory::enums::HIDDEN_PS;
    use ac_render::lighting::{hardware_light_term, RANGE_ADJUST_DEFAULT};

    fn upright(origin: [f32; 3]) -> Frame {
        Frame::from_origin(Vec3::from(origin))
    }

    /// §3.6.11's worked table: the viewer light's FF term (C_D = 1) at the named points,
    /// to the quantised byte. This is the number LT2b proved was MISSING.
    #[test]
    fn viewer_light_reproduces_3_6_11() {
        let player = upright([0.0, 0.0, 0.0]);
        let vl = viewer_light(0, &player);
        // the light sits 2 m up.
        assert!((vl.frame.origin[2] - 2.0).abs() < 1e-6);
        let range = vl.falloff * RANGE_ADJUST_DEFAULT; // 15 m
        let diffuse = [
            vl.color[0] * vl.intensity,
            vl.color[1] * vl.intensity,
            vl.color[2] * vl.intensity,
        ];
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u32;
        // floor under him: N=+Z, 2 m below the light.
        let floor0 = hardware_light_term(
            vl.frame.origin,
            range,
            diffuse,
            [0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
        );
        assert_eq!(byte(floor0[0]), 255, "floor under him saturates");
        // floor 2 m out: d = hypot(2,2) = 2.828, N·L̂ = 2/2.828 = 0.707.
        let floor2 = hardware_light_term(
            vl.frame.origin,
            range,
            diffuse,
            [2.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
        );
        assert_eq!(byte(floor2[0]), 143, "floor 2 m out = 143");
        // floor 3 m out.
        let floor3 = hardware_light_term(
            vl.frame.origin,
            range,
            diffuse,
            [3.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
        );
        assert_eq!(byte(floor3[0]), 88, "floor 3 m out = 88");
        // floor 5 m out.
        let floor5 = hardware_light_term(
            vl.frame.origin,
            range,
            diffuse,
            [5.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
        );
        assert_eq!(byte(floor5[0]), 39, "floor 5 m out = 39");
    }

    #[test]
    fn viewer_light_follows_the_player() {
        let a = viewer_light(0, &upright([1.0, 2.0, 0.0]));
        let b = viewer_light(0, &upright([2.0, 2.0, 0.0]));
        assert!(
            (b.frame.origin[0] - a.frame.origin[0] - 1.0).abs() < 1e-6,
            "the light moves 1 m with the player"
        );
    }

    fn torch_light() -> Light {
        // §3.6.11's Torch 0x020005AF: colour 0xFFFF964B, intensity 100, falloff 7,
        // offset (−0.0025, 0, 0.3325).
        Light {
            light_type: 0,
            offset: ac_dat::setup::Frame {
                origin: [-0.0025, 0.0, 0.3325],
                quat: [1.0, 0.0, 0.0, 0.0],
            },
            color: 0xFFFF_964B,
            intensity: 100.0,
            falloff: 7.0,
            cone_angle: f32::from_bits(0xCDCD_CDCD),
        }
    }

    #[test]
    fn lit_object_joins_only_when_on_and_non_static() {
        let base = |state: u32| LitObject {
            cell: 0,
            frame: upright([3.0, 0.0, 0.0]),
            setup_lights: std::slice::from_ref(Box::leak(Box::new(torch_light()))),
            state,
        };
        // LIGHTING_ON, STATIC clear → one light.
        assert_eq!(object_dynamic_lights(&base(LIGHTING_ON_PS)).len(), 1);
        // LIGHTING_ON but STATIC set → none (the burn's).
        assert_eq!(
            object_dynamic_lights(&base(LIGHTING_ON_PS | STATIC_PS)).len(),
            0
        );
        // not lit → none.
        assert_eq!(object_dynamic_lights(&base(0)).len(), 0);
        // hidden but lit → STILL one (not removed on hide).
        assert_eq!(
            object_dynamic_lights(&base(LIGHTING_ON_PS | HIDDEN_PS)).len(),
            1
        );
    }

    #[test]
    fn viewer_first_and_capped() {
        // eight lit torches around the player + the viewer = nine candidates → capped at 7.
        let player = upright([0.0, 0.0, 0.0]);
        let torch = torch_light();
        let objs: Vec<LitObject> = (1..=8)
            .map(|i| LitObject {
                cell: 0,
                frame: upright([i as f32, 0.0, 0.0]),
                setup_lights: std::slice::from_ref(&torch),
                state: LIGHTING_ON_PS,
            })
            .collect();
        let list = build_dynamic_list(0, &player, &objs);
        assert_eq!(list.len(), MAX_DYNAMIC_LIGHTS, "capped at 7");
        // the viewer light (white, at 2 m) is present and among the nearest.
        assert!(list
            .iter()
            .any(|l| l.color == [1.0, 1.0, 1.0] && l.intensity == VIEWER_INTENSITY));
        // the farthest torch (8 m) was dropped.
        assert!(!list.iter().any(|l| (l.frame.origin[0] - 8.0).abs() < 1e-6));
    }
}
