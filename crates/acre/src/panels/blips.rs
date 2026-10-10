//! `panels.md` §6.9.2 — the radar blip table: which objects are on the radar,
//! what colour each one is, and which primitive draws it.
//!
//! This is the gameplay half of the radar and it lives here for the reason
//! every other binding does: `ac-ui` depends on no gameplay crate, and the
//! ladder below reads six `_bitfield` bits, two wire bytes, the player's own
//! PK state, the fellowship roster and the allegiance monarch. The widget is
//! handed a finished [`Blip`] — position, colour, shape, selected — and draws
//! it (`ac_ui::draw`'s primitive table).
//!
//! **Three things this module is not.** Colour is not a weenie type and not a
//! quality (§6.9's old binding line said both and is corrected); the shape
//! ladder has five reachable values, not seven; and the selection mark is a
//! static box, not an animation. The animated four arrows are a different
//! widget in the 3D window — [`crate::panels::vivid`].

use ac_inventory::place::bf;
use ac_types::position::Position;
use ac_ui::binding::{Blip, BlipShape};

/// The ten literal `RGBAColor` constants of §6.9.2, as (r, g, b) floats. The
/// alpha is 1.0 in every row and is never touched by the brightness rule, so
/// it is not carried.
///
/// These are float constants in the image, not DAT rows, and the channel byte
/// a client must produce is `trunc(c × 255)` — so they stay floats here and
/// are quantised once, after the dim multiply, in [`packed`].
pub mod palette {
    pub const BLUE: [f32; 3] = [0.25, 0.66, 1.0];
    pub const GOLD: [f32; 3] = [1.0, 0.67, 0.0];
    pub const YELLOW: [f32; 3] = [1.0, 1.0, 0.5];
    pub const WHITE: [f32; 3] = [1.0, 1.0, 1.0];
    pub const RED: [f32; 3] = [1.0, 0.25, 0.39];
    pub const PURPLE: [f32; 3] = [0.75, 0.39, 1.0];
    pub const PINK: [f32; 3] = [1.0, 0.66, 0.75];
    pub const GREEN: [f32; 3] = [0.0, 0.5, 0.25];
    pub const CYAN: [f32; 3] = [0.0, 1.0, 1.0];
    pub const BRIGHT_GREEN: [f32; 3] = [0.0, 1.0, 0.0];
}

/// The thirteen role-named globals of §6.9.2, each an alias of one palette
/// entry. Two of them — `RadarNPC` and `RadarAdvocate` — are never reached by
/// the colour ladder (an NPC comes out yellow through `RadarVendor` or a
/// server-set `_blipColor` of 8); they are here because the table is the
/// table, and `RadarGreen` is the one palette colour no role uses at all.
pub mod role {
    use super::palette;

    pub const LIFE_STONE: [f32; 3] = palette::BLUE;
    pub const CREATURE: [f32; 3] = palette::GOLD;
    pub const NPC: [f32; 3] = palette::YELLOW;
    pub const VENDOR: [f32; 3] = palette::YELLOW;
    pub const DEFAULT: [f32; 3] = palette::WHITE;
    pub const PLAYER_KILLER: [f32; 3] = palette::RED;
    pub const PORTAL: [f32; 3] = palette::PURPLE;
    pub const ADVOCATE: [f32; 3] = palette::PINK;
    pub const PK_LITE: [f32; 3] = palette::PINK;
    pub const ADMIN: [f32; 3] = palette::CYAN;
    pub const SENTINEL: [f32; 3] = palette::CYAN;
    pub const FELLOWSHIP: [f32; 3] = palette::BRIGHT_GREEN;
    pub const FELLOWSHIP_LEADER: [f32; 3] = palette::BRIGHT_GREEN;
}

/// `_blipColor` 1…10 → the palette, **in the jump table's own order** — which
/// is not the declaration order, and where 3 is White and not the Yellow a
/// reader expects. Anything outside 1…10 (the zero "no override" included) is
/// not a colour at all and falls through to the rest of the ladder.
fn blip_color_override(v: u8) -> Option<[f32; 3]> {
    Some(match v {
        1 => palette::BLUE,
        2 => palette::GOLD,
        3 => palette::WHITE,
        4 => palette::PURPLE,
        5 => palette::RED,
        6 => palette::PINK,
        7 => palette::GREEN,
        8 => palette::YELLOW,
        9 => palette::CYAN,
        10 => palette::BRIGHT_GREEN,
        _ => return None,
    })
}

/// `RadarEnum` — `ACCWeenieObject::InqShowableOnRadar`'s domain
/// (`messages-inbound.md` §3.7.5 field 21). Only the last three are ever
/// drawn.
pub mod radar_enum {
    pub const UNDEF: u8 = 0;
    pub const SHOW_NEVER: u8 = 1;
    pub const SHOW_MOVEMENT: u8 = 2;
    pub const SHOW_ATTACKING: u8 = 3;
    pub const SHOW_ALWAYS: u8 = 4;
}

/// `ITEM_TYPE::TYPE_CREATURE` — the bit the `IsCreature` arm of ladder row 4
/// reads (`ac_inventory::place::TYPE_CREATURE`, restated here so this module
/// reads as one table).
const TYPE_CREATURE: u32 = 0x0000_0010;

/// `CPlayerSystem::GetRadarRadius`, refreshed every tick: `m_fRadarRange` is
/// **75.0 outdoors and 25.0 indoors** (`RADAR_OUTDOOR_RADIUS` /
/// `RADAR_INDOOR_RADIUS`).
pub const RADAR_OUTDOOR_RADIUS: f32 = 75.0;
pub const RADAR_INDOOR_RADIUS: f32 = 25.0;

/// §6.9.2's brightness rule, and it is the one thing that is not a colour
/// lookup: `DrawObjects` multiplies **r, g and b — never a** — by 1.0 when the
/// object's player-space `|z|` is under 5.0 and by 0.65 otherwise.
pub const DIM_FACTOR: f32 = 0.65;
/// The altitude the dim starts at, in player-space units.
pub const DIM_ALTITUDE: f32 = 5.0;

/// The radar range for a cell: an indoor EnvCell (`(id & 0xFFFF) >= 0x100`,
/// `physics/frame.md` §3.6's band) gets 25 m, everything outdoors 75 m.
pub fn radar_range(objcell_id: u32) -> f32 {
    if objcell_id & 0xFFFF >= 0x100 {
        RADAR_INDOOR_RADIUS
    } else {
        RADAR_OUTDOOR_RADIUS
    }
}

/// `trunc(c × 255)` per channel, packed 0xRRGGBB — applied AFTER the dim
/// multiply, which is the order §6.9.2's worked bytes come out of (dimmed
/// Purple is (124, 64, 165), dimmed Gold (165, 111, 0)).
pub fn packed(c: [f32; 3], factor: f32) -> u32 {
    let q = |v: f32| ((v * factor * 255.0) as u32).min(255);
    (q(c[0]) << 16) | (q(c[1]) << 8) | q(c[2])
}

/// One tracked object, exactly as §6.9.2's two ladders read it. Every field is
/// a wire fact of the object's `PublicWeenieDesc`; nothing here is interpreted
/// before the ladder runs. Where it is is NOT here: a blip's position is the
/// body's live `m_position`, read at the paint (§6.9.9).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RadarObject {
    pub gid: u32,
    /// `_bitfield` — the `BF_*` word.
    pub bitfield: u32,
    /// `_blipColor` (0 = the server set none).
    pub blip_color: u8,
    /// `_radar_enum` — the membership gate.
    pub radar_enum: u8,
    /// `ITEM_TYPE`, read only by the `IsCreature` arm of row 4.
    pub object_type: u32,
    /// `_monarch` — the head of this object's allegiance, or `None`.
    pub monarch: Option<u32>,
    /// Whether the client has a physics object for it — `AddObject`'s third
    /// clause and half of `InqShowableOnRadar`. A create carrying a position
    /// is what makes this true for us.
    pub has_physics: bool,
}

/// The player's own state, which decides half of both ladders: rows 6…12 of
/// the colour ladder and rows 1…4 of the shape ladder all compare the object
/// against **you**. (`OnQualityChanged` re-looks every entry when a quality on
/// the player changes, for exactly this reason.)
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PlayerRadarState {
    pub gid: u32,
    /// The player's own `IsPK` / `IsPKLite`, which rows 3 and 4 of the shape
    /// ladder test MUTUALLY — a PK sees an X only from another PK.
    pub is_pk: bool,
    pub is_pk_lite: bool,
    /// The player's own `_monarch`, for `IsAllegianceMember`.
    pub monarch: Option<u32>,
}

/// `ClientFellowshipSystem` as the two ladders ask for it.
#[derive(Debug, Clone, Copy, Default)]
pub struct FellowshipView<'a> {
    pub members: &'a [u32],
    pub leader: Option<u32>,
}

impl FellowshipView<'_> {
    /// `ClientFellowshipSystem::IsFellow`.
    pub fn is_fellow(&self, id: u32) -> bool {
        self.members.contains(&id)
    }
    /// `ClientFellowshipSystem::IsFellowshipLeader`.
    pub fn is_leader(&self, id: u32) -> bool {
        self.leader == Some(id) && self.is_fellow(id)
    }
}

/// The four `ACCWeenieObject` virtuals §6.9.2 names by vtable slot.
///
/// **[STATED — `ui/panels.md` §6.9.4: A36's readings are correct]** the spec gives these as virtuals (`IsCreature` +0x2C,
/// `IsPlayer` +0x10, `IsPK` +0x20, `IsPKLite` +0x24) and does not say what
/// they read. Three of them are answered here from the `BF_*` bits that carry
/// exactly those meanings (`world/inventory.md` §3.14.10 —
/// `BF_PLAYER 0x8`, `BF_PLAYER_KILLER 0x20`, `BF_PKLITE_PKSTATUS 0x2000000`)
/// and `IsCreature` from `ITEM_TYPE`, which is the same reading
/// `ac_inventory::place`'s §3.14.3 drop path already makes for `IsPlayer`
/// (`is_player` there) and `IsCreature`. It is consistent with the rest of the
/// client rather than newly invented, but it IS a derivation, and it is on the
/// RE-gap list.
pub mod virt {
    use super::{bf, TYPE_CREATURE};

    pub fn is_player(bitfield: u32) -> bool {
        bitfield & bf::PLAYER != 0
    }
    pub fn is_pk(bitfield: u32) -> bool {
        bitfield & bf::PLAYER_KILLER != 0
    }
    pub fn is_pk_lite(bitfield: u32) -> bool {
        bitfield & bf::PKLITE_PKSTATUS != 0
    }
    pub fn is_creature(object_type: u32) -> bool {
        object_type & TYPE_CREATURE != 0
    }
}

/// `gmRadarUI::GetBlipColor` — §6.9.2's colour ladder, first match wins. The
/// answer is the un-dimmed float triple; `DrawObjects` applies the brightness
/// afterwards, which is why this returns a colour and not a packed byte.
///
/// Note where the player-state overlay sits: PK / PK-lite / admin are rows
/// *inside* the ladder, fellowship is applied *after* it — so a fellow who is
/// also a PK draws green, not red. Rows 6–12 are reachable only for players,
/// so a monster is never green.
pub fn blip_color(o: &RadarObject, me: &PlayerRadarState, fel: FellowshipView<'_>) -> [f32; 3] {
    // 0 — UiHidden. (An object with this bit is not in the table at all; the
    // row exists because `GetBlipColor` is also called by id, from the 3D
    // indicator, on an object the radar may never have admitted.)
    if o.bitfield & bf::UI_HIDDEN != 0 {
        return role::DEFAULT;
    }
    // 1 — the wire's own override, before every flag test.
    if o.blip_color != 0 {
        // Anything outside 1…10 is `RadarDefault`, NOT a fall-through.
        return blip_color_override(o.blip_color).unwrap_or(role::DEFAULT);
    }
    // 2, 3 — Portal then Vendor.
    if o.bitfield & bf::PORTAL != 0 {
        return role::PORTAL;
    }
    if o.bitfield & bf::VENDOR != 0 {
        return role::VENDOR;
    }
    // 4 — an attackable non-player creature.
    if o.bitfield & bf::ATTACKABLE != 0
        && virt::is_creature(o.object_type)
        && !virt::is_player(o.bitfield)
    {
        return role::CREATURE;
    }
    // 5 — everything that is not a player stops here.
    if !virt::is_player(o.bitfield) {
        return role::DEFAULT;
    }
    // 6…10 — the player arm.
    let base = if o.bitfield & bf::ADMIN != 0 && o.bitfield & bf::HIDDEN_ADMIN == 0 {
        role::ADMIN
    } else if virt::is_pk(o.bitfield) {
        role::PLAYER_KILLER
    } else if virt::is_pk_lite(o.bitfield) {
        role::PK_LITE
    } else if o.bitfield & bf::FREE_PKSTATUS != 0 {
        role::CREATURE
    } else {
        role::DEFAULT
    };
    // 11, 12 — unconditionally overriding 6…10.
    if fel.is_leader(o.gid) {
        return role::FELLOWSHIP_LEADER;
    }
    if fel.is_fellow(o.gid) {
        return role::FELLOWSHIP;
    }
    let _ = me;
    base
}

/// `gmRadarUI::GetBlipShape` — §6.9.2's shape ladder, first match wins.
/// `None` is `Undef (0)`, and an object whose shape is `Undef` is refused by
/// `AddObject`: it is not a shape, it is a membership answer.
pub fn blip_shape(
    o: &RadarObject,
    me: &PlayerRadarState,
    fel: FellowshipView<'_>,
) -> Option<BlipShape> {
    if o.bitfield & bf::UI_HIDDEN != 0 {
        return None;
    }
    // 1 — a fellow: `Fellowship (6)` MINUS `IsFellowshipLeader`, i.e. 6 for a
    // member and `FellowshipLeader (5)` for the leader.
    if fel.is_fellow(o.gid) {
        return Some(if fel.is_leader(o.gid) {
            BlipShape::FellowshipLeader
        } else {
            BlipShape::Fellowship
        });
    }
    // 2 — `ACCWeenieObject::IsAllegianceMember(player)`.
    if is_allegiance_member(o, me) {
        return Some(BlipShape::AllegianceMember);
    }
    // 3, 4 — the MUTUAL PK tests: each virtual is asked of the other object
    // AND of the player, so a PK sees an X only from another PK.
    if virt::is_pk(o.bitfield) && me.is_pk {
        return Some(BlipShape::Threat);
    }
    if virt::is_pk_lite(o.bitfield) && me.is_pk_lite {
        return Some(BlipShape::Threat);
    }
    // 5 — otherwise.
    Some(BlipShape::Default)
}

/// `ACCWeenieObject::IsAllegianceMember(player)`.
///
/// **[STATED — `ui/panels.md` §6.9.4: A36's readings are correct]** the spec names the call and not its body. Read here as "we
/// share a monarch": the object's `_monarch` (`PublicWeenieDesc` header bit
/// 0x40) equals the player's own and is non-zero. That is the only allegiance
/// identity a world object carries on the wire — the M10 allegiance profile is
/// the player's own tree and says nothing about an arbitrary object — so it is
/// the only reading available from `specs/`, and it is on the RE-gap list.
fn is_allegiance_member(o: &RadarObject, me: &PlayerRadarState) -> bool {
    match (o.monarch, me.monarch) {
        (Some(a), Some(b)) => a != 0 && a == b,
        _ => false,
    }
}

/// `ACCWeenieObject::InqShowableOnRadar` — a physics object exists AND the
/// wire's `radar_enum` is `ShowMovement (2)`, `ShowAttacking (3)` or
/// `ShowAlways (4)`. `Undef (0)` and `ShowNever (1)` are never drawn.
pub fn showable_on_radar(o: &RadarObject) -> bool {
    o.has_physics
        && matches!(
            o.radar_enum,
            radar_enum::SHOW_MOVEMENT | radar_enum::SHOW_ATTACKING | radar_enum::SHOW_ALWAYS
        )
}

/// `gmRadarUI::AddObject` — the membership rule, all five clauses.
pub fn admits(o: &RadarObject, me: &PlayerRadarState, fel: FellowshipView<'_>) -> bool {
    o.bitfield & bf::UI_HIDDEN == 0
        && o.gid != me.gid
        && o.has_physics
        && showable_on_radar(o)
        && blip_shape(o, me, fel).is_some()
}

/// One `m_aRadarInfos` entry (`panels.md` §6.9.9 `[I]`): `{object, colour, shape}` and
/// **no position**. Colour and shape are the ladders' answers cached at `AddObject`
/// and recomputed only on `ChangeRadarLook` or a quality change (§6.9.2); the list is
/// kept by events, never rebuilt per paint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RadarInfo {
    pub gid: u32,
    /// `GetBlipColor`'s answer, undimmed (the brightness is the paint's, by `|z|`).
    pub color: [f32; 3],
    /// `GetBlipShape`'s answer. `None` (`Undef`) only after a re-look of an entry
    /// `AddObject` had admitted — see [`project`].
    pub shape: Option<BlipShape>,
}

/// `GetBlipColor` + `GetBlipShape` for one object — what `AddObject`, a
/// `ChangeRadarLook` and a quality change store in its [`RadarInfo`] (§6.9.2).
pub fn look(o: &RadarObject, me: &PlayerRadarState, fel: FellowshipView<'_>) -> RadarInfo {
    RadarInfo {
        gid: o.gid,
        color: blip_color(o, me, fel),
        shape: blip_shape(o, me, fel),
    }
}

/// `gmRadarUI::DrawObjects` (`panels.md` §6.9.9), once per paint, over the
/// event-kept list in its order:
///
/// 1. the body: `body(gid)` is `CObjectMaint::GetObjectA` → the object's LIVE
///    `CPhysicsObj::m_position` — the frame its model is drawn at now; skipped when
///    there is none or its cell id is 0;
/// 2. `SmartBox::convert_to_player_space` = `Position::localtolocal(&player, &body,
///    (0,0,0))` — the body's origin taken into the player's own live frame (its
///    whole rotation), both read at this paint;
/// 3. the circular cut `v.x² + v.y² < (range − 1.0)²` at the player cell's range
///    (75 m out, 25 m in), and the brightness by `|v.z| < 5.0`.
///
/// What crosses to the widget is `v / range` (a radius fraction); the widget does
/// the `R` scale, the `_ftol2` truncation and the square clip. [DERIVED — declared,
/// RD2 5] retail computes `v·R / range`; `(v / range)·R` can differ in the last ulp
/// (`ac_ui::draw::radar_blip_pixel`). No previous position, velocity or filter
/// exists anywhere on this path (§6.9.9 item 4).
///
/// [DERIVED — declared, RD2 1] An entry whose cached shape is `Undef` draws nothing
/// (a re-look of an admitted entry can answer it; §6.9 does not state `DrawBlip`'s
/// arm for it).
pub fn project(
    player: &Position,
    infos: &[RadarInfo],
    mut body: impl FnMut(u32) -> Option<Position>,
    selected: Option<u32>,
) -> Vec<Blip> {
    let range = radar_range(player.objcell.raw());
    let cut = range - 1.0;
    infos
        .iter()
        .filter_map(|info| {
            let shape = info.shape?;
            let b = body(info.gid)?;
            if b.objcell.raw() == 0 {
                return None;
            }
            let v = player.localtolocal(b.objcell.raw(), b.frame.origin);
            if v.x * v.x + v.y * v.y >= cut * cut {
                return None;
            }
            // The brightness rule: r, g and b (never a) at 0.65 beyond five
            // units of altitude.
            let factor = if v.z.abs() < DIM_ALTITUDE {
                1.0
            } else {
                DIM_FACTOR
            };
            Some(Blip {
                gid: info.gid,
                dx: v.x / range,
                dy: v.y / range,
                color: packed(info.color, factor),
                shape,
                selected: selected == Some(info.gid),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(gid: u32, bitfield: u32) -> RadarObject {
        RadarObject {
            gid,
            bitfield,
            blip_color: 0,
            radar_enum: radar_enum::SHOW_ALWAYS,
            object_type: 0,
            monarch: None,
            has_physics: true,
        }
    }

    /// A position in cell `cell` at `origin`, turned `heading` degrees (0 = north).
    fn at(cell: u32, origin: [f32; 3], heading: f32) -> Position {
        let mut f = ac_types::frame::Frame::from_origin(origin.into());
        f.set_heading(heading);
        Position::new(ac_types::LandcellId(cell), f)
    }

    /// The live-body projection over one contact standing at `body`.
    fn one(player: &Position, o: &RadarObject, body: Position, sel: Option<u32>) -> Vec<Blip> {
        let info = look(o, &ME, FellowshipView::default());
        project(player, &[info], |_| Some(body), sel)
    }

    const ME: PlayerRadarState = PlayerRadarState {
        gid: 7,
        is_pk: false,
        is_pk_lite: false,
        monarch: None,
    };

    /// §6.9.2's own worked bytes: dimmed Purple is (124, 64, 165) and dimmed
    /// Gold (165, 111, 0).
    #[test]
    fn the_dim_law_reproduces_the_spec_bytes() {
        assert_eq!(packed(palette::PURPLE, DIM_FACTOR), 0x7C_40_A5);
        assert_eq!(packed(palette::GOLD, DIM_FACTOR), 0xA5_6F_00);
        assert_eq!(packed(palette::WHITE, 1.0), 0xFF_FF_FF);
        assert_eq!(packed(palette::BRIGHT_GREEN, 1.0), 0x00_FF_00);
    }

    /// Row 1 wins over every flag below it, and a value outside 1…10 is
    /// `RadarDefault` rather than a fall-through to the flags.
    #[test]
    fn the_wire_override_is_row_one_and_out_of_range_is_default() {
        let mut o = obj(1, bf::PORTAL);
        o.blip_color = 8;
        assert_eq!(blip_color(&o, &ME, FellowshipView::default()), role::VENDOR);
        o.blip_color = 42;
        assert_eq!(
            blip_color(&o, &ME, FellowshipView::default()),
            role::DEFAULT
        );
        o.blip_color = 0;
        assert_eq!(blip_color(&o, &ME, FellowshipView::default()), role::PORTAL);
    }

    /// The jump table's own order — 3 is White, 8 is Yellow.
    #[test]
    fn the_override_table_is_the_jump_tables_order() {
        assert_eq!(blip_color_override(3), Some(palette::WHITE));
        assert_eq!(blip_color_override(8), Some(palette::YELLOW));
        assert_eq!(blip_color_override(0), None);
        assert_eq!(blip_color_override(11), None);
    }

    /// Row 4 needs all three of Attackable, IsCreature and not-IsPlayer.
    #[test]
    fn a_monster_is_gold_and_a_bare_item_is_white() {
        let mut m = obj(1, bf::ATTACKABLE);
        m.object_type = TYPE_CREATURE;
        assert_eq!(
            blip_color(&m, &ME, FellowshipView::default()),
            role::CREATURE
        );
        // Attackable but not a creature: falls past row 4 to row 5.
        let mut item = obj(2, bf::ATTACKABLE);
        item.object_type = 0;
        assert_eq!(
            blip_color(&item, &ME, FellowshipView::default()),
            role::DEFAULT
        );
    }

    /// The player arm, and the two orderings that are easy to get wrong: an
    /// admin who is also HiddenAdmin is NOT cyan, and fellowship overrides
    /// PK — a fellow who is a player killer draws green, not red.
    #[test]
    fn the_player_arm_and_the_fellowship_override() {
        let plain = obj(1, bf::PLAYER);
        assert_eq!(
            blip_color(&plain, &ME, FellowshipView::default()),
            role::DEFAULT
        );
        let pk = obj(1, bf::PLAYER | bf::PLAYER_KILLER);
        assert_eq!(
            blip_color(&pk, &ME, FellowshipView::default()),
            role::PLAYER_KILLER
        );
        let lite = obj(1, bf::PLAYER | bf::PKLITE_PKSTATUS);
        assert_eq!(
            blip_color(&lite, &ME, FellowshipView::default()),
            role::PK_LITE
        );
        let admin = obj(1, bf::PLAYER | bf::ADMIN);
        assert_eq!(
            blip_color(&admin, &ME, FellowshipView::default()),
            role::ADMIN
        );
        let hidden = obj(1, bf::PLAYER | bf::ADMIN | bf::HIDDEN_ADMIN);
        assert_eq!(
            blip_color(&hidden, &ME, FellowshipView::default()),
            role::DEFAULT
        );
        let free = obj(1, bf::PLAYER | bf::FREE_PKSTATUS);
        assert_eq!(
            blip_color(&free, &ME, FellowshipView::default()),
            role::CREATURE
        );
        let fel = FellowshipView {
            members: &[1],
            leader: Some(9),
        };
        assert_eq!(blip_color(&pk, &ME, fel), role::FELLOWSHIP);
        let led = FellowshipView {
            members: &[1],
            leader: Some(1),
        };
        assert_eq!(blip_color(&pk, &ME, led), role::FELLOWSHIP_LEADER);
        // Rows 6–12 are reachable only for players: a monster in a fellowship
        // id set is still gold, because row 4 already answered.
        let mut m = obj(1, bf::ATTACKABLE);
        m.object_type = TYPE_CREATURE;
        assert_eq!(blip_color(&m, &ME, fel), role::CREATURE);
    }

    /// The shape ladder, including the MUTUAL PK test.
    #[test]
    fn the_shape_ladder() {
        let fel = FellowshipView {
            members: &[1],
            leader: Some(1),
        };
        assert_eq!(
            blip_shape(&obj(1, bf::PLAYER), &ME, fel),
            Some(BlipShape::FellowshipLeader)
        );
        let member = FellowshipView {
            members: &[1],
            leader: Some(9),
        };
        assert_eq!(
            blip_shape(&obj(1, bf::PLAYER), &ME, member),
            Some(BlipShape::Fellowship)
        );
        // A PK seen by a non-PK is NOT a threat — the test is mutual.
        let pk = obj(1, bf::PLAYER | bf::PLAYER_KILLER);
        assert_eq!(
            blip_shape(&pk, &ME, FellowshipView::default()),
            Some(BlipShape::Default)
        );
        let me_pk = PlayerRadarState { is_pk: true, ..ME };
        assert_eq!(
            blip_shape(&pk, &me_pk, FellowshipView::default()),
            Some(BlipShape::Threat)
        );
        // A shared monarch is the hollow box.
        let mut ally = obj(1, bf::PLAYER);
        ally.monarch = Some(0x5000_0001);
        let me_all = PlayerRadarState {
            monarch: Some(0x5000_0001),
            ..ME
        };
        assert_eq!(
            blip_shape(&ally, &me_all, FellowshipView::default()),
            Some(BlipShape::AllegianceMember)
        );
        // UiHidden is `Undef`, which is a membership answer.
        assert_eq!(
            blip_shape(&obj(1, bf::UI_HIDDEN), &ME, FellowshipView::default()),
            None
        );
    }

    /// `AddObject`'s five clauses, one at a time.
    #[test]
    fn the_membership_rule() {
        let f = FellowshipView::default();
        assert!(admits(&obj(1, 0), &ME, f));
        assert!(!admits(&obj(ME.gid, 0), &ME, f), "never the player itself");
        assert!(!admits(&obj(1, bf::UI_HIDDEN), &ME, f), "UiHidden");
        let mut no_physics = obj(1, 0);
        no_physics.has_physics = false;
        assert!(!admits(&no_physics, &ME, f));
        for e in [radar_enum::UNDEF, radar_enum::SHOW_NEVER] {
            let mut o = obj(1, 0);
            o.radar_enum = e;
            assert!(!admits(&o, &ME, f), "radar_enum {e} is never drawn");
        }
        for e in [
            radar_enum::SHOW_MOVEMENT,
            radar_enum::SHOW_ATTACKING,
            radar_enum::SHOW_ALWAYS,
        ] {
            let mut o = obj(1, 0);
            o.radar_enum = e;
            assert!(admits(&o, &ME, f));
        }
    }

    /// The projection (§6.9.9 step 2): `localtolocal` into the player's own frame
    /// (so the radar is heading-up, not north-up), the circular cut at `range − 1`,
    /// and the altitude dim.
    #[test]
    fn the_projection_is_player_space_and_cuts_at_range_minus_one() {
        let c = 0x0102_0001;
        let player = at(c, [96.0, 96.0, 0.0], 0.0); // facing north (+y)
                                                    // 24 m east of a north-facing player is +x on the radar.
        let east = obj(1, 0);
        let blips = one(&player, &east, at(c, [120.0, 96.0, 0.0], 0.0), None);
        assert_eq!(blips.len(), 1);
        assert!((blips[0].dx - 24.0 / 75.0).abs() < 1e-6);
        assert!(blips[0].dy.abs() < 1e-6);
        // Turn the player to face west (heading 270): the same object is now
        // BEHIND, i.e. −y in player space.
        let west_facing = at(c, [96.0, 96.0, 0.0], 270.0);
        let b = one(&west_facing, &east, at(c, [120.0, 96.0, 0.0], 0.0), None);
        assert!(b[0].dx.abs() < 1e-5);
        assert!((b[0].dy + 24.0 / 75.0).abs() < 1e-5);
        // Exactly at the cut is OUT (the test is strict `<`).
        assert!(one(&player, &east, at(c, [96.0 + 74.0, 96.0, 0.0], 0.0), None).is_empty());
        // Six units up is dimmed; four is not.
        let high = obj(1, bf::PORTAL);
        assert_eq!(
            one(&player, &high, at(c, [100.0, 96.0, 6.0], 0.0), None)[0].color,
            packed(palette::PURPLE, DIM_FACTOR)
        );
        assert_eq!(
            one(&player, &high, at(c, [100.0, 96.0, 4.0], 0.0), None)[0].color,
            packed(palette::PURPLE, 1.0)
        );
    }

    /// Indoors the range is 25 m, not 75.
    #[test]
    fn the_range_is_a_quarter_indoors() {
        assert_eq!(radar_range(0xA9B4_0001), RADAR_OUTDOOR_RADIUS);
        assert_eq!(radar_range(0xA9B4_0100), RADAR_INDOOR_RADIUS);
    }

    /// The selection flag is the id compare and nothing else.
    #[test]
    fn selected_is_the_id_compare() {
        let c = 0x0102_0001;
        let player = at(c, [96.0, 96.0, 0.0], 0.0);
        let o = obj(11, 0);
        let body = at(c, [100.0, 96.0, 0.0], 0.0);
        assert!(one(&player, &o, body, Some(11))[0].selected);
        assert!(!one(&player, &o, body, Some(12))[0].selected);
    }
}
