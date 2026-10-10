//! The `CHAR_GEN` record — `specs/dat/chargen.md`, the whole of it.
//!
//! One record in `client_portal.dat` (`0x0E000002`, 69,469 bytes, byte-identical
//! in the 2013 and 2015 sets) holds **everything character creation knows**: the
//! playable heritages, their attribute and skill credit budgets, their
//! professions, their start areas, and — per heritage *and* gender — the whole
//! appearance model down to individual hair styles and clothing tables.
//!
//! This module owns the **grammar** and nothing else. It carries no gameplay
//! meaning: which heritage is legal, what a credit buys, how a template is
//! fitted — all of that is `ac_character::chargen` over `ui/frontend.md` §6.6.
//!
//! Three things a reader has to get right, all of them §3:
//!
//! 1. **Nothing self-aligns.** The archive this record is read through is not
//!    word-aligned, so `CheckAlignment(4)` is a no-op everywhere *except*
//!    inside the [`ObjDesc`] wrapper (§3.2), which switches alignment on for
//!    the duration and back off afterwards.
//! 2. **The header is the DID twice** (§3.1) and there is **no data-category
//!    word**: the third word of the record is the start-area count.
//! 3. **The packed-DID writer's short-form threshold is `0x4000`, not the
//!    reader's `0x8000`** (§3.2). Values in `[0x4000, 0x7FFF]` are
//!    representable two ways and retail always writes the long one, so a
//!    re-packer that picks the shortest legal form produces a different byte
//!    string that still reads back correctly. That is exactly how the spec
//!    found it, on a single GfxObj part id of `0x010047F6`, and it is why
//!    [`CharGenData::encode`] is a *byte-exact* re-encode rather than a
//!    plausible one.
//!
//! The `ObjDesc`s embedded here are byte-identical to the ones on the wire
//! (`net/messages-inbound.md` §3.7.3) and land in the same runtime model
//! `dat/clothing.md` §3.5 defines — [`crate::clothing::ObjDesc`] — so the
//! appearance pipeline has one type and not two. `clothing.md` §3.5's *"a DAT
//! never stores an ObjDesc"* is about the CLOTHING table specifically; **this
//! record does**.
//!
//! Verified by `cargo xtask parity dat-chargen` (`chargen.md` §6 `[D2]`/`[D3]`).

use crate::clothing::{AnimPartChange, ObjDesc, Subpalette, TextureMapChange};
use crate::cursor::{Cur, Short};
use crate::uiprims::{
    cu32, parse_ihash, pstr_a, put_cu32, put_ihash, put_pstr_a, IHash, UiDatError,
};
use ac_types::DataId;

/// §1: the single DID the record lives at, portal-routed (`dataid.md` §3.3
/// game DB type `CHAR_GEN` 0x10000002, UNIQUEDB enum `0x0E`).
pub const CHAR_GEN_DID: u32 = 0x0E00_0002;

/// §3.2 / `messages-inbound.md` §3.7.3: the `ObjDesc` wire version byte.
const OBJDESC_VERSION: u8 = 0x11;

/// The DID-range bases the packed DIDs inside an `ObjDesc` are relative to
/// (`messages-inbound.md` §3.7.2; `dataid.md` §3.1's ranges).
mod did_base {
    pub const GFX_OBJ: u32 = 0x0100_0000;
    pub const PALETTE: u32 = 0x0400_0000;
    pub const SURFACE_TEXTURE: u32 = 0x0500_0000;
}

#[derive(Debug, thiserror::Error)]
pub enum ChargenError {
    /// The shared interface-DAT primitives §3 names outright: `cu32`, the
    /// intrusive hash and `PStringBase<char>` (`uilayout.md` §3.1).
    #[error("{0}")]
    Prim(#[from] UiDatError),
    #[error("short read at {off}: need {need} of {have}")]
    Short {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("record consumed {consumed} of {have} bytes -- exact consumption required (§6)")]
    Surplus { consumed: usize, have: usize },
    #[error("header DID 0x{found:08X} != 0x{expected:08X} (§3.1: the DID, twice)")]
    WrongDataId { found: u32, expected: u32 },
    #[error("ObjDesc version 0x{0:02X}, expected 0x11 (§3.2)")]
    BadObjDescVersion(u8),
    #[error("ObjDesc alignment pad at {off} is 0x{byte:02X}, not zero (§3.2)")]
    NonZeroPad { off: usize, byte: u8 },
    #[error(
        "DID 0x{id:08X} is 0x{delta:08X} past base 0x{base:08X} -- outside the packed form (§3.2)"
    )]
    UnpackableDid { id: u32, base: u32, delta: u32 },
    #[error("subpalette range ({offset}, {num_colors}) has no wire form (clothing.md §3.5: units of 8, count <= 256)")]
    UnpackableSubpalette { offset: u32, num_colors: u32 },
    #[error("{what} part_index {index} exceeds the wire byte (§3.2)")]
    PartIndexTooLarge { what: &'static str, index: u32 },
    #[error("ObjDesc has subpalettes but no base palette -- no wire form (§3.2)")]
    SubpalettesWithoutPalette,
}

impl From<Short> for ChargenError {
    fn from(s: Short) -> Self {
        ChargenError::Short {
            off: s.off,
            need: s.need,
            have: s.have,
        }
    }
}

type Result<T> = std::result::Result<T, ChargenError>;

// ---- §3.3: the record ------------------------------------------------------

/// `ACCharGenData` — the whole record (§3.3).
#[derive(Debug, Clone, PartialEq)]
pub struct CharGenData {
    /// §3.1: `DBObj::Serialize`'s word.
    pub did: DataId,
    /// §3.1: the **same** DID again, handed to `DBObj::SetDID`.
    pub did_again: DataId,
    /// §3.3: retail ships five, and the index is what the create payload
    /// carries. `OlthoiLair` (4) is unreachable from the town page.
    pub start_areas: Vec<StartArea>,
    /// §4: keyed 1..13, in stored order (which is iteration order — the
    /// reader never re-buckets, `uilayout.md` §3.1.3).
    pub heritages: IHash<HeritageGroup>,
}

/// §3.3 `ACCharGenStartArea`.
#[derive(Debug, Clone, PartialEq)]
pub struct StartArea {
    /// Stored as `PStringBase<char>` — bytes, no terminator.
    pub name: Vec<u8>,
    pub positions: Vec<StartPosition>,
}

/// §3.3: the fixed 32-byte `{u32 objcell_id, f32 origin[3], f32 quat[4]}` of
/// `messages-inbound.md` §3.7.4. Kept as stored words rather than as an
/// [`ac_types::Position`]: that type derives and caches a rotation matrix from
/// the quaternion, and this record has to re-encode **byte-exact**.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StartPosition {
    pub objcell_id: u32,
    pub origin: [f32; 3],
    /// w, x, y, z.
    pub quat: [f32; 4],
}

/// §4 `HeritageGroup_CG`.
#[derive(Debug, Clone, PartialEq)]
pub struct HeritageGroup {
    /// The record's **internal** name (`Gear`, `Tumerok`, `Olthoi`,
    /// `OlthoiAcid`); the UI shows *Gear Knight*, *Aun Tumerok*, *Olthoi
    /// Soldier*, *Olthoi Spitter* out of the string table.
    pub name: Vec<u8>,
    pub icon_image: DataId,
    pub setup_id: DataId,
    pub environment_setup_id: DataId,
    /// 330 for every playable heritage except Olthoi Soldier, which gets 60.
    pub num_attribute_credits: i32,
    /// 52, or 68 for Olthoi Soldier.
    pub num_skill_credits: i32,
    /// Indices into [`CharGenData::start_areas`].
    pub primary_start_areas: Vec<u32>,
    pub secondary_start_areas: Vec<u32>,
    /// §4.1 — the heritage's own skill-cost overrides. Retail gives every
    /// heritage exactly one: `{14 Arcane Lore, trained 0, specialised 2}`.
    pub skills: Vec<SkillCg>,
    /// §4.2 — the professions, **in index order**, which is the profession
    /// page's template index and not its row order.
    pub templates: Vec<TemplateCg>,
    /// §4 row 11: keys **1 = Male, 2 = Female**.
    pub genders: IHash<SexCg>,
}

impl HeritageGroup {
    /// §4.1: this heritage's override for a skill, if it has one.
    pub fn skill_override(&self, skill_num: i32) -> Option<&SkillCg> {
        self.skills.iter().find(|s| s.skill_num == skill_num)
    }
}

/// §4.1 `Skill_CG` — three s32s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillCg {
    pub skill_num: i32,
    /// The **trained** cost. On a hit this replaces the SKILL_TABLE's
    /// `SkillBase` cost outright — it is not a discount (§4.1).
    pub normal_cost: i32,
    /// The **specialised** cost, same rule.
    pub primary_cost: i32,
}

/// §4.2 `Template_CG` — a profession.
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateCg {
    pub name: Vec<u8>,
    pub icon_image: DataId,
    pub title_id: u32,
    /// **Declaration order, not the ATTRIBUTE enum's** (§4.2): strength,
    /// endurance, coordination, quickness, focus, self. Index it through
    /// [`TemplateCg::attribute`] and the two middle ones cannot swap.
    pub attributes: [i32; 6],
    /// Skills the template TRAINS.
    pub normal_skills: Vec<i32>,
    /// Skills it SPECIALISES.
    pub primary_skills: Vec<i32>,
}

/// §4.2: the declaration order the six template attributes are stored in,
/// spelled as ATTRIBUTE ids. `ui/frontend.md` §6.14 names getting this
/// backwards as one of two things to get right early — the ATTRIBUTE enum is
/// Strength, Endurance, **Quickness, Coordination**, Focus, Self, and this
/// record is Strength, Endurance, **Coordination, Quickness**, Focus, Self.
pub const TEMPLATE_ATTRIBUTE_IDS: [u32; 6] = [1, 2, 4, 3, 5, 6];

impl TemplateCg {
    /// The template's value for an ATTRIBUTE **id** (1..=6), not a slot.
    pub fn attribute(&self, id: u32) -> Option<i32> {
        TEMPLATE_ATTRIBUTE_IDS
            .iter()
            .position(|a| *a == id)
            .map(|i| self.attributes[i])
    }
}

/// §5 `Sex_CG` — one gender of one heritage, and the whole appearance model.
///
/// **Every count here is per (heritage, gender) pair**; a client must read the
/// list lengths rather than assume them. The appearance page's spinner counts
/// are exactly these lengths (`ui/frontend.md` §6.10).
///
/// **The serialisation order is not the declaration order** (§5): the three
/// table DIDs sit at struct offsets after `obj_desc` but are written before
/// it, and `base_palette` / `skin_pal_set` likewise move ahead of them. The
/// field order below is the wire order.
#[derive(Debug, Clone, PartialEq)]
pub struct SexCg {
    /// `Male` / `Female`.
    pub name: Vec<u8>,
    /// Percent: 100 for the original heritages, 130 for a Lugian male, 60 for
    /// an Olthoi Spitter.
    pub scaling: i32,
    pub setup: DataId,
    pub sound_table: DataId,
    pub icon_image: DataId,
    pub base_palette: DataId,
    /// A **PalSet** (`0x0F…`), resolved by a shade.
    pub skin_pal_set: DataId,
    pub physics_table: DataId,
    pub motion_table: DataId,
    pub combat_table: DataId,
    /// The base body.
    pub obj_desc: ObjDesc,
    /// **PALSET** ids (`0x0F…`), resolved by a shade.
    pub hair_colors: Vec<DataId>,
    pub hair_styles: Vec<HairStyleCg>,
    /// **PALETTE** ids (`0x04…`), used directly — *not* PalSets. Row 14 was
    /// documented as PalSet by symmetry with row 12 and **corrected by A·R49**;
    /// this is why an eye colour has no shade. `ui/frontend.md` §6.10.1 has
    /// the full rule.
    pub eye_colors: Vec<DataId>,
    pub eye_strips: Vec<EyesStripCg>,
    pub nose_strips: Vec<FaceStripCg>,
    pub mouth_strips: Vec<FaceStripCg>,
    pub headgear: Vec<StyleCg>,
    pub shirts: Vec<StyleCg>,
    pub pants: Vec<StyleCg>,
    pub footwear: Vec<StyleCg>,
    /// **Palette-template ids, not DIDs** (retail: nine small integers).
    pub clothing_colors: Vec<u32>,
}

impl SexCg {
    /// Every `ObjDesc` this pair embeds, labelled — the body, each hair
    /// style's, each eye strip's two, and each nose/mouth strip's.
    pub fn obj_desc_count(&self) -> usize {
        1 + self.hair_styles.len()
            + self.eye_strips.len() * 2
            + self.nose_strips.len()
            + self.mouth_strips.len()
    }
}

/// §5.1 `HairStyle_CG`.
#[derive(Debug, Clone, PartialEq)]
pub struct HairStyleCg {
    pub icon_image: DataId,
    pub bald: bool,
    /// A Setup DID used when the style needs a different body.
    pub alternate_setup: DataId,
    pub obj_desc: ObjDesc,
}

/// §5.1 `EyesStrip_CG` — a second icon **and** a second `ObjDesc` for the bald
/// case, which is why hair and eyes are coupled in the UI.
#[derive(Debug, Clone, PartialEq)]
pub struct EyesStripCg {
    pub icon_image: DataId,
    pub icon_image_bald: DataId,
    pub obj_desc: ObjDesc,
    pub obj_desc_bald: ObjDesc,
}

/// §5.1 `FaceStrip_CG` — used for **both** noses and mouths.
#[derive(Debug, Clone, PartialEq)]
pub struct FaceStripCg {
    pub icon_image: DataId,
    pub obj_desc: ObjDesc,
}

/// §5.2 `Style_CG` — a clothing style. Applied by handing `clothing_table` to
/// the normal clothing pipeline; the appearance page never touches textures.
#[derive(Debug, Clone, PartialEq)]
pub struct StyleCg {
    pub name: Vec<u8>,
    /// A CLOTHING DID (`dat/clothing.md`).
    pub clothing_table: DataId,
    pub weenie_default: u32,
}

// ---- the shared shapes (§3) ------------------------------------------------

/// §3: `array<T>` = `cu32 count` then `count` × `T` (`SB_Container`). The
/// writer emits **no capacity word** — only the count — which is what makes
/// the round-trip byte-exact (§7).
fn array<T>(c: &mut Cur, mut item: impl FnMut(&mut Cur) -> Result<T>) -> Result<Vec<T>> {
    let n = cu32(c)? as usize;
    // The count is attacker-controlled in principle; reserve lazily.
    let mut out = Vec::with_capacity(n.min(1 << 12));
    for _ in 0..n {
        out.push(item(c)?);
    }
    Ok(out)
}

fn put_array<T>(
    out: &mut Vec<u8>,
    v: &[T],
    mut item: impl FnMut(&mut Vec<u8>, &T) -> Result<()>,
) -> Result<()> {
    put_cu32(out, v.len() as u32);
    for e in v {
        item(out, e)?;
    }
    Ok(())
}

fn u32_array(c: &mut Cur) -> Result<Vec<u32>> {
    array(c, |c| Ok(c.u32()?))
}

fn put_u32_array(out: &mut Vec<u8>, v: &[u32]) {
    put_cu32(out, v.len() as u32);
    for e in v {
        out.extend_from_slice(&e.to_le_bytes());
    }
}

fn did_array(c: &mut Cur) -> Result<Vec<DataId>> {
    array(c, |c| Ok(DataId(c.u32()?)))
}

fn put_did_array(out: &mut Vec<u8>, v: &[DataId]) {
    put_cu32(out, v.len() as u32);
    for e in v {
        out.extend_from_slice(&e.0.to_le_bytes());
    }
}

fn i32_array(c: &mut Cur) -> Result<Vec<i32>> {
    array(c, |c| Ok(c.u32()? as i32))
}

fn put_i32_array(out: &mut Vec<u8>, v: &[i32]) {
    put_cu32(out, v.len() as u32);
    for e in v {
        out.extend_from_slice(&e.to_le_bytes());
    }
}

fn did(c: &mut Cur) -> Result<DataId> {
    Ok(DataId(c.u32()?))
}

fn put_did(out: &mut Vec<u8>, v: DataId) {
    out.extend_from_slice(&v.0.to_le_bytes());
}

fn i32v(c: &mut Cur) -> Result<i32> {
    Ok(c.u32()? as i32)
}

fn put_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}

// ---- §3.2: an ObjDesc inside a DAT record ----------------------------------

/// §3.2 step 1: force 4-byte alignment on and align the cursor. **The pad
/// bytes are zero** — asserted rather than skipped, because a non-zero pad
/// would mean the alignment origin is not the record start.
fn align4(c: &mut Cur) -> Result<()> {
    while c.off % 4 != 0 {
        let off = c.off;
        let b = c.u8()?;
        if b != 0 {
            return Err(ChargenError::NonZeroPad { off, byte: b });
        }
    }
    Ok(())
}

fn put_align4(out: &mut Vec<u8>) {
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

/// `Unpack_AsDataIDOfKnownType` (§3.2) — `cursor`'s, shared with
/// `physics/animation.md` §3.4.1's `ReplaceObjectHook`.
fn packed_did(c: &mut Cur, base: u32) -> Result<DataId> {
    Ok(crate::cursor::packed_did(c, base)?)
}

/// `Pack_AsDataIDOfKnownType` (§3.2), `cursor`'s, with this record's error.
fn put_packed_did(out: &mut Vec<u8>, id: DataId, base: u32) -> Result<()> {
    crate::cursor::put_packed_did(out, id, base).map_err(|delta| ChargenError::UnpackableDid {
        id: id.0,
        base,
        delta,
    })
}

/// §3.2 step 2: `ObjDesc::UnPack`, the wire routine unchanged, wrapped in the
/// alignment switch. Lands in `dat/clothing.md` §3.5's runtime model, so the
/// appearance pipeline has one `ObjDesc` and not two.
///
/// Entries are pushed as stored, **not** through the model's `add_*`: those
/// apply §3.6's supersede/replace rules, which would silently drop a stored
/// entry and break the byte-exact re-encode. Composition is the caller's job.
fn obj_desc(c: &mut Cur) -> Result<ObjDesc> {
    align4(c)?;
    let version = c.u8()?;
    if version != OBJDESC_VERSION {
        return Err(ChargenError::BadObjDescVersion(version));
    }
    let num_sub = c.u8()?;
    let num_tm = c.u8()?;
    let num_ap = c.u8()?;
    let palette_id = if num_sub > 0 {
        Some(packed_did(c, did_base::PALETTE)?)
    } else {
        None
    };
    let mut out = ObjDesc {
        palette_id,
        ..Default::default()
    };
    for _ in 0..num_sub {
        let sub_id = packed_did(c, did_base::PALETTE)?;
        let offset = c.u8()?;
        let numcolors = c.u8()?;
        out.subpalettes
            .push(Subpalette::from_wire_units(sub_id, offset, numcolors));
    }
    for _ in 0..num_tm {
        let part_index = u32::from(c.u8()?);
        out.tm_changes.push(TextureMapChange {
            part_index,
            old_tex: packed_did(c, did_base::SURFACE_TEXTURE)?,
            new_tex: packed_did(c, did_base::SURFACE_TEXTURE)?,
        });
    }
    for _ in 0..num_ap {
        let part_index = u32::from(c.u8()?);
        out.ap_changes.push(AnimPartChange {
            part_index,
            part_id: packed_did(c, did_base::GFX_OBJ)?,
        });
    }
    // ObjDesc::Pack's own trailing pad to 4 (§3.2), inside the same switch.
    align4(c)?;
    Ok(out)
}

fn put_obj_desc(out: &mut Vec<u8>, d: &ObjDesc) -> Result<()> {
    put_align4(out);
    out.push(OBJDESC_VERSION);
    let counts = [d.subpalettes.len(), d.tm_changes.len(), d.ap_changes.len()];
    for n in counts {
        // The wire counts are bytes; the model caps every list at 255 (§4).
        out.push(
            u8::try_from(n).map_err(|_| ChargenError::PartIndexTooLarge {
                what: "ObjDesc list",
                index: n as u32,
            })?,
        );
    }
    if !d.subpalettes.is_empty() {
        // §3.7.3: the base palette is present exactly when there are
        // subpalettes; a model with one and not the other has no wire form.
        let p = d
            .palette_id
            .ok_or(ChargenError::SubpalettesWithoutPalette)?;
        put_packed_did(out, p, did_base::PALETTE)?;
    }
    for s in &d.subpalettes {
        put_packed_did(out, s.sub_id, did_base::PALETTE)?;
        let (offset, numcolors) = s.wire_units().ok_or(ChargenError::UnpackableSubpalette {
            offset: s.offset,
            num_colors: s.num_colors,
        })?;
        out.push(offset);
        out.push(numcolors);
    }
    for t in &d.tm_changes {
        out.push(part_byte("TextureMapChange", t.part_index)?);
        put_packed_did(out, t.old_tex, did_base::SURFACE_TEXTURE)?;
        put_packed_did(out, t.new_tex, did_base::SURFACE_TEXTURE)?;
    }
    for a in &d.ap_changes {
        out.push(part_byte("AnimPartChange", a.part_index)?);
        put_packed_did(out, a.part_id, did_base::GFX_OBJ)?;
    }
    put_align4(out);
    Ok(())
}

fn part_byte(what: &'static str, index: u32) -> Result<u8> {
    u8::try_from(index).map_err(|_| ChargenError::PartIndexTooLarge { what, index })
}

// ---- the value types -------------------------------------------------------

impl StartPosition {
    fn read(c: &mut Cur) -> Result<StartPosition> {
        Ok(StartPosition {
            objcell_id: c.u32()?,
            origin: c.vec3()?,
            quat: [c.f32()?, c.f32()?, c.f32()?, c.f32()?],
        })
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.objcell_id.to_le_bytes());
        for v in self.origin.iter().chain(&self.quat) {
            out.extend_from_slice(&v.to_bits().to_le_bytes());
        }
    }
}

impl StartArea {
    fn read(c: &mut Cur) -> Result<StartArea> {
        Ok(StartArea {
            name: pstr_a(c)?,
            positions: array(c, StartPosition::read)?,
        })
    }

    fn write(&self, out: &mut Vec<u8>) {
        put_pstr_a(out, &self.name);
        put_cu32(out, self.positions.len() as u32);
        for p in &self.positions {
            p.write(out);
        }
    }
}

impl SkillCg {
    fn read(c: &mut Cur) -> Result<SkillCg> {
        Ok(SkillCg {
            skill_num: i32v(c)?,
            normal_cost: i32v(c)?,
            primary_cost: i32v(c)?,
        })
    }

    fn write(&self, out: &mut Vec<u8>) {
        put_i32(out, self.skill_num);
        put_i32(out, self.normal_cost);
        put_i32(out, self.primary_cost);
    }
}

impl TemplateCg {
    fn read(c: &mut Cur) -> Result<TemplateCg> {
        let name = pstr_a(c)?;
        let icon_image = did(c)?;
        let title_id = c.u32()?;
        let mut attributes = [0i32; 6];
        for a in &mut attributes {
            *a = i32v(c)?;
        }
        Ok(TemplateCg {
            name,
            icon_image,
            title_id,
            attributes,
            normal_skills: i32_array(c)?,
            primary_skills: i32_array(c)?,
        })
    }

    fn write(&self, out: &mut Vec<u8>) {
        put_pstr_a(out, &self.name);
        put_did(out, self.icon_image);
        out.extend_from_slice(&self.title_id.to_le_bytes());
        for a in self.attributes {
            put_i32(out, a);
        }
        put_i32_array(out, &self.normal_skills);
        put_i32_array(out, &self.primary_skills);
    }
}

impl HairStyleCg {
    fn read(c: &mut Cur) -> Result<HairStyleCg> {
        Ok(HairStyleCg {
            icon_image: did(c)?,
            // §5.1: a single byte. Not routed through `uiprims::bool8`, which
            // rejects anything but 0/1 -- this record's byte is not gated
            // anywhere in `chargen.md`, and rejecting a 2 would be an
            // invention that fails the round-trip on data the client reads.
            bald: c.u8()? != 0,
            alternate_setup: did(c)?,
            obj_desc: obj_desc(c)?,
        })
    }

    fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        put_did(out, self.icon_image);
        out.push(u8::from(self.bald));
        put_did(out, self.alternate_setup);
        put_obj_desc(out, &self.obj_desc)
    }
}

impl EyesStripCg {
    fn read(c: &mut Cur) -> Result<EyesStripCg> {
        Ok(EyesStripCg {
            icon_image: did(c)?,
            icon_image_bald: did(c)?,
            obj_desc: obj_desc(c)?,
            obj_desc_bald: obj_desc(c)?,
        })
    }

    fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        put_did(out, self.icon_image);
        put_did(out, self.icon_image_bald);
        put_obj_desc(out, &self.obj_desc)?;
        put_obj_desc(out, &self.obj_desc_bald)
    }
}

impl FaceStripCg {
    fn read(c: &mut Cur) -> Result<FaceStripCg> {
        Ok(FaceStripCg {
            icon_image: did(c)?,
            obj_desc: obj_desc(c)?,
        })
    }

    fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        put_did(out, self.icon_image);
        put_obj_desc(out, &self.obj_desc)
    }
}

impl StyleCg {
    fn read(c: &mut Cur) -> Result<StyleCg> {
        Ok(StyleCg {
            name: pstr_a(c)?,
            clothing_table: did(c)?,
            weenie_default: c.u32()?,
        })
    }

    fn write(&self, out: &mut Vec<u8>) {
        put_pstr_a(out, &self.name);
        put_did(out, self.clothing_table);
        out.extend_from_slice(&self.weenie_default.to_le_bytes());
    }
}

impl SexCg {
    fn read(c: &mut Cur) -> Result<SexCg> {
        Ok(SexCg {
            name: pstr_a(c)?,
            scaling: i32v(c)?,
            setup: did(c)?,
            sound_table: did(c)?,
            icon_image: did(c)?,
            base_palette: did(c)?,
            skin_pal_set: did(c)?,
            physics_table: did(c)?,
            motion_table: did(c)?,
            combat_table: did(c)?,
            obj_desc: obj_desc(c)?,
            hair_colors: did_array(c)?,
            hair_styles: array(c, HairStyleCg::read)?,
            eye_colors: did_array(c)?,
            eye_strips: array(c, EyesStripCg::read)?,
            nose_strips: array(c, FaceStripCg::read)?,
            mouth_strips: array(c, FaceStripCg::read)?,
            headgear: array(c, StyleCg::read)?,
            shirts: array(c, StyleCg::read)?,
            pants: array(c, StyleCg::read)?,
            footwear: array(c, StyleCg::read)?,
            clothing_colors: u32_array(c)?,
        })
    }

    fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        put_pstr_a(out, &self.name);
        put_i32(out, self.scaling);
        for d in [
            self.setup,
            self.sound_table,
            self.icon_image,
            self.base_palette,
            self.skin_pal_set,
            self.physics_table,
            self.motion_table,
            self.combat_table,
        ] {
            put_did(out, d);
        }
        put_obj_desc(out, &self.obj_desc)?;
        put_did_array(out, &self.hair_colors);
        put_array(out, &self.hair_styles, |o, v| v.write(o))?;
        put_did_array(out, &self.eye_colors);
        put_array(out, &self.eye_strips, |o, v| v.write(o))?;
        put_array(out, &self.nose_strips, |o, v| v.write(o))?;
        put_array(out, &self.mouth_strips, |o, v| v.write(o))?;
        for list in [&self.headgear, &self.shirts, &self.pants, &self.footwear] {
            put_cu32(out, list.len() as u32);
            for s in list {
                s.write(out);
            }
        }
        put_u32_array(out, &self.clothing_colors);
        Ok(())
    }
}

impl HeritageGroup {
    fn read(c: &mut Cur) -> Result<HeritageGroup> {
        Ok(HeritageGroup {
            name: pstr_a(c)?,
            icon_image: did(c)?,
            setup_id: did(c)?,
            environment_setup_id: did(c)?,
            num_attribute_credits: i32v(c)?,
            num_skill_credits: i32v(c)?,
            primary_start_areas: u32_array(c)?,
            secondary_start_areas: u32_array(c)?,
            skills: array(c, SkillCg::read)?,
            templates: array(c, TemplateCg::read)?,
            genders: parse_ihash_of(c, SexCg::read)?,
        })
    }

    fn write(&self, out: &mut Vec<u8>) -> Result<()> {
        put_pstr_a(out, &self.name);
        put_did(out, self.icon_image);
        put_did(out, self.setup_id);
        put_did(out, self.environment_setup_id);
        put_i32(out, self.num_attribute_credits);
        put_i32(out, self.num_skill_credits);
        put_u32_array(out, &self.primary_start_areas);
        put_u32_array(out, &self.secondary_start_areas);
        put_cu32(out, self.skills.len() as u32);
        for s in &self.skills {
            s.write(out);
        }
        put_array(out, &self.templates, |o, v| {
            v.write(o);
            Ok(())
        })?;
        // `put_ihash` cannot carry a fallible value writer, so the genders are
        // written through a local error slot rather than a silent `unwrap`.
        let mut err = None;
        put_ihash(out, &self.genders, |o, v| {
            if err.is_none() {
                if let Err(e) = v.write(o) {
                    err = Some(e);
                }
            }
        });
        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

/// §3: `ihash<K,V>` with a value parser that does not need the key.
fn parse_ihash_of<V>(
    c: &mut Cur,
    mut value: impl FnMut(&mut Cur) -> Result<V>,
) -> Result<IHash<V>> {
    // `parse_ihash` speaks `UiDatError`; carry ours out through a slot so a
    // chargen-specific failure is not flattened into a primitive one.
    let mut err = None;
    let h = parse_ihash(c, |c, _key| match value(c) {
        Ok(v) => Ok(v),
        Err(e) => {
            // Any error ends the parse; the placeholder is never observed
            // because the outer `match` returns before the table is used.
            err = Some(e);
            Err(UiDatError::Trailing(0))
        }
    });
    match (h, err) {
        (_, Some(e)) => Err(e),
        (Ok(h), None) => Ok(h),
        (Err(e), None) => Err(e.into()),
    }
}

impl CharGenData {
    /// Parse the stored record (§3), to **exact consumption**.
    pub fn parse(b: &[u8]) -> Result<CharGenData> {
        let mut c = Cur { b, off: 0 };
        let did0 = DataId(c.u32()?);
        let did1 = DataId(c.u32()?);
        for d in [did0, did1] {
            if d.0 != CHAR_GEN_DID {
                return Err(ChargenError::WrongDataId {
                    found: d.0,
                    expected: CHAR_GEN_DID,
                });
            }
        }
        let start_areas = array(&mut c, StartArea::read)?;
        let heritages = parse_ihash_of(&mut c, HeritageGroup::read)?;
        if c.left() != 0 {
            return Err(ChargenError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(CharGenData {
            did: did0,
            did_again: did1,
            start_areas,
            heritages,
        })
    }

    /// Re-encode from the parsed model alone. Byte-exact on both retail sets
    /// (§6 `[D2]`) — see §3.2 for the packed-DID threshold that makes
    /// "byte-exact" a stronger claim than "reads back the same".
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(70 * 1024);
        put_did(&mut out, self.did);
        put_did(&mut out, self.did_again);
        put_cu32(&mut out, self.start_areas.len() as u32);
        for a in &self.start_areas {
            a.write(&mut out);
        }
        let mut err = None;
        put_ihash(&mut out, &self.heritages, |o, v| {
            if err.is_none() {
                if let Err(e) = v.write(o) {
                    err = Some(e);
                }
            }
        });
        match err {
            Some(e) => Err(e),
            None => Ok(out),
        }
    }

    /// §4 `ACCharGenData::GetHG` — the heritage record for a key.
    pub fn heritage(&self, key: u32) -> Option<&HeritageGroup> {
        self.heritages.get(key)
    }
}

#[cfg(test)]
mod tests;
