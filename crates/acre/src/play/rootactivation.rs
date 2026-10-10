//! The manager's root activation and each root's remembered focus (`ui/framework.md` §3.14.1,
//! §3.14.1.1, §3.12.2 step 4) — ONE model for both stages' managers: the gameplay screen
//! (`App`: the gameplay root, the talk-focus popup, each dialog root; items POP1 / POP2) and the
//! pre-world stage (`Frontend`: the screen's root and each dialog root; item POP6). The owner
//! names its roots and says what one root's `Activate` / `Deactivate` does to its own tree
//! ([`RootHost`]); the ORDER — the refusal of a hidden root, `ActivationAlert` storing the new
//! root before the old one's `Deactivate`, the MRU, the hide arm's `ActivateNext`, a
//! `TakeFocus` on an inactive root only remembering — lives here once.

/// The manager's `m_activeElement` (`None`: no root active), its `m_activatableElements` MRU
/// (oldest first: `Activate` moves a root to the tail, the hide's `UnregisterActivatable`
/// removes it, `ActivateNext` takes the tail), and each root's own `m_pFocusElement` while that
/// root is not active — `Deactivate` clears the manager's focus and the root keeps it;
/// `Activate` restores it into the manager (§3.14.1); `TakeFocus` on an inactive root writes
/// only the root's (§3.14.1.1 item 4). A focus is an element index of that root's own tree.
#[derive(Debug)]
pub struct RootActivation<R> {
    pub active: Option<R>,
    pub mru: Vec<R>,
    kept: Vec<(R, usize)>,
}

impl<R: Copy + PartialEq> RootActivation<R> {
    /// `active` registered as the only MRU entry, or nothing active and an empty MRU.
    pub fn new(active: Option<R>) -> Self {
        RootActivation {
            active,
            mru: active.into_iter().collect(),
            kept: Vec::new(),
        }
    }

    /// The root's `m_pFocusElement` ← `focus` (a `Deactivate` keeping the manager's, or a
    /// `TakeFocus` on the inactive root).
    pub fn remember(&mut self, root: R, focus: Option<usize>) {
        self.kept.retain(|&(r, _)| r != root);
        if let Some(f) = focus {
            self.kept.push((root, f));
        }
    }

    /// The root's remembered focus, while it is not active.
    pub fn remembered(&self, root: R) -> Option<usize> {
        self.kept.iter().find(|&&(r, _)| r == root).map(|&(_, f)| f)
    }

    /// A root whose tree is gone (a closed dialog, a destroyed screen): its remembered index
    /// names nothing any more.
    pub fn forget(&mut self, root: R) {
        self.kept.retain(|&(r, _)| r != root);
    }

    fn take(&mut self, root: R) -> Option<usize> {
        let f = self.remembered(root);
        self.forget(root);
        f
    }
}

/// One manager's roots, as its owner holds them.
pub trait RootHost<R: Copy + PartialEq> {
    fn activation(&self) -> &RootActivation<R>;
    fn activation_mut(&mut self) -> &mut RootActivation<R>;
    /// `IsVisible` — the first thing `Activate` asks (§3.14.1.1 item 4).
    fn root_visible(&self, root: R) -> bool;
    /// The tail of `Activate` on this root, after the MRU move: its 0x29 and `focus` (the
    /// root's remembered `m_pFocusElement`) restored into the manager — the holder's 0x2F / 1.
    fn root_activated(&mut self, root: R, focus: Option<usize>);
    /// `Deactivate` on this root (§3.14.1.1 item 1(b)): the manager's focus cleared — the
    /// holder's 0x2F / 0 — then its 0x2A (`deliver`: at once, else queued behind the hide,
    /// item 3). Answers the focus the manager held, which the root keeps.
    fn root_deactivated(&mut self, root: R, deliver: bool) -> Option<usize>;
}

/// `UIElement::Activate` on a ROOT (§3.14.1, §3.14.1.1): refused, nothing written, when the
/// root is hidden (item 4); nothing more when it is already the active root. Else
/// `ActivationAlert` stores the new root FIRST and only then `Deactivate`s the old one (item
/// 2), so a listener that hides the old root on that 0x2A runs only the hide's unregister — no
/// `ActivateNext`. Then the new root goes to the MRU's tail and gets its 0x29 and its
/// remembered focus back into the manager.
pub fn activate_root<R: Copy + PartialEq, H: RootHost<R> + ?Sized>(h: &mut H, root: R) {
    if !h.root_visible(root) {
        return;
    }
    let old = h.activation().active;
    if old == Some(root) {
        return;
    }
    h.activation_mut().active = Some(root);
    if let Some(old) = old {
        deactivate(h, old, true);
    }
    let a = h.activation_mut();
    a.mru.retain(|&r| r != root);
    a.mru.push(root);
    let focus = a.take(root);
    h.root_activated(root, focus);
}

/// §3.12.2 step 4's other arm (§3.14.1.1 item 2): a press whose root is not activatable, or
/// over no element, only `Deactivate`s the active root — no `ActivateNext`, and no root is
/// active afterwards.
pub fn deactivate_active<R: Copy + PartialEq, H: RootHost<R> + ?Sized>(h: &mut H) {
    if let Some(old) = h.activation_mut().active.take() {
        deactivate(h, old, true);
    }
}

fn deactivate<R: Copy + PartialEq, H: RootHost<R> + ?Sized>(h: &mut H, root: R, deliver: bool) {
    let kept = h.root_deactivated(root, deliver);
    h.activation_mut().remember(root, kept);
}

/// `UIElement::OnVisibilityChanged`'s hide arm on a ROOT (§3.14.1.1 item 1) — the one call
/// site of `UnregisterActivatable` and of `ActivateNext`: (a) the root leaves the MRU; (b) only
/// if it is ACTIVE, its `Deactivate` (its 0x2A raised inside a broadcast, queued: item 3); (c)
/// on that path only, `ActivateNext` — the MRU's most recent root still shown, stepping back
/// over hidden ones.
pub fn root_hidden<R: Copy + PartialEq, H: RootHost<R> + ?Sized>(h: &mut H, root: R) {
    h.activation_mut().mru.retain(|&r| r != root);
    if h.activation().active != Some(root) {
        return;
    }
    h.activation_mut().active = None;
    deactivate(h, root, false);
    let next = h
        .activation()
        .mru
        .iter()
        .rev()
        .copied()
        .find(|&r| h.root_visible(r));
    if let Some(next) = next {
        activate_root(h, next);
    }
}

/// `UIElement::TakeFocus` (§3.14.1.1 item 4): the root's `m_pFocusElement` is always written,
/// the manager's only while that root is ACTIVE. Answers `true` when the caller writes the
/// element into the manager's focus (its tree's); else the root remembers it for its next
/// `Activate`.
pub fn take_focus<R: Copy + PartialEq, H: RootHost<R> + ?Sized>(
    h: &mut H,
    root: R,
    el: usize,
) -> bool {
    if h.activation().active == Some(root) {
        return true;
    }
    h.activation_mut().remember(root, Some(el));
    false
}

/// `DialogFactory::MakeDialog` / `CloseDialog` changed which dialog roots exist (`before` →
/// `now`, contexts), in retail's order (§3.14.1.1 item 5): each removed root's hide FIRST —
/// `DialogDone` → `RemoveRootElement` → `SetVisible(false)`, so an ACTIVE one `Deactivate`s and
/// runs `ActivateNext` — then each built root's activation from inside `CreateRootElement`
/// (`activate_on_show`: all six dialog roots author it). A removed root's remembered focus is
/// dropped with its tree.
pub fn dialog_roots_changed<R: Copy + PartialEq, H: RootHost<R> + ?Sized>(
    h: &mut H,
    before: &[u32],
    now: &[u32],
    root_of: fn(u32) -> R,
) {
    for &ctx in before.iter().filter(|c| !now.contains(c)) {
        root_hidden(h, root_of(ctx));
        h.activation_mut().forget(root_of(ctx));
    }
    for &ctx in now.iter().filter(|c| !before.contains(c)) {
        activate_root(h, root_of(ctx));
    }
}

/// A dialog root's `Deactivate` on its own tree: the manager's focus — the dialog tree's focus
/// holder — cleared and answered, for the root to keep (§3.14.1). No dialog class answers 0x2A
/// (§3.14.1.1 item 5): a deactivated dialog stays open. The holder's own 0x2F / 0 arm (a field's
/// `Deselect`, `widgets.md` §4.5.4 item 1) is its owner's.
pub fn dialog_root_deactivated(
    dialogs: &mut ac_ui::dialog::DialogFactory,
    ctx: u32,
) -> Option<usize> {
    let d = dialogs.open_mut().find(|d| d.context == ctx)?;
    let f = d.mgr.focus();
    d.mgr.set_focus(None);
    f
}

/// A dialog root's `Activate` tail on its own tree: its remembered focus back into the manager
/// (§3.14.1). No dialog class answers 0x29.
pub fn dialog_root_activated(
    dialogs: &mut ac_ui::dialog::DialogFactory,
    ctx: u32,
    focus: Option<usize>,
) {
    if let Some(d) = dialogs.open_mut().find(|d| d.context == ctx) {
        d.mgr.set_focus(focus);
    }
}
