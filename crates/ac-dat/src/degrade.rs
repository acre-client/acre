//! `GfxObjDegradeInfo` records: the LOD table a GfxObj points at — and the
//! reason **a quarter of every dungeon's statics never draw**.
//!
//! Implemented from `specs/world/envcell.md` §3.13 (A·R98); the DID is named
//! by `specs/dat/gfxobj.md` §3.2 field 11, which used to call the record out
//! of scope.
//!
//! # Why a detail table decides visibility
//!
//! The table is trivial — a count and N × 20 bytes, one entry per level, each
//! naming a GfxObj DID and three distances (§3.13.1). What makes it
//! load-bearing is the **`[0, 0]` idiom**: a two-entry table whose level 0 has
//! `min = ideal = max = 0.0` and whose level 1 names GfxObj DID **0**. Level
//! 0's switch threshold works out to `0.0` under *every* bias, and the
//! quantity compared against it is `max(0, |d| − DegradeDistance)`, which is
//! `≥ 0` — so `x < 0.0` is false at every distance, at every bias and at every
//! `Render.DegradeDistance`. **Level 0 is unreachable; level 1 always wins;
//! its mesh is DID 0; and `CPhysicsPart::Draw` returns at
//! `gfxobj[deg_level] == NULL` before its first draw call.** There is no flag
//! anywhere: the object is created, positioned, lit and cross-celled exactly
//! like its neighbours and is skipped at the last instruction (§3.13.3).
//!
//! In the 2015 data set that is **153,793 of 597,863 EnvCell static placements
//! (25.7 %) over 113,669 cells**, plus 4,605 of 42,942 outdoor ones.
//!
//! # Two traps this module is shaped around
//!
//! * **The terminator is not the discriminator.** *Every* retail record's last
//!   entry is `(DID 0, mode 1, FLT_MAX, FLT_MAX, FLT_MAX)` — 4,131 of 4,131 in
//!   the 2015 portal and 4,126 of 4,126 in the 2013 one, no exception in
//!   either. "Past everything, draw nothing" is universal, so a reader who
//!   tests for a DID-0 entry marks every mesh in the game hidden. What
//!   distinguishes the hidden class is the **distances on level 0**.
//! * **The compared quantity is not the distance** (§3.13.2 step 3). The retail
//!   body computes `x = max(0, |d| − Render.DegradeDistance)` and stores it
//!   back over its own argument slot; a decompilation reads as though the raw
//!   distance were compared.
//!
//! # Scope
//!
//! Parsing and [`DegradeInfo::get_degrade`], which is a pure function of the
//! table and four scalars. Nothing here reads a camera, a preference file or a
//! frame: the caller supplies [`DegradeState`]. The **skip** those answers feed
//! is `ac_render::statics`', and it is a DRAW-time skip only — six of the
//! eleven hidden meshes carry a physics section and their collision must keep
//! working (§3.13.3/§3.13.5).

use crate::cursor::Cur;
use ac_types::DataId;

/// §3.13.1: the DID range these records occupy.
pub const DEGRADE_DID_BASE: u32 = 0x1100_0000;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DegradeError {
    #[error("record truncated: need {need} bytes at offset {off}, record is {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("parse consumed {consumed} of {have} bytes -- records are consumed exactly (§3.13.1)")]
    Surplus { consumed: usize, have: usize },
    #[error("num_degrades is 0 -- a table with no level has no mesh to name (§3.13.1)")]
    Empty,
}

type Result<T> = std::result::Result<T, DegradeError>;

/// §3.13.1: one LOD level — 20 bytes, five little-endian dwords, no padding.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DegradeLevel {
    /// The mesh to draw at this level, **or 0 for "draw nothing"**.
    ///
    /// `CPhysicsPart::LoadGfxObjArray` stores NULL in the part's `gfxobj[]`
    /// slot for it, by both of two roads: it compares the entry against the
    /// translation unit's `INVALID_DID` and stores NULL on equal, and the other
    /// arm calls `DBObj::Get` with DID 0, which is absent from both portal
    /// directories. The conclusion does not depend on `INVALID_DID`'s runtime
    /// value (§3.13.3).
    pub gfx: DataId,
    /// `degrade_mode` (`envcell.md` §3.13.1 entry `+0x04`): the part's
    /// **billboard** mode (§3.13.1a, A·R126) — 1 is a rigid mesh, 2–5 rotate
    /// the draw frame to face the viewer. `get_degrade` copies the selected
    /// level's value into `CPhysicsPart::deg_mode`; `CPhysicsPart::Always2D`
    /// reads **level 0's** copy straight from the record
    /// (`physics/collision.md` §3.8.1(e)). It does not affect the never-draw
    /// law, which is decided by the distances and the DID alone. Retail values
    /// (2015, per entry): {1: 13,501, 5: 573, 2: 259, 4: 11}.
    pub mode: u32,
    pub min_dist: f32,
    /// The switch threshold at bias 0.
    pub ideal_dist: f32,
    pub max_dist: f32,
}

impl DegradeLevel {
    /// Does this level draw nothing? (§3.13.3: "the selected level names DID 0"
    /// and "the scan fell all the way through" are the same condition, because
    /// DID 0 appears nowhere but the last entry — 0 exceptions in either set.)
    pub fn is_nodraw(&self) -> bool {
        self.gfx.raw() == 0
    }
}

/// §3.13.1: the whole record.
#[derive(Debug, Clone, PartialEq)]
pub struct DegradeInfo {
    /// Leading u32; equals the record's DataId (the `texture.md` §3.1
    /// envelope).
    pub id: DataId,
    /// One per level, in table order. Retail `num_degrades` is 2…7 and
    /// **never 1** (2015: {2: 1,240, 3: 587, 4: 1,527, 5: 677, 6: 90, 7: 10}).
    pub levels: Vec<DegradeLevel>,
}

/// The four runtime inputs §3.13.2 reads out of `Render` — supplied by the
/// caller so this crate reads no globals.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DegradeState {
    /// `degrades_disabled` (§3.13.4). **The reveal**: the first instruction of
    /// `get_degrade` is the load of this global, and when it is set the
    /// function returns level 0 and level 0's mode without looking at anything
    /// else — which resurrects every hidden object in the world.
    ///
    /// Retail sets it from exactly three call sites, all `CameraSet`'s:
    /// entering overhead **map mode** (`CameraViewMapMode`, numpad Enter) and
    /// `LookDown` while in it; leaving map mode clears it. `CreatureMode::
    /// Render` also sets it for the duration of the examine-avatar viewport and
    /// `SmartBox::SetNormalMode` restores a **saved** value.
    ///
    /// It is **not** the admin-vision mechanism: that is
    /// `ACCWeenieObject::SetHiddenAdmin`, a server property on a weenie, and a
    /// DAT cell static has no `ACCWeenieObject` at all.
    pub degrades_disabled: bool,
    /// `Render::s_rDegradeDistance` — the `Render.DegradeDistance` preference.
    /// Its `.data` init is 50.0 and `Render::Startup` overwrites it from
    /// `RenderConfig`.
    pub degrade_distance: f32,
    /// The bias: `Render::deg_mul` when `Render::auto_update_deg_mul` is set
    /// (its `.data` init is 1), else `Render::s_rUserSuppliedDegradeBias`.
    ///
    /// `bias = 0` means "switch at `ideal_dist`", `+1` stretches each level out
    /// to its `max_dist`, `−1` pulls it in to its `min_dist`.
    pub bias: f32,
    /// `Render::force_level`, `-1` for "not forced".
    ///
    /// **This arm is dead in the shipped client** and is modelled only so the
    /// selection is the whole of §3.13.2: the `.data` initialiser is −1, and a
    /// closed image-wide census of 4-byte absolute references to it finds
    /// `get_degrade` and nothing else in either build, so nothing ever writes
    /// it.
    pub force_level: i32,
}

impl Default for DegradeState {
    /// §3.13.5 step 2's **default arm** — no reveal, no forced level, bias 0,
    /// and the `Render.DegradeDistance` `.data` initialiser. That is enough for
    /// retail parity on the hidden class, because level 0's threshold is 0.0
    /// under every bias.
    fn default() -> Self {
        Self {
            degrades_disabled: false,
            degrade_distance: 50.0,
            bias: 0.0,
            force_level: -1,
        }
    }
}

impl DegradeInfo {
    /// Parse one stored record (§3.13.1). `UnPack` sizes the table as
    /// `count × 5 × 4 + 4`, so the record is consumed exactly; short reads and
    /// surplus bytes are errors.
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let short = |e: crate::cursor::Short| DegradeError::Truncated {
            off: e.off,
            need: e.need,
            have: e.have,
        };
        let id = DataId::new(c.u32().map_err(short)?);
        let num_degrades = c.u32().map_err(short)? as usize;
        if num_degrades == 0 {
            return Err(DegradeError::Empty);
        }
        let mut levels = Vec::with_capacity(num_degrades.min(c.left() / 20));
        for _ in 0..num_degrades {
            levels.push(DegradeLevel {
                gfx: DataId::new(c.u32().map_err(short)?),
                mode: c.u32().map_err(short)?,
                min_dist: c.f32().map_err(short)?,
                ideal_dist: c.f32().map_err(short)?,
                max_dist: c.f32().map_err(short)?,
            });
        }
        if c.off != b.len() {
            return Err(DegradeError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(Self { id, levels })
    }

    /// Re-encode to the stored bytes. The round trip is the recipe's primary
    /// oracle (§6.2 row X1): all 4,131 records of the 2015 portal and all 4,126
    /// of the 2013 one re-encode byte-exactly.
    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(self.levels.len() * 20 + 8);
        b.extend_from_slice(&self.id.raw().to_le_bytes());
        b.extend_from_slice(&(self.levels.len() as u32).to_le_bytes());
        for l in &self.levels {
            b.extend_from_slice(&l.gfx.raw().to_le_bytes());
            b.extend_from_slice(&l.mode.to_le_bytes());
            b.extend_from_slice(&l.min_dist.to_le_bytes());
            b.extend_from_slice(&l.ideal_dist.to_le_bytes());
            b.extend_from_slice(&l.max_dist.to_le_bytes());
        }
        b
    }

    /// `GfxObjDegradeInfo::get_degrade(distance, &level, &mode)` — §3.13.2, in
    /// its stated order. Returns `(level, mode)`.
    ///
    /// Every step here is pinned by direction and operand in the spec, not by
    /// the presence of a compare:
    ///
    /// 1. **`degrades_disabled` first**, before anything else is read: level 0,
    ///    and level 0's own mode.
    /// 2. `force_level != -1` → that level, **clamped to `len − 1`** (a dead
    ///    arm in the shipped client, §3.13.2).
    /// 3. `x = max(0, |distance| − degrade_distance)` — **not the distance**.
    /// 4. The scan runs from level 0 upward in one of two arms, selected by the
    ///    bias's own sign, and falling off the end yields `len − 1`.
    pub fn get_degrade(&self, distance: f32, st: &DegradeState) -> (usize, u32) {
        let last = self.levels.len() - 1;
        if st.degrades_disabled {
            return (0, self.levels[0].mode);
        }
        if st.force_level != -1 {
            let l = (st.force_level.max(0) as usize).min(last);
            return (l, self.levels[l].mode);
        }
        // §3.13.2 step 3. The `FST` that stores this back over the argument
        // slot is why a decompilation reads as though the raw distance were
        // compared; the select is against a literal 0.0f.
        let x = (distance.abs() - st.degrade_distance).max(0.0);
        for (i, l) in self.levels.iter().enumerate() {
            // §3.13.2 step 5. `bias >= 0` anchors on `max_dist`, `bias < 0` on
            // `ideal_dist`; at bias 0 both reduce to "switch at `ideal_dist`".
            let selected = if st.bias >= 0.0 {
                let threshold = l.ideal_dist - (l.ideal_dist - l.max_dist) * st.bias;
                x < threshold
            } else {
                let threshold = l.ideal_dist + (l.ideal_dist - l.min_dist) * st.bias;
                threshold > x
            };
            if selected {
                return (i, l.mode);
            }
        }
        (last, self.levels[last].mode)
    }

    /// Would a part drawn from this table be **skipped** at `distance`?
    /// §3.13.3's law: the selected level's GfxObj DID is 0, so
    /// `CPhysicsPart::Draw` returns before its first draw call.
    pub fn is_hidden_at(&self, distance: f32, st: &DegradeState) -> bool {
        let (level, _) = self.get_degrade(distance, st);
        self.levels[level].is_nodraw()
    }

    /// **The census predicate** (§6.2 row X2): is level 0's distance band
    /// `[0, 0]`? Eleven records in the 2015 portal answer true, ten in the 2013
    /// one — and those eleven meshes are what 153,793 EnvCell placements point
    /// at.
    ///
    /// This is the *shape* the spec counts, and it is deliberately separate
    /// from [`Self::is_never_drawn`], which is the *consequence*. The two agree
    /// on all 4,131 retail records of the 2015 set and all 4,126 of the 2013
    /// one, and `xtask parity degrades` asserts that they do rather than
    /// assuming it: a table with a zero band on level 0 and a real mesh on
    /// level 1 would be a shape neither the spec nor this client has seen, and
    /// it would draw.
    pub fn zero_band_level_0(&self) -> bool {
        let l0 = &self.levels[0];
        !l0.is_nodraw() && l0.min_dist == 0.0 && l0.ideal_dist == 0.0 && l0.max_dist == 0.0
    }

    /// Is this one of the **never-draw** tables — the `[0, 0]` idiom of
    /// §3.13.3? True iff no distance, bias or `DegradeDistance` can ever select
    /// a level with a real mesh.
    ///
    /// Derived the way the spec derives it rather than by sweeping: level 0's
    /// threshold is `0.0` under every bias while the compared `x` is `≥ 0`, so
    /// level 0 is unreachable — and if every level above it draws nothing, the
    /// part is skipped at every distance.
    pub fn is_never_drawn(&self) -> bool {
        self.zero_band_level_0() && self.levels[1..].iter().all(DegradeLevel::is_nodraw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(gfx: u32, mode: u32, min: f32, ideal: f32, max: f32) -> DegradeLevel {
        DegradeLevel {
            gfx: DataId::new(gfx),
            mode,
            min_dist: min,
            ideal_dist: ideal,
            max_dist: max,
        }
    }

    fn encode(id: u32, levels: &[DegradeLevel]) -> Vec<u8> {
        DegradeInfo {
            id: DataId::new(id),
            levels: levels.to_vec(),
        }
        .encode()
    }

    /// §3.13.3's worked table — `0x11000118`, the spawn-point marker's
    /// (§6.2 row X3).
    fn marker() -> DegradeInfo {
        DegradeInfo {
            id: DataId::new(0x1100_0118),
            levels: vec![
                level(0x0100_28CA, 1, 0.0, 0.0, 0.0),
                level(0, 1, f32::MAX, f32::MAX, f32::MAX),
            ],
        }
    }

    /// An ordinary table — §6.2 row X4's control, `0x11000D24`'s bands.
    fn ordinary() -> DegradeInfo {
        DegradeInfo {
            id: DataId::new(0x1100_0D24),
            levels: vec![
                level(0x0100_0001, 1, 25.0, 50.0, 75.0),
                level(0x0100_0002, 1, 75.0, 100.0, 150.0),
                level(0x0100_0003, 1, 150.0, 200.0, 300.0),
                level(0, 1, f32::MAX, f32::MAX, f32::MAX),
            ],
        }
    }

    #[test]
    fn a_record_round_trips_through_the_stored_bytes() {
        let m = marker();
        let b = m.encode();
        // §3.13.1: `count × 5 × 4 + 4` -- the `UnPack` sizing, plus the leading
        // DID envelope.
        assert_eq!(b.len(), 2 * 5 * 4 + 4 + 4);
        assert_eq!(DegradeInfo::parse(&b).unwrap(), m);
        assert_eq!(DegradeInfo::parse(&b).unwrap().encode(), b);
    }

    #[test]
    fn a_record_is_consumed_exactly() {
        let mut b = encode(0x1100_0118, &marker().levels);
        b.push(0);
        assert!(matches!(
            DegradeInfo::parse(&b),
            Err(DegradeError::Surplus { .. })
        ));
        let b = encode(0x1100_0118, &marker().levels);
        assert!(matches!(
            DegradeInfo::parse(&b[..b.len() - 1]),
            Err(DegradeError::Truncated { .. })
        ));
    }

    /// The whole point of §3.13: level 0 is unreachable at **every** distance,
    /// **every** bias and **every** `DegradeDistance`, so the mesh never draws.
    /// This is §6.2 row X4's sweep, in miniature.
    #[test]
    fn the_zero_band_table_never_selects_its_mesh() {
        let m = marker();
        for &d in &[0.0f32, 0.001, 1.0, 10.0, 50.0, 50.001, 1e3, 1e6, 1e9] {
            for &bias in &[-1.0f32, -0.5, -1e-6, 0.0, 1e-6, 0.5, 1.0] {
                for &dd in &[0.0f32, 1.0, 25.0, 50.0, 100.0, 1e6] {
                    let st = DegradeState {
                        degrade_distance: dd,
                        bias,
                        ..Default::default()
                    };
                    let (level, _) = m.get_degrade(d, &st);
                    assert_eq!(level, 1, "d={d} bias={bias} dd={dd}");
                    assert!(m.is_hidden_at(d, &st));
                }
            }
        }
        assert!(m.is_never_drawn());
    }

    /// **The control that makes the sweep above mean something.** Without it a
    /// model that always returned the last level would pass: an ordinary table
    /// must pick level 0 up close and the DID-0 terminator far away.
    #[test]
    fn an_ordinary_table_selects_by_distance() {
        let o = ordinary();
        let st = DegradeState::default();
        assert_eq!(o.get_degrade(0.0, &st).0, 0);
        assert!(!o.is_hidden_at(0.0, &st));
        // `x = max(0, d - 50)`, so the level-0 band reaches out to 100 m.
        assert_eq!(o.get_degrade(99.0, &st).0, 0);
        assert_eq!(o.get_degrade(101.0, &st).0, 1);
        assert_eq!(o.get_degrade(1e9, &st).0, 3);
        assert!(o.is_hidden_at(1e9, &st));
        assert!(!o.is_never_drawn());
    }

    /// The compared quantity is `max(0, |d| - DegradeDistance)`, **not** the
    /// distance -- so raising the preference pushes every switch out by it, and
    /// the sign of the distance does not matter.
    #[test]
    fn the_compared_quantity_is_biased_by_the_preference() {
        let o = ordinary();
        let far = DegradeState {
            degrade_distance: 150.0,
            ..Default::default()
        };
        assert_eq!(o.get_degrade(199.0, &far).0, 0);
        assert_eq!(o.get_degrade(201.0, &far).0, 1);
        let st = DegradeState::default();
        assert_eq!(o.get_degrade(-101.0, &st).0, o.get_degrade(101.0, &st).0);
    }

    /// Bias +1 stretches each level to its `max_dist`, -1 pulls it in to its
    /// `min_dist` -- and the two arms anchor on different fields.
    #[test]
    fn the_bias_stretches_and_shrinks_the_bands() {
        let o = ordinary();
        let out = DegradeState {
            bias: 1.0,
            ..Default::default()
        };
        // level 0 now reaches its max_dist of 75 -> 125 m of real distance.
        assert_eq!(o.get_degrade(124.0, &out).0, 0);
        assert_eq!(o.get_degrade(126.0, &out).0, 1);
        let inw = DegradeState {
            bias: -1.0,
            ..Default::default()
        };
        // level 0 pulls in to its min_dist of 25 -> 75 m.
        assert_eq!(o.get_degrade(74.0, &inw).0, 0);
        assert_eq!(o.get_degrade(76.0, &inw).0, 1);
    }

    /// §3.13.4: the reveal returns level 0 **and level 0's mode**, before any
    /// distance is looked at.
    #[test]
    fn degrades_disabled_resurrects_the_hidden_mesh() {
        let m = marker();
        let st = DegradeState {
            degrades_disabled: true,
            ..Default::default()
        };
        assert_eq!(m.get_degrade(1e9, &st), (0, 1));
        assert!(!m.is_hidden_at(1e9, &st));
    }

    /// The forced arm clamps to the last level rather than indexing past it.
    #[test]
    fn a_forced_level_is_clamped() {
        let o = ordinary();
        let st = |l| DegradeState {
            force_level: l,
            ..Default::default()
        };
        assert_eq!(o.get_degrade(0.0, &st(2)).0, 2);
        assert_eq!(o.get_degrade(0.0, &st(99)).0, 3);
    }

    /// **The terminator is not the discriminator.** Every retail table ends
    /// with a DID-0 entry, so "has a DID-0 level" marks every mesh in the game;
    /// only the level-0 band separates the hidden class.
    #[test]
    fn an_ordinary_table_is_not_never_drawn_despite_its_did_zero_terminator() {
        let o = ordinary();
        assert!(o.levels.last().unwrap().is_nodraw());
        assert!(!o.is_never_drawn());
        assert!(marker().levels.last().unwrap().is_nodraw());
        assert!(marker().is_never_drawn());
    }

    #[test]
    fn an_empty_table_is_rejected() {
        let mut b = Vec::new();
        b.extend_from_slice(&0x1100_0001u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(DegradeInfo::parse(&b), Err(DegradeError::Empty));
    }
}
