//! DID_MAPPER records (`dat/didmapper.md`): a serialized `EnumIDMap` — the
//! dictionary the client uses to name DAT records symbolically ("UIASSET row
//! PlayerIcon" instead of "0x0600127E"). §3.1's format: the `DBObj` envelope
//! (own DID) then FOUR intrusive hash tables in `uilayout.md` §3.2's ihash
//! wire form — enum→DID, enum→name, and the two editor-side *Internal* twins.
//!
//! Lookup is two-level (§3.2): the master map `0x25000000` maps a *map id*
//! to the mapper record's DID; that mapper maps the caller's enum to the
//! target. [`EnumIdMap::did_for`] is one level; the caller composes them.

use crate::cursor::Cur;
use crate::uilayout::IHash;
use crate::uiprims::{done, parse_ihash, pstr_a, UiDatError};

/// The retail master map (`didmapper.md` §3.3).
pub const MASTER_MAP: u32 = 0x2500_0000;
/// Master-map row 7 → the UIASSET mapper (§3.4: `PlayerIcon`, `PaperDollAnimation`, …).
pub const MAP_UIASSET: u32 = 0x7;
/// Master-map row 0x10000002 → `UIAttributeIcons`: the six primary-attribute
/// row icons the `widgets.md` §4.6 InfoRegion rows draw
/// (`types/character.md` §3.7's `DBObj::GetDIDByEnum`).
pub const MAP_UI_ATTRIBUTE_ICONS: u32 = 0x1000_0002;
/// Master-map row 0x10000003 → `UIAttribute2ndIcons`: the vital row icons,
/// keyed by EITHER half of a vital pair (both halves name the same surface).
pub const MAP_UI_ATTRIBUTE2ND_ICONS: u32 = 0x1000_0003;
/// Master-map row 0x10000004 → `UIIconBackgrounds`: the icon underlay per
/// ITEM_TYPE (`ui/widgets.md` §4.2's `RenderIcons`).
pub const MAP_UI_ICON_BACKGROUNDS: u32 = 0x1000_0004;
/// Master-map row 0x10000005 → `UIEffectIcons`: the icon-outline texture per
/// `UIEffects` bit (`ui/widgets.md` §4.2's `RenderIcons` ReplaceColor step).
pub const MAP_UI_EFFECT_ICONS: u32 = 0x1000_0005;
/// Master-map row 0x10000006 → `UISpellBackgrounds`: the scarab plate per
/// power level (`ui/widgets.md` §4.13's `CompositeSpellIcon` pass 1).
pub const MAP_UI_SPELL_BACKGROUNDS: u32 = 0x1000_0006;
/// Master-map row 0x10000007 → `UISpellOverlays`: the `ReplaceColor` ring
/// (rows 1/2) and the self/fellowship target badge (rows 3/4) — §4.13's
/// passes 3 and 4.
pub const MAP_UI_SPELL_OVERLAYS: u32 = 0x1000_0007;
/// Master-map row 0x10000009 → `VividIndicators`: the twelve 3D
/// selection-indicator surfaces (`ui/panels.md` §6.9.4) — four 12x12
/// on-screen corner arrows and eight 24x24 off-screen pointers, fetched by
/// enum 1…12 and installed as Colorized copies (the blip colour's hue at the art's value).
pub const MAP_UI_VIVID_INDICATORS: u32 = 0x1000_0009;

/// UIASSET row "PlayerIcon" — the backpack picture drawn for THE player's
/// own container cell (`ui/widgets.md` §4.2).
pub const UIASSET_PLAYER_ICON: u32 = 0x1000_0004;
/// UIASSET row "PaperDollAnimation" (`0x030003C0` on both retail sets) — the
/// inventory paperdoll's frozen pose, resolved once by the `gmPaperDollUI` ctor
/// (`ui/panels.md` §6.3.1 point 2).
pub const UIASSET_PAPERDOLL_ANIMATION: u32 = 0x1000_0005;
/// UIASSET row "PaperDollHitTest" (`0x06004D8B`) — the paperdoll's colour-keyed
/// click map (`ui/panels.md` §6.28.1).
pub const UIASSET_PAPERDOLL_HIT_TEST: u32 = 0x1000_000C;
/// UIASSET row "CharGenOlthoiAnimation" (`0x03000045`) — `UpdateForRace`'s
/// heritage-12 (`Olthoi`) doll animation (§6.3.1 point 2's table).
pub const UIASSET_CHARGEN_OLTHOI_ANIMATION: u32 = 0x1000_0011;
/// UIASSET row "CharGenOlthoiAcidAnimation" (`0x03000992`) — heritage 13
/// (`OlthoiAcid`).
pub const UIASSET_CHARGEN_OLTHOI_ACID_ANIMATION: u32 = 0x1000_0013;
/// Master-map row `0x0C` → `WCLASSID` (record `0x25000015`): the client's table
/// of 155 named well-known weenie classes (`types/enums.md` §10.3.2).
pub const MAP_WCLASSID: u32 = 0x0C;
/// WCLASSID row `COINSTACK` — the coin WCID (273 in retail). "Is this object
/// coin" is `pwd._wcid == didCoinstack`, and `didCoinstack` is this lookup, not
/// a constant: the coin id is exactly as data-driven as a skill name
/// (`types/enums.md` §10.3.2).
pub const WCLASSID_COINSTACK: u32 = 0x1000_0002;

/// One parsed `EnumIDMap`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumIdMap {
    /// The record's own DID (the `DBObj` envelope).
    pub did: u32,
    /// `m_EnumToID`: enum → target DataID.
    pub enum_to_id: IHash<u32>,
    /// `m_EnumToName`: enum → name (ANSI).
    pub enum_to_name: IHash<Vec<u8>>,
    /// `m_EnumToIDInternal` — editor-side rows, empty in most retail records.
    pub enum_to_id_internal: IHash<u32>,
    /// `m_EnumToNameInternal`.
    pub enum_to_name_internal: IHash<Vec<u8>>,
}

impl EnumIdMap {
    /// `EnumIDMap::Serialize` read back (§3.1), with exact consumption.
    pub fn parse(b: &[u8]) -> Result<Self, UiDatError> {
        let mut c = Cur { b, off: 0 };
        let did = c.u32()?;
        let enum_to_id = parse_ihash(&mut c, |c, _| Ok(c.u32()?))?;
        let enum_to_name = parse_ihash(&mut c, |c, _| pstr_a(c))?;
        let enum_to_id_internal = parse_ihash(&mut c, |c, _| Ok(c.u32()?))?;
        let enum_to_name_internal = parse_ihash(&mut c, |c, _| pstr_a(c))?;
        done(&c)?;
        Ok(EnumIdMap {
            did,
            enum_to_id,
            enum_to_name,
            enum_to_id_internal,
            enum_to_name_internal,
        })
    }

    /// `EnumIDMap::EnumToDID`: the target DID for `e`, or `None` (retail's
    /// `INVALID_DID` miss, §3.2).
    pub fn did_for(&self, e: u32) -> Option<u32> {
        self.enum_to_id.get(e).copied()
    }

    /// `EnumIDMap::GetName`.
    pub fn name_for(&self, e: u32) -> Option<&[u8]> {
        self.enum_to_name.get(e).map(Vec::as_slice)
    }
}

/// One DID_MAPPER record off the portal DAT; `None` when it is absent or does not parse.
pub fn read_map(
    portal: &mut crate::Container<crate::container::DatFile>,
    did: u32,
) -> Option<EnumIdMap> {
    let e = portal.lookup(ac_types::DataId(did)).ok()??;
    EnumIdMap::parse(&portal.read(&e).ok()?).ok()
}

/// §3.2's two-level walk, its first half (item DP2 — the one copy): the master
/// map's row `map` names the mapper record, read and returned.
pub fn mapper(
    portal: &mut crate::Container<crate::container::DatFile>,
    map: u32,
) -> Option<EnumIdMap> {
    let master = read_map(portal, MASTER_MAP)?;
    read_map(portal, master.did_for(map)?)
}

/// `DBObj::GetDIDByEnum(e, map)` — §3.2's two-level walk whole: the master map's
/// row `map` names the mapper record, and that mapper's row `e` is the DID. `None`
/// is retail's `INVALID_DID` miss.
pub fn did_by_enum(
    portal: &mut crate::Container<crate::container::DatFile>,
    map: u32,
    e: u32,
) -> Option<u32> {
    mapper(portal, map)?.did_for(e)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A two-row map in §3.1's wire form: envelope, then the four ihash
    /// tables (bucket byte, cu32 count, key/value pairs).
    fn two_rows() -> Vec<u8> {
        let mut b = vec![0x10, 0x00, 0x00, 0x25]; // own DID 0x25000010
        b.extend([0x01, 0x02]); // EnumToID: bucket 1, count 2
        b.extend(0x1000_0004u32.to_le_bytes());
        b.extend(0x0600_127Eu32.to_le_bytes());
        b.extend(0x1000_0005u32.to_le_bytes());
        b.extend(0x0300_03C0u32.to_le_bytes());
        b.extend([0x01, 0x01]); // EnumToName: one row
        b.extend(0x1000_0004u32.to_le_bytes());
        b.extend([10]);
        b.extend(b"PlayerIcon");
        b.extend([0x01, 0x00]); // internal ids: empty
        b.extend([0x01, 0x00]); // internal names: empty
        b
    }

    #[test]
    fn parses_the_four_tables_and_looks_up_by_enum() {
        let m = EnumIdMap::parse(&two_rows()).unwrap();
        assert_eq!(m.did, 0x2500_0010);
        assert_eq!(m.did_for(UIASSET_PLAYER_ICON), Some(0x0600_127E));
        assert_eq!(m.did_for(0x1000_0005), Some(0x0300_03C0));
        assert_eq!(m.did_for(0x1000_0006), None, "a miss is None, never 0");
        assert_eq!(
            m.name_for(UIASSET_PLAYER_ICON),
            Some(b"PlayerIcon".as_slice())
        );
        assert!(m.enum_to_id_internal.entries.is_empty());
    }

    #[test]
    fn trailing_bytes_are_refused() {
        let mut b = two_rows();
        b.push(0);
        assert!(matches!(EnumIdMap::parse(&b), Err(UiDatError::Trailing(1))));
    }

    /// The specced rows (`didmapper.md` §3.3/§3.4, `widgets.md` §4.2) off
    /// the real portal; skipped without `$AC_INSTALL`.
    #[test]
    fn retail_rows_match_the_spec() {
        let Ok(install) = std::env::var("AC_INSTALL") else {
            eprintln!("AC_INSTALL unset — skipping");
            return;
        };
        let path = std::path::Path::new(&install).join("client_portal.dat");
        let mut portal = crate::Container::open(&path).unwrap();
        let read = |portal: &mut crate::Container<crate::container::DatFile>, did: u32| {
            let e = portal.lookup(ac_types::DataId(did)).unwrap().unwrap();
            EnumIdMap::parse(&portal.read(&e).unwrap()).unwrap()
        };
        let master = read(&mut portal, MASTER_MAP);
        assert_eq!(master.did_for(MAP_UIASSET), Some(0x2500_0010));
        assert_eq!(master.did_for(MAP_UI_ICON_BACKGROUNDS), Some(0x2500_0008));
        assert_eq!(master.did_for(MAP_UI_EFFECT_ICONS), Some(0x2500_0009));
        // `UIEffectIcons`: 14 rows; 0x21 Default is the solid-black outline.
        let effects = read(&mut portal, 0x2500_0009);
        assert_eq!(effects.enum_to_id.entries.len(), 14);
        assert_eq!(effects.did_for(0x21), Some(0x0600_11C5));
        let uiasset = read(&mut portal, 0x2500_0010);
        assert_eq!(uiasset.did_for(UIASSET_PLAYER_ICON), Some(0x0600_127E));
        assert_eq!(
            uiasset.name_for(UIASSET_PLAYER_ICON),
            Some(b"PlayerIcon".as_slice())
        );
        // §4.13's two mappers.
        assert_eq!(master.did_for(MAP_UI_SPELL_BACKGROUNDS), Some(0x2500_000A));
        assert_eq!(master.did_for(MAP_UI_SPELL_OVERLAYS), Some(0x2500_000B));
        let spell_bg = read(&mut portal, 0x2500_000A);
        // Twelve rows; three tiers alias onto one image (§4.13).
        assert_eq!(spell_bg.enum_to_id.entries.len(), 12);
        assert_eq!(spell_bg.did_for(3), Some(0x0600_13F6), "Copper");
        assert_eq!(spell_bg.did_for(7), Some(0x0600_13F6), "Diamond aliases");
        assert_eq!(spell_bg.did_for(9), Some(0x0600_13F6), "Dark aliases");
        let spell_ov = read(&mut portal, 0x2500_000B);
        for row in 1..=4 {
            assert!(spell_ov.did_for(row).is_some(), "UISpellOverlays row {row}");
        }
        let backgrounds = read(&mut portal, 0x2500_0008);
        // Row 0xA "Container" → 0x060011CE (§4.2), 34 rows.
        assert_eq!(backgrounds.did_for(0xA), Some(0x0600_11CE));
        assert_eq!(backgrounds.enum_to_id.entries.len(), 34);
        assert!(backgrounds.did_for(0x21).is_some(), "row 0x21 Default");
    }
}
