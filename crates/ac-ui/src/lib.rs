//! The widget framework: `specs/ui/framework.md` §3's algorithms over
//! `ac-dat`'s verified interface records.
//!
//! Implemented strictly from `../specs/ui/framework.md` (creation, base-
//! reference resolution, incorporation, the property chain, focus/draw/input
//! routing) with `specs/ui/panels.md` naming the panels and
//! `specs/dat/uilayout.md` owning the record shapes. This crate holds NO
//! gameplay state: a widget that displays a value reads it through the
//! caller's [`binding::Bindings`] source at draw time and stores nothing —
//! the finale crates (`ac-character`, `ac-magic`, …) stay the single source
//! of truth, exactly as `panels.md` §6's binding rows demand.
//!
//! Scope (C12.1): the engine and one trivial panel to prove the pipe.
//! What is spec-verified here is the structure — record parsing (gated by
//! `cargo xtask parity ui-dat`), desc resolution/merging, tree shape,
//! routing order. The *visual* semantics the specs defer to the M12
//! screenshot gate (media-machine playback, meter/text drawing, coordinate
//! interpretation) are implemented as stated placeholders in [`draw`], each
//! marked at its definition; they are inputs to that later gate, not parity
//! claims.

pub mod binding;
pub mod canvas;
pub mod caret;
pub mod cursor;
pub mod dialog;
pub mod dirty;
pub mod draw;
pub mod edit;
pub mod globalmsg;
pub mod input;
pub mod keymap;
pub mod layout;
pub mod media;
pub mod panel;
pub mod panels;
pub mod repeat;
pub mod resolve;
pub mod text;
pub mod toggles;
pub mod tooltip;
pub mod tree;

pub use binding::{
    Bindings, BoundIcon, IconBlit, IconComposite, IconLayers, MeterValue, NoBindings, RegionImage,
    Scope, SpellIconLayers,
};
pub use draw::{build_draw_list, compose, DrawCtx, DrawItem, StringTables, TextProps, TextStyle};
pub use layout::Rect;
pub use resolve::{LayoutSet, ResolveError};
pub use text::FontAtlas;
pub use tree::{UiError, UiManager, Widget};
