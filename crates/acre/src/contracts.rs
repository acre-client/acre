//! The player's contracts — `ui/contracts.md` §4 (the store, `CPlayerSystem`'s contract
//! tracker table) and §5.3–§5.7 (every text the Contracts tab draws from it), A·R344,
//! item JN2. Pure: the tab over it is [`crate::play::contracts`].
//!
//! Every record carries its **receipt stamp** (`time_of_server_update`, §3.1) — the
//! `Timer::cur_time` of the frame that received it — and every countdown is drawn from
//! it: the wire's two times are seconds LEFT at the moment of sending.

use ac_dat::contract::{Contract, ContractTable};
use ac_proto::contracts::{ContractEvent, ContractTracker};
use std::collections::BTreeMap;

/// One held contract: the wire record and its receipt stamp.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Held {
    pub tracker: ContractTracker,
    /// `time_of_server_update` — `Timer::cur_time` at receipt.
    pub stamp: f64,
}

/// `m_contractTrackerTable` (`CPlayerSystem +0x2EC`).
///
/// Held in contract-id order. Retail walks its hash table's own order into the tab's
/// vector and then sorts (§5.1); the order among rows the sort calls equal is UNKNOWN
/// (§10 item 1) — ours is ascending id ([`sort`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContractStore {
    pub held: BTreeMap<u32, Held>,
}

/// What one message did — for the log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Replaced(usize),
    Added,
    Updated,
    Removed,
}

impl ContractStore {
    /// §4.1 / §4.2 — apply one decoded message received at `now`.
    pub fn apply(&mut self, event: &ContractEvent, now: f64) -> Change {
        match event {
            // `UpdateContractTrackerTable`: empty, then add every record stamped `now`.
            ContractEvent::Table { entries, .. } => {
                self.held.clear();
                for (key, t) in entries {
                    self.held.insert(
                        *key,
                        Held {
                            tracker: *t,
                            stamp: now,
                        },
                    );
                }
                Change::Replaced(self.held.len())
            }
            // `UpdateContractTracker`'s four rows: held + delete → removed; held → the
            // stage and both times overwritten (version not copied), re-stamped; unheld →
            // ADDED whatever the delete flag says (the server's offer).
            ContractEvent::Tracker {
                tracker, delete, ..
            } => {
                let id = tracker.contract_id;
                match self.held.get_mut(&id) {
                    Some(_) if *delete != 0 => {
                        self.held.remove(&id);
                        Change::Removed
                    }
                    Some(h) => {
                        h.tracker.stage = tracker.stage;
                        h.tracker.time_when_done = tracker.time_when_done;
                        h.tracker.time_when_repeats = tracker.time_when_repeats;
                        h.stamp = now;
                        Change::Updated
                    }
                    None => {
                        self.held.insert(
                            id,
                            Held {
                                tracker: *tracker,
                                stamp: now,
                            },
                        );
                        Change::Added
                    }
                }
            }
        }
    }
}

fn text(b: &[u8]) -> String {
    ac_types::cp1252::decode(b).into_owned()
}

/// §5.2 — the row name: the DAT name, widened, whole.
pub fn name(c: &Contract) -> String {
    text(&c.name)
}

/// The 8-bit `sprintf(format, n)` of §5.3's progress arm. Every `description_progress`
/// with a conversion has exactly one, `%d` ([D3]); `%%` is the literal.
fn sprintf_d(format: &[u8], n: i64) -> String {
    let mut out = Vec::with_capacity(format.len() + 8);
    let mut i = 0;
    while i < format.len() {
        if format[i] == b'%' && i + 1 < format.len() {
            match format[i + 1] {
                b'd' => {
                    out.extend(n.to_string().bytes());
                    i += 2;
                    continue;
                }
                b'%' => {
                    out.push(b'%');
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        out.push(format[i]);
        i += 1;
    }
    text(&out)
}

/// §5.3 `FillProgressString` — the row status and the detail pane's `Status`.
pub fn status_text(h: &Held, c: &Contract, now: f64) -> String {
    let t = &h.tracker;
    match t.stage {
        0 => String::new(),
        1 => "Available".into(),
        2 => "In Progress".into(),
        3 if t.time_when_repeats > 0.0 => {
            let r = t.time_when_repeats - (now - h.stamp);
            if r > 0.0 {
                format!(
                    "Done ({} to Repeat)",
                    crate::journal::delta_time_to_string(r.trunc() as i64)
                )
            } else {
                "Available".into()
            }
        }
        3 => {
            if c.questflag_repeat_time.is_empty() {
                "Done".into()
            } else {
                "Available".into()
            }
        }
        s => {
            if c.description_progress.is_empty() {
                "In Progress".into()
            } else {
                sprintf_d(&c.description_progress, i64::from(s) - 4)
            }
        }
    }
}

/// §5.6 — a location Text for objcell `cell`: `None` = do not write (the Text keeps its
/// value); `Indoors` when `gid_to_lcoord` fails; else `%.1f%s, %.1f%s` (|y| N/S, |x| E/W).
pub fn location_text(cell: u32) -> Option<String> {
    if cell == 0 {
        return None;
    }
    Some(match ac_types::position::gid_to_lcoord(cell) {
        None => "Indoors".into(),
        Some((lx, ly)) => crate::journal::location_text(
            true,
            (f64::from(lx) - 1024.0) * 0.1 + 0.5,
            (f64::from(ly) - 1024.0) * 0.1 + 0.5,
        ),
    })
}

/// §5.7 — the `Timed:` text.
pub fn timer_text(h: &Held, c: &Contract, now: f64) -> String {
    if c.questflag_timer.is_empty() {
        return "None".into();
    }
    let t = h.tracker.time_when_done - (now - h.stamp);
    if t > 0.0 {
        crate::journal::delta_time_to_string(t.trunc() as i64)
    } else {
        "Finished".into()
    }
}

/// §5.5 step 3 — the contact: the END NPC when it has a name AND (stage 2 or ≥ 4, or the
/// start NPC has none); else the START NPC. `(name, location cell)`.
pub fn contact(h: &Held, c: &Contract) -> (String, u32) {
    let s = h.tracker.stage;
    if !c.name_npc_end.is_empty() && (s == 2 || s >= 4 || c.name_npc_start.is_empty()) {
        (text(&c.name_npc_end), c.location_npc_end.objcell_id)
    } else {
        (text(&c.name_npc_start), c.location_npc_start.objcell_id)
    }
}

/// `ContractInfo` — one row of the tab's vector (§5): name, status, the tracker copy.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub name: String,
    pub status: String,
    pub held: Held,
}

/// §5.1 `RebuildContractList`: one row per held contract in the DAT.
/// [DERIVED — a contract id the DAT does not hold is SKIPPED: retail's lookup is not
/// null-checked and faults (§5.1, §9); a client cannot reproduce a fault.]
pub fn rows(store: &ContractStore, table: &ContractTable, now: f64) -> Vec<Row> {
    store
        .held
        .values()
        .filter_map(|h| {
            let c = table.get(h.tracker.contract_id)?;
            Some(Row {
                name: name(c),
                status: status_text(h, c, now),
                held: *h,
            })
        })
        .collect()
}

/// `m_sortCriterion` (§5): 0 name, 1 status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortBy {
    #[default]
    Name,
    Status,
}

/// §5.4 — the four comparators, as a sort over the vector.
/// [DERIVED — rows the comparator calls equal keep ascending contract-id order (a stable
/// sort over the id-ordered store); retail's introsort tie order is UNKNOWN (§10 item 1).]
pub fn sort(rows: &mut [Row], by: SortBy, reverse: bool, now: f64) {
    use std::cmp::Ordering;
    let by_name = |a: &Row, b: &Row| {
        let o = a.name.to_lowercase().cmp(&b.name.to_lowercase());
        if reverse {
            o.reverse()
        } else {
            o
        }
    };
    match by {
        SortBy::Name => rows.sort_by(by_name),
        SortBy::Status => rows.sort_by(|a, b| {
            let (ta, tb) = (&a.held.tracker, &b.held.tracker);
            let o = if ta.stage == 3 && tb.stage == 3 && a.held.stamp != 0.0 && b.held.stamp != 0.0
            {
                let ra = ta.time_when_repeats - (now - a.held.stamp);
                let rb = tb.time_when_repeats - (now - b.held.stamp);
                ra.partial_cmp(&rb).unwrap_or(Ordering::Equal)
            } else {
                match a.status.to_lowercase().cmp(&b.status.to_lowercase()) {
                    Ordering::Equal => return by_name(a, b),
                    o => o,
                }
            };
            if reverse {
                o.reverse()
            } else {
                o
            }
        }),
    }
}
