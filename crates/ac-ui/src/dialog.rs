//! The engine dialog layer — `framework.md` §4.2's `DialogFactory` and the
//! seven `*Dialog` classes, plus the game witnesses `panels.md` §6.19 pins.
//!
//! A dialog is **described, not constructed**: a caller hands over a request
//! (§4.2.1's `UICore_Dialog_*` properties as a typed struct) and the factory
//! queues it, builds the widget out of the ONE engine layout
//! **0x2100003C "Dialog"** by the §4.2.2 type→element-id table, and tears it
//! down on the commit, carrying the family's result (§4.2.4) back to the
//! caller so it can play the `RecvNotice_CloseDialog` half.
//!
//! Each open dialog owns its own [`UiManager`], because a dialog is a fresh
//! ROOT element that is **removed** on close (`RemoveRootElement`) and the
//! manager has no removal: a separate tree has exactly that lifetime, draws
//! after the HUD (a root brought to front sits over the whole screen) and is
//! offered the mouse first. The §4.2.1 **modal law** decides what a click
//! that misses the box does: modal → `blocks_clicks` on the full-screen root
//! swallows it; not modal → it falls through to the HUD.

use crate::binding::{Bindings, MeterValue};
use crate::layout::Rect;
use crate::resolve::LayoutSet;
use crate::tree::{UiError, UiManager};
use ac_dat::uilayout::PropValue;
use std::collections::{BTreeMap, VecDeque};

/// The one engine dialog layout (§4.2.2: `GetDIDByEnum(2)` through the
/// UILAYOUT mapper).
pub const DIALOG_LAYOUT: u32 = 0x2100_003C;

/// §4.2.2's type → root-element table. Type 4 (TextInputDialog, element
/// 0x28) resolves here and simply fails to build — the element is absent
/// from BOTH retail DAT sets, which is retail's own `DynamicCast` failure.
pub fn element_for_type(dialog_type: u32) -> Option<u32> {
    Some(match dialog_type {
        1 => 0x15, // ConfirmationDialog
        2 => 0x31, // WaitDialog
        3 => 0x24, // MessageDialog
        4 => 0x28, // TextInputDialog — DAT-dead in retail
        5 => 0x2C, // ConfirmationTextInputDialog
        6 => 0x1B, // MenuDialog
        7 => 0x1F, // ConfirmationMenuDialog
        _ => return None,
    })
}

/// The dialog types (§4.2.2).
pub const TYPE_CONFIRMATION: u32 = 1;
pub const TYPE_WAIT: u32 = 2;
pub const TYPE_MESSAGE: u32 = 3;
pub const TYPE_CONFIRM_TEXT_INPUT: u32 = 5;
pub const TYPE_MENU: u32 = 6;
pub const TYPE_CONFIRM_MENU: u32 = 7;

/// §4.2.3's shared body plan: the visible box and the message Text.
pub const BOX: u32 = 0x3D;
pub const TEXT: u32 = 0x3E;
/// ConfirmationDialog's two buttons (§4.2.4).
pub const YES_BUTTON: u32 = 0x17;
pub const NO_BUTTON: u32 = 0x19;
/// MessageDialog's OK.
pub const OK_BUTTON: u32 = 0x26;
/// ConfirmationTextInputDialog (§4.2.4): the field 0x2C, *Done* 0x2E, *Cancel* 0x2F.
/// The type-5 ROOT shares id 0x2C (§4.2.2's table), so the field is resolved inside the
/// well [`TEXT_WELL`]'s subtree ([`OpenDialog::text_field`]), never by a flat `GetElement`.
pub const TEXT_FIELD: u32 = 0x2C;
/// §4.2.3: the input well 0x1000047E (160×24, the 3-piece well) holding the editable
/// one-line Text 0x2C. ConfirmationTextInputDialog only.
pub const TEXT_WELL: u32 = 0x1000_047E;
pub const DONE_BUTTON: u32 = 0x2E;
pub const TEXT_CANCEL_BUTTON: u32 = 0x2F;
/// ConfirmationMenuDialog (§4.2.4): the menu 0x21, *OK* 0x22, *Cancel* 0x23.
pub const MENU: u32 = 0x21;
pub const MENU_OK_BUTTON: u32 = 0x22;
pub const MENU_CANCEL_BUTTON: u32 = 0x23;

/// §4.2.1: `UICore_Dialog_queue` defaults to 2; queue **1 is non-queued**
/// (it always opens immediately). Queue 0 is rejected.
pub const DEFAULT_QUEUE: u32 = 2;
pub const NON_QUEUED: u32 = 1;

/// A dialog request — §4.2.1's property collection, typed. Absent labels
/// leave the DAT's own defaults (Yes / No / OK out of string table
/// 0x23000001), which is how every retail caller builds one.
#[derive(Debug, Clone, PartialEq)]
pub struct DialogRequest {
    /// `UICore_Dialog_type` 0x8E.
    pub dialog_type: u32,
    /// `UICore_Dialog_queue` 0xC3.
    pub queue: u32,
    /// `UICore_Dialog_topmost` 0x8D.
    pub topmost: bool,
    /// `UICore_Dialog_modal` 0xAC — the §4.2.1 modal law.
    pub modal: bool,
    /// `UICore_Dialog_text` 0xC5, already rendered from its StringInfo.
    pub text: String,
    /// `..._confirmation_yesbuttontext` 0x90 / `..._nobuttontext` 0x91.
    pub yes_label: Option<String>,
    pub no_label: Option<String>,
    /// `…confirmationmenu_item_array` 0xA6 (type 7): the menu's items, item 0 preselected.
    pub items: Vec<String>,
}

impl DialogRequest {
    /// A plain confirmation (`{0x8E = 1}`) with the DAT's Yes/No labels.
    pub fn confirmation(text: impl Into<String>) -> DialogRequest {
        DialogRequest {
            dialog_type: TYPE_CONFIRMATION,
            queue: DEFAULT_QUEUE,
            topmost: false,
            modal: false,
            text: text.into(),
            yes_label: None,
            no_label: None,
            items: Vec::new(),
        }
    }
    /// A MessageDialog (`{0x8E = 3}`) — one OK button, no result to read.
    /// `ui/frontend.md` §6.4's two name refusals are these: the screen says
    /// what is wrong and stays where it is.
    pub fn message(text: impl Into<String>) -> DialogRequest {
        DialogRequest {
            dialog_type: TYPE_MESSAGE,
            queue: DEFAULT_QUEUE,
            topmost: false,
            modal: false,
            text: text.into(),
            yes_label: None,
            no_label: None,
            items: Vec::new(),
        }
    }

    /// A WaitDialog (`{0x8E = 2}`) — the please-wait §5.2 and §6.5 raise while
    /// a create, delete or restore is outstanding. **It has no timeout**
    /// (§5.2: `deleteCharRequestTime` is write-only and nothing reads it), so
    /// a client must reproduce the ABSENCE and let it stand until the answer
    /// arrives or the user acts.
    pub fn wait(text: impl Into<String>) -> DialogRequest {
        DialogRequest {
            dialog_type: TYPE_WAIT,
            queue: DEFAULT_QUEUE,
            topmost: false,
            modal: false,
            text: text.into(),
            yes_label: None,
            no_label: None,
            items: Vec::new(),
        }
    }

    pub fn queued_on(mut self, queue: u32) -> DialogRequest {
        self.queue = queue;
        self
    }
    /// A ConfirmationTextInputDialog (`{0x8E = 5}`): the field, *Done* / *Cancel*.
    pub fn text_input(text: impl Into<String>) -> DialogRequest {
        DialogRequest {
            dialog_type: TYPE_CONFIRM_TEXT_INPUT,
            ..DialogRequest::confirmation(text)
        }
    }

    /// A ConfirmationMenuDialog (`{0x8E = 7}`) over `items`, *OK* / *Cancel*.
    pub fn menu(text: impl Into<String>, items: Vec<String>) -> DialogRequest {
        DialogRequest {
            dialog_type: TYPE_CONFIRM_MENU,
            items,
            ..DialogRequest::confirmation(text)
        }
    }

    pub fn modal(mut self) -> DialogRequest {
        self.modal = true;
        self
    }
}

/// What closed a dialog — §4.2.4's result property, by family. A
/// ConfirmationDialog's `0x92 ..._confirmation_response` is this bool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogResult {
    /// 0x92 = true: the Yes button (0x17).
    Yes,
    /// 0x92 = false: the No button (0x19), or `CancelDialog`.
    No,
}

/// One open dialog: its context handle, the request it was built from, and
/// the tree it lives in.
pub struct OpenDialog {
    pub context: u32,
    pub request: DialogRequest,
    pub mgr: UiManager,
    pub root: usize,
    /// Type 5: the field 0x2C's text — `…confirmationtextinput_response` 0x9C on *Done*.
    pub typed: String,
    /// Type 7: the dialog's DATA `…confirmationmenu_choice` 0xAB — what the close notice
    /// reads. Item 0 at open, or the caller's preselect (−1 = the request carries none);
    /// only *OK* (the selection) and *Cancel* / `CancelDialog` (−1) rewrite it
    /// ([`Self::commit`]), so `Reset`'s close reads it as made (`panels.md` §6.7.7 item 9 (d),
    /// A·R520; `framework.md` §4.2.4's table). Item TEAR1.
    pub choice: i32,
    /// Type 7: the Menu 0x21's selected item — what the plate shows; a pick moves it, not 0xAB.
    pub selection: i32,
}

impl OpenDialog {
    /// The type-5 field 0x2C (`framework.md` §4.2.3): the editable one-line Text INSIDE the
    /// input well 0x1000047E — the dialog root carries the same id 0x2C (§4.2.2's type table),
    /// so a flat `GetElement(0x2C)` answers the root, which takes no key (item DELF1). `None`
    /// on every other family.
    pub fn text_field(&self) -> Option<usize> {
        let well = self.mgr.get_element(TEXT_WELL)?;
        self.mgr
            .find_in_subtree(well, TEXT_FIELD)
            .filter(|&f| f != well && f != self.root)
    }

    /// The answer a committing close writes into the dialog's data before `DialogDone`
    /// (`framework.md` §4.2.4's table): a ConfirmationMenuDialog's *OK* 0x22 commits the
    /// selection to 0xAB, *Cancel* 0x23 or `CancelDialog` writes −1. `Reset` writes nothing
    /// (`panels.md` §6.7.7 item 9 (d), A·R520 [K3]). Item TEAR1.
    pub fn commit(&mut self, result: DialogResult) {
        if self.request.dialog_type == TYPE_CONFIRM_MENU {
            self.choice = match result {
                DialogResult::Yes => self.selection,
                DialogResult::No => -1,
            };
        }
    }

    /// The dialog's own binding source: the message text on 0x3E and the two
    /// optional label overrides (§4.2.4). Everything else falls back to the
    /// DAT's authored `UICore_Text_entry`.
    pub fn bindings(&self) -> DialogBindings<'_> {
        DialogBindings(self)
    }

    /// Which button element the point is over, in display space — the ids
    /// §4.2.4 names for this family. `None` = the point misses every button.
    pub fn button_at(&self, x: i32, y: i32) -> Option<u32> {
        for id in [
            YES_BUTTON,
            NO_BUTTON,
            OK_BUTTON,
            DONE_BUTTON,
            TEXT_CANCEL_BUTTON,
            MENU_OK_BUTTON,
            MENU_CANCEL_BUTTON,
        ] {
            if let Some(i) = self.mgr.get_element(id) {
                if contains(self.mgr.abs_rect(i), x, y) {
                    return Some(id);
                }
            }
        }
        None
    }

    /// Is the point inside the dialog's own box (0x3D)? A click outside it
    /// is the one the modal law decides (§4.2.1/§4.2.3: the box itself
    /// carries `blocks_clicks` in the DAT and never falls through).
    pub fn box_contains(&self, x: i32, y: i32) -> bool {
        self.mgr
            .get_element(BOX)
            .is_some_and(|i| contains(self.mgr.abs_rect(i), x, y))
    }

    /// The dialog's box in display space (for tests and shots).
    pub fn box_rect(&self) -> Rect {
        self.mgr
            .get_element(BOX)
            .map(|i| self.mgr.abs_rect(i))
            .unwrap_or(Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            })
    }

    /// `Dialog::UpdatePopupSizeAndPosition` (§4.2.3): recalc the message
    /// text; when it overflows, grow the box by the overflow (the button row
    /// below it follows); then `CenterAt(root_w/2, root_h/2)` — the box
    /// always re-centres on screen. `text_height` measures the wrapped
    /// message for a given width; the caller owns the font.
    pub fn update_size_and_position(&mut self, text_height: &dyn Fn(&str, i32) -> i32) {
        let (Some(bx), Some(tx)) = (self.mgr.get_element(BOX), self.mgr.get_element(TEXT)) else {
            return;
        };
        let text_box = self.mgr.elements[tx].rect;
        let grown = text_height(&self.request.text, text_box.w);
        if grown > text_box.h {
            let overflow = grown - text_box.h;
            let r = self.mgr.elements[bx].rect;
            self.mgr.set_box(
                tx,
                Rect {
                    h: grown,
                    ..text_box
                },
            );
            for c in self.mgr.elements[bx].children.clone() {
                if self.mgr.elements[c].desc.element_id == TEXT {
                    continue;
                }
                let cr = self.mgr.elements[c].rect;
                if cr.y >= text_box.y + text_box.h {
                    self.mgr.set_box(
                        c,
                        Rect {
                            y: cr.y + overflow,
                            ..cr
                        },
                    );
                }
            }
            self.mgr.set_box(
                bx,
                Rect {
                    h: r.h + overflow,
                    ..r
                },
            );
        }
        let (dw, dh) = self.mgr.display();
        let r = self.mgr.elements[bx].rect;
        self.mgr.move_to(bx, (dw - r.w) / 2, (dh - r.h) / 2);
    }
}

fn contains(r: Rect, x: i32, y: i32) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h
}

/// [`OpenDialog`]'s read-through source (§4.2.4's label properties + the
/// 0xC5 text).
pub struct DialogBindings<'a>(&'a OpenDialog);

impl Bindings for DialogBindings<'_> {
    fn meter(&self, _: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, element_id: u32) -> Option<String> {
        let d = self.0;
        match element_id {
            TEXT => Some(d.request.text.clone()),
            YES_BUTTON => d.request.yes_label.clone(),
            NO_BUTTON => d.request.no_label.clone(),
            _ => None,
        }
    }
}

/// Building a dialog failed the way retail's `CreateDialog_` can.
#[derive(Debug)]
pub enum DialogError {
    /// Queue 0 is rejected (§4.2.2).
    QueueZero,
    /// `UICore_Dialog_type` outside 1–7.
    UnknownType(u32),
    /// The type's element id is not in the layout — retail's DynamicCast
    /// failure, which type 4 hits in both retail DAT sets (§4.2.2).
    Build(UiError),
}

/// `DialogFactory` (§4.2): the per-queue FIFO, the non-queued list, and the
/// context handles.
#[derive(Default)]
pub struct DialogFactory {
    next_context: u32,
    /// `s_hashCurInfos[queue]` — the one open dialog per queue.
    current: BTreeMap<u32, OpenDialog>,
    /// `s_hashDialogQueues[queue]` — the waiting requests, FIFO.
    /// Each waiting request with the context `make` returned for it: a queued request gets its
    /// context at `MakeDialog` and keeps it when `OpenNextDialog` builds it, so the panel that
    /// latched the context matches its close (`ui/panels.md` §6.19.1 (b) / (e), item CD2).
    queues: BTreeMap<u32, VecDeque<(u32, DialogRequest)>>,
    /// `s_listNonQueuedInfos` — queue 1's dialogs, which always open at once.
    non_queued: Vec<OpenDialog>,
    /// `UICore_Text_entry`'s name id, which a dialog's build writes its message and button
    /// labels through (item DD1). Set by the owner once the master properties are read.
    pub text_entry: Option<u32>,
    /// Item FT8: the one global-message table every dialog's tree joins at its build.
    pub global_table: Option<crate::globalmsg::SharedTable>,
}

impl DialogFactory {
    pub fn new() -> DialogFactory {
        DialogFactory::default()
    }

    /// A factory whose dialogs write their texts through `entry` (item DD1).
    pub fn with_text_entry(entry: Option<u32>) -> DialogFactory {
        DialogFactory {
            text_entry: entry,
            ..DialogFactory::default()
        }
    }

    /// `MakeDialog` (§4.2.2). Returns the context handle; the dialog is open
    /// immediately unless its queue is busy — then it waits, FIFO, unless
    /// `topmost` closes the current one and jumps the line (the closed
    /// dialog's request goes back at the head).
    pub fn make(
        &mut self,
        set: &LayoutSet,
        display: (i32, i32),
        request: DialogRequest,
    ) -> Result<u32, DialogError> {
        if request.queue == 0 {
            return Err(DialogError::QueueZero);
        }
        self.next_context += 1;
        let context = self.next_context;
        if request.queue == NON_QUEUED {
            let d = build(
                set,
                display,
                context,
                request,
                self.text_entry,
                self.global_table.as_ref(),
            )?;
            self.non_queued.push(d);
            return Ok(context);
        }
        let queue = request.queue;
        if let Some(open) = self.current.remove(&queue) {
            if request.topmost {
                self.queues
                    .entry(queue)
                    .or_default()
                    .push_front((open.context, open.request));
            } else {
                self.current.insert(queue, open);
                self.queues
                    .entry(queue)
                    .or_default()
                    .push_back((context, request));
                return Ok(context);
            }
        }
        let d = build(
            set,
            display,
            context,
            request,
            self.text_entry,
            self.global_table.as_ref(),
        )?;
        self.current.insert(queue, d);
        Ok(context)
    }

    /// `Dialog::SetData`'s duration arm re-rendering `0xC5` (`framework.md` §4.2.1, `0xC6`):
    /// the open dialog `context`'s message text replaced. Answers whether it was open.
    pub fn set_text(&mut self, context: u32, text: &str) -> bool {
        let entry = self.text_entry;
        let Some(d) = self.open_mut().find(|d| d.context == context) else {
            return false;
        };
        d.request.text = text.to_string();
        if let (Some(entry), Some(i)) = (entry, d.mgr.get_element(TEXT)) {
            d.mgr.set_text(i, entry, text);
        }
        true
    }

    /// `IsDialogOpen(0)` — anything open at all.
    pub fn any_open(&self) -> bool {
        !self.current.is_empty() || !self.non_queued.is_empty()
    }

    /// The open dialogs, in draw order (the queued ones, then the non-queued,
    /// which opened over them).
    pub fn open(&self) -> impl Iterator<Item = &OpenDialog> {
        self.current.values().chain(self.non_queued.iter())
    }

    pub fn open_mut(&mut self) -> impl Iterator<Item = &mut OpenDialog> {
        self.current.values_mut().chain(self.non_queued.iter_mut())
    }

    /// The topmost open dialog — the one the mouse is offered first
    /// (`BringToFront` puts each new dialog root over the last).
    pub fn topmost(&self) -> Option<&OpenDialog> {
        self.non_queued
            .last()
            .or_else(|| self.current.values().next_back())
    }

    /// Is any open dialog modal (`UICore_Dialog_modal` → `blocks_clicks` on
    /// its full-screen root, §4.2.1)?
    pub fn modal_open(&self) -> bool {
        self.open().any(|d| d.request.modal)
    }

    /// The number of requests waiting behind the open dialogs
    /// (`UpdatePendingDialogDisplay_`'s count — §4.2.5: retail has nowhere to
    /// draw it, but the queue itself is real).
    pub fn pending(&self) -> usize {
        self.queues.values().map(|q| q.len()).sum()
    }

    /// Is `context` a request still WAITING in its queue (queued with no widget, `framework.md`
    /// §4.2.2, A·R517 `[M]`) — neither a current dialog nor a non-queued one?
    pub fn is_waiting(&self, context: u32) -> bool {
        self.queues.values().flatten().any(|(c, _)| *c == context)
    }

    /// `DialogFactory::Reset` (`framework.md` §4.2's row / §4.2.2, A·R517 `[R]` `[U]`), the first
    /// act of every `~UIMainFramework`: every non-queued dialog, every queue's current dialog and
    /// every waiting entry goes, then the tables are freed — no queue survives a screen swap. The
    /// `DialogDone` notices are the caller's (in-world: `acre::play::hud::reset_dialogs`, item
    /// ALLEG3, over [`Self::reset_order`]): this drops the entries only. The context counter
    /// is kept, so a latch that outlived its dialog can never match a later one.
    pub fn reset(&mut self) {
        self.current.clear();
        self.queues.clear();
        self.non_queued.clear();
    }

    /// The open contexts in `Reset`'s `DialogDone` order (`framework.md` §4.2.2, A·R519 `[T3]`):
    /// every non-queued dialog, then every queue's current dialog. The waiting entries come
    /// last in retail and are not listed: the owner's `Reset` drops them (item ALLEG3).
    pub fn reset_order(&self) -> Vec<u32> {
        self.non_queued
            .iter()
            .chain(self.current.values())
            .map(|d| d.context)
            .collect()
    }

    /// `CloseDialog(context)` with no notice between its halves: [`Self::close_slot`] then
    /// [`Self::open_next`]. Returns the closed dialog's request and result. A caller that plays
    /// the `RecvNotice_CloseDialog` half runs it BETWEEN the two (`framework.md` §4.2.2, A·R515 —
    /// the shared body is `acre::play::hud::close_dialog`, item POP8).
    pub fn close(
        &mut self,
        set: &LayoutSet,
        display: (i32, i32),
        context: u32,
        result: DialogResult,
    ) -> Option<(DialogRequest, DialogResult)> {
        let closed = self.close_slot(context, result)?;
        self.open_next(set, display, &closed);
        Some((closed.request, closed.result))
    }

    /// `CloseDialog`'s first half (`framework.md` §4.2.2, A·R515 `[C]`): for a queue's current
    /// dialog the entry is unlinked from `s_hashCurInfos` BEFORE `DialogDone`'s notice runs, so
    /// while the notice runs the queue has NO current dialog and a `MakeDialog` on it builds at
    /// once (`[M]`). The widget goes with the entry. A non-queued dialog leaves its list; a
    /// request still waiting is dequeued — neither owes an `OpenNextDialog`.
    pub fn close_slot(&mut self, context: u32, result: DialogResult) -> Option<Closed> {
        if let Some(i) = self.non_queued.iter().position(|d| d.context == context) {
            let d = self.non_queued.remove(i);
            return Some(Closed {
                request: d.request,
                result,
                queue: None,
            });
        }
        // A request still WAITING in its queue (`framework.md` §4.2.2, A·R517 / A·R518): retail's
        // `CloseDialog` runs `DialogDone` on a deep LOCAL copy of the queue — the REAL queue keeps
        // the entry — and the notice it sends carries data `0x5FC`, which every reachable reader
        // faults on (`panels.md` §6.19.1 (g), `frontend.md` §5.2.0b (5)). The owner's close body
        // (`acre::play::hud::close_dialog`) runs no notice for this arm.
        // [DERIVED — the entry is taken OUT of the real queue here, where retail keeps it: the declared continuation at retail's fault (2026-10-08), so no later `OpenNextDialog` builds a zombie whose answer reaches nobody; items CD2 / POP10 / POP11]
        for q in self.queues.values_mut() {
            if let Some(i) = q.iter().position(|(c, _)| *c == context) {
                let (_, req) = q.remove(i).expect("position is in range");
                self.queues.retain(|_, q| !q.is_empty());
                return Some(Closed {
                    request: req,
                    result,
                    queue: None,
                });
            }
        }
        let queue = *self
            .current
            .iter()
            .find(|(_, d)| d.context == context)
            .map(|(q, _)| q)?;
        let d = self.current.remove(&queue)?;
        Some(Closed {
            request: d.request,
            result,
            queue: Some(queue),
        })
    }

    /// `CloseDialog`'s last call, `OpenNextDialog(queue)` (`framework.md` §4.2.2, A·R515 `[O]`
    /// `[K]`): the waiting head is POPPED first (an emptied queue erased), then handed to
    /// `CreateDialog_`, which builds nothing into an occupied slot — a dialog the close notice
    /// made on the same queue already holds it, and the popped request is DISCARDED: no
    /// widget, no open notice, no close notice, ever. Answers the context it built.
    pub fn open_next(
        &mut self,
        set: &LayoutSet,
        display: (i32, i32),
        closed: &Closed,
    ) -> Option<u32> {
        let queue = closed.queue?;
        let (ctx, req) = self.queues.get_mut(&queue).and_then(|q| q.pop_front())?;
        if self.queues.get(&queue).is_some_and(|q| q.is_empty()) {
            self.queues.remove(&queue);
        }
        if self.current.contains_key(&queue) {
            return None;
        }
        let open = build(
            set,
            display,
            ctx,
            req,
            self.text_entry,
            self.global_table.as_ref(),
        )
        .ok()?;
        self.current.insert(queue, open);
        Some(ctx)
    }
}

/// What `CloseDialog`'s first half unlinked ([`DialogFactory::close_slot`]): the request and
/// result the close notice reads, and the queue whose `OpenNextDialog` is owed (none for a
/// non-queued dialog or a request that never left the waiting list).
#[derive(Debug, Clone)]
pub struct Closed {
    pub request: DialogRequest,
    pub result: DialogResult,
    queue: Option<u32>,
}

/// `CreateDialog_`'s widget half (§4.2.2/§4.2.3): the root element for the
/// type out of layout 0x2100003C, mapped to the display.
fn build(
    set: &LayoutSet,
    display: (i32, i32),
    context: u32,
    request: DialogRequest,
    entry: Option<u32>,
    table: Option<&crate::globalmsg::SharedTable>,
) -> Result<OpenDialog, DialogError> {
    let element = element_for_type(request.dialog_type)
        .ok_or(DialogError::UnknownType(request.dialog_type))?;
    let mut mgr = UiManager::new();
    // Item FT8: ONE table (`framework.md` §4.1) — the dialog's machines, bars and focused
    // Text register where every other tree's do.
    if let Some(t) = table {
        mgr.share_global_table(t);
    }
    mgr.register_engine_widgets();
    crate::panels::register_game_widgets(&mut mgr);
    mgr.set_display(display.0, display.1);
    let root = mgr
        .create_root_by_did(set, DIALOG_LAYOUT, element)
        .map_err(DialogError::Build)?;
    // `SetText` of the message and the two labels as the dialog is made (§4.2; item DD1).
    if let Some(entry) = entry {
        let texts = [
            (TEXT, Some(request.text.clone())),
            (YES_BUTTON, request.yes_label.clone()),
            (NO_BUTTON, request.no_label.clone()),
        ];
        for (id, t) in texts {
            if let (Some(t), Some(i)) = (t, mgr.get_element(id)) {
                mgr.set_text(i, entry, &t);
            }
        }
    }
    Ok(OpenDialog {
        context,
        request,
        mgr,
        root,
        typed: String::new(),
        choice: 0,
        selection: 0,
    })
}

/// The §4.2.1 modal law, applied once the caller has resolved
/// `UICore_Element_blocks_clicks` by spelling: the full-screen root swallows
/// every click not on the dialog. A non-modal dialog's root is left alone.
pub fn apply_modal(d: &mut OpenDialog, blocks_clicks: u32) {
    if !d.request.modal {
        return;
    }
    let root = d.root;
    // An input attribute: it paints nothing.
    d.mgr
        .set_prop_quiet(root, blocks_clicks, PropValue::Bool(true));
}
