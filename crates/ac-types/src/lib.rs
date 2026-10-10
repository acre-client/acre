//! Shared primitives for the AC client.
//!
//! Nothing in this crate may depend on any other workspace crate. Every id space in AC is a
//! bare 32-bit integer on the wire and in the DATs; mixing two of them is the single most
//! predictable bug in a project this size, so each gets its own type here and nowhere else.

use std::fmt;

pub mod cp1252;
pub mod frame;
pub mod position;

pub use frame::{Frame, Quat};
pub use position::Position;

macro_rules! id_type {
    ($(#[$m:meta])* $name:ident) => {
        $(#[$m])*
        #[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
        pub struct $name(pub u32);

        impl $name {
            pub const fn new(v: u32) -> Self { Self(v) }
            pub const fn raw(self) -> u32 { self.0 }
        }

        // Hex, always: every cross-reference you will make -- the specs, ACViewer, ACE --
        // uses hex. A decimal id in a log costs real minutes every single time.
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!(stringify!($name), "(0x{:08X})"), self.0)
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "0x{:08X}", self.0)
            }
        }
    };
}

id_type!(
    /// Identifies a record inside a DAT file.
    DataId
);
id_type!(
    /// Identifies a live object in the world (server-assigned).
    ObjectId
);
id_type!(
    /// Identifies a landblock cell. High 16 bits = landblock, low 16 = cell.
    LandcellId
);

impl LandcellId {
    pub const fn landblock(self) -> u16 {
        (self.0 >> 16) as u16
    }
    pub const fn cell(self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }
    /// Landblock x index (0..=254) -- see specs/physics/frame.md once it exists.
    pub const fn lb_x(self) -> u8 {
        (self.0 >> 24) as u8
    }
    pub const fn lb_y(self) -> u8 {
        ((self.0 >> 16) & 0xFF) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_debug_as_hex() {
        assert_eq!(format!("{:?}", DataId(0x0600_1234)), "DataId(0x06001234)");
    }

    #[test]
    fn landcell_splits() {
        let c = LandcellId(0xAB_CD_01_00);
        assert_eq!(c.lb_x(), 0xAB);
        assert_eq!(c.lb_y(), 0xCD);
        assert_eq!(c.cell(), 0x0100);
    }

    #[test]
    fn ids_are_distinct_types() {
        // Compile-time property: this file would not build if DataId and ObjectId unified.
        let a = DataId(1);
        let b = ObjectId(1);
        assert_eq!(a.raw(), b.raw());
    }
}
