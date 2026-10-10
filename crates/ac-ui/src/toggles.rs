//! The visibility-toggle action path — `framework.md` §3.16 (the mechanism)
//! and `panels.md` §5.4 (the policy).
//!
//! Registration is DAT-authored, never coded (§3.16.1): an element opts into
//! a toggle by carrying `UICore_Element_VisibilityToggle_InputAction` (0x57)
//! and `_ToggleType` (0x58). A key or button fires the action; the manager's
//! `DoVisibilityToggleAction` broadcasts element message 0x31 to every
//! registered element, which flips / shows / hides itself by its toggle type
//! (§3.16.3). `SetVisible` then broadcasts element message 0x18 to the
//! container hosting it (§3.16.4) — and the docked content region's
//! `gmPanelUI` turns that into its one-panel-at-a-time policy keyed by
//! `UICore_Element_PanelID` (§5.4.3), while the toolbar lights a button IFF
//! its panel is the shown one (§5.4.4).
//!
//! Nothing here knows an action id or an element id by heart: the registry
//! is read off the built tree, the targets are whatever authored the rows.

use std::collections::HashMap;

use crate::draw::{BUTTON_CHECKED, BUTTON_NORMAL};
use crate::input::InputProps;
use crate::panel;
use crate::tree::{UiManager, Widget, WidgetProps};

/// Element message 0x18 (§3.16.4) — re-exported from [`crate::panel`], the
/// module that emits it.
pub use crate::panel::Flip;

/// `UICore_Element_VisibilityToggle_ToggleType` values (§3.16.1).
pub const TOGGLE_FLIP: u32 = 1;
pub const TOGGLE_SHOW: u32 = 2;
pub const TOGGLE_HIDE: u32 = 3;

/// `m_elementInputActionListenerTable` (§3.16.1): action id → the elements
/// that authored 0x57 for it, in creation order, each with its 0x58 type.
#[derive(Debug, Default, Clone)]
pub struct ToggleRegistry {
    by_action: HashMap<u32, Vec<(usize, u32)>>,
}

impl ToggleRegistry {
    /// `UIElement::OnSetAttribute(0x57)` → `RegisterElementForInputAction`
    /// for every element of the built tree that authors the property.
    pub fn from_tree(mgr: &UiManager, props: &InputProps) -> ToggleRegistry {
        let mut by_action: HashMap<u32, Vec<(usize, u32)>> = HashMap::new();
        for i in 0..mgr.elements.len() {
            if let Some((action, ty)) = props.toggle_of(mgr, i) {
                by_action.entry(action).or_default().push((i, ty));
            }
        }
        ToggleRegistry { by_action }
    }

    /// The registered `(element, toggle type)` list for an action.
    pub fn targets(&self, action: u32) -> &[(usize, u32)] {
        self.by_action
            .get(&action)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Every registered action id.
    pub fn actions(&self) -> impl Iterator<Item = u32> + '_ {
        self.by_action.keys().copied()
    }

    /// The action an element registered for, if any.
    pub fn action_of(&self, element: usize) -> Option<u32> {
        self.by_action
            .iter()
            .find(|(_, v)| v.iter().any(|(e, _)| *e == element))
            .map(|(a, _)| *a)
    }

    /// The number of registered elements (the §5.4.1 census).
    pub fn len(&self) -> usize {
        self.by_action.values().map(Vec::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.by_action.is_empty()
    }
}

/// `UIElementManager::DoVisibilityToggleAction(action)` (§3.16.3): look the
/// action up; on a hit broadcast 0x31 to each registered element, whose
/// `ListenToElementMessage` reads its own toggle type (0x58) and calls
/// `SetVisible`. Returns the 0x18 notices in broadcast order (an element
/// whose bit did not change emits none), or an empty list on a miss.
///
/// The element-level effect is **just** a `SetVisible` — every window and
/// panel consequence is downstream of that one call. In particular a
/// registered element that is a PAGE of an engine Panel (the
/// allegiance/fellowship/attributes/… leaves, and every Options page) needs
/// no special case here: `widgets.md` §4.4.1's parent role is what opens its
/// tab and shows its host, and its own bit already equals its effective
/// visibility because the sender role clears every page bit under a hidden
/// host. That relay lives in [`crate::panel::set_visible`], which is the
/// `SetVisible` this calls.
pub fn do_visibility_toggle_action(
    mgr: &mut UiManager,
    wprops: Option<&WidgetProps>,
    reg: &ToggleRegistry,
    action: u32,
) -> Vec<Flip> {
    let mut out = Vec::new();
    for &(el, ty) in reg.targets(action) {
        let vis = mgr.elements[el].visible;
        let want = match ty {
            TOGGLE_SHOW => true,
            TOGGLE_HIDE => false,
            _ => !vis,
        };
        match wprops {
            Some(wp) => out.extend(panel::set_visible(mgr, wp, el, want)),
            None => {
                if want != vis {
                    mgr.set_visible(el, want);
                    out.push(Flip {
                        element: el,
                        shown: want,
                    });
                }
            }
        }
    }
    out
}

/// `gmPanelUI` (`panels.md` §5.4.3): the docked content region — the shell
/// window and its tab container — showing ONE content panel at a time,
/// keyed by each tab's `UICore_Element_PanelID`, with the transient
/// overlays (`UI_Panel_RestoreLastOpenPanelWhenClosed`) restoring the panel
/// they covered when they close.
#[derive(Debug, Clone)]
pub struct DockedRegion {
    /// The shell window (classic_floatypanel's host, `UI_Chat_WindowID` 9).
    pub shell: usize,
    /// The tab container whose children are the content panels.
    pub container: usize,
    shown: Option<u32>,
    restore: Option<u32>,
}

impl DockedRegion {
    pub fn new(mgr: &UiManager, shell_id: u32, container_id: u32) -> Option<DockedRegion> {
        Some(DockedRegion {
            shell: mgr.get_element(shell_id)?,
            container: mgr.get_element(container_id)?,
            shown: None,
            restore: None,
        })
    }

    /// `gmPanelUI::SetupChildren`: every content panel starts hidden and so
    /// does the shell.
    ///
    /// Nothing here has to place a nested Panel on its default page:
    /// `setup_tab_page_hash` seeded every `m_OpenPageToken` from the
    /// authored `page_open`, and hiding a tab runs §4.4.1's sender role,
    /// which clears every page bit under it. A tab that is shown again
    /// re-opens the page its token names — which is why the token, not the
    /// visible bit, is the Panel's memory.
    pub fn init(&mut self, mgr: &mut UiManager, wprops: Option<&WidgetProps>) {
        let tabs = mgr.elements[self.container].children.clone();
        for t in tabs {
            match wprops {
                Some(wp) => {
                    panel::set_visible(mgr, wp, t, false);
                }
                None => mgr.set_visible(t, false),
            }
        }
        mgr.set_visible(self.shell, false);
        self.shown = None;
        self.restore = None;
    }

    /// The `PanelID` of the panel currently shown, if any.
    pub fn shown(&self) -> Option<u32> {
        self.shown
    }

    /// The panel a transient overlay will restore when it closes.
    pub fn pending_restore(&self) -> Option<u32> {
        self.restore
    }

    /// The tab child carrying `PanelID == pid`.
    pub fn tab_of(&self, mgr: &UiManager, props: &InputProps, pid: u32) -> Option<usize> {
        mgr.elements[self.container]
            .children
            .iter()
            .copied()
            .find(|&t| props.panel_id_of(mgr, t) == Some(pid))
    }

    /// The tab element of the shown panel.
    pub fn shown_tab(&self, mgr: &UiManager, props: &InputProps) -> Option<usize> {
        self.shown.and_then(|p| self.tab_of(mgr, props, p))
    }

    /// The `PanelID` of the tab that IS `element` or contains it.
    pub fn panel_of(&self, mgr: &UiManager, props: &InputProps, element: usize) -> Option<u32> {
        mgr.elements[self.container]
            .children
            .iter()
            .copied()
            .find(|&t| t == element || mgr.is_descendant(element, t))
            .and_then(|t| props.panel_id_of(mgr, t))
    }

    /// `gmPanelUI::ListenToElementMessage(0x18)`: a hosted child's own
    /// visibility flipped → `SendNotice_SetPanelVisibility(PanelID, shown)`.
    /// Returns false when the element is not one of this region's tabs.
    pub fn on_flip(
        &mut self,
        mgr: &mut UiManager,
        props: &InputProps,
        wprops: Option<&WidgetProps>,
        flip: Flip,
    ) -> bool {
        if mgr.elements[flip.element].parent != Some(self.container) {
            return false;
        }
        let Some(pid) = props.panel_id_of(mgr, flip.element) else {
            return false;
        };
        self.recv_set_panel_visibility(mgr, props, wprops, pid, flip.shown);
        true
    }

    /// Show/hide one content tab through §4.4.1's `SetVisible`, so a nested
    /// engine Panel's sender role runs: hiding clears every page bit under
    /// it, showing re-opens the page its `m_OpenPageToken` names. The flips
    /// this produces are the region's OWN doing and are deliberately not
    /// re-fed to [`DockedRegion::on_flip`] — retail's would land right back
    /// in this same policy with `m_currentlyShownPanel` already set, i.e. a
    /// no-op.
    fn set_tab_visible(
        &self,
        mgr: &mut UiManager,
        wprops: Option<&WidgetProps>,
        tab: usize,
        visible: bool,
    ) {
        match wprops {
            Some(wp) => {
                panel::set_visible(mgr, wp, tab, visible);
            }
            None => mgr.set_visible(tab, visible),
        }
    }

    /// `gmPanelUI::RecvNotice_SetPanelVisibility(PanelID, shown)` — the
    /// policy itself (§5.4.3):
    ///
    /// - **show P**: hide the currently-shown panel first, then show P and
    ///   the shell. When P is a transient overlay (it authors
    ///   `RestoreLastOpenPanelWhenClosed`) the panel it covers is remembered
    ///   (a pending restore is kept when the covered panel is itself an
    ///   overlay); a plain content panel forgets any pending restore.
    /// - **hide P** while P is the shown one: hide it; re-show the remembered
    ///   panel if one is pending, else hide the shell. Hiding a panel that
    ///   is not the shown one does nothing.
    pub fn recv_set_panel_visibility(
        &mut self,
        mgr: &mut UiManager,
        props: &InputProps,
        wprops: Option<&WidgetProps>,
        pid: u32,
        shown: bool,
    ) {
        let Some(tab) = self.tab_of(mgr, props, pid) else {
            return;
        };
        if shown {
            if self.shown != Some(pid) {
                if let Some(q) = self.shown {
                    if let Some(qt) = self.tab_of(mgr, props, q) {
                        self.set_tab_visible(mgr, wprops, qt, false);
                    }
                    if props.restore_last_of(mgr, tab) {
                        let q_transient = self
                            .tab_of(mgr, props, q)
                            .is_some_and(|qt| props.restore_last_of(mgr, qt));
                        if !q_transient || self.restore.is_none() {
                            self.restore = Some(q);
                        }
                    } else {
                        self.restore = None;
                    }
                }
                self.shown = Some(pid);
            }
            // The tab's own `SetVisible` runs §4.4.1's sender role, which
            // is what re-opens a nested Panel on the page its token names.
            self.set_tab_visible(mgr, wprops, tab, true);
            if !mgr.elements[self.shell].visible {
                mgr.set_visible(self.shell, true);
            }
        } else {
            if self.shown != Some(pid) {
                return;
            }
            self.set_tab_visible(mgr, wprops, tab, false);
            self.shown = None;
            match self.restore.take() {
                Some(r) => self.recv_set_panel_visibility(mgr, props, wprops, r, true),
                None => mgr.set_visible(self.shell, false),
            }
        }
    }
}

/// `gmToolbarUI::RecvNotice_SetPanelVisibility` + `gmMainChatUI::…` (§5.4.4):
/// a toolbar / chat-band Button is lit (state 6) IFF what it toggles is the
/// visible one — panel-driven, never press-driven. A button carrying
/// `UICore_Element_PanelID` lights when that panel is the shown one; a
/// button whose click action is registered only by window roots (the four
/// chat-window buttons) lights while that window is visible. Only Buttons
/// that author the checked state take part; the indicators carry no PanelID
/// and no state 6 and are untouched — their state is the §6.12 indicator
/// law. A pressed button keeps its pressed look ([`light`]: the Button's `UpdateState_`).
pub fn illuminate(
    mgr: &mut UiManager,
    props: &InputProps,
    reg: &ToggleRegistry,
    shown_panel: Option<u32>,
) {
    let lamps = lamps(mgr, props, reg);
    light(mgr, &lamps, shown_panel);
}

/// One Button [`illuminate`] drives (item UF1): what it lights off, resolved once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lamp {
    /// Lit IFF this `PanelID` is the shown one (`gmToolbarUI::RecvNotice_SetPanelVisibility`).
    Panel { button: usize, pid: u32 },
    /// Lit while any of these window roots is visible (`gmMainChatUI::…`, the chat band).
    Window { button: usize, targets: Vec<usize> },
    /// A checked-state Button with a click action that neither law lights: kept unlit, as
    /// [`illuminate`] has always left it.
    Unlit { button: usize },
}

/// The lamps of a tree: every Button that authors the checked state and a click action,
/// with the law that lights it — the property-chain reads (`click_action_of`,
/// `panel_id_of`, `window_id_of`) done once for a tree's shape, not per frame (item UF1).
pub fn lamps(mgr: &UiManager, props: &InputProps, reg: &ToggleRegistry) -> Vec<Lamp> {
    let mut out = Vec::new();
    for i in 0..mgr.elements.len() {
        if mgr.elements[i].widget != Widget::Button {
            continue;
        }
        let Some(action) = props.click_action_of(mgr, i) else {
            continue;
        };
        if mgr.elements[i].desc.states.get(BUTTON_CHECKED).is_none() {
            continue;
        }
        out.push(match props.panel_id_of(mgr, i) {
            Some(pid) => Lamp::Panel { button: i, pid },
            None => {
                let targets = reg.targets(action);
                if !targets.is_empty()
                    && targets
                        .iter()
                        .all(|&(e, _)| props.window_id_of(mgr, e).is_some())
                {
                    Lamp::Window {
                        button: i,
                        targets: targets.iter().map(|&(e, _)| e).collect(),
                    }
                } else {
                    Lamp::Unlit { button: i }
                }
            }
        });
    }
    out
}

/// §5.4.4's law over resolved [`Lamp`]s: state 6 when lit, else 1, through the boolean
/// Button's own `SetState` (item FX7: `set_button_state` maps 6 / 1 onto `highlighted`
/// and runs `UpdateState_`, `widgets.md` §4.4.3–§4.4.4 — so a pressed or hovered button
/// keeps its pressed / hover look over the new base, and a hover never un-lights it).
pub fn light(mgr: &mut UiManager, lamps: &[Lamp], shown_panel: Option<u32>) {
    for lamp in lamps {
        let (button, lit) = match lamp {
            Lamp::Panel { button, pid } => (*button, shown_panel == Some(*pid)),
            Lamp::Window { button, targets } => {
                (*button, targets.iter().any(|&e| mgr.elements[e].visible))
            }
            Lamp::Unlit { button } => (*button, false),
        };
        mgr.set_button_state(button, if lit { BUTTON_CHECKED } else { BUTTON_NORMAL });
    }
}
