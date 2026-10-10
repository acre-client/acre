//! `UIElementManager::m_globalMessageListenerTable` — the global-message listener
//! table (`ui/framework.md` §4.1; `physics/frame.md` §3.7 rows W8b / W8e, §3.7.3; item FT1).
//!
//! `UIListener::RegisterForGlobalMessage(id)` puts a listener into `id`'s array;
//! `BroadcastGlobalMessage(id, param)` is **one hash lookup, then that id's array** — it
//! never walks the element tree. An unregister only drops the entry's count; W8b
//! (`ProcessUIMessageRemovalData`) removes the zero-count entries at the next frame's UI step,
//! and the broadcast skips a null listener or a count ≤ 0 (`[G] bgm.null`).
//!
//! The listeners this client has. The framework's own kinds carry the TREE (the
//! [`crate::tree::UiManager`]'s `tree_id`) and the element they belong to; `Client` is a
//! panel-class listener the game layer names (its `ClientListener`), since the panel classes
//! (`gmVendorUI`, `gmSpewBoxUI`, …) are not elements here.
//!
//! **Item FT8 — ONE table.** Retail has one `UIElementManager` and one table; this client
//! builds a `UiManager` per tree (the gameplay HUD, each dialog, the tooltip, the talk-focus
//! popup, the pre-world screens). They SHARE one table ([`SharedTable`]): every manager
//! registers into it with its own tree id, every broadcast is one lookup of it, and a manager
//! that dies takes its tree's entries out ([`GlobalListenerTable::forget_tree`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// The one table, shared by every manager (item FT8).
pub type SharedTable = Rc<RefCell<GlobalListenerTable>>;

/// The per-frame UI tick: `BroadcastGlobalMessage(3, 0)` (W8e).
pub const TICK: u32 = 3;

/// One subscriber of a global message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Listener {
    /// `MediaMachine` of element `el` of tree `tree` — subscribed while its program is
    /// suspended (§3.7.3: *"`Update` unsubscribes first and re-subscribes only if it is not
    /// finished"*).
    Media(u32, usize),
    /// `UIElement_Scrollbar::Global_Loop` — subscribed while the bar animates
    /// (`widgets.md` §4.8.4 item 1); it unregisters itself when the move completes.
    Scrollbar(u32, usize),
    /// `UIElement_Button` — subscribed while a hot click is held (`widgets.md` §4.8.5
    /// item 3); `MouseUp` unregisters it.
    HotButton,
    /// `UIElement_Text` of element `el` of tree `tree` — subscribed while focused (message
    /// `0x2F`, `widgets.md` §4.5.2 item 6).
    Text(u32, usize),
    /// A game-layer panel class, by the game layer's own tag.
    Client(u32),
}

/// The table: id → its listener array, each entry with its registration count.
#[derive(Debug, Default, Clone)]
pub struct GlobalListenerTable {
    table: HashMap<u32, Vec<(Listener, i32)>>,
    /// W8b's pending removals: `(id, listener)` whose count reached 0.
    removals: Vec<(u32, Listener)>,
    /// **Item UM4** — the one UI's media-link journal: every tree's elements post the links
    /// their image writes make and drop ([`crate::media::LinkJournal`]); shared with the table.
    pub links: crate::media::LinkJournal,
}

impl GlobalListenerTable {
    /// `RegisterForGlobalMessage(id)`: a new entry at count 1, or the entry's count up by one.
    pub fn register(&mut self, id: u32, l: Listener) {
        let arr = self.table.entry(id).or_default();
        match arr.iter_mut().find(|(k, _)| *k == l) {
            Some(e) => e.1 = e.1.max(0) + 1,
            None => arr.push((l, 1)),
        }
    }

    /// `UnRegisterForGlobalMessage(id)`: the count down by one; at zero the entry is queued
    /// for W8b. A listener never registered is a no-op.
    pub fn unregister(&mut self, id: u32, l: Listener) {
        if let Some(e) = self
            .table
            .get_mut(&id)
            .and_then(|arr| arr.iter_mut().find(|(k, _)| *k == l))
        {
            if e.1 > 0 {
                e.1 -= 1;
                if e.1 == 0 {
                    self.removals.push((id, l));
                }
            }
        }
    }

    /// Is `l` a live (count > 0) listener of `id`?
    pub fn is_registered(&self, id: u32, l: Listener) -> bool {
        self.table
            .get(&id)
            .is_some_and(|arr| arr.iter().any(|(k, c)| *k == l && *c > 0))
    }

    /// `BroadcastGlobalMessage`'s read: `id`'s array, the zero-count entries skipped
    /// (`[G] bgm.null`). A copy, so a listener may unregister itself during the walk.
    pub fn listeners(&self, id: u32) -> Vec<Listener> {
        self.table
            .get(&id)
            .map(|arr| {
                arr.iter()
                    .filter(|(_, c)| *c > 0)
                    .map(|(k, _)| *k)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Every live `(id, listener)` entry (item FT8: a fresh manager's table folding into the one).
    pub fn entries(&self) -> Vec<(u32, Listener)> {
        self.table
            .iter()
            .flat_map(|(id, arr)| {
                arr.iter()
                    .filter(|(_, c)| *c > 0)
                    .map(move |(l, _)| (*id, *l))
            })
            .collect()
    }

    /// The live listeners of `id`, counted.
    pub fn count(&self, id: u32) -> usize {
        self.table
            .get(&id)
            .map_or(0, |arr| arr.iter().filter(|(_, c)| *c > 0).count())
    }

    /// W8b `ProcessUIMessageRemovalData`: every pending removal whose entry is still at
    /// count ≤ 0 leaves its array (a re-registered one stays). Answers how many left.
    pub fn process_removals(&mut self) -> usize {
        if self.removals.is_empty() {
            return 0;
        }
        let mut removed = 0;
        for (id, l) in std::mem::take(&mut self.removals) {
            if let Some(arr) = self.table.get_mut(&id) {
                let before = arr.len();
                arr.retain(|(k, c)| !(*k == l && *c <= 0));
                removed += before - arr.len();
            }
        }
        removed
    }

    /// The element's deleting destructor: every entry that names element `el` of tree `tree`
    /// is gone at once.
    pub fn forget_element(&mut self, tree: u32, el: usize) {
        let names = |l: &Listener| matches!(l, Listener::Media(t, e) | Listener::Scrollbar(t, e) | Listener::Text(t, e) if *t == tree && *e == el);
        for arr in self.table.values_mut() {
            arr.retain(|(k, _)| !names(k));
        }
        self.removals.retain(|(_, k)| !names(k));
    }

    /// A manager's destructor (item FT8): every entry of tree `tree` is gone at once.
    pub fn forget_tree(&mut self, tree: u32) {
        let names = |l: &Listener| matches!(l, Listener::Media(t, _) | Listener::Scrollbar(t, _) | Listener::Text(t, _) if *t == tree);
        for arr in self.table.values_mut() {
            arr.retain(|(k, _)| !names(k));
        }
        self.removals.retain(|(_, k)| !names(k));
    }

    /// The tree of a framework listener; `None` for the hot button and the game layer's.
    pub fn tree_of(l: &Listener) -> Option<u32> {
        match l {
            Listener::Media(t, _) | Listener::Scrollbar(t, _) | Listener::Text(t, _) => Some(*t),
            Listener::HotButton | Listener::Client(_) => None,
        }
    }
}
