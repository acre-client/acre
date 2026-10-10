//! ENUM_MAPPER records (`types/enums.md` §11.4): the `0x22xxxxxx` id→name
//! tables the client resolves symbolic ids through — the input-action name
//! space (§11.2: `0x22000021` InputActions chained to `0x2200002B`) is the one
//! the interface consumes: a keymap names an action by spelling, the DAT's
//! `UICore_Button_click_action` properties carry the id.
//!
//! One grammar covers all 40 records per portal:
//!
//! ```text
//! u32   DID                 (own id; DBObj::Serialize envelope)
//! u32   m_base_emp_did      (0 = root; else the base mapper this chains to)
//! ihash m_id_to_string_map  (u8 bucket index + cu32 count, count × (u32 id, pstrA))
//! ```
//!
//! `GetString` walks child-then-base (a child row shadows a base row of the
//! same id); the reverse string→id map is built at load, case-insensitively
//! — [`EnumMapperChain`] is that runtime shape.

use crate::cursor::Cur;
use crate::uilayout::IHash;
use crate::uiprims::{done, parse_ihash, pstr_a, UiDatError};

/// EMAPPER master row `0x19` → the game input-action table (§11.2).
pub const INPUT_ACTIONS: u32 = 0x2200_0021;
/// The engine input-action table `InputActions` chains to (§11.2).
pub const INPUT_ACTIONS_BASE: u32 = 0x2200_002B;
/// EMAPPER master row `0x1A` → the game input-map table `InputMap` (§11.3) — the
/// section names of a keymap file (`types/enums.md` §11.6.2).
pub const INPUT_MAPS: u32 = 0x2200_0022;
/// The engine input-map table `InputMap` chains to (§11.3).
pub const INPUT_MAPS_BASE: u32 = 0x2200_0032;

/// One parsed `EnumMapper` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumMapper {
    pub did: u32,
    /// `m_base_emp_did`: 0 for a root table.
    pub base: u32,
    /// `m_id_to_string_map`: id → name (ANSI).
    pub id_to_string: IHash<Vec<u8>>,
}

impl EnumMapper {
    /// `EnumMapper::Serialize` read back (§11.4), with exact consumption.
    pub fn parse(b: &[u8]) -> Result<Self, UiDatError> {
        let mut c = Cur { b, off: 0 };
        let did = c.u32()?;
        let base = c.u32()?;
        let id_to_string = parse_ihash(&mut c, |c, _| pstr_a(c))?;
        done(&c)?;
        Ok(EnumMapper {
            did,
            base,
            id_to_string,
        })
    }

    /// This record's own row for `id` (no chaining).
    pub fn name_for(&self, id: u32) -> Option<&[u8]> {
        self.id_to_string.get(id).map(Vec::as_slice)
    }
}

/// A child-then-base chain of mappers (`GetString`'s walk) with the
/// case-insensitive reverse lookup the client builds at load.
#[derive(Debug, Clone, Default)]
pub struct EnumMapperChain {
    /// Child first, then its base, then the base's base …
    pub tables: Vec<EnumMapper>,
}

impl EnumMapperChain {
    /// `GetString(id)`: the first table (child-most) that names `id` wins.
    pub fn name_for(&self, id: u32) -> Option<&[u8]> {
        self.tables.iter().find_map(|t| t.name_for(id))
    }

    /// The reverse map: the id whose name equals `spelling`
    /// case-insensitively (ASCII), child-most table first.
    pub fn id_for(&self, spelling: &str) -> Option<u32> {
        for t in &self.tables {
            if let Some((id, _)) = t
                .id_to_string
                .entries
                .iter()
                .find(|(_, n)| n.eq_ignore_ascii_case(spelling.as_bytes()))
            {
                return Some(*id);
            }
        }
        None
    }

    /// Every (id, name) row across the chain, child rows first.
    pub fn rows(&self) -> impl Iterator<Item = (u32, &[u8])> {
        self.tables.iter().flat_map(|t| {
            t.id_to_string
                .entries
                .iter()
                .map(|(k, n)| (*k, n.as_slice()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A two-row child table chained to a one-row base, in §11.4's wire form.
    fn child() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend(INPUT_ACTIONS.to_le_bytes());
        b.extend(INPUT_ACTIONS_BASE.to_le_bytes());
        b.extend([0x01, 0x02]); // bucket 1, count 2
        b.extend(0x1000_0019u32.to_le_bytes());
        b.extend([20]);
        b.extend(b"ToggleInventoryPanel");
        b.extend(0x1000_000Du32.to_le_bytes());
        b.extend([21]);
        b.extend(b"ToggleAllegiancePanel");
        b
    }

    fn base() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend(INPUT_ACTIONS_BASE.to_le_bytes());
        b.extend(0u32.to_le_bytes());
        b.extend([0x01, 0x01]);
        b.extend(7u32.to_le_bytes());
        b.extend([10]);
        b.extend(b"SelectLeft");
        b
    }

    #[test]
    fn parses_and_chains_child_then_base() {
        let c = EnumMapper::parse(&child()).unwrap();
        assert_eq!(c.base, INPUT_ACTIONS_BASE);
        let b = EnumMapper::parse(&base()).unwrap();
        assert_eq!(b.base, 0);
        let chain = EnumMapperChain { tables: vec![c, b] };
        assert_eq!(chain.name_for(7), Some(b"SelectLeft".as_slice()));
        assert_eq!(chain.id_for("ToggleInventoryPanel"), Some(0x1000_0019));
        // The reverse map is case-insensitive.
        assert_eq!(chain.id_for("toggleallegiancepanel"), Some(0x1000_000D));
        assert_eq!(chain.id_for("selectleft"), Some(7));
        assert_eq!(chain.id_for("Nope"), None);
        assert_eq!(chain.rows().count(), 3);
    }

    #[test]
    fn trailing_bytes_are_refused() {
        let mut b = base();
        b.push(0);
        assert!(matches!(
            EnumMapper::parse(&b),
            Err(UiDatError::Trailing(1))
        ));
    }

    /// §11.2's census off the real portal: 294 game actions chained to 128
    /// engine actions; skipped without `$AC_INSTALL`.
    #[test]
    fn retail_input_actions_match_the_census() {
        let Ok(install) = std::env::var("AC_INSTALL") else {
            eprintln!("AC_INSTALL unset — skipping");
            return;
        };
        let path = std::path::Path::new(&install).join("client_portal.dat");
        let mut portal = crate::Container::open(&path).unwrap();
        let read = |portal: &mut crate::Container<crate::container::DatFile>, did: u32| {
            let e = portal.lookup(ac_types::DataId(did)).unwrap().unwrap();
            EnumMapper::parse(&portal.read(&e).unwrap()).unwrap()
        };
        let game = read(&mut portal, INPUT_ACTIONS);
        assert_eq!(game.base, INPUT_ACTIONS_BASE);
        assert_eq!(game.id_to_string.entries.len(), 294);
        let engine = read(&mut portal, INPUT_ACTIONS_BASE);
        assert_eq!(engine.base, 0);
        assert_eq!(engine.id_to_string.entries.len(), 128);
        let chain = EnumMapperChain {
            tables: vec![game, engine],
        };
        assert_eq!(chain.name_for(0), Some(b"Invalid".as_slice()));
        assert_eq!(chain.name_for(1), Some(b"DoNothing".as_slice()));
        assert_eq!(chain.id_for("SelectLeft"), Some(7));
        assert_eq!(chain.id_for("SelectDblLeft"), Some(10));
        assert!(chain.id_for("ToggleInventoryPanel").is_some());
    }
}
