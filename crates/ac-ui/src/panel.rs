//! The engine Panel's tab row — `widgets.md` §4.4 and §4.4.1.
//!
//! A tabbed container is an element declaring `UICore_Panel_pages` (0x2E):
//! an array of `{tab_element 0x30, page_element 0x31, page_open 0x32}`.
//! `SetupTabPageHash` builds the tab↔page maps
//! ([`crate::tree::UiManager::setup_tab_page_hash`]); a tab child's click
//! runs `OpenTab` → `Update`, which shows the active page, hides its
//! siblings and puts the tab states at **0xC** (active) / **0xB**
//! (inactive).
//!
//! §4.4.1 is the half that makes the row part of the HUD rather than a
//! widget curiosity: `UIElement_Panel::ListenToElementMessage` answers
//! element message **0x18** (a visibility flip, `framework.md` §3.16.4) in
//! two roles, and a tab click in a third.
//!
//! * **as the sender** (its own bit flipped): on hide it clears **every**
//!   page's bit; on show it sets the open page's bit only. So a page is
//!   never left visible under a hidden host, and the host's own bit is the
//!   one thing that decides whether any page draws.
//! * **as the parent** (0x18 from a direct child that is one of its pages):
//!   a page that just became visible opens its tab; then, visible or not,
//!   the host takes the open page's current bit as its own. *A page shown ⇒
//!   its tab opens and the host shows; the open page hidden ⇒ the host
//!   hides.* This is what makes `ToggleAllegiancePanel` — which the DAT
//!   registers on the allegiance **leaf**, not on classic_social — open the
//!   social view from any prior state, and F3-again close it.
//! * **as the parent** of a **tab** child, on message 0x19 (click) or 0x29
//!   (activated): `OpenTab(sender)` — the ordinary tab click.
//!
//! Everything here therefore hangs off ONE primitive: a `SetVisible` that
//! actually delivers its 0x18. That is [`set_visible`], and it is what the
//! toggle path (`framework.md` §3.16.3) and the docked region
//! (`panels.md` §5.4.3) both call.

use crate::tree::{UiManager, WidgetProps, TAB_ACTIVE, TAB_INACTIVE};

/// Element message 0x18 (`framework.md` §3.16.4): an element's OWN visible
/// bit flipped. Emitted only on a real flip, in broadcast order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flip {
    pub element: usize,
    pub shown: bool,
}

/// `UIElement::SetVisible(b)` (§3.16.4) with its message: set the bit, and
/// **if it actually flipped** deliver 0x18 — to the element itself when it
/// declares pages (§4.4.1's sender role) and to its parent when that parent
/// declares it as a page (the parent role).
///
/// Returns every own-bit flip the call produced, the host's included, in the
/// order they were broadcast. `panels.md` §5.4.3's docked region reads that
/// list: it hears the flip of a direct child of its tab container and
/// nothing deeper, exactly as `gmPanelUI::ListenToElementMessage` matches
/// `m_childrenInfoArray` entries by pointer.
///
/// The recursion terminates because every step is guarded by a real flip:
/// the sender role's page hides are no-ops once the pages are hidden, and
/// the parent role's `OpenTab` is a no-op once the token already names the
/// page.
pub fn set_visible(
    mgr: &mut UiManager,
    props: &WidgetProps,
    el: usize,
    visible: bool,
) -> Vec<Flip> {
    let mut out = Vec::new();
    set_visible_into(mgr, props, el, visible, None, &mut out);
    out
}

/// `skip_host` names a Panel whose PARENT role must not run for this flip.
/// It is set only while that Panel is itself mid-`Update`: retail's `Update`
/// is one operation over the whole page array, and its own caller (the
/// parent role, or a tab click) is what settles the host's bit afterwards.
/// Without it the array order becomes observable — hiding the outgoing page
/// before the incoming one is shown would read the host's bit off a page
/// that has not been touched yet and flip the host off and on again, which
/// the docked region would hear as two `SetPanelVisibility` notices.
fn set_visible_into(
    mgr: &mut UiManager,
    props: &WidgetProps,
    el: usize,
    visible: bool,
    skip_host: Option<usize>,
    out: &mut Vec<Flip>,
) {
    if mgr.elements[el].visible == visible {
        // §3.16.4: no flip, no 0x18. Hiding a non-open page is silent, and
        // re-showing the open page under a shown host relays nothing.
        return;
    }
    mgr.set_visible(el, visible);
    out.push(Flip {
        element: el,
        shown: visible,
    });

    // --- the sender role: `pElement == this`, message 0x18 ------------------
    let pages = mgr.panel_pages(props, el);
    if !pages.is_empty() {
        if visible {
            // On show: SetVisible(true) the OPEN page only.
            if let Some(open) = mgr.panel_open_page(props, el) {
                if let Some(p) = mgr.find_in_subtree(el, open) {
                    set_visible_into(mgr, props, p, true, Some(el), out);
                }
            }
        } else {
            // On hide: SetVisible(false) EVERY page.
            for pg in &pages {
                if let Some(p) = mgr.find_in_subtree(el, pg.page) {
                    set_visible_into(mgr, props, p, false, Some(el), out);
                }
            }
        }
    }

    // --- the parent role: the sender's parent hosts it as a page -----------
    let Some(host) = mgr.page_host(props, el) else {
        return;
    };
    if skip_host == Some(host) {
        return;
    }
    if visible {
        // A page shown ⇒ its tab opens (siblings hide, states 0xC/0xB).
        let id = mgr.elements[el].desc.element_id;
        if let Some(tab) = mgr.panel_tab_of_page(props, host, id) {
            open_tab_into(mgr, props, host, tab, out);
        }
    }
    // Then, visible or not: the host takes the open page's current bit.
    let open_bit = mgr
        .panel_open_page(props, host)
        .and_then(|pg| mgr.find_in_subtree(host, pg))
        .is_some_and(|p| mgr.elements[p].visible);
    set_visible_into(mgr, props, host, open_bit, None, out);
}

/// `UIElement_Panel::OpenTab(tab)` → `Update` (§4.4): make `tab`'s page the
/// open one, show it, hide every sibling page, and set each tab's state to
/// **0xC** when it is the open one and **0xB** otherwise. Returns the 0x18
/// flips the page show/hide produced.
///
/// A no-op (empty) for an element that declares no pages, or a tab it does
/// not declare.
pub fn open_tab(mgr: &mut UiManager, props: &WidgetProps, panel: usize, tab: u32) -> Vec<Flip> {
    let mut out = Vec::new();
    open_tab_into(mgr, props, panel, tab, &mut out);
    out
}

fn open_tab_into(
    mgr: &mut UiManager,
    props: &WidgetProps,
    panel: usize,
    tab: u32,
    out: &mut Vec<Flip>,
) {
    let Some(page) = mgr.panel_page_of_tab(props, panel, tab) else {
        return;
    };
    mgr.elements[panel].open_page = Some(page);
    update(mgr, props, panel, out);
}

/// `UIElement_Panel::Update` (§4.4): the pages and tab states re-entered
/// from `m_OpenPageToken` — the open page's own bit set, every sibling's
/// cleared, the tab states 0xC / 0xB.
///
/// It does NOT touch the host's own bit: §4.4.1 puts that one step later, in
/// the parent role that called `OpenTab`. And it does not re-enter that
/// parent role for its own pages (see `skip_host`), so the whole array is
/// one operation.
fn update(mgr: &mut UiManager, props: &WidgetProps, panel: usize, out: &mut Vec<Flip>) {
    let pages = mgr.panel_pages(props, panel);
    let open = mgr.panel_open_page(props, panel);
    for pg in pages {
        let active = Some(pg.page) == open;
        if let Some(t) = mgr.find_in_subtree(panel, pg.tab) {
            mgr.set_state(t, if active { TAB_ACTIVE } else { TAB_INACTIVE });
        }
        if let Some(p) = mgr.find_in_subtree(panel, pg.page) {
            set_visible_into(mgr, props, p, active, Some(panel), out);
        }
    }
    // `Update`'s tail: one push of element message `0x2C`, then `BroadcastElementMessage`
    // (`ui/panels.md` §6.4.2.2 (c.1), A·R424; item WG1) — the caller delivers it up the
    // panel's parents.
    mgr.element_messages
        .push((panel, crate::tree::ELEMENT_MESSAGE_PAGE_OPENED));
}

/// §4.4.1's third role: element message **0x19** (click) or **0x29**
/// (activated) from a **direct child** that the parent declares as a tab —
/// `OpenTab(sender id)`. Returns `None` when the element is not a tab of its
/// parent, so a caller's message walk can keep bubbling.
pub fn tab_click(mgr: &mut UiManager, props: &WidgetProps, element: usize) -> Option<Vec<Flip>> {
    let host = mgr.tab_host(props, element)?;
    let tab = mgr.elements[element].desc.element_id;
    Some(open_tab(mgr, props, host, tab))
}
