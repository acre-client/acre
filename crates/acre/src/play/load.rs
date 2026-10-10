//! `LoadChanged` (`ui/framework.md` §3.18.4, A·R296; item DD1 stage 3): its one sender,
//! `CPlayerSystem::OnLoadChanged`, and its three subscribers — the backpack's burden meter
//! and text (`panels.md` §6.3), Character Information (§6.13) and the toolbar's burden
//! indicator (§6.12) — each writing what it displays into the tree.

use crate::panels as bind;
use crate::panels::held::{self, Held};
use crate::play::app::App;
use crate::play::net::{PROPERTY_INT_CARRY_AUGS, PROPERTY_INT_ENCUMBRANCE};
use ac_ui::panels;

impl App {
    /// `CACQualities::InqLoad` (`world/inventory.md` §3.13): the float load, `None` when it
    /// fails (no player description, no capacity).
    pub fn inq_load(&self) -> Option<f32> {
        self.session.player_description()?;
        let props = self.session.player_properties()?;
        let int_prop = |id: u32| props.ints.get(&id).copied().unwrap_or(0);
        let capacity = self.load_capacity();
        (capacity > 0).then(|| bind::burden_load(capacity, int_prop(PROPERTY_INT_ENCUMBRANCE)))
    }

    /// `EncumbranceCapacity(enchanted Strength, augs)` (§3.13) — never on the wire.
    pub fn load_capacity(&self) -> u32 {
        let augs = self
            .session
            .player_properties()
            .and_then(|p| p.ints.get(&PROPERTY_INT_CARRY_AUGS).copied())
            .unwrap_or(0);
        let strength = bind::enchanted_attribute(
            self.session.sheet().attribute(1).unwrap_or(0),
            self.session.enchantments(),
            1,
        );
        bind::encumbrance_capacity(strength, augs)
    }

    /// `CPlayerSystem::OnLoadChanged` (§3.18.4): run by the player's Int 5 / Attribute 1 /
    /// Int 230 changes and by `EnchantmentsChanged`. The load compared by float equality
    /// with the last one sent (zeroed at `Begin`); an upward crossing of 2.0 or 1.0 prints
    /// its line at `0x1A`; then the store and `SendNotice_LoadChanged`.
    pub fn on_load_changed(&mut self) {
        let Some(load) = self.inq_load() else {
            return;
        };
        if load == self.load_sent {
            return;
        }
        let old = self.load_sent;
        if old < 2.0 && load >= 2.0 {
            self.add_text_to_scroll("You are severely encumbered!", 0x1A, 0);
        } else if old < 1.0 && load >= 1.0 {
            self.add_text_to_scroll("You are encumbered!", 0x1A, 0);
        }
        self.load_sent = load;
        // The subscribers, in construction order: the backpack, Character Information,
        // the burden indicator.
        self.backpack_set_load_level(load);
        self.char_info_update();
        self.burden_load = self.inq_load();
    }

    /// The three subscribers' `PlayerDescReceived` (§3.18.4's last paragraph): each reads
    /// `InqLoad` itself; the sender's `m_fLoad` is not touched.
    pub fn load_player_desc_received(&mut self) {
        let load = self.inq_load().unwrap_or(0.0);
        self.backpack_set_load_level(load);
        self.char_info_update();
        self.burden_load = self.inq_load();
    }

    /// `gmBackpackUI::SetLoadLevel(load)` (`panels.md` §6.3): meter `0x100001D9`'s `0x69` =
    /// clamp(load / 3, 0, 1) — the whole box, every call — and text `0x100001D8` =
    /// floor(clamped · 300) %.
    pub fn backpack_set_load_level(&mut self, load: f32) {
        let clamped = (load / bind::LOAD_LIMIT).clamp(0.0, 1.0);
        for m in self.ui.gameplay.find_all(panels::backpack::BURDEN_METER) {
            self.ui.gameplay.set_meter_position(m, clamped);
        }
        let text = format!("{}%", (clamped * 300.0).floor() as u32);
        self.write_text_by_id(panels::backpack::BURDEN_TEXT, Some(text));
    }

    /// `gmCharacterInfoUI::Update()` (`panels.md` §6.13): nothing while the window is hidden;
    /// else the text set to "" and the six blocks appended — written into `0x1000011D`. Run
    /// by `LoadChanged`, `PlayerDescReceived`, the Age quality (`0x7D`) and the show `0x18`.
    pub fn char_info_update(&mut self) {
        let (Some(entry), Some(root)) = (
            self.ui.text_props().map(|tp| tp.entry),
            self.ui.panel_tab(panels::characterinfo::PANEL_ID),
        ) else {
            return;
        };
        if !self.ui.gameplay.is_shown(root) {
            return;
        }
        let default = ac_object::PropertyStore::default();
        let props = self.session.player_properties().unwrap_or(&default);
        let inputs = bind::launched::CharInfoInputs {
            ints: &props.ints,
            sheet: self.session.sheet(),
            load: self.inq_load(),
            capacity: self.load_capacity(),
        };
        let strings = bind::launched::Strings {
            tables: &self.ui.strings,
            fmt: &self.ui.number_format,
        };
        let text = bind::launched::character_info_text(&inputs, strings);
        let mut w = Vec::new();
        held::each(
            &self.ui.gameplay,
            root,
            panels::characterinfo::TEXT,
            Held::Text(Some(text)),
            &mut w,
        );
        held::apply(&mut self.ui.gameplay, entry, w);
    }
}
