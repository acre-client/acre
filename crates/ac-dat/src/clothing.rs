//! The CLOTHING record (DB_TYPE 0x19, class `ClothingTable`) and the
//! appearance-override machinery — `specs/dat/clothing.md`.
//!
//! A CLOTHING record is a lookup table, not an appearance: per wearer
//! base-setup DID a [`ClothingBase`] (part swaps + per-part texture swaps),
//! and per palette-template key a [`CloPaletteTemplate`] (icon + subpal
//! effects, each a PalSet DID plus ranges). This module carries:
//!
//! - the record byte-exact (§3.1–§3.3 — the `CloSubpalEffect` wire order
//!   puts `palSet` **last**, opposite its in-memory struct, §4);
//! - the runtime [`ObjDesc`] model and its composition laws (§3.5–§3.6:
//!   replaces/supercedes/dedup, the full-palette bulldozer-and-shield, the
//!   255-entry caps) — the *wire* ObjDesc stays `ac-proto`'s
//!   (`net/messages-inbound.md` §3.7.3); wire ranges are in slot-groups of
//!   8, the values here are palette **slots** (§4);
//! - [`build_obj_desc`] (§3.4: base lookup with the hardcoded fallback
//!   table, `ShadePackage` shade clamp, `dat/palette.md` §3.3 selection);
//! - the substitution core (§3.6: [`palette_modify`],
//!   [`make_modified_palette`]).
//!
//! *Application* to drawn parts (surface cloning, retarget, re-bake) is the
//! renderer's (`ac-render::appearance`, clothing.md §3.7–§3.8).

use crate::cursor::{Cur, Short};
use crate::texture::{PalSet, Palette};
use ac_types::DataId;

/// Scope: CLOTHING DIDs.
pub const CLOTHING_DID_FIRST: u32 = 0x1000_0000;
pub const CLOTHING_DID_LAST: u32 = 0x1000_FFFF;
/// Referenced DID families (`dat/dataid.md`).
const GFXOBJ_FIRST: u32 = 0x0100_0000;
const GFXOBJ_LAST: u32 = 0x01FF_FFFF;
const ST_FIRST: u32 = 0x0500_0000;
const ST_LAST: u32 = 0x05FF_FFFF;
const RS_FIRST: u32 = 0x0600_0000;
const RS_LAST: u32 = 0x07FF_FFFF;
const PALSET_FIRST: u32 = 0x0F00_0000;
const PALSET_LAST: u32 = 0x0F00_FFFF;

/// §3.6: the full-palette Subpalette — offset 0, 0x800 colours.
pub const FULL_PALETTE_COLORS: u32 = 0x800;
/// §3.5: each ObjDesc list caps at 255 entries (u8 wire counts); overflow
/// entries are deleted on arrival, not an error (§4).
pub const OBJDESC_LIST_CAP: usize = 255;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ClothingError {
    #[error("record needs {need} bytes at offset {off}, has {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("record consumed {consumed} of {have} bytes -- exact consumption required (§6)")]
    Surplus { consumed: usize, have: usize },
    #[error("leading DID 0x{found:08X} != directory DID 0x{expected:08X} (§3.1)")]
    WrongDataId { found: u32, expected: u32 },
    #[error("hash-table header at {off}: table_size {table_size} / count {count} out of range (spell.md §3.2)")]
    HashHeader {
        off: usize,
        table_size: u32,
        count: u32,
    },
    #[error("duplicate hash key 0x{key:08X} at offset {off}")]
    DuplicateKey { off: usize, key: u32 },
    #[error("{what} DID 0x{did:08X} outside its family range (§3.2/§3.3)")]
    DidOutOfRange { what: &'static str, did: u32 },
    #[error("subpal range ({offset}, {num_colors}) exceeds the 2048-slot palette space (§3.3)")]
    RangeOutOfPalette { offset: u32, num_colors: u32 },
    #[error("Palette::Modify span ({offset}, {num_colors}) exceeds target {target_len} / source {source_len} colours (§3.6)")]
    ModifyRange {
        offset: u32,
        num_colors: u32,
        target_len: usize,
        source_len: usize,
    },
    #[error("palette 0x{0:08X} did not resolve (§3.6)")]
    MissingPalette(u32),
}

impl From<Short> for ClothingError {
    fn from(s: Short) -> Self {
        ClothingError::Truncated {
            off: s.off,
            need: s.need,
            have: s.have,
        }
    }
}

/// §3.2: one texture swap on a part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloTextureEffect {
    pub old_tex: DataId,
    pub new_tex: DataId,
}

/// §3.2: one part override — re-point part `part_num` at `object_id`, then
/// swap textures on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloObjectEffect {
    pub part_num: u32,
    pub object_id: DataId,
    pub textures: Vec<CloTextureEffect>,
}

/// §3.2: the shape overrides for one wearer base setup.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClothingBase {
    pub effects: Vec<CloObjectEffect>,
}

/// §3.3: one sub-palette effect — a PalSet plus 1..n `(offset, numColors)`
/// ranges in palette **slots** (not /8; the /8 encoding is wire-only). On
/// the wire the ranges come first and `palSet` is serialized **last** (§4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloSubpalEffect {
    pub ranges: Vec<(u32, u32)>,
    pub pal_set: DataId,
}

/// §3.3: the colour overrides for one palette-template key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloPaletteTemplate {
    /// RenderSurface DID or 0 — the inventory icon.
    pub icon: DataId,
    pub subpal_effects: Vec<CloSubpalEffect>,
}

/// §3.1: the whole record — DID envelope plus two PackableHashTables in
/// stored (bucket-walk) order, kept verbatim for byte-exact re-encode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClothingTable {
    pub id: DataId,
    pub base_table_size: u32,
    /// key = wearer base-setup DID (0x02xxxxxx).
    pub bases: Vec<(u32, ClothingBase)>,
    pub template_table_size: u32,
    /// key = palette-template id (the wire `PaletteTemplate` vocabulary).
    pub templates: Vec<(u32, CloPaletteTemplate)>,
}

/// spell.md §3.2's PackableHashTable header: `table_size << 16 | count`.
fn hash_header(c: &mut Cur<'_>) -> Result<(u32, u32), ClothingError> {
    let off = c.off;
    let header = c.u32()?;
    let (table_size, count) = (header >> 16, header & 0xFFFF);
    if table_size == 0 && count != 0 {
        return Err(ClothingError::HashHeader {
            off,
            table_size,
            count,
        });
    }
    Ok((table_size, count))
}

fn did_in(
    c: &mut Cur<'_>,
    what: &'static str,
    first: u32,
    last: u32,
) -> Result<DataId, ClothingError> {
    let raw = c.u32()?;
    if !(first..=last).contains(&raw) {
        return Err(ClothingError::DidOutOfRange { what, did: raw });
    }
    Ok(DataId::new(raw))
}

impl ClothingTable {
    /// Parse the container's stored bytes for one CLOTHING record. The
    /// leading DID must equal `expected` (the directory entry, §3.1) and the
    /// record must be consumed exactly.
    pub fn parse(b: &[u8], expected: DataId) -> Result<Self, ClothingError> {
        let mut c = Cur { b, off: 0 };
        let id = c.u32()?;
        if id != expected.raw() {
            return Err(ClothingError::WrongDataId {
                found: id,
                expected: expected.raw(),
            });
        }

        let (base_table_size, n_bases) = hash_header(&mut c)?;
        let mut bases = Vec::with_capacity(n_bases as usize);
        let mut seen = std::collections::HashSet::new();
        for _ in 0..n_bases {
            let off = c.off;
            let key = c.u32()?;
            if !seen.insert(key) {
                return Err(ClothingError::DuplicateKey { off, key });
            }
            let n_eff = c.u32()? as usize;
            let mut effects = Vec::with_capacity(n_eff.min(c.left() / 12));
            for _ in 0..n_eff {
                let part_num = c.u32()?;
                let object_id = did_in(&mut c, "GfxObj", GFXOBJ_FIRST, GFXOBJ_LAST)?;
                let n_tex = c.u32()? as usize;
                let mut textures = Vec::with_capacity(n_tex.min(c.left() / 8));
                for _ in 0..n_tex {
                    textures.push(CloTextureEffect {
                        old_tex: did_in(&mut c, "SurfaceTexture", ST_FIRST, ST_LAST)?,
                        new_tex: did_in(&mut c, "SurfaceTexture", ST_FIRST, ST_LAST)?,
                    });
                }
                effects.push(CloObjectEffect {
                    part_num,
                    object_id,
                    textures,
                });
            }
            bases.push((key, ClothingBase { effects }));
        }

        let (template_table_size, n_tmpl) = hash_header(&mut c)?;
        let mut templates = Vec::with_capacity(n_tmpl as usize);
        let mut seen_t = std::collections::HashSet::new();
        for _ in 0..n_tmpl {
            let off = c.off;
            let key = c.u32()?;
            if !seen_t.insert(key) {
                return Err(ClothingError::DuplicateKey { off, key });
            }
            let icon_raw = c.u32()?;
            if icon_raw != 0 && !(RS_FIRST..=RS_LAST).contains(&icon_raw) {
                return Err(ClothingError::DidOutOfRange {
                    what: "icon RenderSurface",
                    did: icon_raw,
                });
            }
            let n_sub = c.u32()? as usize;
            let mut subpal_effects = Vec::with_capacity(n_sub.min(c.left() / 12));
            for _ in 0..n_sub {
                let n_ranges = c.u32()? as usize;
                let mut ranges = Vec::with_capacity(n_ranges.min(c.left() / 8));
                for _ in 0..n_ranges {
                    let offset = c.u32()?;
                    let num_colors = c.u32()?;
                    // §3.3: offset + numColors ≤ 2048 in every retail range
                    // (8-alignment is a census fact the parity check owns).
                    if offset.saturating_add(num_colors) > FULL_PALETTE_COLORS {
                        return Err(ClothingError::RangeOutOfPalette { offset, num_colors });
                    }
                    ranges.push((offset, num_colors));
                }
                // §3.3/§4: palSet is serialized LAST (the in-memory struct
                // orders it first — a struct-order writer corrupts records).
                let pal_set = did_in(&mut c, "PalSet", PALSET_FIRST, PALSET_LAST)?;
                subpal_effects.push(CloSubpalEffect { ranges, pal_set });
            }
            templates.push((
                key,
                CloPaletteTemplate {
                    icon: DataId::new(icon_raw),
                    subpal_effects,
                },
            ));
        }

        if c.left() != 0 {
            return Err(ClothingError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(Self {
            id: DataId::new(id),
            base_table_size,
            bases,
            template_table_size,
            templates,
        })
    }

    /// Re-encode through the §3.1–§3.3 layout, stored order kept — byte-exact
    /// against the retail bytes the record was parsed from.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let w = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
        w(&mut out, self.id.raw());
        w(
            &mut out,
            (self.base_table_size << 16) | (self.bases.len() as u32 & 0xFFFF),
        );
        for (key, base) in &self.bases {
            w(&mut out, *key);
            w(&mut out, base.effects.len() as u32);
            for e in &base.effects {
                w(&mut out, e.part_num);
                w(&mut out, e.object_id.raw());
                w(&mut out, e.textures.len() as u32);
                for t in &e.textures {
                    w(&mut out, t.old_tex.raw());
                    w(&mut out, t.new_tex.raw());
                }
            }
        }
        w(
            &mut out,
            (self.template_table_size << 16) | (self.templates.len() as u32 & 0xFFFF),
        );
        for (key, t) in &self.templates {
            w(&mut out, *key);
            w(&mut out, t.icon.raw());
            w(&mut out, t.subpal_effects.len() as u32);
            for s in &t.subpal_effects {
                w(&mut out, s.ranges.len() as u32);
                for (off, n) in &s.ranges {
                    w(&mut out, *off);
                    w(&mut out, *n);
                }
                w(&mut out, s.pal_set.raw());
            }
        }
        out
    }

    /// §3.4 step 1: the ClothingBase for a wearer setup — direct hit, or the
    /// hardcoded fallback table's default wearer, or nothing (a miss is
    /// success-with-no-changes, §4).
    pub fn base_for_setup(&self, setup: DataId) -> Option<&ClothingBase> {
        let find = |key: u32| self.bases.iter().find(|(k, _)| *k == key).map(|(_, b)| b);
        find(setup.raw()).or_else(|| {
            CLOTHING_BASE_FALLBACK
                .iter()
                .find(|(s, _)| *s == setup.raw())
                .and_then(|(_, d)| find(*d))
        })
    }
}

/// §3.4's hardcoded fallback: ~30 special wearer setups borrow a default
/// wearer's ClothingBase. Constants re-read from both builds by the RE gate;
/// the case→default *pairing* is DERIVED from 11.4186's branch structure
/// (clothing.md §5). Duplicated .data entries (the female crown setups appear
/// twice in the 30-value multiset) collapse in this lookup form.
pub const CLOTHING_BASE_FALLBACK: [(u32, u32); 26] = [
    // Umbraen ♂ (crown / crown-gen / nocrown / void) → the crown setup.
    (0x0200_196F, 0x0200_196F),
    (0x0200_1972, 0x0200_196F),
    (0x0200_1A5F, 0x0200_196F),
    (0x0200_1A6F, 0x0200_196F),
    // Umbraen ♀.
    (0x0200_1970, 0x0200_1970),
    (0x0200_1A5E, 0x0200_1970),
    (0x0200_1A6E, 0x0200_1970),
    // Penumbraen ♂.
    (0x0200_196E, 0x0200_196E),
    (0x0200_1971, 0x0200_196E),
    (0x0200_1A5D, 0x0200_196E),
    (0x0200_1A70, 0x0200_196E),
    // Penumbraen ♀.
    (0x0200_196D, 0x0200_196D),
    (0x0200_1A5C, 0x0200_196D),
    (0x0200_1A71, 0x0200_196D),
    // Undead ♂ (gen / skeletons / zombies) → UNDEAD_MALE_UNDEAD_SETUP.
    (0x0200_1A0F, 0x0200_1A0E),
    (0x0200_1A9C, 0x0200_1A0E),
    (0x0200_1A9E, 0x0200_1A0E),
    (0x0200_1A9D, 0x0200_1A0E),
    (0x0200_1A96, 0x0200_1A0E),
    // Undead ♀.
    (0x0200_1A0D, 0x0200_1A0C),
    (0x0200_1AA0, 0x0200_1A0C),
    (0x0200_1A9F, 0x0200_1A0C),
    (0x0200_1AA1, 0x0200_1A0C),
    (0x0200_1AA2, 0x0200_1A0C),
    // Anakshay → the human defaults.
    (0x0200_1AA3, 0x0200_0001),
    (0x0200_1AA4, 0x0200_004E),
];

// ---- the runtime ObjDesc model (§3.5–§3.6) --------------------------------

/// §3.5: one palette-range override, values in palette **slots**. The wire
/// form (u8 `offset/8`, u8 `numcolors/8` with 0 ⇒ 256) is `ac-proto`'s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subpalette {
    pub sub_id: DataId,
    pub offset: u32,
    pub num_colors: u32,
}

impl Subpalette {
    /// §3.5's wire→slot scale, and the **only** copy of it: `offset · 8`, and
    /// `numcolors · 8` with a stored **0 meaning 256** first. Confusing the two
    /// scales corrupts colours by a factor of 8 (§3.5's own warning), which is
    /// why both directions live here rather than at each carrier — the wire
    /// (`ac_proto::objects::ObjDesc`) and the CHAR_GEN record
    /// (`ac_dat::chargen`) read the same bytes.
    pub fn from_wire_units(sub_id: DataId, offset: u8, numcolors: u8) -> Subpalette {
        let n = if numcolors == 0 {
            0x100
        } else {
            u32::from(numcolors)
        };
        Subpalette {
            sub_id,
            offset: u32::from(offset) * 8,
            num_colors: n * 8,
        }
    }

    /// The inverse of [`Subpalette::from_wire_units`], for a re-encode.
    /// `None` when the range has no wire form: both values must be whole
    /// units of 8, the offset at most 255 units and the count 1..=256.
    pub fn wire_units(&self) -> Option<(u8, u8)> {
        if self.offset % 8 != 0 || self.num_colors % 8 != 0 {
            return None;
        }
        let off = u8::try_from(self.offset / 8).ok()?;
        let n = self.num_colors / 8;
        match n {
            0x100 => Some((off, 0)),
            1..=0xFF => Some((off, n as u8)),
            _ => None,
        }
    }

    /// §3.6: the full-palette entry (0, 0x800) — bulldozer and shield.
    pub fn is_full_palette(&self) -> bool {
        self.offset == 0 && self.num_colors == FULL_PALETTE_COLORS
    }

    /// §3.6 `Subpalette::replaces`: identical range, or self is full-palette.
    fn replaces(&self, old: &Subpalette) -> bool {
        self.is_full_palette() || (self.offset == old.offset && self.num_colors == old.num_colors)
    }
}

/// §3.5: one texture swap by *original* texture id on one part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureMapChange {
    pub part_index: u32,
    pub old_tex: DataId,
    pub new_tex: DataId,
}

/// §3.5: one part-model swap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnimPartChange {
    pub part_index: u32,
    pub part_id: DataId,
}

/// §3.5: the runtime appearance-override model — a base palette plus three
/// capped lists. Built (§3.4), received from the wire, or authored by
/// chargen; a DAT never stores one.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ObjDesc {
    /// The base palette the subpalettes overlay; `None` = no palette pass.
    pub palette_id: Option<DataId>,
    pub subpalettes: Vec<Subpalette>,
    pub tm_changes: Vec<TextureMapChange>,
    pub ap_changes: Vec<AnimPartChange>,
}

impl ObjDesc {
    /// §3.6 `AddSubpalette`: an existing full-palette entry **drops** an
    /// incoming partial (supercede); otherwise remove every entry the new one
    /// replaces (identical range, or all of them when the new entry is
    /// full-palette — `RemoveDuplicateSubpalette` loops over all matches),
    /// then append (255 cap; overflow entries are deleted on arrival, §4).
    pub fn add_subpalette(&mut self, s: Subpalette) {
        if !s.is_full_palette() && self.subpalettes.iter().any(|e| e.is_full_palette()) {
            return;
        }
        self.subpalettes.retain(|e| !s.replaces(e));
        if self.subpalettes.len() < OBJDESC_LIST_CAP {
            self.subpalettes.push(s);
        }
    }

    /// §3.6: replaces = same `part_index` AND same `old_tex_id` — first match
    /// only is removed; then append with the 255 cap.
    pub fn add_texture_map_change(&mut self, t: TextureMapChange) {
        if let Some(i) = self
            .tm_changes
            .iter()
            .position(|e| e.part_index == t.part_index && e.old_tex == t.old_tex)
        {
            self.tm_changes.remove(i);
        }
        if self.tm_changes.len() < OBJDESC_LIST_CAP {
            self.tm_changes.push(t);
        }
    }

    /// §3.6: replaces = same `part_index` (first match); 255 cap.
    pub fn add_anim_part_change(&mut self, a: AnimPartChange) {
        if let Some(i) = self
            .ap_changes
            .iter()
            .position(|e| e.part_index == a.part_index)
        {
            self.ap_changes.remove(i);
        }
        if self.ap_changes.len() < OBJDESC_LIST_CAP {
            self.ap_changes.push(a);
        }
    }
}

// ---- BuildObjDesc (§3.4) --------------------------------------------------

/// §3.4: four shade doubles, one per subpal-effect slot; effect index ≥ 4
/// clamps to slot 3 (a template with more effects reuses the last shade).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadePackage {
    vals: [f64; 4],
}

impl ShadePackage {
    pub fn new(vals: [f64; 4]) -> Self {
        Self { vals }
    }

    /// The single-value ctor replicates one shade to all four slots.
    pub fn splat(v: f64) -> Self {
        Self { vals: [v; 4] }
    }

    /// `ShadePackage::GetVal` — clamps, not wraps (§3.4/§4).
    pub fn get(&self, i: usize) -> f64 {
        self.vals[i.min(3)]
    }
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum BuildError {
    /// §3.4 step 3: a non-zero template key that is not in the table fails
    /// the whole build.
    #[error("palette template key {0} not in the record (§3.4)")]
    MissingTemplate(u32),
    #[error("PalSet 0x{0:08X} did not resolve (§3.4)")]
    PalSetUnresolved(u32),
    #[error("PalSet 0x{pal_set:08X} rejected shade {shade} (palette.md §3.3)")]
    ShadeSelection { pal_set: u32, shade: f64 },
}

/// §3.4 `ClothingTable::BuildObjDesc`: turn a clothing item + palette
/// template + shades into ObjDesc changes, appended to `out`.
///
/// Step 1 resolves the wearer's ClothingBase (hardcoded fallback on a miss;
/// a fallback miss is success with nothing applied). Step 2 adds one
/// AnimPartChange per object effect, then its TextureMapChanges, in stored
/// order. Step 3 (only when `pal_template_key != 0`) picks one palette per
/// subpal effect by shade (`PalSet::palette_for_shade`, palette.md §3.3's
/// trunc law — reused, not respecced) and adds one Subpalette per range.
/// `palset` resolves a PalSet DID from the portal (retail resolution for
/// every referenced set is the RE gate's proof).
pub fn build_obj_desc<F>(
    table: &ClothingTable,
    setup: DataId,
    pal_template_key: u32,
    shades: &ShadePackage,
    mut palset: F,
    out: &mut ObjDesc,
) -> Result<(), BuildError>
where
    F: FnMut(DataId) -> Option<PalSet>,
{
    let Some(base) = table.base_for_setup(setup) else {
        return Ok(()); // §3.4/§4: a fallback miss applies nothing.
    };

    // §3.4 step 2 (ApplyPartAndTextureChanges): parse-time range checks make
    // the INVALID-texture failure path unreachable here (retail has none).
    for e in &base.effects {
        out.add_anim_part_change(AnimPartChange {
            part_index: e.part_num,
            part_id: e.object_id,
        });
        for t in &e.textures {
            out.add_texture_map_change(TextureMapChange {
                part_index: e.part_num,
                old_tex: t.old_tex,
                new_tex: t.new_tex,
            });
        }
    }

    // §3.4 step 3.
    if pal_template_key != 0 {
        let (_, template) = table
            .templates
            .iter()
            .find(|(k, _)| *k == pal_template_key)
            .ok_or(BuildError::MissingTemplate(pal_template_key))?;
        for (i, eff) in template.subpal_effects.iter().enumerate() {
            let shade = shades.get(i);
            let set = palset(eff.pal_set).ok_or(BuildError::PalSetUnresolved(eff.pal_set.raw()))?;
            let palette = set
                .palette_for_shade(shade)
                .ok_or(BuildError::ShadeSelection {
                    pal_set: eff.pal_set.raw(),
                    shade,
                })?;
            for &(offset, num_colors) in &eff.ranges {
                out.add_subpalette(Subpalette {
                    sub_id: palette,
                    offset,
                    num_colors,
                });
            }
        }
    }
    Ok(())
}

// ---- the substitution core (§3.6) -----------------------------------------

/// §3.6 `Palette::Modify`: copy the source's ARGB entries
/// `[offset, offset + num_colors)` into the target's same slots. Fails when
/// the span exceeds either side. Sources go through
/// `Palette::effective_colors` (the 256→2048 load expansion, palette.md).
pub fn palette_modify(
    target: &mut [u32],
    source: &Palette,
    offset: u32,
    num_colors: u32,
) -> Result<(), ClothingError> {
    let src = source.effective_colors();
    let (o, n) = (offset as usize, num_colors as usize);
    let end = o.saturating_add(n);
    if end > target.len() || end > src.len() {
        return Err(ClothingError::ModifyRange {
            offset,
            num_colors,
            target_len: target.len(),
            source_len: src.len(),
        });
    }
    target[o..end].copy_from_slice(&src[o..end]);
    Ok(())
}

/// §3.6 `Palette::makeModifiedPalette`: a single full-palette chain entry
/// just fetches that palette (no copy); otherwise a fresh 2048-slot palette
/// takes the whole base, then the chain in order. `fetch` resolves a Palette
/// DID from the portal.
pub fn make_modified_palette<F>(
    base: &Palette,
    chain: &[Subpalette],
    mut fetch: F,
) -> Result<Vec<u32>, ClothingError>
where
    F: FnMut(DataId) -> Option<Palette>,
{
    if let [only] = chain {
        if only.is_full_palette() {
            let p = fetch(only.sub_id).ok_or(ClothingError::MissingPalette(only.sub_id.raw()))?;
            return Ok(p.effective_colors().into_owned());
        }
    }
    let mut out = vec![0u32; FULL_PALETTE_COLORS as usize];
    palette_modify(&mut out, base, 0, FULL_PALETTE_COLORS)?;
    for s in chain {
        let p = fetch(s.sub_id).ok_or(ClothingError::MissingPalette(s.sub_id.raw()))?;
        palette_modify(&mut out, &p, s.offset, s.num_colors)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&v.to_le_bytes());
    }

    /// A synthetic two-table record: one base (one effect, one texture swap)
    /// and one template (one effect, two ranges) — the §3.1–§3.3 layout with
    /// palSet last.
    fn record_bytes() -> Vec<u8> {
        let mut b = Vec::new();
        w(&mut b, 0x1000_0002); // DID
        w(&mut b, (32 << 16) | 1); // base hash: table_size 32, count 1
        w(&mut b, 0x0200_0001); // key: wearer setup
        w(&mut b, 1); // numObjectEffects
        w(&mut b, 5); // partNum
        w(&mut b, 0x0100_1234); // objectID
        w(&mut b, 1); // numTextureEffects
        w(&mut b, 0x0500_0010); // oldTexID
        w(&mut b, 0x0500_0020); // newTexID
        w(&mut b, (32 << 16) | 1); // template hash
        w(&mut b, 4); // key: palette template id
        w(&mut b, 0x0600_7777); // iconID
        w(&mut b, 1); // numSubpalEffects
        w(&mut b, 2); // numRanges
        w(&mut b, 0); // offset
        w(&mut b, 8); // numColors
        w(&mut b, 16);
        w(&mut b, 24);
        w(&mut b, 0x0F00_0042); // palSetID — LAST (§4)
        b
    }

    /// §3.1–§3.3: exact consumption, field placement (palSet after the
    /// ranges), byte-exact re-encode.
    #[test]
    fn record_roundtrip() {
        let b = record_bytes();
        let t = ClothingTable::parse(&b, DataId::new(0x1000_0002)).unwrap();
        assert_eq!(t.bases.len(), 1);
        let base = &t.bases[0].1;
        assert_eq!(base.effects[0].part_num, 5);
        assert_eq!(base.effects[0].object_id, DataId::new(0x0100_1234));
        assert_eq!(
            base.effects[0].textures[0].new_tex,
            DataId::new(0x0500_0020)
        );
        let tmpl = &t.templates[0].1;
        assert_eq!(t.templates[0].0, 4);
        assert_eq!(tmpl.subpal_effects[0].pal_set, DataId::new(0x0F00_0042));
        assert_eq!(tmpl.subpal_effects[0].ranges, vec![(0, 8), (16, 24)]);
        assert_eq!(t.encode(), b);

        let mut extra = b.clone();
        extra.push(0);
        assert!(matches!(
            ClothingTable::parse(&extra, DataId::new(0x1000_0002)),
            Err(ClothingError::Surplus { .. })
        ));
    }

    /// §3.4: build through the direct base + template — one AnimPartChange,
    /// one TextureMapChange, one Subpalette per range with the shade-selected
    /// palette; the fallback path borrows the default wearer's base; an
    /// unmapped setup builds nothing.
    #[test]
    fn build_obj_desc_law() {
        let b = record_bytes();
        let t = ClothingTable::parse(&b, DataId::new(0x1000_0002)).unwrap();
        let palset = |did: DataId| {
            assert_eq!(did, DataId::new(0x0F00_0042));
            Some(PalSet {
                id: did,
                palettes: vec![DataId::new(0x0400_0001), DataId::new(0x0400_0002)],
            })
        };
        let mut out = ObjDesc::default();
        build_obj_desc(
            &t,
            DataId::new(0x0200_0001),
            4,
            &ShadePackage::splat(1.0),
            palset,
            &mut out,
        )
        .unwrap();
        assert_eq!(
            out.ap_changes,
            vec![AnimPartChange {
                part_index: 5,
                part_id: DataId::new(0x0100_1234),
            }]
        );
        assert_eq!(out.tm_changes.len(), 1);
        // Shade 1.0 selects the LAST palette (palette.md §3.3's epsilon law).
        assert_eq!(
            out.subpalettes,
            vec![
                Subpalette {
                    sub_id: DataId::new(0x0400_0002),
                    offset: 0,
                    num_colors: 8,
                },
                Subpalette {
                    sub_id: DataId::new(0x0400_0002),
                    offset: 16,
                    num_colors: 24,
                },
            ]
        );

        // An unmapped setup: success with nothing applied (§3.4/§4).
        let mut none = ObjDesc::default();
        build_obj_desc(
            &t,
            DataId::new(0x0200_9999),
            4,
            &ShadePackage::splat(0.0),
            palset,
            &mut none,
        )
        .unwrap();
        assert_eq!(none, ObjDesc::default());

        // A missing template key fails the build (§3.4).
        let mut out2 = ObjDesc::default();
        assert_eq!(
            build_obj_desc(
                &t,
                DataId::new(0x0200_0001),
                9,
                &ShadePackage::splat(0.0),
                palset,
                &mut out2,
            ),
            Err(BuildError::MissingTemplate(9))
        );
    }

    /// §3.4: ShadePackage clamps (index ≥ 4 reads slot 3), splat replicates.
    #[test]
    fn shade_package_clamps() {
        let s = ShadePackage::new([0.1, 0.2, 0.3, 0.4]);
        assert_eq!(s.get(0), 0.1);
        assert_eq!(s.get(3), 0.4);
        assert_eq!(s.get(7), 0.4);
        assert_eq!(ShadePackage::splat(0.9).get(2), 0.9);
    }

    /// §3.6: the full-palette entry removes every existing entry when added
    /// (bulldozer) and blocks later partials (shield); identical ranges
    /// replace; the 255 cap drops overflow.
    #[test]
    fn subpalette_composition_laws() {
        let sp = |sub: u32, off: u32, n: u32| Subpalette {
            sub_id: DataId::new(sub),
            offset: off,
            num_colors: n,
        };
        let mut d = ObjDesc::default();
        d.add_subpalette(sp(1, 0, 8));
        d.add_subpalette(sp(2, 16, 8));
        // Identical range replaces (the newer entry wins, appended last).
        d.add_subpalette(sp(3, 0, 8));
        assert_eq!(d.subpalettes, vec![sp(2, 16, 8), sp(3, 0, 8)]);
        // Bulldozer: full-palette removes everything.
        d.add_subpalette(sp(4, 0, 0x800));
        assert_eq!(d.subpalettes, vec![sp(4, 0, 0x800)]);
        // Shield: later partials are dropped entirely.
        d.add_subpalette(sp(5, 8, 8));
        assert_eq!(d.subpalettes, vec![sp(4, 0, 0x800)]);
        // A later full-palette still replaces (order of arrival matters).
        d.add_subpalette(sp(6, 0, 0x800));
        assert_eq!(d.subpalettes, vec![sp(6, 0, 0x800)]);

        // The 255 cap: entry 256 is deleted on arrival.
        let mut full = ObjDesc::default();
        for i in 0..300u32 {
            full.add_subpalette(sp(7, i * 8, 8));
        }
        assert_eq!(full.subpalettes.len(), OBJDESC_LIST_CAP);
    }

    /// §3.6: texture replaces on (part, old); part replaces on part alone.
    #[test]
    fn change_replacement_laws() {
        let mut d = ObjDesc::default();
        let tm = |p: u32, old: u32, new: u32| TextureMapChange {
            part_index: p,
            old_tex: DataId::new(old),
            new_tex: DataId::new(new),
        };
        d.add_texture_map_change(tm(1, 0x0500_0001, 0x0500_0002));
        d.add_texture_map_change(tm(1, 0x0500_0003, 0x0500_0004));
        d.add_texture_map_change(tm(1, 0x0500_0001, 0x0500_0005));
        assert_eq!(
            d.tm_changes,
            vec![
                tm(1, 0x0500_0003, 0x0500_0004),
                tm(1, 0x0500_0001, 0x0500_0005)
            ]
        );
        let ap = |p: u32, id: u32| AnimPartChange {
            part_index: p,
            part_id: DataId::new(id),
        };
        d.add_anim_part_change(ap(2, 0x0100_0001));
        d.add_anim_part_change(ap(2, 0x0100_0002));
        assert_eq!(d.ap_changes, vec![ap(2, 0x0100_0002)]);
    }

    /// §3.6: Modify copies the span into the same slots and bounds-checks;
    /// makeModifiedPalette takes the whole base then the chain in order, with
    /// the single-full-palette shortcut.
    #[test]
    fn substitution_core() {
        let pal = |id: u32, fill: u32| Palette {
            id: DataId::new(id),
            colors: vec![fill; 0x800],
        };
        let base = pal(0x0400_0001, 0xAAAA_AAAA);
        let red = pal(0x0400_0002, 0xFFFF_0000);
        let fetch = |did: DataId| match did.raw() {
            0x0400_0002 => Some(red.clone()),
            _ => None,
        };
        let chain = [Subpalette {
            sub_id: DataId::new(0x0400_0002),
            offset: 8,
            num_colors: 16,
        }];
        let out = make_modified_palette(&base, &chain, fetch).unwrap();
        assert_eq!(out.len(), 0x800);
        assert_eq!(out[7], 0xAAAA_AAAA);
        assert_eq!(out[8], 0xFFFF_0000);
        assert_eq!(out[23], 0xFFFF_0000);
        assert_eq!(out[24], 0xAAAA_AAAA);

        // The single-full-palette shortcut fetches, never copies the base.
        let full = [Subpalette {
            sub_id: DataId::new(0x0400_0002),
            offset: 0,
            num_colors: 0x800,
        }];
        let out = make_modified_palette(&base, &full, fetch).unwrap();
        assert!(out.iter().all(|&c| c == 0xFFFF_0000));

        // Modify bounds-checks the span.
        let mut target = vec![0u32; 16];
        assert!(matches!(
            palette_modify(&mut target, &red, 8, 16),
            Err(ClothingError::ModifyRange { .. })
        ));
    }
}
