//! DBPROPERTIES (`0x78000000`–`0x7FFFFFFF`, DB type `0x31`) — a record of UI properties
//! (`ui/chat.md` §5.5.1, A·R229).
//!
//! `{u32 did; ihash<name → property>}`: the DAT hash grammar (`dat/uilayout.md` §3.1.3)
//! whose values are `uilayout.md` §3.5's `BaseProperty` (the name, then the value by the
//! name's MASTER_PROPERTY type), each entry's key equal to its property's name. The two
//! shipped records §5.5.1 reads are `0x78000000` `GameplayOptionList` and `0x78000001`
//! `GameplayOptionDefaults`.

use crate::cursor::Cur;
use crate::uilayout::{BaseProperty, MasterProperty};
use crate::uiprims::{done, parse_ihash, IHash, UiDatError};

/// `UNIQUEDB[0x15]` — the `GameplayOptionList` record (§5.5.1).
pub const GAMEPLAY_OPTION_LIST: u32 = 0x7800_0000;
/// `UNIQUEDB[0x16]` — the `GameplayOptionDefaults` record (§5.5.1).
pub const GAMEPLAY_OPTION_DEFAULTS: u32 = 0x7800_0001;

/// One DBPROPERTIES record.
#[derive(Debug, Clone, PartialEq)]
pub struct DbProperties {
    pub did: u32,
    pub properties: IHash<BaseProperty>,
}

impl DbProperties {
    /// Parse the record's bytes to exact consumption; `mp` types each property name.
    pub fn parse(b: &[u8], mp: &MasterProperty) -> Result<DbProperties, UiDatError> {
        let mut c = Cur { b, off: 0 };
        let did = c.u32()?;
        let resolve = |n: u32| mp.type_of(n);
        let properties = parse_ihash(&mut c, |c, key| {
            let p = BaseProperty::parse(c, &resolve)?;
            if p.name != key {
                return Err(UiDatError::KeyIdMismatch { key, id: p.name });
            }
            Ok(p)
        })?;
        done(&c)?;
        Ok(DbProperties { did, properties })
    }
}
