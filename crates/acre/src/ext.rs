//! Item EXT1 — the extension seams (`docs/adr/0005-deliberate-divergences.md` D9).
//!
//! A SEPARATE binary (the plugin host) attaches to the running client through the
//! [`Extensions`] trait: one method per seam, every method a no-op by default. The `acre`
//! binary passes [`NoExtensions`], and with it the client's behaviour is what it was before
//! this item: no seam changes what the client does with a message, draws, or sends unless
//! an extension returns something. Retail has no such surface (its plugin API reached one
//! sender, `messages-outbound.md` §3.22; Decal injected the rest); this is a declared
//! platform seam, not a retail mechanism — `[DERIVED — platform]` rows in `04-DERIVED.md`.
//!
//! The five seams, in the order the frame meets them:
//!
//! 1. **events** — [`Extensions::delivered`] once per blob the session's handler ran
//!    (after the handler, never instead of it) and [`Extensions::events`] with the
//!    client's own typed [`Event`]s of that step.
//! 2. **tick** — [`Extensions::tick`] once per frame after the world update and the object
//!    drain, before anything is drawn, with a read-only view of the whole [`App`].
//! 3. **actions** — the [`Action`]s the tick hands back are performed on the client's OWN
//!    player paths at one fixed point of the same frame; a path that refuses reports
//!    through [`Extensions::refused`].
//! 4. **ui** — [`Extensions::ui_built`] once the gameplay tree exists, [`Extensions::click`]
//!    / [`Extensions::text_edited`] for elements the client's own handlers did not claim,
//!    [`Extensions::status_lines`] for rows on the status overlay.
//! 5. **input** — [`Extensions::input`] sees every window input event first and may swallow
//!    it; [`Extensions::hotkey`] sees a key edge before the in-world keymap; and
//!    [`Extensions::chat_line`] is retail's own step 1 of `OnChatCommand` ("a plugin is
//!    offered the line", `ui/chat.md`).
//!
//! Navigation and storage are the host's; a headless mode is a later item.

/// Item EXT32: a host's 2-D draw lists and their textures (`Action::HostDraw`,
/// `Action::HostTexture`).
pub use crate::hostdraw::{HostCmd, HostDrawData, HostTexture, HostVertex};
use crate::play::app::App;
use crate::play::hud::UiEnv;
use crate::Event;
/// Item EXT30: a canvas shape (`Action::Canvas`).
pub use ac_ui::canvas::CanvasItem;

/// Which session lane delivered a blob: the login / UI queues (4 and 9), or the object
/// queue (10). The lane is known at the handler, the exact queue is not always.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    /// `handle_login_blob`: the UI queue (9) and the logon queue's Turbine chat (4).
    Login,
    /// `handle_object_blob`: the object queue (10), replays included.
    Object,
}

/// A blob the session's own handler ran for, in delivery order.
#[derive(Debug, Clone, Copy)]
pub struct Delivered<'a> {
    pub lane: Lane,
    pub blob: &'a [u8],
}

impl Delivered<'_> {
    /// The generic typed form, decoded on request. Most families decode elsewhere in the
    /// session (answers, combat, magic, chat, vendor, trade, …) and come back here as
    /// `InboundMessage::Other`; the bytes are the authoritative record.
    pub fn message(&self) -> Option<ac_proto::inbound::InboundMessage> {
        ac_proto::inbound::InboundMessage::decode(self.blob).ok()
    }
}

/// What the tick knows about the frame.
#[derive(Debug, Clone, Copy)]
pub struct Frame {
    /// `Timer::cur_time` as the frame latched it (`App::now`).
    pub now: f64,
    /// The last frame's length, when the clock has one.
    pub frame_ms: Option<f32>,
    /// The world is up (the player's body exists); false pre-create and in portal space.
    pub body: bool,
}

/// An action the host asks for. Each maps to the function the player's own key or click
/// calls, and inherits every check that function makes (busy gates, selection, distance,
/// an open vendor); nothing here reaches a sender directly.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Item EXT4: stamp the input clock (`m_ttLastInputEvent`) as a key press would, so the
    /// idle log-off (20 min without input) does not end a session a host is driving — what
    /// VTank's presence does for retail (the owner, 2026-12-03). Nothing else moves.
    KeepAwake,
    /// `App::set_selected` — the one selection the whole client reads.
    Select(Option<u32>),
    /// `App::selection_action` by its keymap name (`SelectionClosestMonster`, …).
    SelectionAction(String),
    /// `App::set_combat_mode_ui` — refused by the function for a stance the weapon cannot use.
    CombatMode(ac_combat::enums::CombatMode),
    /// `App::combat_action` by keymap action id, the press / release edge.
    CombatAction { action: u32, start: bool },
    /// `App::game_action` — any keymap action id the in-world layers know.
    GameAction(u32),
    /// `App::spellbar_cast` — the selected row of the open spell bank, at the selection.
    SpellbarCast,
    /// `App::use_object`.
    Use(u32),
    /// `App::use_object_with(source, Some(target))`.
    UseOn { source: u32, target: u32 },
    /// `App::pick_up_selected`.
    PickUpSelected,
    /// `App::selection_place_in_3d(false)`.
    DropSelected,
    /// `App::selection_place_in_3d(true)`.
    GiveSelected,
    /// `App::move_selected_to_main_pack`.
    MoveSelectedToMainPack,
    /// Item EXT9 (keys mode): a movement key pressed or released through the client's own
    /// keyboard path (`App::movement_action` — `HandleKeyboardCommand`, the take-back, the
    /// `MoveToState` on each edge, exactly as a key does). The host's steering decides the
    /// edges; to the server it is a player at the keys.
    MoveKey { key: MoveKey, down: bool },
    /// Item EXT9 (move-to mode): the client's own `MoveToPosition` toward a point
    /// (`physics/movement.md` §3.8) — `objcell` and the cell-local origin — stopping within
    /// `stop_distance`. Only `AutonomousPosition` reports it (retail has no player-initiated
    /// move-to; this is the comparison mode). Cancelled by any key or server movement.
    MoveToPosition {
        objcell: u32,
        origin: [f32; 3],
        stop_distance: f32,
    },
    /// Item EXT9: cancel a move-to started by [`Action::MoveToPosition`].
    StopMoveTo,
    /// Item EXT5: `App::set_attack_power` — the power bar, as the slider sets it
    /// (`ui/panels.md` §6.11.5 item 6: `p` clamped to [0, 1]); the thumb follows.
    AttackPower(f32),
    /// Item EXT5: `App::attack_height_press` — the height key's PRESS (`messages-outbound.md`
    /// §3.9.3.1 item 2): the height set and an attack request started at the selection, the
    /// client's own Repeat Attacks carrying the swings after it, exactly as the key does.
    AttackHeight(ac_combat::AttackHeight),
    /// Item EXT5: `App::attack_release` — the height key's RELEASE (ends the key hold; the
    /// attack request already started runs on).
    AttackRelease,
    /// Item EXT7: `App::merge_stack` — `ItemHolder::AttemptMerge(from, into)` on the
    /// inventory's own resolver (`world/inventory.md` §3.14.4: the amount is the source's whole
    /// stack clamped to the destination's headroom; `0x0054 StackableMerge`), as a drop of one
    /// stack onto another does. Refused by the resolver's own tests (not the same kind, a full
    /// destination, an item action already in flight).
    MergeStack { from: u32, to: u32 },
    /// Item EXT15: `App::wield_item` — an item BY ID wielded through the inventory's own
    /// `AutoWield(item, side, quiet_gate = 0, allow_swap = 1, prefer_other_side = 0)`
    /// (`world/inventory.md` §3.14.5), exactly the paperdoll drop on a named cell: `offhand`
    /// false = the right (main) hand, true = the left, which is the shield slot a dual wielder's
    /// second weapon takes (§3.14.5's dual-wield coverage). One item action in flight at a time.
    Wield { item: u32, offhand: bool },
    /// Item EXT6: `App::move_item` — an item BY ID into a container on the inventory's own
    /// resolvers: `container` 0 or the player = `PlaceInBackpack` (the pickup, the pack the
    /// option names), else `AttemptToPlaceInContainer(item, player, container, merge, placement)`
    /// (a side pack). Every §3.14 test the player's own drop makes applies; one item action in
    /// flight at a time (the serialiser refuses a second).
    MoveItem {
        item: u32,
        container: u32,
        placement: i32,
    },
    /// Item EXT8: `App::salvage_items` — salvage through the ust without the player's drops:
    /// the panel opened on `tool`, each item added by the panel's own suitability law
    /// (`ui/panels.md` §6.34.3: a valid material, `_structure < 100`, the Salvage Multiple
    /// clause), `0x027D` sent for the rows that passed, the panel closed. Items the law
    /// refused are left out silently, as the panel leaves them.
    Salvage { tool: u32, items: Vec<u32> },
    /// `App::examine_object` (0 enters target mode, as the key does).
    Examine(u32),
    /// `App::vendor_buy_single` — the amount is the vendor window's split strip, as the
    /// quick buy's is.
    VendorBuy(u32),
    /// Item EXT13: `App::vendor_buy_n` — the quick buy with the amount given, so a host's
    /// "one note" is one note whatever the panel's split strip says.
    VendorBuyAmount { object: u32, amount: u32 },
    /// `App::vendor_buy_all`.
    VendorBuyAll,
    /// `App::vendor_add_to_sell`.
    VendorAddToSell(u32),
    /// `App::vendor_sell_item`.
    VendorSell(u32),
    /// `App::vendor_sell_all`.
    VendorSellAll,
    /// Item EXT16: `App::vendor_sell_amount` — part of a stack onto the Selling list by the
    /// list's own split-before-sell (`ui/panels.md` §6.6.6 item 5): the item selected, the
    /// split strip set to `amount`, the drop made; a whole stack (or `amount` ≥ it) goes in
    /// whole. The host still presses Sell (`VendorSellAll`) once the split pile arrives.
    VendorSellAmount { item: u32, amount: u32 },
    /// Item EXT17: `App::set_option` — a PlayerOption by its ordinal, through
    /// `PlayerModule::SetOption` → `CPlayerModule::OnChanged`, the one path every writer
    /// takes (`ui/panels.md` §6.10.2 item 6.2): the bit, the option-changed notice, the local
    /// side effects and the `0x0005` / `0x01A1` save. No change = nothing happens.
    SetPlayerOption { option: u32, value: bool },
    /// Item EXT18: `Device::set_background_pace` — while the app is inactive, frames pace at
    /// `fps` instead of retail's ~100 ms pad (`render/pipeline.md` §3.10.1.1); `None` restores
    /// retail's pad. The active window's pacing is never changed.
    BackgroundPace { fps: Option<u32> },
    /// Item EXT19: the host's world markers — lines and points in world space drawn over the
    /// 3-D view after the world and before the HUD, every frame (`crate::markers`). A FULL
    /// replacement each time it is sent; both lists empty clears them. Not retail (VTank's
    /// route line); nothing draws while none are set.
    SetMarkers {
        lines: Vec<MarkerLine>,
        points: Vec<MarkerPoint>,
    },
    /// Item EXT33: the host's filled marker triangles (replacing the last set; empty clears),
    /// drawn in the marker pass with the lines and points.
    SetMarkerTriangles(Vec<MarkerTriangle>),
    /// `App::ground_panel_hide` — closes the open container's panel.
    GroundPanelHide,
    /// `App::on_chat_command` — the chat box's own path: a slash command or a said line.
    Chat { text: String, window: u32 },
    /// Item EXT20: `App::add_text_to_scroll` — a line shown to the player only (a host's own
    /// messages: "[RynthNav] arrived"), through the same funnel the client's own text takes, so
    /// the chat windows' filters, time stamps and scroll lock treat it as theirs. `chat_type` is
    /// the client's text type (retail's `ChatType`), `window` the target pane (0 = all that take
    /// the type).
    ChatPrint {
        text: String,
        chat_type: u32,
        window: u32,
    },
    /// Item EXT21: turn the player's body to a compass heading (degrees, 0 = north, clockwise)
    /// through the client's own `MoveToManager::TurnToHeading` node — the one the first-person
    /// mouse turn drives — so the server hears it as the player turning.
    TurnToHeading { heading: f32 },
    /// Item EXT28: write the player body's heading at once (degrees, 0 = north, clockwise),
    /// leaving every motion as it is — a run keeps running on the new heading. Not retail's
    /// player path (its `CommandInterpreter::TurnToHeading` queues a turn node whose end stops
    /// the body, `physics/movement.md` §3.9.5): the RynthCore plugin contract, whose plugins
    /// steer a run by snapping the heading (RynthCore's headless host: "TurnToHeading turns at
    /// once"). The server hears it through the ordinary position reports.
    SetHeading { heading: f32 },
    /// Item EXT30: replace a host-built element's canvas — plain shapes (rectangles, lines, dots,
    /// circles, short labels) in its own pixels, drawn over its art (`ac_ui::canvas`); an empty
    /// list clears it. Refused for an index outside the gameplay tree. Not retail: the host's
    /// dungeon map and the like. [DERIVED — host seam.]
    Canvas {
        element: usize,
        items: Vec<CanvasItem>,
    },
    /// Item EXT32: replace the host's 2-D frame — textured, coloured triangles in screen pixels,
    /// clipped per command, drawn over the HUD every frame until the next one (`crate::hostdraw`;
    /// Dear ImGui's draw data shape: the RynthCore plugin contract's windows). An empty frame
    /// draws nothing. Not retail. [DERIVED — host seam.]
    HostDraw(std::sync::Arc<HostDrawData>),
    /// Item EXT32: make, replace (same id) or drop (empty pixels) a texture the host's 2-D frame
    /// draws with. [DERIVED — host seam.]
    HostTexture(HostTexture),
    /// Item EXT21: `Session::query_health` — ask the server for an object's health (the answer
    /// arrives as `UpdateHealth`, as for the selection's own query).
    QueryHealth(u32),
    /// Item EXT33: `CM_Combat::Event_CancelAttack` — `0x01B7` sent as it is (`messages-outbound.md`
    /// §3.9.5: no payload, cancels the client's attack intent, whatever it was). The client's own
    /// four sites send it when something is outstanding; a host's cancel sends it whenever asked,
    /// as RynthCore's does, and leaves the client's combat state to the server's answer.
    CancelAttack,
    /// Item EXT33: an item message sent as it is — the bare `CM_Inventory` sender (`0x0019`,
    /// `0x001A`, `0x0054`, `0x0195` …), BELOW `IsPlayerReadyToMakeInventoryRequest`'s
    /// one-at-a-time gate (`messages-outbound.md` §3.8.10), as RynthCore's calls are: no gate
    /// consulted or armed, no resolver, no selection change.
    SendItem(ac_proto::items::ItemAction),
    /// Item EXT33: a combat message sent as it is (`CM_Combat`, §3.9): RynthCore's attacks with
    /// the plugin's own power, no attack-key path.
    SendCombat(ac_proto::combat::CombatAction),
    /// Item EXT33: the busy count to 0 (RynthCore's ForceResetBusyCount and its stuck-count
    /// watchdog).
    ResetBusyCount,
    /// Item EXT33: a raw movement command — `0xF61E DoMovementCommand {motion, speed, holdkey}` when
    /// `start`, else `0xF661 StopMovementCommand {motion, holdkey}` — as RynthCore's DoMovement /
    /// StopMovement send it. Nothing local moves (measured in acclient + RynthCore, 2026-12-09:
    /// no motion on screen, no MoveToState, the position unchanged).
    MovementCommand {
        motion: u32,
        speed: f32,
        holdkey: u32,
        start: bool,
    },
    /// Item EXT33: one shop event through the client's own sender (`gmVendorUI::SendShopEvent`,
    /// `messages-outbound.md` §3.15: `0x005F` Buy / `0x0060` Sell, `RecordRequest(vendor,
    /// IR_SHOP_EVENT)` and the busy count), with the host's own list — RynthCore's VendorBuy /
    /// VendorSell, which fill the list the Buy All / Sell All buttons fill. Refused when nothing
    /// was sent.
    SendShopEvent(ac_proto::vendor::VendorAction),
    /// Item EXT33: `CM_Movement::Event_Jump_NonAutonomous` — `0xF7C9 {f32 extent}` sent as it is
    /// (`messages-outbound.md` §3.5.4; no local jump), extent clamped to 0..1.
    JumpNonAutonomous { extent: f32 },
    /// Item EXT33: release a charged jump with a chosen motion (RynthCore's LaunchJumpWithMotion);
    /// refused with no charge pending.
    JumpWithMotion {
        shift: bool,
        forward: bool,
        backward: bool,
        left: bool,
        right: bool,
    },
    /// Item EXT33: remove an object from this client as a server `0xF747` would (the session's
    /// delete, then the same teardown and the host's delete notice). The server's next create
    /// brings a real object back.
    RemoveObject(u32),
    /// Item EXT33: the client's radar draws (and picks) no blip while true.
    SuppressRadarBlips(bool),
    /// Item EXT33: the floaty power bar hears no notice while true (hidden when set).
    SuppressPowerBar(bool),
    /// Item EXT33: a per-channel floor under the world ambient light, `0x00RRGGBB` (0 = none).
    AmbientFloor(u32),
    /// Item EXT33: `gmSalvageUI::OpenSalvagePanel(tool)` (`ui/panels.md` §6.34.1) — the panel shown
    /// on the ust, nothing sent.
    SalvageOpen(u32),
    /// Item EXT33: a keymap action delivered as a bound key delivers it (`ui/panels.md` §3.11.2b,
    /// `App::deliver_action`): `map` the action map (`input_map`), `action` its id, `start` the
    /// press (true) or release. The camera's verbs and the quickslot uses go this way.
    KeyAction { map: u32, action: u32, start: bool },
    /// Item EXT33: `gmPanelUI::RecvNotice_SetPanelVisibility(panel, shown)` (§5.4.3) — a panel
    /// opened or closed as the toolbar's own buttons do.
    SetPanelVisible { panel: u32, shown: bool },
    /// Item EXT33: end an item drag with no placement (nothing sent, the item stays).
    AbandonDrag,
    /// Item EXT33: `CreateShortcutToItem(object, slot)` without pickup (§6.22.4's law and lines).
    SetShortcut { slot: i32, object: u32 },
    /// Item EXT33: `SetAutoRun(on)` as the autorun key does it (`physics/movement.md` §3.9.1
    /// (b)/(c)): the command interpreter's own flag and one `MoveToState`; nothing on no change.
    SetAutoRun(bool),
    /// Item EXT33: a host's cap on the frame rate while the window is active (`None` removes it;
    /// retail has none: `Sleep(0)`, `render/pipeline.md` §3.10.1.1).
    ForegroundPace { fps: Option<u32> },
    /// Item EXT33: an attack as the client makes one: `StartAttackRequest` at `height`, then
    /// `EndAttackRequest(height, power)` with the power as given (`net/messages-outbound.md`
    /// §3.9.3.1 items 4–5), through the combat state, the power bar and its notices.
    NativeAttack {
        height: ac_combat::AttackHeight,
        power: f32,
    },
    /// Item EXT33: `RemoveShortcut(slot)` (`0x019D`, §6.22).
    ClearShortcut { slot: i32 },
    /// Item EXT33: the keyboard panel's `SetBinding` (`bind`) or `EraseBinding` for one key on one
    /// action of one input map (`ui/panels.md` §6.33.7–6.33.8): bound, the key leaves every
    /// conflicting map; refused when a conflict is not user-bindable (the panel's OK-only refusal).
    /// The live map changes at once; the file is written as the panel's are (§6.33.10).
    BindKey {
        map: u32,
        action: u32,
        key: ac_ui::keymap::QualifiedControl,
        bind: bool,
    },
    /// Item EXT33: `gmSalvageUI::AddNewItem(item)` (§6.34.3 items 5–7: a container adds its
    /// contents, each row by `_AddItem`'s suitability law). Refused when the panel is not shown.
    SalvageAdd(u32),
    /// Item EXT33: the panel's Salvage button's send (§6.34.5): `0x027D` for the rows, in
    /// reverse panel order. Refused when the panel is not shown.
    SalvageExecute,
    /// Item EXT33: a trade verb as RynthCore sends it (`messages-outbound.md` §3.16).
    Trade(HostTradeOp),
    /// Item EXT33: a raise or a skill training (`TrainAction`, §3.11) sent as it is — the
    /// `CM_Train` event, below the stat panel: the panel's awaiting-raise latch (§3.11.7) is
    /// neither consulted nor armed. The host checks cost, experience and rank first.
    Train(ac_proto::train::TrainAction),
    /// Item EXT33: `0x00CD GiveObjectRequest` through the session's item sender (the §3.8.10
    /// request gate, `IR_GIVE`): `amount` of `item` to `target` (`messages-outbound.md` §3.8.7).
    /// The player's own give is a drop on the target (`GiveSelected`); this is the same request
    /// by id, without the drop resolver (which on a player opens a trade instead).
    Give { item: u32, target: u32, amount: i32 },
    /// Item EXT33: `0x0055 StackableSplitToContainer` through the item sender (§3.8.10's gate,
    /// `IR_SPLIT`): `amount` off `stack` into `container` at `placement` (§3.8.6) — the split
    /// panel's own send, by id.
    SplitStack {
        stack: u32,
        container: u32,
        placement: i32,
        amount: i32,
    },
    /// `App::set_window_visible` by element index.
    WindowVisible { window: usize, visible: bool },
    /// Item EXT22: `UIElement_Text::SetText` on an element a host built under the gameplay root
    /// ([`Extensions::ui_built`]): its live text (a status line, a button's label), marking the
    /// box as any text write does. Refused for an element the tree doesn't hold.
    UiText { element: usize, text: String },
    /// Item EXT22: `UIElement::SetState` on an element a host built: a check gem on/off, a
    /// plate button's chosen state. The state's media and sounds run as the client's own do.
    UiState { element: usize, state: u32 },
    /// Item EXT23: move a window a host built to (x, y) in the gameplay canvas — its
    /// `@loadui`, the client's own layout load doing the same for its 16 windows.
    UiMove { element: usize, x: i32, y: i32 },
    /// Item EXT24: show or hide an element a host built (`UIElement::SetVisible`): a window it
    /// opens and closes, a row part a kind of setting doesn't use.
    UiVisible { element: usize, visible: bool },
    /// Item EXT25: the client's own ConfirmationTextInputDialog (*Done* / *Cancel*) with
    /// `prompt`, its field holding `initial`; the answer comes back through
    /// [`Extensions::dialog_answer`] with `tag`. One host dialog at a time; refused while the
    /// keyboard panel's own Load / Save As dialog is open.
    AskText {
        tag: u32,
        prompt: String,
        initial: String,
    },
    /// Item EXT25: the client's ConfirmationMenuDialog (*OK* / *Cancel*) over `items`, `pick`
    /// preselected; the answer's `choice` is the index (−1 = cancelled).
    AskChoice {
        tag: u32,
        prompt: String,
        items: Vec<String>,
        pick: Option<usize>,
    },
    /// Item EXT26: a meter a host built (a clone of a vitals bar) to `level` 0..1
    /// (`UIElement::OnSetAttribute(UICore_Meter_position)`).
    UiMeter { element: usize, level: f32 },
    /// Item EXT27: resize an element a host built (`UiManager::set_box`, its children following
    /// their anchors): a window folded to its header and opened again.
    UiSize { element: usize, w: i32, h: i32 },
    /// Leave the world and exit the client cleanly: `App::quit_from_gameplay`, the session's
    /// log-off, then the console log's exit — the same end the chat feeder (`--chat-line`) uses.
    Quit,
    /// Item EXT2: `App::cast_spell` — the spell bar's own cast steps (`ui/panels.md` §6.4.2.1:
    /// components, the decision, the line, the stop, the send) for a spell id, at a target
    /// (`None` = the self arm, as an empty selection gives the bar).
    Cast { spell: u32, target: Option<u32> },
    /// Item EXT2: `App::appraise_quietly` — the `0x00C8` request without the examine window:
    /// the answer is stored in the registry (every `0x00C9` is) and shows nothing.
    Appraise(u32),
    /// Item EXT2: `App::set_os_window_visible` — hide or show the client's OS window; while
    /// hidden the frame runs everything but the draw and the present.
    ShowOsWindow(bool),
}

/// Item EXT3: what a host may ask of the pre-world screens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontAction {
    /// Leave through the epilogue: the log-off on the wire, then the process ends (what the
    /// selection screen's own Exit does).
    Quit,
}

/// The host's side of the seams. Every method has a no-op default; [`NoExtensions`] is the
/// vanilla binary's implementation.
pub trait Extensions {
    /// A name for the log's `extensions:` line.
    fn name(&self) -> &str {
        "none"
    }
    /// Seam 1: the session's handler ran for this blob.
    fn delivered(&mut self, _d: &Delivered) {}
    /// Seam 1: the client's own typed events of one step, after their hearers ran.
    fn events(&mut self, _events: &[Event]) {}
    /// Seam 2 + 3: the frame's read-only view; push [`Action`]s to have them performed now.
    fn tick(&mut self, _app: &App, _frame: &Frame, _actions: &mut Vec<Action>) {}
    /// Item EXT3: the pre-world screens' frame (character selection, creation, the intro):
    /// no view, the one action a host can ask for there is [`FrontAction::Quit`]. Lets a host
    /// keep its connection to a launcher alive before the world, so a launcher's Quit reaches
    /// a client sitting on the character list (the owner, 2026-12-03).
    fn front_tick(&mut self, _actions: &mut Vec<FrontAction>) {}
    /// Item EXT33: the server asked a yes/no question (`0x0274`, `messages-inbound.md` §3.18.9),
    /// BEFORE the client opens its dialog (`ui/panels.md` §6.19.1). `Some(answer)` = the host
    /// answers it now (`0x0275`) and no dialog opens; `None` = the client's own dialog, as
    /// without a host. `kind` is the confirmation type (`types/enums.md` §10.5).
    fn confirmation_request(&mut self, _kind: i32, _context: u32, _text: &str) -> Option<bool> {
        None
    }
    /// Item EXT33: the host's answer to [`Extensions::confirmation_request`] — `sent` false when
    /// the session held no such question (nothing went out).
    fn confirmation_answered(&mut self, _kind: i32, _context: u32, _accepted: bool, _sent: bool) {}
    /// Seam 3: a path refused an action (its own line already printed where it does).
    fn refused(&mut self, _action: &Action, _why: &str) {}
    /// Item EXT29: the player is about to leave the world — the log-off (`LogOffCharacter`, the
    /// panel's Log Off, the idle log-off) or the quit — called first, while the world can still
    /// be read, so a host can run its own logout (a plugin's OnLogout) before the client exits.
    /// May come more than once for one session (a log-off then the quit); a host latches.
    fn leaving_world(&mut self, _app: &App) {}
    /// Seam 4: the gameplay tree exists; build panels under `ui.gameplay_root`.
    fn ui_built(&mut self, _ui: &mut UiEnv) {}
    /// Seam 4: a left click no client handler claimed. `true` = handled.
    fn click(&mut self, _element: usize, _action: u32, _over: bool, _dbl: bool) -> bool {
        false
    }
    /// Seam 4: an editable text element changed.
    fn text_edited(&mut self, _element: usize) {}
    /// Seam 4: rows for the status overlay (drawn whether or not `--debug-line` is on).
    fn status_lines(&mut self, _out: &mut Vec<String>) {}
    /// Seam 5: every keyboard / mouse window event, before the client. `true` = swallowed.
    fn input(&mut self, _event: &winit::event::WindowEvent) -> bool {
        false
    }
    /// Seam 5: a key edge (DirectInput scan code) before the in-world keymap. `true` = taken.
    fn hotkey(&mut self, _dik: u16, _down: bool) -> bool {
        false
    }
    /// Seam 5: `OnChatCommand` step 1 — the line as typed, before the client's own
    /// command table. `true` = consumed (the client does nothing further with it).
    fn chat_line(&mut self, _text: &str, _window: u32) -> bool {
        false
    }
    /// Item EXT20: every line entering `ClientSystem::AddTextToScroll` (`ui/chat.md` §3.1), before
    /// the chat windows take it: what the player is about to read, with its text type. `true` =
    /// eaten (no window shows it). Lines a host printed with [`Action::ChatPrint`] pass here too.
    fn chat_text(&mut self, _text: &str, _chat_type: u32) -> bool {
        false
    }
    /// Item EXT25: a dialog opened with [`Action::AskText`] / [`Action::AskChoice`] closed:
    /// `ok` (Done / OK), the typed text (text dialogs), the chosen index (menus, −1 = none).
    fn dialog_answer(&mut self, _tag: u32, _ok: bool, _text: &str, _choice: i32) {}
}

/// The vanilla binary's extensions: nothing attached.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoExtensions;

impl Extensions for NoExtensions {}

/// The box the `acre` binary passes.
pub fn no_extensions() -> Box<dyn Extensions> {
    Box::new(NoExtensions)
}

/// Item EXT33: the trade verbs a host sends (`Action::Trade`). Open, Add, Reset and Close are the
/// `CM_Trade` events themselves (no peace-mode or ownership check: RynthCore's raw sends); Accept
/// is `ClientTradeSystem::AcceptTrade` (§3.16.6 rule 1: the flag, then the whole window, no
/// length check) and Decline `ClientTradeSystem::DeclineTrade` — both need an open trade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostTradeOp {
    Open { partner: u32 },
    Add { item: u32, slot: u32 },
    Accept,
    Decline,
    Reset,
    Close,
}

/// Item EXT9: the movement keys a host may hold, by their keymap action names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveKey {
    Forward,
    Backup,
    TurnLeft,
    TurnRight,
    StrafeLeft,
    StrafeRight,
    WalkMode,
    /// Item EXT33: the jump key — down charges (`CommenceJump`), up jumps (`DoJump`), the
    /// player's own `MovementJump` path (`physics/movement.md` §3.7.3).
    Jump,
}

impl MoveKey {
    /// The keymap action's name (`MovementForward`, …).
    pub fn action_name(self) -> &'static str {
        match self {
            MoveKey::Forward => "MovementForward",
            MoveKey::Backup => "MovementBackup",
            MoveKey::TurnLeft => "MovementTurnLeft",
            MoveKey::TurnRight => "MovementTurnRight",
            MoveKey::StrafeLeft => "MovementStrafeLeft",
            MoveKey::StrafeRight => "MovementStrafeRight",
            MoveKey::WalkMode => "MovementWalkMode",
            MoveKey::Jump => "MovementJump",
        }
    }
}

/// Item EXT19: a point in the world as the client holds one — the cell and the cell's
/// block-local origin (`Position`'s `objcell` + `frame.origin`), metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarkerPos {
    pub objcell: u32,
    pub origin: [f32; 3],
}

/// Item EXT19: a world-space line from `from` to `to`, drawn `width` px wide (antialiased)
/// in `rgba` (straight alpha, 0..=255). `arrows`: chevrons every that many metres along the
/// segment, pointing from `from` toward `to` (`None` = a plain line).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarkerLine {
    pub from: MarkerPos,
    pub to: MarkerPos,
    pub rgba: [u8; 4],
    pub width: f32,
    pub arrows: Option<f32>,
}

/// Item EXT33: a filled world-space triangle in `rgba` (a host's passability fill), depth-tested
/// like the lines and clipped at the near plane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarkerTriangle {
    pub a: MarkerPos,
    pub b: MarkerPos,
    pub c: MarkerPos,
    pub rgba: [u8; 4],
}

/// Item EXT19: a world-space point drawn as a round dot `size` px across in `rgba`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MarkerPoint {
    pub at: MarkerPos,
    pub rgba: [u8; 4],
    pub size: f32,
}
