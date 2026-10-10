//! The spellbook **quality** — `specs/net/messages-inbound.md` §3.10.7.
//!
//! `0x02C1 MagicUpdateSpell` and `0x01A8 MagicRemoveSpell` are the only two `CM_Magic`
//! cases that are not the enchantment registry, and **they are not part of a cast**:
//! exactly one of the 1,450,057 measured casts had one in its window. They say *you
//! have learned* or *you have forgotten* a spell.
//!
//! ## The one thing to get right: this is a quality, not a list of its own
//!
//! Both handlers query the `PlayerDesc` interface and call `CACQualities::AddSpell` /
//! `RemoveSpell` on it. So the spellbook lives in the qualities blob
//! (`types/qualities.md` §3.6.4, `ac-object::qualities::AcQualities::spell_book`), and
//! **a client that keeps a separate spell list will have two sources of truth**.
//!
//! [`Spellbook`] is therefore seeded from the login blob's own map
//! ([`Spellbook::from_login`]) and amended by the two events — the same one map, moved
//! rather than copied. It is not a second store; it is where the store lives once the
//! blob has been parsed.
//!
//! The two handlers are the **same body** outside the relocation mask in both builds:
//! add and remove differ only in which addresses sit in the call slots. That is why a
//! masked search finds both and neither uniquely, and it is a good reason not to
//! believe an implementation that treats them as structurally different.
//!
//! `0x01A8` is also **the same opcode in both directions** — outbound it is the
//! spellbook's own delete-spell request (`ac_proto::magic`). Only the wrapper
//! separates them.

use std::collections::BTreeMap;

use ac_object::qualities::SpellBookPage;
use ac_proto::magicevents::MagicEvent;

/// What one spellbook event did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpellbookChange {
    /// The spell was not in the book and now is.
    Learned(u32),
    /// It was already there; the page was overwritten.
    Relearned(u32),
    /// It was in the book and now is not.
    Forgotten(u32),
    /// A remove naming a spell the book does not hold. Not an error — 70 removes over
    /// 56 distinct ids is all the corpus has, and a capture that opens mid-session
    /// cannot know what was learned before it.
    NotHeld(u32),
}

/// The player's spellbook, as the qualities blob holds it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Spellbook {
    pages: BTreeMap<u32, SpellBookPage>,
}

/// What `CACQualities::AddSpell` writes for a spell the server merely says you know.
///
/// The event carries a spell id and **nothing else** — no page, no likelihood — so the
/// page has to come from somewhere, and this is the form every one of the 1,641,393
/// captured pages takes: the 4-byte `v >= 2.0` retail encoding with a zero likelihood.
/// Naming the constant is the honest way to say "this value is not on the wire".
pub const DEFAULT_PAGE: SpellBookPage = SpellBookPage::Retail {
    casting_likelihood: 0.0,
};

impl Spellbook {
    pub fn new() -> Spellbook {
        Spellbook::default()
    }

    /// Seed from the login `0x0013`'s `CSpellBook` (`qualities.md` §3.6.4).
    ///
    /// Like the enchantment registry, a fresh `PlayerDescription` **replaces** — the
    /// sub-object is destroyed and refilled, not merged into.
    pub fn from_login(pages: &BTreeMap<u32, SpellBookPage>) -> Spellbook {
        Spellbook {
            pages: pages.clone(),
        }
    }

    pub fn knows(&self, spell_id: u32) -> bool {
        self.pages.contains_key(&spell_id)
    }
    pub fn page(&self, spell_id: u32) -> Option<&SpellBookPage> {
        self.pages.get(&spell_id)
    }
    pub fn ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.pages.keys().copied()
    }
    pub fn len(&self) -> usize {
        self.pages.len()
    }
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    pub fn add(&mut self, spell_id: u32) -> SpellbookChange {
        match self.pages.insert(spell_id, DEFAULT_PAGE) {
            None => SpellbookChange::Learned(spell_id),
            Some(_) => SpellbookChange::Relearned(spell_id),
        }
    }

    pub fn remove(&mut self, spell_id: u32) -> SpellbookChange {
        match self.pages.remove(&spell_id) {
            Some(_) => SpellbookChange::Forgotten(spell_id),
            None => SpellbookChange::NotHeld(spell_id),
        }
    }

    /// Apply one decoded event. `None` for anything outside §3.10.7's pair — including
    /// every enchantment message, which is [`crate::registry`]'s.
    pub fn apply(&mut self, ev: &MagicEvent) -> Option<SpellbookChange> {
        match ev {
            MagicEvent::MagicUpdateSpell { spell_id } => Some(self.add(*spell_id)),
            MagicEvent::MagicRemoveSpell { spell_id } => Some(self.remove(*spell_id)),
            _ => None,
        }
    }
}
