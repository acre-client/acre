//! Per-part selection lighting — `render/lighting.md` §3.6.10 (A·R166): the
//! `CPhysicsPart` override that retail's two selection effects drive, and the
//! paperdoll's flash (`ui/panels.md` §6.28.5).
//!
//! `CPhysicsPart::SetLighting(lum, dif)` gives the part a private, DEFAULT-constructed
//! `CMaterial` and writes `Emissive.rgb = lum`, `Diffuse.rgb = dif`; its `Ambient` stays
//! white and no alpha is touched. The two floats are a `(luminosity, diffuse)` PAIR —
//! `LIGHT_*_MIN` / `LIGHT_*_MAX` are the retail symbols, and not a range. Everything is
//! immediate: no duration, no hook, no ramp.
//!
//! Two behaviours are reproduced on purpose, because they change what the player sees:
//! `SetLighting` returns early on an equal pair, and `RestoreLighting`'s ordinary arm drops
//! the material WITHOUT resetting the cached pair — so a restore taken while the pair still
//! reads HIGH makes the next HIGH a no-op (§3.6.10's stale-field trap).
//!
//! What a held material does to the draw is `ac_render::statics::StaticsRenderer::set_part_material`.

/// `LIGHT_HIGH_MIN` / `LIGHT_HIGH_MAX` — the HIGH state's `(luminosity, diffuse)`.
pub const LIGHT_HIGH: (f32, f32) = (0.99, 1.0);
/// `LIGHT_LOW_MIN` / `LIGHT_LOW_MAX` — the LOW state's `(luminosity, diffuse)`.
pub const LIGHT_LOW: (f32, f32) = (0.0, 0.35);
/// `SELECTION_FLIP_TIME`, an `f64` — both drivers' flip interval, in seconds.
pub const SELECTION_FLIP_TIME: f64 = 0.2;

/// One `CPhysicsPart`'s lighting fields: `curTranslucency` / `curDiffuse` /
/// `curLuminosity` and whether it holds a private material. A GfxObj never carries a
/// material (§3.6.10's census), so the defaults are `0.0 / 1.0 / 0.0` and no material.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartLight {
    cur_translucency: f32,
    cur_diffuse: f32,
    cur_luminosity: f32,
    /// The private material's `(Emissive.rgb, Diffuse.rgb)` while one is held.
    material: Option<(f32, f32)>,
}

impl Default for PartLight {
    fn default() -> PartLight {
        PartLight {
            cur_translucency: 0.0,
            cur_diffuse: 1.0,
            cur_luminosity: 0.0,
            material: None,
        }
    }
}

impl PartLight {
    /// The private material the part's subsets draw with, `(luminosity, diffuse)`.
    pub fn material(&self) -> Option<(f32, f32)> {
        self.material
    }

    /// The cached pair — what `SetLighting`'s early return compares against.
    pub fn cur_pair(&self) -> (f32, f32) {
        (self.cur_luminosity, self.cur_diffuse)
    }

    /// `CPhysicsPart::SetLighting(lum, dif)`. Returns whether anything was written.
    pub fn set_lighting(&mut self, lum: f32, dif: f32) -> bool {
        if lum == self.cur_luminosity && dif == self.cur_diffuse {
            return false;
        }
        self.cur_diffuse = dif;
        self.cur_luminosity = lum;
        // `CurSettingsAreDefault` against the GfxObj's (absent ⇒ 0 / 1 / 0) material.
        self.material = if self.cur_translucency == 0.0
            && self.cur_diffuse == 1.0
            && self.cur_luminosity == 0.0
        {
            None
        } else {
            // `CopyMaterial` (a no-op when one is already private), then the two
            // `Simple` setters.
            Some((lum, dif))
        };
        true
    }

    /// `CPhysicsPart::SetLuminosity(v)` (`render/sky.md` §3.6.1) — what
    /// `physics/animation.md` §3.4.4's hook types 3 and 5 reach. Gate (c): an equal
    /// field returns; then the field; gate (d): at the defaults the private material
    /// is released, otherwise `CopyMaterial()` (a no-op while one is held, the
    /// GfxObj's absent material ⇒ `0.0 / 1.0` when not) then
    /// `SetLuminositySimple(v)` — `Emissive.rgb` alone. The SAME fields
    /// [`Self::set_lighting`] writes: the selection blink and a hook share them, and
    /// the last write wins. Returns whether anything was written.
    pub fn set_luminosity(&mut self, v: f32) -> bool {
        if v == self.cur_luminosity {
            return false;
        }
        self.cur_luminosity = v;
        self.material = if self.cur_settings_are_default() {
            None
        } else {
            let (_, dif) = self.material.unwrap_or((0.0, 1.0));
            Some((v, dif))
        };
        true
    }

    /// `CPhysicsPart::SetDiffusion(v)` (§3.6.1) — hook types 4 and 6: the same gates,
    /// `SetDiffuseSimple(v)` — `Diffuse.rgb` alone.
    pub fn set_diffusion(&mut self, v: f32) -> bool {
        if v == self.cur_diffuse {
            return false;
        }
        self.cur_diffuse = v;
        self.material = if self.cur_settings_are_default() {
            None
        } else {
            let (lum, _) = self.material.unwrap_or((0.0, 1.0));
            Some((lum, v))
        };
        true
    }

    /// `CurSettingsAreDefault` against the GfxObj's (absent ⇒ 0 / 1 / 0) material.
    fn cur_settings_are_default(&self) -> bool {
        self.cur_translucency == 0.0 && self.cur_diffuse == 1.0 && self.cur_luminosity == 0.0
    }

    /// `CPhysicsPart::RestoreLighting`: the GfxObj's translucency (0.0) against
    /// `curTranslucency`. Equal — always, since this family never writes it — drops the
    /// material and writes NOTHING else; different tail-calls `SetLighting(0.0, 1.0)`.
    pub fn restore(&mut self) {
        if self.cur_translucency == 0.0 {
            self.material = None;
        } else {
            self.set_lighting(0.0, 1.0);
        }
    }
}

/// One `CPhysicsObj`'s parts, in part-array order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObjLight {
    pub parts: Vec<PartLight>,
}

impl ObjLight {
    /// Match the part array's length, keeping every existing part's state.
    pub fn resize(&mut self, parts: usize) {
        self.parts.resize(parts, PartLight::default());
    }

    /// `CPhysicsObj::SetLighting` → `CPartArray::SetLightingInternal`: every part.
    pub fn set_lighting(&mut self, lum: f32, dif: f32) {
        for p in &mut self.parts {
            p.set_lighting(lum, dif);
        }
    }

    /// `CPhysicsObj::SetPartLighting(index, lum, dif)`: 1 when the index is in range, 0
    /// otherwise.
    pub fn set_part_lighting(&mut self, index: usize, lum: f32, dif: f32) -> bool {
        match self.parts.get_mut(index) {
            Some(p) => {
                p.set_lighting(lum, dif);
                true
            }
            None => false,
        }
    }

    /// `CPhysicsObj::RestoreLighting`: every part.
    pub fn restore(&mut self) {
        for p in &mut self.parts {
            p.restore();
        }
    }

    /// Each part's held material, the renderer's input.
    pub fn materials(&self) -> Vec<Option<(f32, f32)>> {
        self.parts.iter().map(PartLight::material).collect()
    }
}

/// **Item LG1 (U39), CLONE2** — `physics/animation.md` §3.4.4's hook types 3/4/5/6 write
/// `CPartArray::Set{Luminosity,Diffusion,PartLuminosity,PartDiffusion}Internal`, i.e.
/// `CPhysicsPart::SetLuminosity` / `SetDiffusion` per part (`render/sky.md` §3.6.1) — the
/// SAME `curLuminosity` / `curDiffuse` and the same private `CMaterial`
/// `CPhysicsPart::SetLighting` writes for the selection effects (`render/lighting.md`
/// §3.6.10). So an object's parts have ONE light state, `light`, every driver writes it and
/// the last write wins. `lit` is each part's pair as the effects' record holds it; `last`
/// what was last handed on, so a pair reaches `light` only when the hook CHANGED it — a hook
/// that has stopped writing does not overwrite a later selection flip. The one body for
/// every object: the world's (`App::forward_hook_lighting`) and a `CreatureMode` clone's
/// (`Doll::prepare`). Returns whether a part's material state was written.
pub fn forward_hook_lighting(
    last: &mut Vec<(f32, f32)>,
    lit: &[(f32, f32)],
    light: &mut ObjLight,
) -> bool {
    last.resize(lit.len(), (0.0, 1.0));
    let mut wrote = false;
    for (i, (&(lum, dif), prev)) in lit.iter().zip(last.iter_mut()).enumerate() {
        if (lum, dif) == *prev {
            continue;
        }
        if light.parts.len() < lit.len() {
            light.resize(lit.len());
        }
        if lum != prev.0 {
            wrote |= light.parts[i].set_luminosity(lum);
        }
        if dif != prev.1 {
            wrote |= light.parts[i].set_diffusion(dif);
        }
        *prev = (lum, dif);
    }
    wrote
}

/// `GetSelectionMaskFromObject`'s answer for the player's own id — the whole figure.
pub const WHOLE_FIGURE: u32 = 0x7FFF_FFFF;

/// `GetSelectionMaskFromObject`'s ten `(mask, region bit)` queries, in body order
/// (`0x404` twice — a harmless duplicate).
pub const SELECTION_QUERIES: [(u32, u32); 10] = [
    (0x404, 0x4),
    (0x2040, 0x40),
    (0x4080, 0x80),
    (0x100, 0x100),
    (0x202, 0x2),
    (0x808, 0x8),
    (0x1010, 0x10),
    (0x20, 0x20),
    (0x404, 0x4),
    (0x1, 0x1),
];

/// `ApplyPartSelectionLighting`'s seventeen part indices, in body order, keyed by the
/// region bits each rung tests (the armour halves are unreachable but tested).
pub const PART_SELECTION: [(u32, &[usize]); 9] = [
    (0x1, &[0x10]),
    (0x2 | 0x200, &[9]),
    (0x4 | 0x400, &[0]),
    (0x8 | 0x800, &[0xA, 0xD]),
    (0x10 | 0x1000, &[0xB, 0xE]),
    (0x40 | 0x2000, &[1, 5]),
    (0x80 | 0x4000, &[2, 6]),
    (0x20, &[0xC, 0xF]),
    (0x100, &[3, 7, 4, 8]),
];

/// `gmPaperDollUI::GetSelectionMaskFromObject(id)`: the player ⇒ the whole figure;
/// otherwise the region bit of every query whose top layer (`GetUpperInvObj`) IS `id`.
pub fn selection_mask_from_object(id: u32, player: u32, upper_inv_obj: impl Fn(u32) -> u32) -> u32 {
    if id == player {
        return WHOLE_FIGURE;
    }
    SELECTION_QUERIES
        .iter()
        .filter(|(mask, _)| upper_inv_obj(*mask) == id)
        .fold(0, |m, (_, bit)| m | bit)
}

/// `gmPaperDollUI::ApplyPartSelectionLighting(mask, lum, dif)`.
pub fn apply_part_selection_lighting(obj: &mut ObjLight, mask: u32, (lum, dif): (f32, f32)) {
    if mask == WHOLE_FIGURE {
        obj.set_lighting(lum, dif);
        return;
    }
    for (bits, parts) in PART_SELECTION {
        if mask & bits != 0 {
            for &p in parts {
                obj.set_part_lighting(p, lum, dif);
            }
        }
    }
}

/// The paperdoll's flash state — `m_cFlipCount`, `m_timeNextFlip`, `m_selectionMask`, and
/// whether global message 3 is registered (`ui/panels.md` §6.28.5).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DollFlash {
    pub flip_count: u32,
    pub next_flip: f64,
    pub mask: u32,
    pub registered: bool,
}

impl DollFlash {
    /// `BeginPartSelectionLighting`: a zero mask arms nothing; otherwise the count goes to
    /// 1 and the next flip to `cur_time` with NO addition, and — inside the
    /// `m_pInventoryObject != NULL` guard — the doll is restored first and message 3 is
    /// registered. With no doll the counter is armed and never ticks.
    pub fn begin(&mut self, mask: u32, now: f64, doll: Option<&mut ObjLight>) {
        if mask == 0 {
            return;
        }
        self.mask = mask;
        self.flip_count = 1;
        self.next_flip = now;
        if let Some(o) = doll {
            o.restore();
            self.registered = true;
        }
    }

    /// `UpdatePartSelectionLighting` on the per-frame tick: while the count is non-zero
    /// and the flip is due, HIGH, then LOW 0.2 s later, then `End` (restore, clear the
    /// count and the mask, unregister) 0.2 s after that. Returns whether a rung ran.
    pub fn update(&mut self, now: f64, doll: &mut ObjLight) -> bool {
        if !self.registered || self.flip_count == 0 || self.next_flip > now {
            return false;
        }
        match self.flip_count {
            1 | 2 => {
                let pair = if self.flip_count == 1 {
                    LIGHT_HIGH
                } else {
                    LIGHT_LOW
                };
                apply_part_selection_lighting(doll, self.mask, pair);
                self.flip_count += 1;
                self.next_flip = now + SELECTION_FLIP_TIME;
            }
            _ => {
                doll.restore();
                self.flip_count = 0;
                self.mask = 0;
                self.registered = false;
            }
        }
        true
    }
}

/// `UIElement_SmartBoxWrapper::SearchReason` (`ui/panels.md` §6.24.1) — the value IS the
/// priority.
pub mod sr {
    pub const NONE: u32 = 0;
    pub const MOUSE_OVER: u32 = 1;
    pub const SELECT: u32 = 2;
    pub const EXAMINE: u32 = 3;
    pub const USE: u32 = 4;
    pub const DROP: u32 = 5;
    pub const DRAG: u32 = 6;
    pub const TARGETED_USE: u32 = 7;
}

/// One `CPhysicsObj` lighting call the 3D-view blink makes on an object id.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LightOp {
    /// `CPhysicsObj::RestoreLighting` (`LM_RESTORE_LIGHTING`).
    Restore,
    /// `CPhysicsObj::SetLighting(lum, dif)` — `LM_LOW_LIGHTING` / `LM_HIGH_LIGHTING`.
    Set((f32, f32)),
}

/// The 3D view's selection blink (`ui/panels.md` §6.24.4 step 2, A·R168):
/// `m_cFlipCount`, `m_timeNextFlip` and `m_iidSelectedObject` — despite the name, the
/// last id the wrapper was told about, hover answers included.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Blink {
    pub flip_count: u32,
    pub next_flip: f64,
    pub selected: u32,
}

impl Blink {
    /// `RecvNotice_SmartBoxObjectFound` for one answer, after step 1's acceptance filter
    /// (a rejected or missed pick arrives as `id 0`): the id compare first — CHANGED and
    /// NON-ZERO — then, inside CHANGED only, the restore of the previous object if a blink
    /// is counting; a zero id stops there; a reason below `sr_Select` skips the HIGH and
    /// the arm; otherwise HIGH on the new object, count 1, next flip `now + 0.2` (whether
    /// or not the object resolves). `m_iidSelectedObject` is written on the CHANGED path
    /// only. Returns the lighting calls, in body order.
    pub fn found(&mut self, id: u32, reason: u32, now: f64) -> Vec<(u32, LightOp)> {
        let changed = id != self.selected;
        let mut ops = Vec::new();
        if changed && self.flip_count != 0 {
            ops.push((self.selected, LightOp::Restore));
            self.flip_count = 0;
        }
        if id != 0 && reason >= sr::SELECT {
            ops.push((id, LightOp::Set(LIGHT_HIGH)));
            self.flip_count = 1;
            self.next_flip = now + SELECTION_FLIP_TIME;
        }
        if changed {
            self.selected = id;
        }
        ops
    }

    /// `Global_Loop`'s blink tick (global message 3, before its hover arm): while the
    /// count is non-zero and the flip is due, the count goes up; below 5 the timer rearms
    /// 0.2 s out and `ApplyLighting(m_iidSelectedObject, LM_LOW + (count & 1))`; at 5 the
    /// count is zeroed and the object restored.
    pub fn tick(&mut self, now: f64) -> Option<(u32, LightOp)> {
        if self.flip_count == 0 || self.next_flip > now {
            return None;
        }
        let count = self.flip_count + 1;
        if count < 5 {
            self.flip_count = count;
            self.next_flip = now + SELECTION_FLIP_TIME;
            let pair = if count & 1 == 1 {
                LIGHT_HIGH
            } else {
                LIGHT_LOW
            };
            Some((self.selected, LightOp::Set(pair)))
        } else {
            self.flip_count = 0;
            Some((self.selected, LightOp::Restore))
        }
    }
}

impl ObjLight {
    /// Does any part hold a private material?
    pub fn any_material(&self) -> bool {
        self.parts.iter().any(|p| p.material.is_some())
    }
}

/// `ApplyLighting` / the handler's HIGH through `CObjectMaint::GetObjectA`: `parts` is the
/// object's part count when it is drawn, `None` when it does not resolve — then nothing is
/// applied. The object's state persists in `lights` (its cached pairs are what §3.6.10's
/// stale-field trap reads). Returns whether anything was applied.
pub fn apply_light_op(
    lights: &mut std::collections::HashMap<u32, ObjLight>,
    gid: u32,
    op: LightOp,
    parts: Option<usize>,
) -> bool {
    let Some(n) = parts.filter(|&n| n > 0) else {
        return false;
    };
    let l = lights.entry(gid).or_default();
    l.resize(n);
    match op {
        LightOp::Restore => l.restore(),
        LightOp::Set((lum, dif)) => l.set_lighting(lum, dif),
    }
    true
}

/// Hand an object's held part materials to its renderer object — every part, `None`
/// dropping one. Returns the slots written.
pub fn push_object(
    r: &mut ac_render::statics::StaticsRenderer,
    queue: &wgpu::Queue,
    object: usize,
    light: &ObjLight,
) -> usize {
    light
        .parts
        .iter()
        .enumerate()
        .map(|(i, p)| r.set_part_material(queue, object, i, p.material()))
        .sum()
}

#[cfg(test)]
mod blink_tests {
    use super::*;

    const A: u32 = 0x8000_0001;
    const B: u32 = 0x8000_0002;

    /// §6.24.4's timeline with the pointer resting: HIGH, LOW 0.2, HIGH 0.4, LOW 0.6,
    /// restore 0.8 — and the same-id hover answer every frame changes nothing.
    #[test]
    fn a_click_with_the_pointer_resting_blinks_five_states() {
        let mut b = Blink::default();
        assert_eq!(
            b.found(A, sr::SELECT, 1.0),
            vec![(A, LightOp::Set(LIGHT_HIGH))]
        );
        let mut seen: Vec<(f64, (u32, LightOp))> = Vec::new();
        for k in 1..=40 {
            let t = 1.0 + 0.025 * f64::from(k);
            if let Some(op) = b.tick(t) {
                seen.push((t - 1.0, op));
            }
            assert!(b.found(A, sr::MOUSE_OVER, t).is_empty(), "same id: no-op");
        }
        // Each flip lands on the first frame at or past its due time, and re-arms from
        // THAT time (frames 25 ms apart): every gap is 0.2 s plus at most one frame.
        let times: Vec<f64> = seen.iter().map(|s| s.0).collect();
        assert_eq!(times.len(), 4, "{times:?}");
        let mut prev = 0.0;
        for got in &times {
            let gap = got - prev;
            assert!((0.2 - 1e-9..0.2 + 0.026).contains(&gap), "{times:?}");
            prev = *got;
        }
        assert_eq!(
            seen.iter().map(|s| s.1).collect::<Vec<_>>(),
            vec![
                (A, LightOp::Set(LIGHT_LOW)),
                (A, LightOp::Set(LIGHT_HIGH)),
                (A, LightOp::Set(LIGHT_LOW)),
                (A, LightOp::Restore),
            ]
        );
        assert_eq!(b.flip_count, 0);
    }

    /// A hover onto another object (or a miss) mid-blink restores the first and lights
    /// nothing; a hover that changes id when no blink runs restores nothing.
    #[test]
    fn a_hover_onto_another_object_truncates_the_blink() {
        let mut b = Blink::default();
        b.found(A, sr::SELECT, 0.0);
        b.tick(0.2);
        assert_eq!(b.found(B, sr::MOUSE_OVER, 0.3), vec![(A, LightOp::Restore)]);
        assert_eq!(b.flip_count, 0);
        assert_eq!(b.tick(0.4), None);
        assert!(
            b.found(0, sr::MOUSE_OVER, 0.5).is_empty(),
            "no blink to cancel"
        );
        assert_eq!(b.selected, 0);
    }

    /// A second select on the blinking object re-arms with no restore; a select of a
    /// different object while one blinks restores it first, then lights the new one.
    #[test]
    fn a_reselect_rearms_and_a_new_select_moves_the_blink() {
        let mut b = Blink::default();
        b.found(A, sr::SELECT, 0.0);
        assert_eq!(
            b.found(A, sr::SELECT, 0.1),
            vec![(A, LightOp::Set(LIGHT_HIGH))]
        );
        assert_eq!((b.flip_count, b.next_flip), (1, 0.1 + SELECTION_FLIP_TIME));
        assert_eq!(
            b.found(B, sr::EXAMINE, 0.15),
            vec![(A, LightOp::Restore), (B, LightOp::Set(LIGHT_HIGH))]
        );
        assert_eq!(b.selected, B);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §3.6.10: an equal pair writes nothing; a non-default pair takes a material; the
    /// default pair drops it.
    #[test]
    fn set_lighting_is_immediate_and_returns_on_an_equal_pair() {
        let mut p = PartLight::default();
        assert!(
            !p.set_lighting(0.0, 1.0),
            "the default pair is already cached"
        );
        assert!(p.set_lighting(0.99, 1.0));
        assert_eq!(p.material(), Some((0.99, 1.0)));
        assert!(!p.set_lighting(0.99, 1.0), "equal pair: nothing written");
        assert!(p.set_lighting(0.0, 0.35));
        assert_eq!(p.material(), Some((0.0, 0.35)));
        assert!(p.set_lighting(0.0, 1.0));
        assert_eq!(p.material(), None);
    }

    /// The stale-field trap: a restore keeps the HIGH pair cached, so the next HIGH is a
    /// no-op and the part does not light.
    #[test]
    fn a_restore_leaves_the_pair_stale() {
        let mut p = PartLight::default();
        p.set_lighting(0.99, 1.0);
        p.restore();
        assert_eq!(p.material(), None);
        assert_eq!(p.cur_pair(), (0.99, 1.0), "the fields lie");
        assert!(!p.set_lighting(0.99, 1.0), "the next HIGH is a no-op");
        assert_eq!(p.material(), None, "…and the part stays unlit");
    }

    /// §6.28.5's timeline: HIGH at the first tick (0.0), LOW at +0.2, restore at +0.4, on
    /// exactly the table's parts.
    #[test]
    fn the_doll_flash_is_high_low_restore() {
        let mut doll = ObjLight::default();
        doll.resize(34);
        let mut f = DollFlash::default();
        f.begin(0x2, 10.0, Some(&mut doll));
        assert!(f.update(10.0, &mut doll), "flip 1 is due at once");
        assert_eq!(doll.parts[9].material(), Some(LIGHT_HIGH));
        assert!(doll
            .parts
            .iter()
            .enumerate()
            .all(|(i, p)| i == 9 || p.material().is_none()));
        assert!(!f.update(10.1, &mut doll));
        assert!(f.update(10.2, &mut doll));
        assert_eq!(doll.parts[9].material(), Some(LIGHT_LOW));
        assert!(f.update(10.4, &mut doll));
        assert_eq!(doll.parts[9].material(), None);
        assert_eq!((f.flip_count, f.mask, f.registered), (0, 0, false));
        assert!(!f.update(11.0, &mut doll));
    }

    /// With no doll object the counter arms and never ticks; the whole-figure mask lights
    /// every part.
    #[test]
    fn no_doll_never_ticks_and_the_player_lights_the_whole_figure() {
        let mut doll = ObjLight::default();
        doll.resize(34);
        let mut f = DollFlash::default();
        f.begin(WHOLE_FIGURE, 0.0, None);
        assert_eq!(f.flip_count, 1);
        assert!(!f.update(1.0, &mut doll));
        f.begin(WHOLE_FIGURE, 1.0, Some(&mut doll));
        f.update(1.0, &mut doll);
        assert!(doll.parts.iter().all(|p| p.material() == Some(LIGHT_HIGH)));
        assert_eq!(selection_mask_from_object(7, 7, |_| 0), WHOLE_FIGURE);
        assert_eq!(
            selection_mask_from_object(5, 7, |m| if m == 0x202 { 5 } else { 7 }),
            0x2
        );
    }
}
