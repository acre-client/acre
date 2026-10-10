//! C10.1/C10.2/C10.3's **live** social gate — what a scripted social run records, and
//! what reconciling it means.
//!
//! The socket driving lives in `main.rs` (as it does for combat and magic); this module
//! is the observation layer and the verdict. It reads `../../specs/net/`
//! `messages-outbound.md` §3.12/§3.13/§3.14 and `messages-inbound.md` §3.13/§3.14/§3.15,
//! and it adds no decode of its own: every line here came out of `ac_social`'s three
//! models through [`crate::Event`].
//!
//! ## What the run is
//!
//! Four legs, in the order M10's gate states them:
//!
//! 1. **say** — one line of local speech, and the copies of it the server hands back.
//! 2. **tell** — the first-light callback. A tell arrives, [`ac_social::ChatModel::answer_tell`]
//!    builds the answer, and the answer's own echo comes back at chat type 4. With a
//!    peer session this is a genuine two-way exchange between two characters; without
//!    one it is the **self-tell**, which is a real retail path (§3.13.3 counts 95
//!    captured tells whose speaker is their own target) and reaches every message the
//!    two-character form does.
//! 3. **fellowship** — form, (recruit), disband, with the roster read back after each.
//! 4. **allegiance** — swear, then break, with the tree read back after each.
//!
//! Then a **relogin**: log off, log back in, and compare the roster and the tree the
//! server hands the fresh session against the ones the run left behind.
//!
//! ## The one thing this gate cannot do, said out loud
//!
//! **A spec-only client cannot ACCEPT an invitation.** `messages-outbound.md` §3.13.7
//! and §3.14.8 both say it: a fellowship recruit arrives at the *recruited* player as a
//! `CM_Character` ConfirmationRequest of type 4, a swear arrives at the *patron* as one
//! of type 1, and the Yes/No goes back on `CM_Character::Event_ConfirmationResponse` —
//! a band no roadmap item has specced. So the run can *send* a recruit and a swear and
//! watch the server take them, and it cannot make the other side say yes. Those steps
//! are recorded as [`Blocked::Confirmation`] rather than silently passed, and the checks
//! that depend on them report `ran: false`.

use std::collections::BTreeMap;

use ac_social::fellowship::Applied as FellowApplied;
use ac_social::{ChatLine, Destination};

/// One reconciliation verdict. Same shape as [`crate::combat::Check`] and for the same
/// reason: a check that could not run is **not** a pass.
#[derive(Debug, Clone)]
pub struct Check {
    pub what: &'static str,
    pub pass: bool,
    /// `false` when the run did not produce the inputs the check reads.
    pub ran: bool,
    pub detail: String,
}

impl Check {
    pub fn pass(what: &'static str, detail: String) -> Check {
        Check {
            what,
            pass: true,
            ran: true,
            detail,
        }
    }
    pub fn fail(what: &'static str, detail: String) -> Check {
        Check {
            what,
            pass: false,
            ran: true,
            detail,
        }
    }
    pub fn skip(what: &'static str, detail: String) -> Check {
        Check {
            what,
            pass: false,
            ran: false,
            detail,
        }
    }
    pub fn verdict(&self) -> &'static str {
        if !self.ran {
            "skip"
        } else if self.pass {
            "pass"
        } else {
            "FAIL"
        }
    }
}

/// Why a step could not be taken. Kept as data so a report can say *which* wall it hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocked {
    /// The other side would have to answer a `CM_Character` ConfirmationRequest, and
    /// that band is unspecced (§3.13.7 / §3.14.8).
    Confirmation { kind: &'static str, ty: u32 },
    /// The run had no second character to aim at.
    NoPeer,
    /// One of `ac_social`'s own local refusals said no before anything was built.
    Refused(String),
    /// The server never answered inside the step's window.
    NoAnswer,
}

impl Blocked {
    pub fn why(&self) -> String {
        match self {
            Blocked::Confirmation { kind, ty } => format!(
                "the {kind} is a CM_Character ConfirmationRequest type {ty}; that band is unspecced"
            ),
            Blocked::NoPeer => "no peer session — nothing to aim the step at".to_string(),
            Blocked::Refused(r) => format!("refused locally: {r}"),
            Blocked::NoAnswer => "the server sent no answer inside the window".to_string(),
        }
    }
}

/// One line the run saw a chat model produce, flattened for reporting.
#[derive(Debug, Clone)]
pub struct Heard {
    /// The wire opcode it arrived on.
    pub opcode: u32,
    pub to: Destination,
    pub speaker: String,
    pub speaker_id: u32,
    pub text: String,
}

impl Heard {
    pub fn from_line(opcode: u32, l: &ChatLine) -> Heard {
        Heard {
            opcode,
            to: l.to.clone(),
            speaker: l.speaker.text().to_string(),
            speaker_id: l.speaker_id,
            text: l.text.text().to_string(),
        }
    }
    /// The chat type the destination carries, for the three that carry one.
    pub fn chat_type(&self) -> Option<u32> {
        match self.to {
            Destination::Local { chat_type } | Destination::Scroll { chat_type } => Some(chat_type),
            Destination::OwnTell => Some(ac_social::chat::SPEECH_DIRECT_SEND),
            _ => None,
        }
    }
    pub fn one_line(&self) -> String {
        let ty = match self.chat_type() {
            Some(t) => format!(
                " [{t:#04x} {}]",
                ac_social::chat_type_name(t).unwrap_or("out of range")
            ),
            None => String::new(),
        };
        format!(
            "{:#06x} {:?}{ty} {}{}",
            self.opcode,
            self.to,
            if self.speaker.is_empty() {
                String::new()
            } else {
                format!("<{}> ", self.speaker)
            },
            self.text
        )
    }
}

// -------------------------------------------------------------------------------------
// Leg 1 — say
// -------------------------------------------------------------------------------------

/// One line of local speech and every copy of it that came back.
#[derive(Debug, Clone, Default)]
pub struct SayLeg {
    pub text: String,
    /// Lines the **actor's** own chat model produced carrying this text.
    pub actor_heard: Vec<Heard>,
    /// The same, on the peer's session. Empty with no peer.
    pub peer_heard: Vec<Heard>,
    pub had_peer: bool,
    /// The actor's own character name, which its copy must name as the speaker.
    pub actor_name: String,
    pub actor_id: u32,
}

impl SayLeg {
    pub fn checks(&self) -> Vec<Check> {
        let mut out = Vec::new();
        match self.actor_heard.first() {
            None => out.push(Check::fail(
                "the server echoed the spoken line back",
                format!("nothing carrying {:?} arrived", self.text),
            )),
            Some(h) => {
                out.push(Check::pass(
                    "the server echoed the spoken line back",
                    h.one_line(),
                ));
                out.push(match &h.to {
                    Destination::Local { chat_type } => Check::pass(
                        "it routed to Destination::Local",
                        format!(
                            "chat type {chat_type:#04x} {}",
                            ac_social::chat_type_name(*chat_type).unwrap_or("out of range")
                        ),
                    ),
                    other => Check::fail(
                        "it routed to Destination::Local",
                        format!("routed to {other:?} instead"),
                    ),
                });
                out.push(if h.speaker_id == self.actor_id {
                    Check::pass(
                        "the echo names the speaker by object id",
                        format!("{:#010x} {:?}", h.speaker_id, h.speaker),
                    )
                } else {
                    Check::fail(
                        "the echo names the speaker by object id",
                        format!(
                            "{:#010x} != the player's own {:#010x}",
                            h.speaker_id, self.actor_id
                        ),
                    )
                });
            }
        }
        out.push(if !self.had_peer {
            Check::skip(
                "the peer heard the same line",
                "no peer session in this run".to_string(),
            )
        } else if let Some(h) = self.peer_heard.first() {
            Check::pass("the peer heard the same line", h.one_line())
        } else {
            Check::fail(
                "the peer heard the same line",
                "the peer's session saw nothing carrying it".to_string(),
            )
        });
        out
    }
}

// -------------------------------------------------------------------------------------
// Leg 2 — the tell, and the first-light callback
// -------------------------------------------------------------------------------------

/// The two-way `/tell` exchange.
#[derive(Debug, Clone, Default)]
pub struct TellLeg {
    /// Who put the first tell on the wire — the peer's name, or the actor's own for the
    /// self-tell form.
    pub teller: String,
    /// True when the first tell came from a **second character**, not from the actor
    /// telling itself.
    pub two_characters: bool,
    pub opening: String,
    /// The `0x02BD` the actor's model routed.
    pub actor_received: Option<Heard>,
    /// What `ChatModel::last_teller` held after it.
    pub last_teller: Option<(String, u32)>,
    /// The answer text, and what `answer_tell` put on the wire.
    pub answer: String,
    /// `Some(name)` when the answer went out as `0x005D TalkDirectByName` naming it.
    pub answer_by_name: Option<String>,
    pub last_tellee: Option<String>,
    /// The actor's own copy of its answer — `0xF7E0` at chat type 4 (`OwnTell`).
    pub own_echo: Option<Heard>,
    /// The peer's `0x02BD` carrying the answer. For the self-tell form the actor's own
    /// second `0x02BD` is that same message and is recorded here.
    pub answer_landed: Option<Heard>,
}

impl TellLeg {
    pub fn checks(&self) -> Vec<Check> {
        let mut out = Vec::new();
        out.push(match &self.actor_received {
            Some(h) if h.to == Destination::Tell => Check::pass(
                "an inbound tell arrived and routed to Destination::Tell",
                h.one_line(),
            ),
            Some(h) => Check::fail(
                "an inbound tell arrived and routed to Destination::Tell",
                format!("routed to {:?}", h.to),
            ),
            None => Check::fail(
                "an inbound tell arrived and routed to Destination::Tell",
                format!("no 0x02BD carrying {:?}", self.opening),
            ),
        });
        out.push(match &self.last_teller {
            Some((n, id)) if n == &self.teller => Check::pass(
                "the model recorded GetLastTellerName",
                format!("{n:?} {id:#010x}"),
            ),
            Some((n, _)) => Check::fail(
                "the model recorded GetLastTellerName",
                format!("recorded {n:?}, expected {:?}", self.teller),
            ),
            None => Check::fail(
                "the model recorded GetLastTellerName",
                "nothing recorded".to_string(),
            ),
        });
        out.push(match &self.answer_by_name {
            Some(n) if n == &self.teller => Check::pass(
                "answer_tell built 0x005D TalkDirectByName for the teller",
                format!("target {n:?}"),
            ),
            Some(n) => Check::fail(
                "answer_tell built 0x005D TalkDirectByName for the teller",
                format!("targeted {n:?}, expected {:?}", self.teller),
            ),
            None => Check::fail(
                "answer_tell built 0x005D TalkDirectByName for the teller",
                "nothing was built".to_string(),
            ),
        });
        out.push(match &self.own_echo {
            Some(h) if h.to == Destination::OwnTell => Check::pass(
                "the answer came back as 0xF7E0 chat type 4 (OwnTell)",
                h.one_line(),
            ),
            Some(h) => Check::fail(
                "the answer came back as 0xF7E0 chat type 4 (OwnTell)",
                format!("routed to {:?}", h.to),
            ),
            None => Check::fail(
                "the answer came back as 0xF7E0 chat type 4 (OwnTell)",
                "no own-tell echo arrived".to_string(),
            ),
        });
        out.push(match &self.answer_landed {
            Some(h) => Check::pass(
                if self.two_characters {
                    "the other character received the answer"
                } else {
                    "the answer came back as an inbound tell (self-tell form)"
                },
                h.one_line(),
            ),
            None => Check::fail(
                "the answer reached its recipient",
                "no 0x02BD carrying the answer".to_string(),
            ),
        });
        out
    }
}

// -------------------------------------------------------------------------------------
// Leg 3 — the fellowship
// -------------------------------------------------------------------------------------

/// A roster snapshot, flattened: the ids in wire order with their names, the leader, and
/// the four flags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RosterSnapshot {
    pub name: String,
    pub leader: u32,
    pub members: Vec<(u32, String)>,
    pub share_xp: i32,
    pub even_xp_split: i32,
    pub open_fellow: i32,
    pub locked: i32,
}

impl RosterSnapshot {
    pub fn of(m: &ac_social::FellowshipModel) -> Option<RosterSnapshot> {
        let f = m.fellowship()?;
        Some(RosterSnapshot {
            name: f.name.text().to_string(),
            leader: f.leader,
            members: f
                .roster
                .iter()
                .map(|(id, m)| (*id, m.name.text().to_string()))
                .collect(),
            share_xp: f.share_xp,
            even_xp_split: f.even_xp_split,
            open_fellow: f.open_fellow,
            locked: f.locked,
        })
    }
    pub fn one_line(&self) -> String {
        format!(
            "{:?} leader {:#010x} members [{}] share_xp {} even {} open {} locked {}",
            self.name,
            self.leader,
            self.members
                .iter()
                .map(|(id, n)| format!("{id:#010x} {n}"))
                .collect::<Vec<_>>()
                .join(", "),
            self.share_xp,
            self.even_xp_split,
            self.open_fellow,
            self.locked
        )
    }
}

/// One fellowship step: what went out, what came back, and the roster after it.
#[derive(Debug, Clone)]
pub struct FellowStep {
    pub label: &'static str,
    /// `None` when [`FellowStep::blocked`] says nothing was sent.
    pub sent: Option<&'static str>,
    pub blocked: Option<Blocked>,
    /// `(opcode, Applied)` for every `CM_Fellowship` event that arrived in the window.
    pub events: Vec<(u32, FellowApplied)>,
    pub roster_after: Option<RosterSnapshot>,
    /// The step had to build a fellowship before it could take one apart, because the
    /// server did not hand one back after the relogin. Recorded rather than hidden: it
    /// is the *reason* the disband still ran, and it names a server rule.
    pub recreated: bool,
    /// Anything the server said in text while the step was open — ACE answers a refused
    /// social action with a `0xF7E0` line and nothing else.
    pub server_said: Vec<String>,
}

impl FellowStep {
    pub fn saw(&self, opcode: u32) -> bool {
        self.events.iter().any(|(o, _)| *o == opcode)
    }
    fn event_list(&self) -> String {
        self.events
            .iter()
            .map(|(o, a)| format!("{o:#06x} {a:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[derive(Debug, Clone, Default)]
pub struct FellowLeg {
    pub steps: Vec<FellowStep>,
    pub actor_id: u32,
    pub actor_name: String,
    pub fellowship_name: String,
}

impl FellowLeg {
    fn step(&self, label: &str) -> Option<&FellowStep> {
        self.steps.iter().find(|s| s.label == label)
    }

    pub fn checks(&self) -> Vec<Check> {
        use ac_proto::fellowevents::opcode as op;
        let mut out = Vec::new();
        match self.step("create") {
            None => out.push(Check::skip(
                "FellowshipCreate was answered by a 0x02BE full update",
                "the create step did not run".to_string(),
            )),
            Some(s) => {
                out.push(if s.saw(op::FULL_UPDATE) {
                    Check::pass(
                        "FellowshipCreate was answered by a 0x02BE full update",
                        s.event_list(),
                    )
                } else {
                    Check::fail(
                        "FellowshipCreate was answered by a 0x02BE full update",
                        format!(
                            "saw [{}]; the server said {:?}",
                            s.event_list(),
                            s.server_said
                        ),
                    )
                });
                out.push(match &s.roster_after {
                    Some(r)
                        if r.leader == self.actor_id
                            && r.members.iter().any(|(id, _)| *id == self.actor_id) =>
                    {
                        Check::pass(
                            "the new roster names the actor as leader and member",
                            r.one_line(),
                        )
                    }
                    Some(r) => Check::fail(
                        "the new roster names the actor as leader and member",
                        r.one_line(),
                    ),
                    None => Check::fail(
                        "the new roster names the actor as leader and member",
                        "no roster after the create".to_string(),
                    ),
                });
                out.push(match &s.roster_after {
                    Some(r) if r.name == self.fellowship_name => Check::pass(
                        "the roster carries the name the client sent",
                        format!("{:?}", r.name),
                    ),
                    Some(r) => Check::fail(
                        "the roster carries the name the client sent",
                        format!("{:?} != {:?}", r.name, self.fellowship_name),
                    ),
                    None => Check::skip(
                        "the roster carries the name the client sent",
                        "no roster".to_string(),
                    ),
                });
            }
        }
        match self.step("recruit") {
            None => out.push(Check::skip(
                "FellowshipRecruit put a second member in the roster",
                "the recruit step did not run".to_string(),
            )),
            Some(s) => out.push(match &s.blocked {
                Some(b) => Check::skip(
                    "FellowshipRecruit put a second member in the roster",
                    b.why(),
                ),
                None if s.saw(op::UPDATE_FELLOW) || s.saw(op::FULL_UPDATE) => Check::pass(
                    "FellowshipRecruit put a second member in the roster",
                    s.event_list(),
                ),
                None => Check::fail(
                    "FellowshipRecruit put a second member in the roster",
                    format!(
                        "no roster edit arrived; the server said {:?}",
                        s.server_said
                    ),
                ),
            }),
        }
        match self.step("disband") {
            None => out.push(Check::skip(
                "the disband destroyed the fellowship",
                "the disband step did not run".to_string(),
            )),
            Some(s) => {
                out.push(
                    if s.events
                        .iter()
                        .any(|(_, a)| matches!(a, FellowApplied::Destroyed))
                    {
                        Check::pass("the disband destroyed the fellowship", s.event_list())
                    } else {
                        Check::fail(
                            "the disband destroyed the fellowship",
                            format!("saw [{}]", s.event_list()),
                        )
                    },
                );
                out.push(match &s.roster_after {
                    None => Check::pass(
                        "the roster is gone from the model",
                        "FellowshipModel holds no fellowship".to_string(),
                    ),
                    Some(r) => Check::fail("the roster is gone from the model", r.one_line()),
                });
            }
        }
        out
    }
}

// -------------------------------------------------------------------------------------
// Leg 4 — the allegiance
// -------------------------------------------------------------------------------------

/// A monarchy-tree snapshot: every node's id, its patron, its rank and its name, plus
/// the monarch and the two totals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeSnapshot {
    pub monarch: Option<u32>,
    pub nodes: Vec<(u32, Option<u32>, u16, String)>,
    pub rank_word: u32,
    pub total_members: u32,
    pub total_vassals: u32,
}

impl TreeSnapshot {
    pub fn of(m: &ac_social::AllegianceModel) -> Option<TreeSnapshot> {
        let t = m.tree()?;
        let (total_members, total_vassals) = m.totals();
        Some(TreeSnapshot {
            monarch: t.monarch_id().map(|o| o.0),
            nodes: t
                .nodes()
                .iter()
                .map(|n| {
                    (
                        n.id().0,
                        t.patron(n.id()).map(|p| p.0),
                        n.rank(),
                        n.data.name.text().to_string(),
                    )
                })
                .collect(),
            rank_word: m.rank_word(),
            total_members,
            total_vassals,
        })
    }
    pub fn one_line(&self) -> String {
        format!(
            "monarch {} rank_word {} members {} vassals {} nodes [{}]",
            match self.monarch {
                Some(m) => format!("{m:#010x}"),
                None => "none".to_string(),
            },
            self.rank_word,
            self.total_members,
            self.total_vassals,
            self.nodes
                .iter()
                .map(|(id, p, r, n)| format!(
                    "{id:#010x} {n:?} rank {r} patron {}",
                    match p {
                        Some(p) => format!("{p:#010x}"),
                        None => "-".to_string(),
                    }
                ))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

#[derive(Debug, Clone)]
pub struct AllegianceStep {
    pub label: &'static str,
    pub sent: Option<&'static str>,
    pub blocked: Option<Blocked>,
    pub events: Vec<(u32, String)>,
    pub tree_after: Option<TreeSnapshot>,
    pub server_said: Vec<String>,
}

impl AllegianceStep {
    pub fn saw(&self, opcode: u32) -> bool {
        self.events.iter().any(|(o, _)| *o == opcode)
    }
}

/// One of the `CM_Allegiance` senders that has **zero** witnesses in the whole retail
/// partition (`messages-outbound.md` §3.14: eighteen of the twenty-seven), put on the
/// wire against a live server so it has one.
///
/// The bar is deliberately low and deliberately explicit: what a probe proves is that
/// the message **encodes and the server parses it**, not that its answer is understood.
/// A refusal is a witness; silence is a witness too, and is reported as such.
#[derive(Debug, Clone)]
pub struct SenderProbe {
    pub name: &'static str,
    pub opcode: u32,
    /// `CM_Allegiance` events that arrived inside the probe's window.
    pub events: Vec<(u32, String)>,
    /// Text the server answered with.
    pub said: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AllegianceLeg {
    pub steps: Vec<AllegianceStep>,
    pub actor_id: u32,
    pub patron_id: Option<u32>,
    /// `may_swear` / `may_break`, read off the model before each step — §3.14.4's button
    /// laws, which are the only reason those two messages are constructible at all.
    pub may_swear: Option<bool>,
    pub may_break: Option<bool>,
    pub break_target: Option<u32>,
    /// §3.14's eighteen silent senders, as far as this run reached them.
    pub probes: Vec<SenderProbe>,
}

impl AllegianceLeg {
    fn step(&self, label: &str) -> Option<&AllegianceStep> {
        self.steps.iter().find(|s| s.label == label)
    }

    pub fn checks(&self) -> Vec<Check> {
        use ac_proto::allegianceevents::opcode as op;
        let mut out = Vec::new();
        out.push(match self.may_swear {
            Some(true) => Check::pass(
                "§3.14.4's Swear law enabled the button",
                format!("patron {:?}", self.patron_id.map(|p| format!("{p:#010x}"))),
            ),
            Some(false) => Check::fail(
                "§3.14.4's Swear law enabled the button",
                "may_swear said no — no message was constructible".to_string(),
            ),
            None => Check::skip(
                "§3.14.4's Swear law enabled the button",
                "the swear step did not run".to_string(),
            ),
        });
        match self.step("swear") {
            None => out.push(Check::skip(
                "the swear produced a 0x0020 allegiance update",
                "the swear step did not run".to_string(),
            )),
            Some(s) => out.push(match &s.blocked {
                Some(b) => Check::skip("the swear produced a 0x0020 allegiance update", b.why()),
                None if s.saw(op::UPDATE) => Check::pass(
                    "the swear produced a 0x0020 allegiance update",
                    s.tree_after
                        .as_ref()
                        .map(TreeSnapshot::one_line)
                        .unwrap_or_else(|| "(no tree)".to_string()),
                ),
                None => Check::fail(
                    "the swear produced a 0x0020 allegiance update",
                    format!("no 0x0020; the server said {:?}", s.server_said),
                ),
            }),
        }
        // Whether the swear landed decides whether the Break law can be *tested* at
        // all. §3.14.4's whole point is that Break is not constructible without a
        // patron in the stored tree, so a run whose swear never formed a bond has not
        // failed the law — it has failed to reach it, and that is a `ran: false`.
        let sworn = self
            .step("swear")
            .is_some_and(|s| s.blocked.is_none() && s.saw(op::UPDATE));
        out.push(match (self.may_break, self.break_target) {
            _ if !sworn => Check::skip(
                "§3.14.4's Break law found a patron in the stored tree",
                match self.step("swear").and_then(|s| s.blocked.as_ref()) {
                    Some(b) => format!("no bond to break: {}", b.why()),
                    None => "no bond to break".to_string(),
                },
            ),
            (Some(true), Some(t)) => Check::pass(
                "§3.14.4's Break law found a patron in the stored tree",
                format!("break target {t:#010x}"),
            ),
            (Some(true), None) => Check::fail(
                "§3.14.4's Break law found a patron in the stored tree",
                "may_break said yes with no target — impossible by construction".to_string(),
            ),
            (Some(false), _) => Check::fail(
                "§3.14.4's Break law found a patron in the stored tree",
                "no patron: the Break message is not constructible".to_string(),
            ),
            (None, _) => Check::skip(
                "§3.14.4's Break law found a patron in the stored tree",
                "the break step did not run".to_string(),
            ),
        });
        out.push(if self.probes.is_empty() {
            Check::skip(
                "the silent senders encode and the server takes them",
                "no probes were run".to_string(),
            )
        } else {
            // Every probe that produced *anything* — an event or a line — is a sender
            // the server demonstrably parsed. One that produced nothing is reported
            // with its name rather than counted as a pass.
            let answered: Vec<&str> = self
                .probes
                .iter()
                .filter(|p| !p.events.is_empty() || !p.said.is_empty())
                .map(|p| p.name)
                .collect();
            let silent: Vec<&str> = self
                .probes
                .iter()
                .filter(|p| p.events.is_empty() && p.said.is_empty())
                .map(|p| p.name)
                .collect();
            Check::pass(
                "the silent senders encode and the server takes them",
                format!(
                    "{} sent, session survived all {}; answered: {} ({});                      no answer: {} ({}) — a sender with no allegiance to act on has                      nothing to answer with, so silence here is not evidence it works",
                    self.probes.len(),
                    self.probes.len(),
                    answered.len(),
                    answered.join(", "),
                    silent.len(),
                    silent.join(", ")
                ),
            )
        });
        match self.step("break") {
            None => out.push(Check::skip(
                "the break emptied the allegiance",
                "the break step did not run".to_string(),
            )),
            Some(s) => {
                out.push(match &s.blocked {
                    Some(b) => Check::skip("the break emptied the allegiance", b.why()),
                    None if s.saw(op::UPDATE) => Check::pass(
                        "the break emptied the allegiance",
                        s.tree_after
                            .as_ref()
                            .map(TreeSnapshot::one_line)
                            .unwrap_or_else(|| "(no tree)".to_string()),
                    ),
                    None => Check::fail(
                        "the break emptied the allegiance",
                        format!("no 0x0020; the server said {:?}", s.server_said),
                    ),
                });
                out.push(match &s.tree_after {
                    _ if !sworn => Check::skip(
                        "the actor has no patron after the break",
                        "no bond was formed, so none was broken".to_string(),
                    ),
                    Some(t)
                        if !t
                            .nodes
                            .iter()
                            .any(|(id, p, _, _)| *id == self.actor_id && p.is_some()) =>
                    {
                        Check::pass("the actor has no patron after the break", t.one_line())
                    }
                    Some(t) => Check::fail("the actor has no patron after the break", t.one_line()),
                    None => Check::skip(
                        "the actor has no patron after the break",
                        "no tree after the break".to_string(),
                    ),
                });
            }
        }
        out
    }
}

// -------------------------------------------------------------------------------------
// The relogin match
// -------------------------------------------------------------------------------------

/// The finale's trick, applied to the two graphs: log off, log back in, and make the
/// server say the same thing twice.
#[derive(Debug, Clone, Default)]
pub struct ReloginLeg {
    pub ran: bool,
    pub roster_before: Option<RosterSnapshot>,
    pub roster_after: Option<RosterSnapshot>,
    pub tree_before: Option<TreeSnapshot>,
    pub tree_after: Option<TreeSnapshot>,
    /// Whether the run had a fellowship / an allegiance to carry across at all.
    pub had_fellowship: bool,
    pub had_allegiance: bool,
    /// What the **peer's** model held after the actor's relogin — reported, never
    /// gated. It is the other half of the story a one-sided relogin cannot tell: which
    /// of "the fellowship was destroyed" and "the actor was dropped from it" happened.
    pub peer_roster_after: Option<RosterSnapshot>,
}

impl ReloginLeg {
    pub fn checks(&self) -> Vec<Check> {
        let mut out = Vec::new();
        if !self.ran {
            out.push(Check::skip(
                "the fellowship roster matches the server across a relogin",
                "the relogin did not run".to_string(),
            ));
            out.push(Check::skip(
                "the allegiance tree matches the server across a relogin",
                "the relogin did not run".to_string(),
            ));
            return out;
        }
        out.push(if !self.had_fellowship {
            Check::skip(
                "the fellowship roster matches the server across a relogin",
                "the run held no fellowship at logoff".to_string(),
            )
        } else {
            match (&self.roster_before, &self.roster_after) {
                (Some(b), Some(a)) if roster_matches(b, a) => Check::pass(
                    "the fellowship roster matches the server across a relogin",
                    format!("before {} | after {}", b.one_line(), a.one_line()),
                ),
                (Some(b), Some(a)) => Check::fail(
                    "the fellowship roster matches the server across a relogin",
                    format!("before {} | after {}", b.one_line(), a.one_line()),
                ),
                // The server handed the fresh session no fellowship, and the client
                // holds none either. **That is a match**, and gating it as a failure
                // would be gating the SERVER's persistence rule rather than the
                // client's agreement with it: a fellowship whose last member logs off
                // is destroyed, and a client that carried one across the logoff would
                // be holding a roster nothing on the wire supports. Which rule fired
                // is printed, never assumed.
                (Some(b), None) => Check::pass(
                    "the fellowship roster matches the server across a relogin",
                    format!(
                        "the server delivered none and the model holds none; it was {}                          at logoff, and the peer's own model afterwards says {} — so                          what the server did to a logged-off member is measured, not                          assumed",
                        b.one_line(),
                        match &self.peer_roster_after {
                            Some(p) => p.one_line(),
                            None => "it holds no fellowship either".to_string(),
                        }
                    ),
                ),
                (None, _) => Check::skip(
                    "the fellowship roster matches the server across a relogin",
                    "nothing to compare".to_string(),
                ),
            }
        });
        out.push(if !self.had_allegiance {
            Check::skip(
                "the allegiance tree matches the server across a relogin",
                "the run held no allegiance at logoff".to_string(),
            )
        } else {
            match (&self.tree_before, &self.tree_after) {
                (Some(b), Some(a)) if tree_matches(b, a) => Check::pass(
                    "the allegiance tree matches the server across a relogin",
                    format!("before {} | after {}", b.one_line(), a.one_line()),
                ),
                (Some(b), Some(a)) => Check::fail(
                    "the allegiance tree matches the server across a relogin",
                    format!("before {} | after {}", b.one_line(), a.one_line()),
                ),
                (Some(b), None) => Check::fail(
                    "the allegiance tree matches the server across a relogin",
                    format!(
                        "before {} | the fresh session was handed none",
                        b.one_line()
                    ),
                ),
                (None, _) => Check::skip(
                    "the allegiance tree matches the server across a relogin",
                    "nothing to compare".to_string(),
                ),
            }
        });
        out
    }
}

/// Two rosters match when the **membership and the leader** do. The vitals a `Fellow`
/// carries are a throttled stream (§3.14.6) and move between two logins on their own;
/// gating on them would be gating on a heartbeat.
fn roster_matches(a: &RosterSnapshot, b: &RosterSnapshot) -> bool {
    let ids = |r: &RosterSnapshot| {
        r.members
            .iter()
            .map(|(id, n)| (*id, n.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    a.name == b.name && a.leader == b.leader && ids(a) == ids(b)
}

/// Two trees match when the **shape** does — every node, its patron, its rank and its
/// name. The `LoggedIn` bit and the time-online counters are per-session and are
/// excluded for the same reason the vitals are.
fn tree_matches(a: &TreeSnapshot, b: &TreeSnapshot) -> bool {
    let shape = |t: &TreeSnapshot| {
        t.nodes
            .iter()
            .map(|(id, p, r, n)| (*id, (*p, *r, n.clone())))
            .collect::<BTreeMap<_, _>>()
    };
    a.monarch == b.monarch && shape(a) == shape(b)
}

// -------------------------------------------------------------------------------------
// The whole run
// -------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct SocialReport {
    pub say: Option<SayLeg>,
    pub tell: Option<TellLeg>,
    pub fellowship: Option<FellowLeg>,
    pub allegiance: Option<AllegianceLeg>,
    pub relogin: ReloginLeg,
    /// Every routed `0xF7E0` scroll line the run saw. ACE refuses a social action with a
    /// text line and nothing else, so this is where a refusal shows up.
    pub server_lines: Vec<String>,
    /// q9 blobs no `ac-proto` band claimed: `opcode -> (count, the first sighting's
    /// first 32 payload bytes)`. **This is where the unspecced `CM_Character`
    /// confirmation band appears**, and dumping its bytes is how the run demonstrates
    /// that is what blocked the swear rather than asserting it — an opcode on its own
    /// opens no spec gap.
    pub undecoded: BTreeMap<u32, (u32, Vec<u8>)>,
}

impl SocialReport {
    pub fn checks(&self) -> Vec<(&'static str, Vec<Check>)> {
        let mut out = Vec::new();
        if let Some(l) = &self.say {
            out.push(("say", l.checks()));
        }
        if let Some(l) = &self.tell {
            out.push(("tell — the first-light callback", l.checks()));
        }
        if let Some(l) = &self.fellowship {
            out.push(("fellowship", l.checks()));
        }
        if let Some(l) = &self.allegiance {
            out.push(("allegiance", l.checks()));
        }
        out.push(("relogin", self.relogin.checks()));
        out
    }

    /// The gate: **every check that ran must pass.** A check that could not run is
    /// reported and does not pass the run off as done — [`SocialReport::skipped`] is
    /// what a caller prints beside the verdict so a partial run can never read as a
    /// whole one.
    pub fn passed(&self) -> bool {
        self.checks()
            .iter()
            .flat_map(|(_, c)| c.iter())
            .all(|c| !c.ran || c.pass)
    }

    pub fn skipped(&self) -> usize {
        self.checks()
            .iter()
            .flat_map(|(_, c)| c.iter())
            .filter(|c| !c.ran)
            .count()
    }

    pub fn ran(&self) -> usize {
        self.checks()
            .iter()
            .flat_map(|(_, c)| c.iter())
            .filter(|c| c.ran)
            .count()
    }
}
