//! The portal-space tunnel's scene and its pose — `world/portalspace.md` §3.6
//! drawn through `physics/animation.md` §3.10.
//!
//! **Why this is in the lib and not in `acre.rs`.** It decides what
//! production draws, so `client/CLAUDE.md`'s file-placement rule puts it where
//! `xtask` can reach it; `cargo xtask parity portal-tunnel-spin` renders exactly
//! these types through the real GPU path. B.1b shipped the indoor draw from the
//! binary and had no offline gate at all for a milestone — this is the same
//! shape, so it starts on the right side of the line.
//!
//! # What was wrong before B.4b, in one sentence
//!
//! The tunnel's frame CLOCK ran — it had to, because `world/portalspace.md`
//! §3.4's window quantises portal space's *length* against it — but no pose was
//! ever read from `0x030005AC`, because this client had no `ANIM` reader at all,
//! so the geometry stood still while the camera wandered. Watched against
//! retail (item B.4b): the tunnel geometry stood STILL while the camera walked left and
//! right, so it read as an oscillating, repeating image. The camera walk was
//! already §3.3's; the missing half was the tunnel turning under it.
//!
//! # What the record actually holds
//!
//! `0x030005AC` is 120 frames of **pure rotation**: both parts' origins are the
//! constant `(0, 0, 51)` at every frame, and only the quaternion moves, by
//! `1.4994°` per frame. At `TELEPORT_ANIM_FPS` = 40 that is **59.98 °/s** — a
//! half-turn across the record's whole 120-frame span. It carries no
//! `pos_frames` (nothing translates). Every number in this paragraph is asserted
//! by `dat-anim` and `portal-tunnel-spin` against the real portal, on both DAT
//! sets; none of it is typed in from a reading.
//!
//! **It DOES carry a hook** — this module used to say it carried none, and that was
//! wrong (item PT1, read with the client's own `Animation::parse`: record flags `0x2`
//! = `has_hooks`). Frame **2** holds one type-21 `SoundTweakedHook {Wave 0x0A000316,
//! probability 1.0, (dead) 1.0, volume 0.3}` (`physics/animation.md` §3.4.3's record
//! order) — the tunnel's drone, fired each time the looping node crosses frame 2
//! (§3.4.2), with the listener swapped to the tunnel camera for that update
//! (`audio/sound.md` §3.5.4 item 3; `App::play_tunnel_hooks`).

use ac_dat::animation::Animation;
use ac_dat::setup::{Frame, SetupModel};
use ac_render::convert;
use ac_render::material::{load_material_routed, SurfaceOverride};
use ac_render::statics::{build_dressed_scene, SceneParams, StaticsScene};
use ac_render::texture::PortalPool;
use ac_types::DataId;
use ac_world::animpose::{pose, Posed};
use ac_world::assembly::{assemble, combine};
use ac_world::block::{StaticKind, StaticPlacement};
use glam::Mat4;

use crate::portalspace;
use crate::scene::Dats;

/// `SetCameraDirection_Degrees`'s one `.rdata` `f32`: `π/180`
/// (`world/portalspace.md` §3.3.1, `render/camera.md` §3.14).
pub const DEG_TO_RAD: f32 = std::f32::consts::PI / 180.0;

/// The widget camera — `CreatureMode`'s one `Frame` at `+0x1C`
/// (`render/camera.md` §3.14, A·R177). No follow, no smoothing, no collision:
/// three setters write it and nothing else does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CreatureModeCamera {
    frame: ac_types::frame::Frame,
}

impl Default for CreatureModeCamera {
    fn default() -> Self {
        Self::new()
    }
}

impl CreatureModeCamera {
    /// `CreatureMode::CreatureMode`: the frame at identity, the origin at zero
    /// — a camera never given a direction looks along **+Y** (§3.3.1).
    pub fn new() -> Self {
        CreatureModeCamera {
            frame: ac_types::frame::Frame::IDENTITY,
        }
    }

    /// The camera's `Frame` as the physics type — `CreatureMode::Render`'s listener
    /// swap hands `{cell 0, this}` to `SetPlayerPosition` (`audio/sound.md` §3.5.4).
    pub fn ac_frame(&self) -> ac_types::frame::Frame {
        self.frame
    }

    /// `CreatureMode::SetCameraPosition(const Vector3&)`: the Frame's origin
    /// (`CreatureMode+0x50`) and nothing else — it survives every direction set.
    pub fn set_camera_position(&mut self, v: [f32; 3]) {
        self.frame.origin = glam::Vec3::from_array(v);
    }

    /// `CreatureMode::SetCameraDirection(const Vector3&)`, radians:
    /// `Frame::euler_set_rotate(0, 0, 0, 0)` — the rotation reset to identity,
    /// the origin untouched — then `Frame::rotate(v)`, AXIS-ANGLE about a LOCAL
    /// axis (`physics/frame.md` §3.3: `|v|` the angle, `v/|v|` the axis). The
    /// `Vector3` is not a Euler triple and not a heading.
    pub fn set_camera_direction(&mut self, v: glam::Vec3) {
        self.frame.euler_set_rotate(0.0, 0.0, 0.0, 0);
        self.frame.rotate(v);
    }

    /// `CreatureMode::SetCameraDirection_Degrees(const Vector3&)`: the same
    /// body with each component multiplied by [`DEG_TO_RAD`] first.
    pub fn set_camera_direction_degrees(&mut self, v: glam::Vec3) {
        self.set_camera_direction(v * DEG_TO_RAD);
    }

    /// The frame `CreatureMode::Render` hands `Render::update_viewpoint`
    /// verbatim (`objcell_id = 0`): its +Y is the look direction, its +Z is up
    /// (`render/pipeline.md` §3.3).
    pub fn frame(&self) -> Frame {
        let q = self.frame.quat();
        Frame {
            origin: self.frame.origin.to_array(),
            quat: [q.w, q.x, q.y, q.z],
        }
    }

    /// The look direction in the scene — `Frame::get_vector_heading`'s local
    /// +Y in world (`physics/frame.md` §3.5).
    pub fn forward(&self) -> glam::Vec3 {
        self.frame.forward()
    }
}

/// The portal-space camera on one tunnel tick (`world/portalspace.md` §3.3
/// step 4 + §3.3.1): `SetCameraPosition(0.24, −2.7, 0.88)` — `PostInit`'s pose,
/// re-set by the install block — then `SetCameraDirection_Degrees((0, curAngle,
/// 0))`: a ROLL of `curAngle` about the camera's own +Y, which is the look
/// axis. The look direction is therefore the same `(0, 1, 0)` — straight down
/// the tunnel (§3.6.1) — for every `curAngle`; only the picture turns about
/// screen centre. This is the one body `prepare_tunnel`, the portal-space shot
/// and the `portal-camera` parity check all take the camera from.
pub fn tunnel_camera(roll_deg: f64) -> CreatureModeCamera {
    let mut cam = CreatureModeCamera::new();
    cam.set_camera_position(portalspace::TUNNEL_CAMERA_POS);
    cam.set_camera_direction_degrees(glam::Vec3::new(0.0, roll_deg as f32, 0.0));
    cam
}

/// The tunnel's object frame. §3.6 instantiates the Setup with no placement of
/// its own — the camera is what is placed — so it is the identity, and the
/// animation's part frames are therefore the parts' world frames outright.
const OBJECT_FRAME: Frame = Frame {
    origin: [0.0; 3],
    quat: [1.0, 0.0, 0.0, 0.0],
};

/// The tunnel's object scale. `Frame::combine`'s scale argument is the
/// *object's*; the Setup's own per-part `default_scale` is a separate draw-time
/// model scale (`world/objects.md` §3.8) and rides in the model matrix.
const OBJECT_SCALE: [f32; 3] = [1.0; 3];

/// The tunnel: its uploadable scene, its animation, and the pose it is holding.
pub struct Tunnel {
    /// The draw lists. Built once — the geometry never changes, only the
    /// per-part transforms do.
    pub scene: StaticsScene,
    /// `0x030005AC`, parsed from the portal.
    pub anim: Animation,
    /// Per-part world frames, the thing §3.10 writes. Seeded from the Setup's
    /// **placement frame**, which is `CSequence::get_curr_animframe`'s own
    /// fallback when there is no current animation (§3.10), so the pose before
    /// the first tick is the resting one rather than an identity.
    frames: Vec<Frame>,
    /// Per-part draw-time model scale (`objects.md` §3.8).
    scales: Vec<[f32; 3]>,
}

impl Tunnel {
    /// Load Setup `0x02000306` and animation `0x030005AC` and build the scene.
    ///
    /// It is deliberately NOT the doll path: that bakes in a heading and an
    /// `ObjDesc`, and §3.6's tunnel has neither — *"there is no branch on
    /// heritage, character, destination or anything else anywhere in the
    /// path"*.
    pub fn load(dats: &mut Dats) -> Result<Tunnel, String> {
        let setup_did = DataId::new(portalspace::TUNNEL_SETUP);
        let placement = StaticPlacement {
            did: setup_did,
            kind: StaticKind::Setup,
            // `CreatureMode::Render`'s private cell — `objcell_id = 0`
            // (`camera.md` §3.13.7 point 5); the tunnel camera is cell 0 too.
            cell: 0,
            frame: OBJECT_FRAME,
        };
        let inst = {
            let d = dats.parts_mut();
            d.mesh_cache.instantiate(d.portal, &placement)
        }
        .map_err(|e| format!("portal-space setup 0x{:08X}: {e}", setup_did.raw()))?;
        let scales: Vec<[f32; 3]> = inst.parts.iter().map(|p| p.scale).collect();

        // §3.10's fallback pose: the Setup's placement frames, composed with the
        // object frame exactly as `instantiate` composed them.
        let setup = read_setup(dats, setup_did)?;
        let rest = assemble(&setup).map_err(|e| format!("portal-space setup: {e}"))?;
        let frames: Vec<Frame> = rest
            .parts
            .iter()
            .map(|p| combine(&OBJECT_FRAME, &p.frame, OBJECT_SCALE))
            .collect();

        let anim_did = DataId::new(portalspace::TUNNEL_ANIMATION);
        let entry = dats
            .portal()
            .lookup(anim_did)
            .map_err(|e| format!("portal-space animation lookup: {e}"))?
            .ok_or_else(|| format!("animation 0x{:08X} is not in the portal", anim_did.raw()))?;
        let bytes = dats
            .portal()
            .read(&entry)
            .map_err(|e| format!("portal-space animation read: {e}"))?;
        let anim = Animation::parse(&bytes)
            .map_err(|e| format!("portal-space animation 0x{:08X}: {e}", anim_did.raw()))?;

        let level = dats.surface_level();
        let scene = build_dressed_scene(&inst, &[], &SceneParams::default(), |did, app| {
            load_material_routed(
                &mut {
                    // Item HH12a: see `doll.rs` — `parts_mut` holds both.
                    let d = dats.parts_mut();
                    PortalPool {
                        portal: d.portal,
                        highres: d.highres,
                    }
                },
                level,
                did,
                SurfaceOverride {
                    texture_swaps: Some(&app.texture_swaps),
                    palette: app
                        .shift_palette
                        .as_ref()
                        .map(|p| (p.0, p.1.as_slice(), p.2)),
                },
            )
        })
        .map_err(|e| format!("portal-space material: {e}"))?;

        Ok(Tunnel {
            scene,
            anim,
            frames,
            scales,
        })
    }

    /// Frame `i`'s hooks (`AnimFrame.hooks`), empty outside the record.
    pub fn hooks_of(&self, i: u32) -> &[ac_dat::animation::AnimHook] {
        self.anim
            .part_frames
            .get(i as usize)
            .map_or(&[][..], |f| &f.hooks[..])
    }

    /// Parts, i.e. what `set_part_transforms` is indexed by.
    pub fn parts(&self) -> usize {
        self.frames.len()
    }

    /// §3.10's pose write at `frame_number`, which the caller takes from
    /// [`crate::portalspace::PortalSpace::tunnel_frame`].
    ///
    /// Returns [`Posed::Kept`] when the index is outside the record — on which
    /// nothing is written and the previous pose stands, which is the law and
    /// not a shortcut.
    pub fn pose_at(&mut self, frame_number: f32) -> Posed {
        pose(
            &OBJECT_FRAME,
            &self.anim,
            frame_number,
            OBJECT_SCALE,
            &mut self.frames,
        )
    }

    /// The current pose as the `(model, rot)` pairs
    /// `StaticsRenderer::set_part_transforms` wants — the same two matrices the
    /// scene builder bakes for a static part, from the same two functions, so an
    /// animated part and a still one differ only in where the frame came from.
    pub fn transforms(&self) -> Vec<(Mat4, Mat4)> {
        self.frames
            .iter()
            .zip(&self.scales)
            .map(|(f, &s)| (convert::model_to_world_ac(f, s), convert::model_rotation(f)))
            .collect()
    }

    /// The current per-part world frames (a gate reads these to measure the
    /// turn without going through the device).
    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }
}

fn read_setup(dats: &mut Dats, did: DataId) -> Result<SetupModel, String> {
    let entry = dats
        .portal()
        .lookup(did)
        .map_err(|e| format!("setup 0x{:08X} lookup: {e}", did.raw()))?
        .ok_or_else(|| format!("setup 0x{:08X} is not in the portal", did.raw()))?;
    let bytes = dats
        .portal()
        .read(&entry)
        .map_err(|e| format!("setup 0x{:08X} read: {e}", did.raw()))?;
    SetupModel::parse(&bytes).map_err(|e| format!("setup 0x{:08X}: {e}", did.raw()))
}
