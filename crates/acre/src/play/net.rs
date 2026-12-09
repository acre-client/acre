//! The socket and the session: pumping the wire, folding inbound events into the live state,
//! and every outbound send the world wiring makes (moved out of `acre.rs` at the
//! 2026-09-10 split, see [`super`]).

use crate::auth;
use crate::movement::ServerReaction;
use crate::panels as bind;
use crate::panels::launched::Datagram;
use crate::play::app::BODY;
use crate::play::app::{ac_net_max, App, Args};
use crate::play::hud::{write_placements, StatRefresh, MODULE_SAVE_INTERVAL};
use crate::scene::placed_position;
use crate::{Event, Session};
use ac_physics::command::command;
use ac_proto::interactevents::InteractEvent;
use ac_proto::items::ItemAction;
use ac_social::Received;
use ac_types::ObjectId;
use ac_ui::panels;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

/// Seconds of inbound silence after which `--probe-ui` calls the session dead.
/// `panels.md` §6.14's own ladder is 5 / 20 / 40 s (green / yellow / red); a live
/// run hears from ACE several times a second, so 20 s is the first threshold that
/// cannot be ordinary jitter.
pub const LINK_SILENCE_SECS: f64 = 20.0;

/// The cooperative half of board defect 79's watchdog, for the two pure-CPU
/// passes that caused it.
///
/// `pick_reference_grid`'s own doc comment named this hazard before it happened:
/// *"a pure-CPU pass over the whole pick set and the socket is unread while it
/// runs. If this line ever prints a figure near `LINK_SILENCE_SECS` it is the next
/// thing that has to be made interruptible."* It was written down and left armed,
/// and it then burned 400-500 s and lost three runs. So the threshold is
/// [`LINK_SILENCE_SECS`] itself, not a number of its own: past that the client's
/// own §6.14 clock would call the link dead, so whatever the pass eventually
/// answers is being computed for a session the shard has already reaped.
///
/// Bailing here ends the run through [`App::probe_summary`], which prints the
/// score AND says it is not a result. The watchdog thread is the backstop for a
/// loop with no check in it at all.
pub fn probe_cpu_budget(started: Instant, what: &str) -> Result<(), String> {
    let took = started.elapsed().as_secs_f64();
    if took < LINK_SILENCE_SECS {
        return Ok(());
    }
    Err(format!(
        "{what} has run {took:.0}s of pure CPU with nothing reading the socket, past the \
         {LINK_SILENCE_SECS:.0}s this client itself calls a dead link. Stopping here: the \
         shard reaps a silent session 60s in, so every row after this one would be scored \
         against a link that is already gone (board defect 79)"
    ))
}

/// `SharedNet::UseTime`'s read budget (`physics/frame.md` §3.7 W4, `[G] snc.50ms`): the read
/// and the connection walk stop once 50 ms of `GetTickCount` are spent (item FT5).
pub const READ_BUDGET: Duration = Duration::from_millis(50);

// -------------------------------------------------------------------------------------
// Login (the acre enter loop, verbatim in shape)
// -------------------------------------------------------------------------------------

pub fn send(socket: &UdpSocket, to: SocketAddr, datagram: &[u8]) -> Result<(), String> {
    socket
        .send_to(datagram, to)
        .map_err(|e| format!("send to {to}: {e}"))?;
    Ok(())
}

pub fn send_step(socket: &UdpSocket, step: &crate::Step) -> Result<(), String> {
    for out in &step.send {
        send(socket, out.to, &out.datagram)?;
    }
    Ok(())
}

pub fn pick_character(
    cs: &crate::CharacterSet,
    want: Option<&str>,
) -> Result<(ObjectId, String), String> {
    // The exact name first; else the name with the server's admin marker (`+`) and letter
    // case ignored on both sides, so a launcher's "Name" finds the server's "+Name" (the go,
    // 2026-12-02). Exact wins when both exist.
    let loose = |s: &str| s.trim_start_matches('+').to_lowercase();
    let hit = match want {
        Some(name) => cs
            .characters
            .iter()
            .find(|c| c.name.text() == name)
            .or_else(|| {
                cs.characters
                    .iter()
                    .find(|c| loose(&c.name.text()) == loose(name))
            })
            .ok_or_else(|| {
                let have: Vec<String> = cs
                    .characters
                    .iter()
                    .map(|c| c.name.text().into_owned())
                    .collect();
                format!("no character named {name:?} on this account (have: {have:?})")
            })?,
        None => cs
            .characters
            .iter()
            .find(|c| c.seconds_greyed_out == 0)
            .ok_or("no selectable character on this account")?,
    };
    Ok((hit.gid, hit.name.text().to_string()))
}

/// Log in and drive the session in-world; returns the live socket + session.
///
/// **Every failing exit path logs off first, and this wrapper is why it is not a
/// promise but a property of the shape.** Root `CLAUDE.md`: a leg that errors out
/// without a log-off still holds the account, and the shard then ignores the next
/// login SILENTLY — no *Account In Use* line, nothing, until the 60 s
/// `DefaultSessionTimeout` expires. [`enter_inner`] has a dozen `?`s and the two
/// that fire in practice are an unknown `--character` and "did not reach the
/// world"; **the unknown-character one cost this lane a run** (B.6, 2026-09-10 —
/// the shard's own log showed the session authenticating, answering the DDD
/// interrogation and then simply sitting there). Naming each site would have
/// been the same bug waiting for the thirteenth. The `Err` arm gets one shot at
/// the socket — a LogOff is unsequenced and unacknowledged (`session.md` §3.8),
/// so there is nothing to wait for and a send failure here cannot make anything
/// worse.
pub fn enter(
    args: &Args,
    server: SocketAddr,
    tables: &ac_character::Tables,
) -> Result<(UdpSocket, Session, String, crate::clock::ProcessClock), String> {
    enter_until(args, server, tables, EnterUntil::InWorld)
}

/// Where the unattended entry hands the session over (item LF4).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EnterUntil {
    /// The player stands in the world — the probe legs that read his body at once.
    InWorld,
    /// The `0xF657` has gone out: the gameplay UI is built in this frame
    /// (`ui/frontend.md` §3.6.5.3 item 5), the body at the player's create.
    EnterWorldSent,
    /// The character list has arrived; no character is selected (the headless
    /// binary's `--charselect-only`, item DP2).
    CharacterSelect,
}

/// **What the entry needs from a launch** (item DP2 — the one login path): the
/// account line, the bind port, the install (the DDD answer is read off it), the
/// character to pick and the deadline. [`Args::entry`] builds it for acre;
/// the headless `acre` binary builds its own.
pub struct Entry<'a> {
    pub account: &'a str,
    pub password: &'a str,
    pub gls_ticket: &'a str,
    pub local_port: u16,
    pub install: &'a std::path::Path,
    pub character: Option<&'a str>,
    pub timeout_ms: u64,
    /// A pre-built auth blob (the headless binary's `--auth-blob-*`); `None` builds
    /// it from the line ([`auth::login_blob`]).
    pub auth_blob: Option<&'a [u8]>,
}

impl Args {
    pub fn entry(&self) -> Entry<'_> {
        Entry {
            account: &self.account,
            password: &self.password,
            gls_ticket: &self.launch.gls_ticket,
            local_port: self.local_port(),
            install: &self.install,
            character: self.character.as_deref(),
            timeout_ms: self.timeout_ms,
            auth_blob: None,
        }
    }
}

pub fn enter_until(
    args: &Args,
    server: SocketAddr,
    tables: &ac_character::Tables,
    until: EnterUntil,
) -> Result<(UdpSocket, Session, String, crate::clock::ProcessClock), String> {
    enter_with(&args.entry(), server, tables, until, &mut |_| {})
}

/// [`enter_until`] over an [`Entry`], `on_event` shown every event the entry pumps
/// (after the entry's own `dropped_line` print) — the ONE login body, the headless
/// `acre` binary's too (item DP2).
///
/// **Item PR1 (BACKLOG CH7) — the TOOL's one retry.** This entry is reached only by the
/// unattended tools (`--character`, the probes, the headless binary); the player's path is the
/// selection screen, which keeps production's answer to a boot (`0xF7DC` / a lost server →
/// DISCONNECTED, never a reconnect — NW1 / NW2 / NW3). A tool's entry that was booted — an
/// `AccountBooted`, a `0xF659` code 0x01 (the account still held), a lost logon server, or no
/// arrival before the deadline — logs off, waits [`TOOL_RETRY_SETTLE`] and tries ONCE more,
/// and says so. Tooling: retail has no unattended entry to retry; this is the harness's
/// loop, not the client's behaviour.
pub fn enter_with(
    entry: &Entry<'_>,
    server: SocketAddr,
    tables: &ac_character::Tables,
    until: EnterUntil,
    on_event: &mut dyn FnMut(&Event),
) -> Result<(UdpSocket, Session, String, crate::clock::ProcessClock), String> {
    let mut booted = false;
    let first = enter_once(entry, server, tables, until, &mut |ev: &Event| {
        if matches!(
            ev,
            Event::AccountBooted { .. }
                | Event::CharacterError { error: 0x01 }
                | Event::ConnectionRemoved {
                    server_lost: true,
                    ..
                }
        ) {
            booted = true;
        }
        on_event(ev);
    });
    match first {
        Err(e) if booted || e.starts_with("did not reach") => {
            println!(
                "entry: TOOL RETRY — the entry failed ({e}); booted / held: {booted}. Logged off; \
                 one more entry in {} s (the harness's loop, not the client's — item PR1)",
                TOOL_RETRY_SETTLE.as_secs()
            );
            std::thread::sleep(TOOL_RETRY_SETTLE);
            enter_once(entry, server, tables, until, on_event)
        }
        other => other,
    }
}

/// The tool retry's settle (item PR1): past ACE's ~2 s session teardown and the ~5 s a
/// booted retail-like client waits (CH7's shard log), well under its 60 s timeout.
pub const TOOL_RETRY_SETTLE: Duration = Duration::from_secs(5);

/// One entry: [`enter_inner`], logging off whatever it held on any failure.
fn enter_once(
    entry: &Entry<'_>,
    server: SocketAddr,
    tables: &ac_character::Tables,
    until: EnterUntil,
    on_event: &mut dyn FnMut(&Event),
) -> Result<(UdpSocket, Session, String, crate::clock::ProcessClock), String> {
    let mut carry: Option<(UdpSocket, Session)> = None;
    match enter_inner(entry, server, tables, &mut carry, until, on_event) {
        Ok(v) => Ok(v),
        Err(e) => {
            if let Some((socket, session)) = carry.as_mut() {
                for out in session.logoff() {
                    let _ = send(socket, out.to, &out.datagram);
                }
            }
            Err(e)
        }
    }
}

/// The body of [`enter`]. It hands its socket and session to the caller through
/// `carry` **as soon as both exist**, so the wrapper can log off whatever the
/// failure was and wherever in the ladder it happened.
pub fn enter_inner(
    args: &Entry<'_>,
    server: SocketAddr,
    tables: &ac_character::Tables,
    carry: &mut Option<(UdpSocket, Session)>,
    until: EnterUntil,
    on_event: &mut dyn FnMut(&Event),
) -> Result<(UdpSocket, Session, String, crate::clock::ProcessClock), String> {
    let blob = match args.auth_blob {
        Some(b) => b.to_vec(),
        None => auth::login_blob(args.account, args.password, args.gls_ticket)
            .map_err(|e| e.to_string())?,
    };

    let socket = UdpSocket::bind(("0.0.0.0", args.local_port)).map_err(|e| format!("bind: {e}"))?;
    socket
        .set_read_timeout(Some(Duration::from_millis(20)))
        .map_err(|e| format!("set_read_timeout: {e}"))?;

    // `physics/frame.md` §3.4: the ONE process clock, from the first datagram on —
    // every TimeSync the login carries reaches it (`crate::clock`).
    let mut clock = crate::clock::ProcessClock::new();
    let mut session = Session::new();
    // Item NW1 — the `0xF7E6` from this install's own DATs (`messages-outbound.md` §3.7.3).
    session.set_ddd_response(crate::ddd_response_from_install(args.install));
    // Item DDD1 (ADR 0014) — the DAT writer, so a patching server's data lands in retail's
    // DATs (read-only by default, so nothing is written unless `-rodat` opened them writable).
    session.set_ddd_writer(crate::ddd_write::DddWriter::new(args.install));
    // The sheet only runs with XP_TABLE in hand, and it has to be there before
    // the login 0x0013 arrives (types/character.md §3.5) — the vitals panel
    // reads the sheet, so acre always seeds it.
    session.set_experience_table(tables.xp.clone());
    session.set_vital_tables(tables.clone());
    // Item LF1 — `ui/frontend.md` §3.6.5.2: queue 9 is dispatched only after `Connect` has
    // returned, and the DDD band advances one blob per pass (§3.6.5.1a) — on every path.
    session.hold_for_boot();
    let step = session.start(server, &blob);
    send_step(&socket, &step)?;
    // From here on the shard may hold a session for this account, so the wrapper
    // needs to be able to reach it. Both are taken back at every `Ok`/`Err` exit
    // below; `carry` is the only owner in between.
    *carry = Some((socket, session));
    let (socket, session) = carry.as_mut().expect("just stored");

    let start = Instant::now();
    let deadline = start + Duration::from_millis(args.timeout_ms);
    let mut selected_at: Option<Instant> = None;
    let mut name = String::new();
    let mut buf = vec![0u8; ac_net_max()];

    let arrived = |s: &Session| match until {
        EnterUntil::InWorld => s.in_world(),
        EnterUntil::EnterWorldSent => s.enter_world_sent(),
        EnterUntil::CharacterSelect => s.reached_character_select(),
    };
    while Instant::now() < deadline && !arrived(session) {
        clock.latch();
        clock.idle_tick(&|_| false);
        // `ProcessConnections` every pass (`session.md` §3.2): the ConnectResponse
        // retransmit, the periodic sends, the referral retry — the session's own timers on
        // the process clock (item NG5).
        for out in session.process_connections(clock.timer.cur_time(), clock.timer.local_time()) {
            send(socket, out.to, &out.datagram)?;
        }
        if selected_at.is_none() && until != EnterUntil::CharacterSelect {
            if let Some(cs) = session.character_set() {
                let (gid, n) = pick_character(cs, args.character)?;
                println!("-> selecting character {n:?} ({:#010x})", gid.0);
                name = n;
                let step = session
                    .select_character(gid)
                    .map_err(|e| format!("select_character: {e}"))?;
                send_step(socket, &step)?;
                // Item FX6 (LO4): the unattended entry's selection stands in for the Enter
                // World click. [DERIVED — a harness entry has no retail input; it stamps the
                // clock as the click it replaces would (§3.22.5.1's `FireInputEvent`).]
                clock.stamp_input();
                selected_at = Some(Instant::now());
            }
        }
        // Item LF1 — `net/session.md` §3.7 (A·R383): there is no DDD timeout; the `0xF7C8`
        // follows the DDD exchange's end, never a timer. `CLCache::UseTime` (§3.6.5.1a): one
        // queue-5 blob per pass; then, once `Connect` has returned (the logon connection up,
        // §3.6.5.2), the held queue-9 messages, in arrival order.
        let mut steps = vec![session.ddd_use_time()];
        if session.ui_queue_held() && session.logon_connected() {
            steps.push(session.release_ui_queue());
        }
        for step in &steps {
            for ev in &step.events {
                if let Some(line) = dropped_line(ev, "entry") {
                    println!("{line}");
                }
                on_event(ev);
            }
            send_step(socket, step)?;
        }
        match socket.recv_from(&mut buf) {
            Ok((n, from)) => {
                // `Timer::cur_time` for the enchantment rebase — the login PlayerDescription's
                // registry is stamped here, on the clock the App carries (§3.11.2, item ES1).
                session.set_cur_time(clock.timer.cur_time());
                let step = session.on_datagram(&buf[..n], from);
                clock.on_step(&step);
                for ev in &step.events {
                    if let Some(line) = dropped_line(ev, "entry") {
                        println!("{line}");
                    }
                    on_event(ev);
                }
                send_step(socket, &step)?;
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) => return Err(format!("recv: {e}")),
        }
    }
    if !arrived(session) {
        return Err(format!(
            "did not reach {} within {} ms",
            if until == EnterUntil::CharacterSelect {
                "character select"
            } else {
                "the world"
            },
            args.timeout_ms
        ));
    }
    // **Entry stops HERE, at the world, and NOT at `0x00A1`.**
    //
    // It used to drain `login_complete_tick` in a loop right here, which was
    // correct while `0x00A1` left on the arrival. `world/portalspace.md` §9 step
    // 7 moves the trigger: the message goes out at the end of
    // `TAS_WORLD_FADE_IN`, four to seven seconds later, and the ladder that gets
    // it there lives in [`App::tick_portal_space`] — which does not exist yet at
    // this point in the program. Draining it here would ALSO mean no unattended
    // path ever draws portal space, since the App is built after this returns.
    //
    // So the caller builds the App and then waits with
    // [`App::await_portal_space`], which pumps the same socket through the same
    // ladder and says what it saw. `Session::login_complete_tick`'s ordering gate
    // (§3.7.4.3) is untouched and still the only thing that sends.
    let (socket, session) = carry.take().expect("stored above");
    Ok((socket, session, name, clock))
}

/// Which stat-page entry `ev` reaches (`ui/panels.md` §6.2's entries), if any. The page's
/// `Update`: `RecvNotice_PlayerDescReceived`; an accepted player quality update the page's
/// `PostInit` registered (`types/character.md` §3.7: `Int` 24, 25, 30, 113, 134, 188, `Int64`
/// 1, 2, 6, 7, `String` 1); `CM_Magic::SendNotice_EnchantmentsChanged`, the player's registry
/// changing (`net/messages-inbound.md` §3.11.9). A ROW's registration (`Attribute` /
/// `Attribute_2nd` / `Skill`, §3.12.6) is `InfoRegion::OnQualityChanged` — the row's own
/// `Update` and the `0x10000004` arm (item RAISE1).
fn stat_page_trigger(ev: &Event) -> Option<StatRefresh> {
    use ac_object::enums::StatType;
    match ev {
        Event::PlayerDescription { .. } => Some(StatRefresh::Update),
        // The page registers its qualities FOR THE PLAYER (`RegisterQualityHandlerForThePlayer`,
        // `world/inventory.md` §3.14.11 item 3): the private form or a public one naming the
        // player — the carrier of the player's own PK status (item PK1).
        Event::QualityUpdate {
            property,
            stat,
            outcome: ac_object::ApplyOutcome::Applied,
            sheet,
            for_player,
            ..
        } if *for_player || sheet.is_some() => match stat {
            StatType::Int if matches!(property, 24 | 25 | 30 | 113 | 134 | 188) => {
                Some(StatRefresh::Update)
            }
            StatType::Int64 if matches!(property, 1 | 2 | 6 | 7) => Some(StatRefresh::Update),
            StatType::String if *property == 1 => Some(StatRefresh::Update),
            StatType::Attribute | StatType::Attribute2nd | StatType::Skill => {
                Some(StatRefresh::QualityChanged {
                    stat: *stat,
                    property: *property,
                })
            }
            _ => None,
        },
        _ => enchantments_changed(ev).then_some(StatRefresh::Update),
    }
}

/// The objects an inbound event raises `ItemAttributesChanged` for (`widgets.md` §4.2.1 (b)'s
/// raisers, by the message that runs them): `ServerSaysMoveItem` (`0x0022` / `0x0023` / `0x019A`
/// and the descriptor route), `RemoveContent` (`0x0024`), `ServerSaysAttemptFailed` (`0x00A0`),
/// `AddContent` (`0x0196`'s container), `ServerSaysSetStackSize` (`0x0197`), `DeclareValid`
/// (a create, a gate cleared), `IconDataChanged` (an object description), and a quality update
/// on an object (structure, value).
fn item_notice_objects(ev: &Event) -> Vec<u32> {
    use ac_proto::answers::ItemAnswer as A;
    match ev {
        Event::ItemAnswer { answer, .. } => match answer.as_ref() {
            A::ServerSaysContainId {
                item, container, ..
            } => vec![*item, *container],
            A::WieldObject { item, .. } => vec![*item],
            A::RemoveObject { object } => vec![*object],
            A::ServerSaveFailed { object, .. } => vec![*object],
            A::ViewContents { container, .. } => vec![*container],
            A::SetStackSize { object, .. } => vec![*object],
            A::PutObjectIn3D { object } => vec![*object],
            _ => Vec::new(),
        },
        Event::ItemGateCleared { object, .. } | Event::DescriptorMovedItem { object, .. } => {
            vec![object.0]
        }
        Event::ObjectCreated { gid, .. } => vec![*gid],
        Event::ObjDescEventSeen(t) => vec![t.gid.0],
        Event::QualityUpdate {
            object: Some(o), ..
        } => vec![*o],
        _ => Vec::new(),
    }
}

/// **Item DV1 — the inventory's own events**: the inbound events that fill, re-fill or
/// re-run item cells (`ui/widgets.md` §4.2.1 (a)/(b), `panels.md` §6.26) — an item move /
/// create / delete (`ItemList_AddItem`, `UpdateEmptySlots`), an `ItemAttributesChanged`
/// raiser ([`item_notice_objects`]), a ground container's contents, the login blob (every
/// list's first fill), the spellbook's and the vendor's and the trade window's own lists.
/// A movement, a position, a chat line or a combat event is not one.
fn is_item_event(ev: &Event) -> bool {
    !item_notice_objects(ev).is_empty()
        || matches!(
            ev,
            Event::ObjectTornDown { .. }
                | Event::GroundContents { .. }
                | Event::GroundClosedByServer { .. }
                | Event::PlayerObjDescChanged { .. }
                | Event::PlayerDescription { .. }
                | Event::ItemAnswer { .. }
                | Event::ItemMana { .. }
                | Event::Magic { .. }
                | Event::Vendor { .. }
                | Event::Trade { .. }
        )
}

/// `CM_Magic::SendNotice_EnchantmentsChanged`: its six callers, the `ClientMagicSystem`
/// handlers `UpdateEnchantment`, `UpdateMultipleEnchantments`, `PurgeEnchantments`,
/// `PurgeBadEnchantments`, `RemoveEnchantment`, `RemoveMultipleEnchantments`
/// (`ui/framework.md` §3.18.4, A·R296) — the two dispels are not among them.
fn enchantments_changed(ev: &Event) -> bool {
    use ac_proto::magicevents::MagicEvent;
    match ev {
        Event::Magic { event, .. } => matches!(
            event.as_ref(),
            MagicEvent::MagicUpdateEnchantment(_)
                | MagicEvent::MagicRemoveEnchantment { .. }
                | MagicEvent::MagicUpdateMultipleEnchantments(_)
                | MagicEvent::MagicRemoveMultipleEnchantments(_)
                | MagicEvent::MagicPurgeEnchantments
                | MagicEvent::MagicPurgeBadEnchantments
        ),
        _ => false,
    }
}

/// One console line for the inbound answers a live run is read by (item CT1): `0x028A`
/// WeenieError, `0x028B` WeenieErrorWithString, `0x01C7` UseDone, and every chat line the
/// funnel is handed (its type and text). `None` for everything else.
pub fn inbound_line(ev: &Event) -> Option<String> {
    use ac_proto::magicevents::MagicEvent;
    match ev {
        Event::Magic { event, .. } => match event.as_ref() {
            MagicEvent::WeenieError { error } => {
                Some(format!("in 0x028a WeenieError {error:#06x} ({error})"))
            }
            MagicEvent::WeenieErrorWithString { error, text } => Some(format!(
                "in 0x028b WeenieErrorWithString {error:#06x} ({error}) {:?}",
                text.text()
            )),
            _ => None,
        },
        Event::ItemAnswer { answer, .. } => match answer.as_ref() {
            ac_proto::answers::ItemAnswer::UseDone { result } => {
                Some(format!("in 0x01c7 UseDone {result:#06x} ({result})"))
            }
            _ => None,
        },
        Event::Chat {
            opcode,
            received: Received::Line(l),
            ..
        } => {
            let mut out: Vec<String> = Vec::new();
            for s in l.scroll.iter().chain(l.also.iter()) {
                out.push(format!(
                    "in {opcode:#06x} chat [{:#04x}] {:?}",
                    s.chat_type, s.text
                ));
            }
            (!out.is_empty()).then(|| out.join("\n"))
        }
        // Item RJ1: one line per accepted `0xF74E` (§3.7.10), gid and velocity.
        Event::VectorUpdate { gid, velocity, .. } => Some(format!(
            "in 0xf74e VectorUpdate {:#010x} v=({:.3}, {:.3}, {:.3})",
            gid.0, velocity[0], velocity[1], velocity[2]
        )),
        _ => None,
    }
}

/// One console line for an inbound message the client DROPS — a blob that failed to
/// decode, one no band claimed, a chat message the model filtered; `at` names the loop
/// that saw it. A dropped inbound message is never silent (item CH11). `None` for
/// everything else — a message before the `0xF657` is dispatched to the systems on arrival and
/// no screen replays it (`ui/frontend.md` §3.6.5.3, item LF4).
pub fn dropped_line(ev: &Event, at: &str) -> Option<String> {
    match ev {
        Event::DecodeError { queue_id, error } => {
            Some(format!("drop ({at}): q{queue_id} decode error: {error}"))
        }
        Event::Unhandled {
            opcode, inner, len, ..
        } => Some(format!(
            "drop ({at}): unhandled {opcode:#06x}{} ({len} B)",
            inner.map(|i| format!("/{i:#06x}")).unwrap_or_default()
        )),
        Event::Chat {
            opcode,
            received: ac_social::Received::Dropped(r),
            ..
        } => Some(format!("drop ({at}): chat {opcode:#06x} {r:?}")),
        _ => None,
    }
}

/// What `UiEnv::sync_social` shapes the social tree from — read off the
/// live stores by `App::compose_hud` each compose.
#[derive(Debug, Clone, Copy, Default)]
pub struct SocialSync {
    pub vassals: usize,
    pub fellows: usize,
    /// `UpdateMonarchData`'s `SetVisible` on the monarch Field (§6.5, A·R531).
    pub monarch_shown: bool,
    pub has_patron: bool,
    pub patron_is_monarch: bool,
    pub may_break: bool,
    /// `gmAllegianceUI::UpdateSwearButton` (`panels.md` §6.29): no patron, and the world
    /// selection non-zero, not me, a player and not in my allegiance.
    pub may_swear: bool,
    /// `gmAllegianceUI::Update`'s Kick: `m_iidSelectedVassal` ≠ 0 (§6.29).
    pub may_kick: bool,
    pub in_fellowship: bool,
    pub appear_offline: bool,
}

/// The server-declared stance, for `player_in_ready_position` (§6.3 — the
/// client cannot derive its own combat style; it reads the one the server
/// states, exactly as the C7.3 live gate did). The ONE copy (item DP2): the
/// headless `acre` binary uses it too.
#[derive(Debug, Clone, Copy)]
pub struct ServerStance {
    pub style: u32,
    pub forward: u32,
}

impl Default for ServerStance {
    fn default() -> ServerStance {
        ServerStance {
            style: command::NON_COMBAT,
            forward: command::READY,
        }
    }
}

pub fn note_server_stance(stance: &mut ServerStance, ev: &Event) {
    let Event::ServerMovement { event, .. } = ev else {
        return;
    };
    if let Some(full) = ac_physics::command::resolve_index(event.payload.style_index) {
        stance.style = full;
    }
    if let ac_proto::movement::MovementBody::InterpretedState { state, .. } = &event.payload.body {
        stance.style = state
            .style_index
            .and_then(ac_physics::command::resolve_index)
            .unwrap_or(stance.style);
        stance.forward = state
            .forward_index
            .and_then(ac_physics::command::resolve_index)
            .unwrap_or(command::READY);
    }
}

pub const PROPERTY_INT_ATTACK_TYPE: u32 = 47;

pub const PROPERTY_DID_COMBAT_TABLE: u32 = 4;

pub const PROPERTY_INT_ENCUMBRANCE: u32 = 5;

/// `AugmentationIncreasedCarryingCapacity` (PropertyInt 230) — the
/// augmentation count `EncumbranceCapacity` prices (`inventory.md` §3.13).
pub const PROPERTY_INT_CARRY_AUGS: u32 = 230;

/// `PlayerInReadyPosition` (§6.3 + `dat/combat.md` §3.2). `combat_table_loads` is
/// [`App::combat_table_loads`]; `attack_path` is true from `ExecuteAttack` / the attack
/// build, false from `SetCombatMode` and the deferred mode. The `AttackType` read of the
/// melee arm is dead in retail (§3.2 step 1) and is not made. `motions_pending` is `None`
/// before the player's create: `GetPhysicsObject(player_id)` is null and the answer is
/// **not ready** (`ui/frontend.md` §3.6.5.3 item 6, A·R427; item LF5).
pub fn ready(
    stance: &ServerStance,
    mode: ac_combat::CombatMode,
    combat_table_loads: bool,
    attack_path: bool,
    motions_pending: Option<bool>,
) -> bool {
    let Some(motions_pending) = motions_pending else {
        return false;
    };
    ac_combat::player_in_ready_position(
        mode,
        motions_pending,
        combat_table_loads,
        attack_path,
        stance.style,
        stance.forward,
    )
}

impl App {
    // ---- net ------------------------------------------------------------------------

    /// **Board defect 78's third half: a session that dies must SAY so.**
    ///
    /// The client had no voice for this at all. `--probe-ui`'s `gate_checkpoint`
    /// learned to refuse to score a dead link (defect 58), but that is the GATE
    /// noticing at a section boundary; an ordinary run — and every second of a
    /// gate run between boundaries — went on drawing frames against a server
    /// that had stopped answering, and printed nothing. Six sessions were
    /// reaped by ace-vanilla with *"Reason: Network Timeout"* before anyone
    /// looked at the other end's log.
    ///
    /// It prints BOTH clocks, because the two say different things and only
    /// together do they name the side at fault:
    ///
    /// - **heard** is §6.14's own `m_tLastHeardFromCurServer`. Long silence
    ///   here alone is the server (or the path) going quiet.
    /// - **sent** is this client's own last datagram. A "Network Timeout" is a
    ///   statement about THIS number — ACE reaps a session
    ///   `DefaultSessionTimeout` seconds after the last packet it *received* —
    ///   so a run that is dropped while this figure keeps advancing means our
    ///   packets are arriving and being discarded, and a run dropped while it
    ///   stalls means we stopped talking. Nothing could tell those apart
    ///   before, which is why defect 78 was filed twice against the wrong side.
    ///
    /// One shot. The threshold is `LINK_SILENCE_SECS`, the same one
    /// `gate_checkpoint` judges by, so the two cannot disagree about what dead
    /// means.
    pub fn announce_dead_link(&mut self) {
        if self.link_dead_said {
            return;
        }
        let now = self.now();
        let (silent, connected) = self.link.connection_status(now);
        if connected && silent <= LINK_SILENCE_SECS {
            return;
        }
        // Before the first datagram there is nothing to be silent about.
        if self.last_heard_at <= 0.0 {
            return;
        }
        self.link_dead_said = true;
        let line = format!(
            "!! THE LINK IS DEAD: nothing heard from the server for {:.1}s \
             (connected={connected}). Last datagram HEARD at t+{:.1}s; last datagram \
             SENT at t+{:.1}s, {:.1}s ago. If 'sent' is still advancing, our packets are \
             reaching the server and being discarded; if it stalled, we stopped talking \
             and the server reaped us. Read the server's own log \
             (vanilla_test_server/, ACE_Log.txt) for the reason it recorded.",
            silent,
            self.last_heard_at,
            self.last_sent_at,
            now - self.last_sent_at,
        );
        println!("{line}");
        self.log(&line);
    }

    /// Drain the socket, apply every inbound update, answer what needs answering.
    /// **Item CN1 — an instrument**: one console line naming the player's
    /// pack-slot objects (`CObjectInventory::_containersList`, `world/inventory.md`
    /// §3.11 — the column's order is the slot), at login and whenever the line
    /// would read differently. The inventory's revision is compared first, so a
    /// pass with no inventory write builds nothing. Prints only.
    // Item CN1 (tooling): an instrument, not retail — prints only.
    fn pack_slot_census(&mut self) {
        let Some(player) = self.session.player_id() else {
            return;
        };
        let model = self.session.inventory();
        let rev = model.revision();
        if self
            .pack_slots_seen
            .as_ref()
            .is_some_and(|(r, _)| *r == rev)
        {
            return;
        }
        let slots = crate::items::pack_containers(model, player);
        let line = if slots.is_empty() {
            "none".to_string()
        } else {
            slots
                .iter()
                .enumerate()
                .map(|(i, gid)| {
                    let name = self.session.object(*gid).map_or_else(
                        || "(no create yet)".to_string(),
                        |o| o.name.text().into_owned(),
                    );
                    format!("slot {i} {gid:#010x} \"{name}\"")
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let changed = !self
            .pack_slots_seen
            .as_ref()
            .is_some_and(|(_, l)| *l == line);
        if changed {
            println!("pack slots: {} — {line}", slots.len());
        }
        self.pack_slots_seen = Some((rev, line));
    }

    pub fn pump_net(&mut self) -> Result<(), String> {
        // Item LF4: a session already standing in the world when this App was built (the
        // offline seat, a probe's late build) takes the player's create arm here; a live
        // world entry takes it at the player's own `0xF745` (`on_event`).
        self.player_create_arm();
        self.announce_dead_link();
        let now = self.now();
        // Item FT5 — `physics/frame.md` §3.7 W4, `SharedNet::UseTime`'s `ReadAndProcessPackets`:
        // every waiting datagram until the read is empty or 50 ms of `GetTickCount` are spent.
        // The queue-9 / queue-4 / queue-10 blobs it completes are QUEUED for W1 / W5 / W9i.
        let budget = Instant::now();
        let spent = || budget.elapsed() >= READ_BUDGET;
        loop {
            if spent() {
                break;
            }
            match self.socket.recv_from(&mut self.buf) {
                Ok((n, from)) => {
                    // `LinkStatusHolder::OnHeartbeat` (§6.14): heard from the server.
                    let now = self.now();
                    self.link.heard(now);
                    self.last_heard_at = now;
                    self.link_stats.record(now, Datagram::Received);
                    let datagram = self.buf[..n].to_vec();
                    // `Timer::cur_time` for the enchantment rebase (§3.11.2, item ES1).
                    self.session.set_cur_time(now);
                    let step = self.session.on_datagram(&datagram, from);
                    self.net_step(step)?;
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut =>
                {
                    break;
                }
                Err(e) => return Err(format!("recv: {e}")),
            }
        }
        // Then `ClientNet::ProcessConnections` (W4): the referral queue, then the LIVE
        // connections, under the same budget — a referred world connection's handshake, and the
        // periodic sends while `cs_Connected` (item NG5) — the session's own timers on
        // `Timer::cur_time` / `Timer::local_time`.
        let walked = self.session.process_connections_until(
            self.clock.cur_time(),
            self.clock.local_time(),
            &spent,
        );
        self.send_connection_outbound(walked, now)?;
        for ev in self.session.take_net_events() {
            self.on_event(&ev)?;
        }
        // Item FT5 — W5: `Client::ProcessLogonEventQueue`, after the read.
        let logon = self.session.process_logon_event_queue();
        self.net_step(logon)?;
        // Item FT9 — W6 `PacketController::UseTime` (`physics/frame.md` §3.7 W6): the due flow
        // timers, then `haveNaks_` — the queued headers' packets (Ack, NAK, the resends) go here.
        let flowed = self
            .session
            .packet_controller_use_time(self.clock.cur_time(), self.clock.local_time());
        self.send_connection_outbound(flowed, now)?;
        self.pack_slot_census();

        // `CObjectMaint::UseTime` (§3.18): the stub sweep — ForceObjdesc for every
        // stub older than 20 s, reap at 25 s. Item MO1 — `render/lighting.md` §3.9:
        // it runs ONCE PER FRAME inside `SmartBox::UseTime`, ahead of
        // `CPhysics::UseTime` — not on the 500 ms net tick (a stub asked up to 0.5 s
        // late before MO1).
        let maintain = self.session.maintain(now);
        self.emit(&maintain)?;
        self.last_pump = Some(Instant::now());
        // Item LS2 — `Client::UseTime`'s `CLCache::UseTime`: one queue-5 blob per frame
        // (`ui/frontend.md` §3.6.5.1a). Empty unless the front end booted this session.
        let ddd = self.session.ddd_use_time();
        self.emit(&ddd)?;
        for ev in ddd.events {
            self.on_event(&ev)?;
        }
        Ok(())
    }

    /// **Item FT5** — a loop of a tool's own (a probe leg, a capture, `await_portal_space`), which
    /// drives no frame: [`Self::pump_net`] and then the two drains a frame runs around it
    /// (W1, W9i), so the loop sees what it read as it did before the frame shape.
    pub fn pump_net_unframed(&mut self) -> Result<(), String> {
        self.pump_net()?;
        let ui = self.session.ui_queue_use_time();
        self.net_step(ui)?;
        let objects = self.session.smartbox_use_time();
        self.net_step(objects)
    }

    /// The connection layer's datagrams (the walk's, W6's): each counted `Sent` for §6.14, a
    /// RequestRetransmit also `Nak`, then sent.
    fn send_connection_outbound(
        &mut self,
        outs: Vec<crate::Outbound>,
        now: f64,
    ) -> Result<(), String> {
        for out in outs {
            self.link_stats.record(now, Datagram::Sent);
            // Item TW1 — `ui/panels.md` §6.14: the snapshot's NAKed count — our RequestRetransmit
            // (`EnqueueNaks` queues it in `ProcessConnection`; W6 sends it, item FT9).
            // [DERIVED — `ui/panels.md` §6.14 (item TW1): "NAKed" counted per RequestRetransmit
            // datagram; whether retail counts the packet or the ids it names is not stated.]
            if out.what == "RequestRetransmit" {
                self.link_stats.record(now, Datagram::Nak);
            }
            self.last_sent_at = now;
            send(&self.socket, out.to, &out.datagram)?;
        }
        Ok(())
    }

    /// One step of inbound work — a datagram, or a queue's drain (W1 / W5 / W9i, item FT5):
    /// its sends, then its events and the hearers on the same edge.
    pub fn net_step(&mut self, step: crate::Step) -> Result<(), String> {
        self.emit(&step)?;
        for ev in &step.events {
            self.on_event(ev)?;
            self.vivid_hears(ev);
            self.inscription_hears(ev);
            self.well_hears(ev);
            self.combat_text_hears(ev);
            self.targeting_hears(ev);
        }
        // Item PST1 — `remote-objects.md` §3.7: a `0xF74B` / re-create for HIS gid is
        // `set_state` on his body at its arrival, as a creature's word is on hers.
        if let Some(me) = self.session.player_id() {
            if self.session.state_event_pending(me.0) {
                self.apply_player_state_word("0xF74B SetState / a re-create");
            }
        }
        // `ACCWeenieObject::DeclareValid` (`panels.md` §6.21.6) may
        // have matched the split latch against an object this
        // datagram created — the 34th `SetSelectedObject` call site
        // and the only one on an inbound path, and the whole reason
        // the selection ends on the pile a split makes rather than
        // on the stack it came out of. `force = 0`, so if the
        // arriving pile somehow already were the selection nothing
        // happens at all.
        if let Some(id) = self.session.take_split_reselect() {
            self.log(&format!(
                "the split's new pile {id:#010x} arrived — it takes the selection (§6.21.6)"
            ));
            self.set_selected(Some(id));
        }
        // §6.18.1's refresh law, on the same edge: a `0x0197` that
        // shrinks the selected stack repaints the name line.
        self.item_attributes_changed();
        // `panels.md` §6.6.6 item 5: a split-before-sell's pile (item VW2).
        self.vendor_split_pile_arrived();
        // `panels.md` §6.6.7's answer + §6.6.3 item 6 (item VW3).
        self.vendor_answer_tick();
        // Item EXT1 seam 1: after the client's own hearers, the host sees the step.
        self.ext_after_step(&step);
        Ok(())
    }

    /// Send a step's datagrams and count them for the §6.14 averages: every
    /// one is `Sent`; a verbatim answer to the server's NAK is also a
    /// `Retransmit`.
    pub fn emit(&mut self, step: &crate::Step) -> Result<(), String> {
        let now = self.now();
        for out in &step.send {
            self.link_stats.record(now, Datagram::Sent);
            self.last_sent_at = now;
            if out.what == "Retransmit" {
                self.link_stats.record(now, Datagram::Retransmit);
            }
            // Item TW1 — §6.14's NAKed count (a RequestRetransmit, wherever it is emitted).
            if out.what == "RequestRetransmit" {
                self.link_stats.record(now, Datagram::Nak);
            }
            // `--trace-wire` (A·R82): one line per outbound, on the session
            // clock. Instrument only — nothing downstream reads it.
            if self.args.trace_wire {
                println!("[wire {now:9.3}] -> {}", out.what);
            }
        }
        send_step(&self.socket, step)
    }

    /// `gmLinkStatusUI::Update`'s ping half (§6.14 / `messages-outbound.md`
    /// §3.19): while the Link Status window is shown, `0x01E9 RequestPing`
    /// goes out once on the visibility flip and then every 120 s. The message
    /// is empty and so is its `0x01EA` answer — [`LinkStatusClock`] stamps the
    /// send here and times the reply in [`App::on_event`].
    pub fn send_ping_if_due(&mut self) {
        let visible = self.panel_shown(panels::linkstatus::PANEL_ID);
        let now = self.now();
        if !self.link_text.ping_due(now, visible) {
            return;
        }
        let step = self
            .session
            .send_action(&ac_proto::outbound::ActionPayload::RequestPing);
        let _ = self.emit(&step);
    }

    /// Pump the wire until the Link Status ping has answered, or `budget`
    /// elapses. The probe has no frame loop, so it drives the §6.14 clock
    /// itself.
    pub fn await_ping(&mut self, budget: Duration) -> Result<bool, String> {
        let start = Instant::now();
        while start.elapsed() < budget {
            self.send_ping_if_due();
            self.pump_net_unframed()?;
            if self.link_text.ping_ms.is_some() {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(self.link_text.ping_ms.is_some())
    }

    /// **Item DG3c** — the world-space position of the object a type-6/type-8
    /// payload names, for `apply_movement_body`'s bearing (`movement.md` §3.8:
    /// `MoveToObject`/`TurnToObject` build their nodes on the TARGET's own
    /// position — a `TurnToObject` faces the bearing to it, not the packet's
    /// `desired_heading`). The player is `self.driver`, not a session object, so
    /// he is resolved first; every other object from its create. `None` (unknown
    /// gid) is §3.10 row 8's `TurnToHeading` fallback — face the packet heading.
    pub(crate) fn movement_target(
        &mut self,
        body: &ac_proto::movement::MovementBody,
    ) -> Option<crate::movement::MoveTarget> {
        use ac_proto::movement::MovementBody;
        let gid = match body {
            MovementBody::TurnToObject { target_gid, .. }
            | MovementBody::MoveToObject { target_gid, .. } => *target_gid,
            _ => return None,
        };
        // Item MF2 — `movement.md` §3.8.2 (a) / (e)(5): the target's position as its last
        // update gave it — a tracked creature's LIVE (sim) position, the same one every
        // later re-aim hands the approach (`App::retarget_approaches`); the wire's last
        // position only for an object with no body of ours.
        let position = if self.session.player_id().map(|i| i.0) == Some(gid) {
            // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6: before his create
            // `CPhysicsObj::GetObjectA(target)` is null → the unknown-target fallbacks
            // (`apply_movement_body`'s `None`: type 6 → `MoveToPosition` at the packed origin,
            // type 8 → `TurnToHeading` with the packed heading).
            self.body_position()?
        } else if let Some(p) = self.motions.position(gid) {
            p
        } else {
            self.session
                .objects()
                .find(|o| o.gid.0 == gid)
                .and_then(|o| o.position.as_ref().map(placed_position))?
        };
        // Item MV1 — `movement.md` §3.8.2 (c): `CPhysicsObj::MoveToObject` reads the
        // TARGET's own part array once, as the order arrives.
        let (radius, height) = self.part_array_cylinder(gid);
        Some(crate::movement::MoveTarget {
            position,
            radius,
            height,
        })
    }

    /// Fold one inbound event into the live state (the C4.3 movement law +
    /// the chat log + the stance note).
    /// `RecvNotice_PlayerDescReceived` for the panels this arm serves (item LF4).
    pub fn player_desc_received(&mut self) {
        // Item LF4 — the HUD exists before the `0x0013` (`ui/frontend.md` §3.6.5.3
        // item 5), so every panel's `RecvNotice_PlayerDescReceived` runs HERE, at the
        // notice: the spellbook's `UpdateFromPlayerDesc` (`panels.md` §6.4.1), the load
        // subscribers' (`framework.md` §3.18.4), the bar's `UpdateFromPlayerModule`
        // (§6.4.2), the combat mode's PropertyInt 40 at `notify = 0` (§6.11.2), the
        // toolbar's `UpdateAmmoID` (§6.11.8) — the radar's `Init`, the vitals and the
        // stat pages run on their own arms in `on_event`.
        self.spellbook_update_from_player_desc();
        self.load_player_desc_received();
        self.spellbar_update_from_player_module();
        self.spellbar_login_line();
        // `CPlayerModule::OnInitialize` (`render/sky.md` §3.10.1): the module arrived.
        self.enable_weather_from_option();
        // `Handle_PlayerDescription` → ReloadOptions (`panels.md` §6.5.3 item 6): the
        // rows built OFF at `PostInit` are repainted from the store.
        self.reload_options();
        self.apply_property_combat_mode();
        self.update_ammo_id();
    }

    pub fn on_event(&mut self, ev: &Event) -> Result<(), String> {
        // Item UP1: every inbound event is a notice source for the UI's writers.
        self.ui_events += 1;
        // Item OQ1 — `ComponentTracker::AddComponent`'s order is the ARRIVAL order (`panels.md`
        // §6.4.3, item CP2's map): the piles this event's message made the player's own are
        // stamped now, message by message — not at the next HUD compose, which met a whole
        // login's piles in one pass. [DERIVED — several piles one message brings take
        // ascending ids; the order inside one message is not stated.]
        self.components_stamp();
        // Item LF4 — `SmartBox::HandleCreateObject` for the player's own `0xF745`: the body
        // and the square load, before anything else reads this event.
        if let Event::InWorld { .. } = ev {
            self.player_create_arm();
        }
        // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6. Item FX6: the SESSION parks the player's
        // pre-create `0xF748` / `0xF74C` on his stub and replays them after the weenie's
        // `0x0013` run (`Session::handle_object_blob`); what still reaches here with no body is
        // a position-less create's window (`InWorld` waits for the position), held for the
        // body's build as before.
        // Item PCRE2: his in-place re-create's movement is his body's too (§3.10's in-place row).
        let my_create_movement = matches!(ev, Event::CreateMovement { gid, .. }
            if self.session.player_id().map(|i| i.0) == Some(*gid));
        if self.driver.is_none()
            && (my_create_movement
                || matches!(
                    ev,
                    Event::ServerPosition { .. } | Event::ServerMovement { .. }
                ))
        {
            self.held_player_physics.push(ev.clone());
            return Ok(());
        }
        // Item DV1: the item cells' notice source is the inventory's own events.
        if is_item_event(ev) {
            self.item_events += 1;
        }
        if let Some(line) = dropped_line(ev, "world") {
            println!("{line}");
        }
        if let Some(line) = inbound_line(ev) {
            self.log(&line);
        }
        note_server_stance(&mut self.stance, ev);
        // Item RD2 — the radar's contact list is kept by its notices (`panels.md` §6.9.2 /
        // §6.9.9): `Init` on `RecvNotice_PlayerDescReceived`, `AddObject` on the create
        // notice `0x186AE`, removal on `BeingDeleted` `0x186AF`; `OnQualityChanged`
        // re-looks the object it names, or every entry for the player; a fellowship
        // roster mutation raises `ChangeRadarLook` for the ids it touches
        // (`messages-inbound.md` §3.14 item 4).
        match ev {
            Event::PlayerDescription { .. } => self.radar_init(),
            Event::ObjectCreated { gid, .. } => self.radar_add_object(*gid),
            Event::ObjectTornDown { gid, .. } => self.radar_remove_object(*gid),
            Event::QualityUpdate {
                for_player: true, ..
            } => self.radar_relook(None),
            Event::QualityUpdate {
                object: Some(g), ..
            } => self.radar_relook(Some(*g)),
            // [DERIVED — declared, RD2 2] a Fellow event with no subject (a whole-roster
            // event, e.g. a disband) re-looks every entry; §3.14 item 4 names the touched ids.
            Event::Fellow { subject, .. } => self.radar_relook(*subject),
            // Item DDD1 — a refused DAT save (`ui/frontend.md` §3.6.5.1b (a) step 4): retail
            // shows error box 0xCF (`dsError`) and `_exit`s. The box's exact text is UNKNOWN
            // (§2.3.8 (a), same open as 0xCD / 0xCA); acre names the failure and ends.
            Event::DddSaveFatal { dat_file, id } => {
                let text = format!(
                    "A data patch could not be saved (DAT {dat_file:?} id {id:#010x}). \
                     The client cannot continue. [string 0xCF]"
                );
                crate::cmdline::show_error_box(&text);
                crate::play::consolelog::exit(1);
            }
            _ => {}
        }
        // `movement.md` §3.5: a server movement or position can re-apply the
        // player's movement, which asks `InqRunRate` — answer it as of now.
        if matches!(
            ev,
            Event::ServerMovement { .. } | Event::ServerPosition { .. }
        ) {
            self.refresh_player_run_rate();
        }
        // `panels.md` §6.11.2: `OnQualityChanged`'s `PropertyInt 40` arm (item CM1).
        if let Event::QualityUpdate {
            for_player: true,
            property: crate::play::combatmode::PROPERTY_INT_COMBAT_MODE,
            stat: ac_object::enums::StatType::Int,
            ..
        } = ev
        {
            self.apply_property_combat_mode();
        }
        // `panels.md` §6.6.3 item 6: `OnQualityChanged`'s PropertyInt 5 arm (item SD1).
        if let Event::QualityUpdate {
            for_player: true,
            property: crate::play::vendortx::ENCUMBRANCE_VAL,
            stat: ac_object::enums::StatType::Int,
            outcome: ac_object::ApplyOutcome::Applied,
            ..
        } = ev
        {
            self.vendor_burden_quality_changed();
        }
        // `ui/chat.md` §5.4.1 (A·R379): `gmAllegianceUI::OnQualityChanged` (the same body is
        // `OnQualityRemoved`) — the listener `PostInit` registers for the player's InstanceID
        // 0x19 Patron / 0x1A Monarch: a change or a removal of either asks for an update.
        if let Event::QualityUpdate {
            for_player: true,
            property: 0x19 | 0x1A,
            stat: ac_object::enums::StatType::InstanceId,
            outcome: ac_object::ApplyOutcome::Applied,
            ..
        } = ev
        {
            self.allegiance_request_update();
        }
        // The stat pages' `Update` (`ui/panels.md` §6.2; item DD1 stage 2):
        // `RecvNotice_PlayerDescReceived`, a quality the page or one of its rows
        // registered (`types/character.md` §3.7), and `RecvNotice_EnchantmentsChanged`.
        // Run after the arms below (a vital's `BoundsCheck` comes before the change handler).
        let stat_page = stat_page_trigger(ev);
        match ev {
            // `SetAttribute2nd` → `CACQualities::BoundsCheck` (`types/character.md`
            // §3.2 witness 2, §3.3.2): a current vital set above the enchanted,
            // vitae-reduced maximum is set down to it. The `*Level` form's even
            // id is the stated path (§3.4); `slot` s is current id 2s + 2.
            Event::QualityUpdate {
                sheet: Some(ac_character::SheetField::VitalCurrent(slot)),
                ..
            } => {
                self.bounds_check_player_vital(2 * *slot as u32 + 2);
                self.vitals_update();
            }
            // `gmVitalsUI::Update`'s two callers (`types/character.md` §3.3.2, A·R157):
            // `OnQualityChanged` for the player's `Attribute_2nd` 1..6, and
            // `RecvNotice_PlayerDescReceived` (item DD1 stage 2).
            Event::QualityUpdate {
                sheet:
                    Some(ac_character::SheetField::Vital(_) | ac_character::SheetField::VitalInit(_)),
                ..
            }
            | Event::PlayerDescription { .. } => self.vitals_update(),
            // `ClientNet::HandleTimeSynch` → `Timer::set_time` (`render/sky.md` §3.8,
            // `physics/frame.md` §3.4): forward only, the one writer of `cur_time`.
            Event::TimeSync { time } => self.clock.set_time(*time),
            // `ui/contracts.md` §4 (item JN2): stamped with this frame's `cur_time`.
            Event::Contract { event } => {
                let now = self.now();
                self.contracts_notice(event, now);
            }
            // `CLCache::OnServerInterrogation` (`dat/dataid.md` §3.3): bit 0x4 of
            // `m_dwProductID` → `LoadHighResDat`. Clear in every retail capture.
            Event::DddInterrogation(Some(m)) if m.wants_highres() => {
                let dir = self.args.install.clone();
                if self.dats.load_high_res_dat(&dir) {
                    self.log("the server asked for client_highres.dat; it is open in slot 3");
                }
            }
            // `UIPersistantData::RecvNotice_CharacterSet` (§4) — the list keeps
            // arriving in-world, and `gmGamePlayUI::Update` is what reads it
            // there. It goes into the SAME persistant data the selection screen
            // reads, because there is one of it (§4), and the flag is picked up
            // by [`App::tick_flow`] on the frame tick rather than swapping here.
            Event::CharacterSet(cs) => {
                self.flow
                    .persistant_mut()
                    .recv_notice_character_set(cs.clone());
                self.char_set_in_world = true;
                self.log("the character set arrived in-world (§3.4: back to character selection)");
            }
            // §3.21.3's four-byte answer to `0xF653`. Recorded, not acted on:
            // the SET is the edge, not this.
            Event::ExecuteLogOff => {
                self.log("ExecuteLogOff (0xF653) — the server is tearing the session down")
            }
            // `types/appraisal.md` §3.11 — the examination window's whole input.
            Event::Appraisal {
                object, profile, ..
            } => self.set_appraise_info(*object, profile),
            // **Item TP4** — `world/objects.md` §3.8.1: the object's
            // `CPhysicsObj` goes with it. Ours is the `Motions` entry (the
            // simulated body, its sim, its sticky and interpolation state) and
            // the `refused` mark that would otherwise make a re-create with a
            // valid Setup untrackable for ever.
            // Item PH1: and every other holder of the `CPhysicsObj`'s halves —
            // the integrated body, the door, the lost-cell / destruction-queue
            // entry — so a deleted object leaves nothing simulating.
            Event::ObjectTornDown { gid, weenie } => {
                // Item FX1 — `world/objects.md` §3.8: *"no property row, timestamp, placement
                // or physics state survives an ObjectDelete into the re-created object"*. The
                // parts' light state is the physics object's (both paths); the waiting flag
                // (`+0x70`) and the shortcut ghost are the weenie's (the delete only).
                self.world_lights.remove(gid);
                self.hook_lighting.remove(gid);
                // Item FX2 (§3.8.1, A·R412): `CPhysicsObj::Destroy` frees the script and
                // particle managers at the delete — a running script or emitter stops now,
                // not at the next dynamics diff.
                for c in self.effects.object_left(*gid) {
                    self.apply_effect_change(c);
                }
                if *weenie {
                    self.waiting.remove(gid);
                    self.ghosted_shortcuts.remove(gid);
                    self.item_notice();
                }
                // `CPhysicsObj::leave_world +0x5` → `report_collision_end(1)`
                // (`world/portalspace.md` §8.1.2a's census; item TOUCH1): the deleted
                // object's own table emptied and its ends reported before the body goes.
                {
                    let session = &self.session;
                    let mut resolve =
                        |id: u32| crate::play::world::session_object_state(session, id);
                    self.motions.leave_world(*gid, &mut resolve);
                    self.bodies.leave_world(*gid, &mut resolve);
                }
                self.motions.forget(*gid);
                self.bodies.forget(*gid);
                self.doors.forget(*gid);
                self.objmaint.forget(*gid);
                // Item MR2 (`world/memory.md` S2.2 (d)): its part array's links go at the delete.
                self.drop_dyn_record(*gid);
                self.init_defaults.remove(gid);
                // `ACCObjectMaint::DeleteObject` → `SetCorpseDeleted` (panels.md §6.11.6.5).
                self.set_corpse_deleted(*gid);
                // Item SL1: `ObjectBeingDeleted` → `ACCWeenieObject::Remove` (§6.21.5).
                self.selection_object_removed(*gid);
                // `gmSlumlordUI`'s per-object `BeingDeleted` notice (`ui/slumlord.md` §5.3).
                self.slumlord_object_removed(*gid);
            }
            // Item W1 (PU1) — `leave_world`'s `RemoveFromLostCell` +
            // `RemoveObjectToBeDestroyed` (`world/inventory.md` §3.3).
            Event::LeftWorld { gid } => self.objmaint.leave_world(*gid),
            // A·R101 / §3.7.9's second path: `SetPlayerVisualDesc` raises a
            // notice and three UIs answer it. Two of them exist here — the paperdoll's
            // Viewport (`widgets.md` §4.7) and the examination window's avatar
            // (`appraisal.md` §3.16.3) — and both draw the player from a CLONE,
            // which is exactly why the notice exists: the world body follows the
            // directory on the next `rebuild_dynamics_if_due`, the clones do not
            // follow anything unless they are told.
            // Item LT2 — `OnViewContents` opens the window; the server's `0x0052` closes
            // `ClientUISystem`'s ground object (`panels.md` §6.26.6 items 2 / 8).
            Event::GroundContents { container } => self.ground_contents(*container),
            Event::GroundClosedByServer {
                container,
                contents,
            } => self.ground_closed_by_server(*container, contents.clone()),
            // Item SF3: `makeObject`'s `InitDefaults` at the create (`render/particles.md` §3.1).
            Event::ObjectCreated { gid, replacing } => self.object_created(*gid, *replacing),
            Event::PlayerObjDescChanged { .. } => {
                // `RedressCreature` — the paperdoll's one re-dress (§4.7). The examine avatar
                // is not re-dressed: its clone is re-made only by `Init` on an appraisal
                // answer (`types/appraisal.md` §3.16.3, [`Doll::reinit`]; item DV1).
                if let Some(d) = &mut self.doll {
                    d.invalidate();
                }
                // `gmBarberUI::RecvNotice_PlayerObjDescChanged` (`ui/barber.md` §4): while shown,
                // the preview's `Update` again (item BARBER1).
                if self.barber_shown() {
                    self.barber_view_update();
                }
                self.log("0xF625 ObjDescEvent — the player was re-dressed (§3.7.9)");
            }
            // `world/portalspace.md` §8.1.2 step 2 — the arrival bubble, and the
            // only part of `set_hidden` left to do here: the `PhysicsScript` off
            // THIS object's `phstable_id` at the client's own intensity 1.0,
            // played through the one script queue. The word, the children's
            // `NODRAW_PS` and the collision swap are the tree's and are already
            // done. It runs for the player and for every other character in view
            // alike — an observer sees the bubble (§8.1.3: 62,280 of them).
            Event::SetHidden {
                gid, hidden, word, ..
            } => self.set_hidden(gid.0, *hidden, *word),
            // The per-event trace, on EVERY `0xF625` and whatever became of it —
            // the un-equip investigation's whole instrument. It is logged rather
            // than acted on: this lane's job is to discriminate "the revert
            // arrived and we mis-applied it" from "our shard never named the
            // part", and a fix written before that is a guess.
            Event::ObjDescEventSeen(t) => {
                self.log(&t.line());
                self.obj_desc_traces.push((**t).clone());
            }
            Event::ServerPosition { pos } => {
                let ours = self.driver.as_mut().expect(BODY).position();
                // Item SC1 — `SmartBox::TeleportPlayer` (`portals.md` §3.3): the destination
                // after `0xF751` keys the sky cells before the rebuild (§3.10.6.1(g.1) item 4).
                if std::mem::take(&mut self.sky_awaiting_teleport) {
                    self.sky_teleport(ours.objcell.raw(), pos.objcell_id);
                }
                // Item SY1 — `HandleReceivedPosition`'s arms by STAMP (`movement.md` §3.11.2 (j)
                // LOCAL 3): only the force-position arm (`BlipPlayer`) and the teleport arm
                // (`TeleportPlayer`) move the body; the ordinary arm only re-anchors the leash.
                let r = self.driver.as_mut().expect(BODY).on_server_position(pos);
                let teleport = r == ServerReaction::PositionTeleport;
                if teleport || r == ServerReaction::PositionBlip {
                    // Item TP7 — `collision.md` §3.10 (3) (A·R437): `TeleportPlayer` runs
                    // `SetPositionSimple` BEFORE anything loads the destination, so near or far
                    // is asked of the ONE loaded landscape as it stands. Far (the cell not
                    // loaded): the requested position is stored with NO cell and no probe;
                    // the viewer and the cell load follow it, and `reenter_visibility` places
                    // him when the cell loads. Never the old position.
                    let far = teleport
                        && crate::movement::to_typed(pos.objcell_id, pos.origin, pos.quat)
                            .is_some_and(|p| !crate::motions::cell_held(&*self.land.handle(), &p));
                    let moved = if far {
                        self.driver.as_mut().expect(BODY).store_no_cell(pos)
                    } else {
                        let d = self.dats.parts_mut();
                        self.land.ensure_cell_on(
                            d.mesh_cache,
                            d.cells,
                            &mut self.scene.lscape,
                            pos.objcell_id,
                        )?;
                        self.driver
                            .as_mut()
                            .expect(BODY)
                            .set_landscape(self.land.handle());
                        // Item PB3 — `collision.md` §3.10: both arms are `SetPositionSimple(pos,
                        // 1)`, flags `0x1012` — the canon sliding placement (`MoveDriver::adopt`);
                        // TP7: on a NEAR destination only, its cell already loaded.
                        self.driver
                            .as_mut()
                            .expect(BODY)
                            .adopt(pos)
                            .map_err(|e| format!("adopting a server position: {e}"))?
                    };
                    if moved {
                        // `camera.md` §3.12: `PlayerPositionUpdated` snaps on a teleport
                        // (`TeleportPlayer`, `FLT_MAX`), and on a blip only past
                        // `GetAutonomyBlipDistance`; a smaller blip is lerped like anything else.
                        if teleport || self.driver.as_mut().expect(BODY).blip_snaps() {
                            self.camera_snap_to_player();
                        }
                        if teleport {
                            // `TeleportPlayer`: velocity := 0 (§3.11.2 (j) LOCAL 3).
                            self.driver.as_mut().expect(BODY).teleport_stop();
                            // Item FX17 — `PlayerPositionUpdated(1, FLT_MAX)` → `teleport_hook`
                            // (`remote-objects.md` §5), near and far: the shard's approach from a
                            // Use dies here, so it never steers him on after the arrival.
                            let states = self.player_table_states();
                            let mut resolve = |id: u32| states.get(&id).copied();
                            self.driver
                                .as_mut()
                                .expect(BODY)
                                .teleport_hook(&mut resolve)
                                .map_err(|e| format!("teleport_hook: {e}"))?;
                            self.log_player_collision_reports("teleport_hook");
                            // Item OUTB1 — `messages-outbound.md` §3.7.4.2: retail's teleport arm
                            // calls no `0x00A1` sender; the two `gmSmartBoxUI::UseTime` sites
                            // (`App::tick_portal_space`) are the only ones.
                            // `PlayerPositionUpdated`'s teleport arm → `teleport_hook` →
                            // `ACCmdInterp::PlayerTeleported` (`physics/movement.md` §3.9.1
                            // (e) #6): `SetAutoRun(0, 1)` — the line and a re-apply if it
                            // was on — then `SendMovementEvent`, one `0xF61C`.
                            self.player_teleported();
                            self.log(&format!(
                                "== teleported to block {:#06x}",
                                pos.objcell_id >> 16
                            ));
                            // Item DC1 — `render/camera.md` §3.13.2: a part's block
                            // term is its object's CURRENT cell against the viewer's.
                            // The device holds the player's slot in the block it was
                            // uploaded in, so this frame's dynamics tick runs (the
                            // replace uploads him in the new block) BEFORE
                            // `pose_player_body` composes his body — never a pose
                            // against the departed world's block.
                            self.dyn_dirty = true;
                        }
                    }
                }
                // §3.11.2 (j) LOCAL 3 (item LH1): the leash, armed by the teleport arm (after
                // `TeleportPlayer` moved the body) and the ordinary arm — never by the blip
                // arm, which returns before it, nor by a stale message.
                let leashed = teleport || r == ServerReaction::PositionOrdinary;
                if let Some(d) = leashed
                    .then(|| self.driver.as_mut().expect(BODY).leash_received(pos))
                    .flatten()
                {
                    let c = self.driver.as_mut().expect(BODY).sim.obj.constraint;
                    self.log(&format!(
                        "leash: ConstrainTo the received position — start distance {d:.3} m, start {} / max {} m",
                        c.start, c.max
                    ));
                }
            }
            Event::ServerMovement { event, .. } => {
                // §3.8's target tracking, in the one-shot form this client can
                // give it: the named object's placed origin, when its create
                // is known. A type 8 answering a door Use arrived with heading
                // 0.0 (run 4) — the body must face the DOOR, not north (DG3c: the
                // same resolver the creature path uses, player included).
                let target = self.movement_target(&event.payload.body);
                // Item MV1 — `movement.md` §3.8.2 (c): the MOVER's cylinder is its own
                // part array's; the driver's body carries the player's.
                if let Some(me) = self.session.player_id().map(|i| i.0) {
                    self.driver.as_mut().expect(BODY).sim.obj.part_array = self.part_array_of(me);
                }
                let r = self
                    .driver
                    .as_mut()
                    .expect(BODY)
                    .on_server_movement_toward(event, target);
                if matches!(
                    r,
                    ServerReaction::ServerControl | ServerReaction::ServerWalkSuppressed
                ) {
                    // `LoseControlToServer` (`physics/movement.md` §3.9.1 (e) #7): the driver's
                    // flag is set by `on_server_movement_toward`; `SetAutoRun(0, 0)` and
                    // `FinishJump` here (item PCRE2: the `FinishJump` was owed).
                    self.lose_control_to_server("a server movement");
                }
                if r == ServerReaction::ServerWalkSuppressed {
                    // `--probe-door-control`: the walk was consumed and NOT run.
                    // Still `LoseControlToServer` from the wire's side, so the
                    // latch is set exactly as it would be for an applied one.
                    self.server_control = true;
                    let (n, last) = self.driver.as_mut().expect(BODY).server_walks_suppressed();
                    println!(
                        "DOOR: server movement (type {}) SUPPRESSED — control mode withheld \
                         it from the body ({n} so far; target {})",
                        event.payload.movement_type,
                        match last {
                            Some(Some(gid)) => format!("{gid:#010x}"),
                            _ => "a position".to_string(),
                        }
                    );
                }
                if r == ServerReaction::ServerControl {
                    self.server_control = true;
                    // Item C2: a type-0 payload's ACTIONS, issued into the body's
                    // motion path — the log-off's `LogOut 0x1000011E` is one
                    // (`world/portalspace.md` §8.1.4a). Named so the run log
                    // shows the field the A1-era decoder threw away.
                    let (issued, echoed) = self.driver.as_mut().expect(BODY).last_actions_issued();
                    if !issued.is_empty() {
                        let list: Vec<String> = issued
                            .iter()
                            .map(|(c, s)| format!("{c:#010x} @ {s}"))
                            .collect();
                        self.log(&format!(
                            "server movement: {} action(s) issued through the motion table: [{}] (echoes consumed so far: {echoed})",
                            list.len(),
                            list.join(", ")
                        ));
                    }
                    // Not an anomaly — `movement.md` §3.10 says a non-autonomous
                    // payload is APPLIED, and this is how retail's walk-to-the-
                    // item happens (board defect 28(a)). Name what arrived, so a
                    // console reader can tell an approach from a rubber-band.
                    self.log(&format!(
                        "server movement (type {}) applied: {}",
                        event.payload.movement_type,
                        match &event.payload.body {
                            // Item MF2: the wire's MovementParameters on every player
                            // MoveTo — CanCharge 0x10 / FailWalk 0x20 are carried, not
                            // read — and the distance to the target as the order lands.
                            ac_proto::movement::MovementBody::MoveToObject {
                                target_gid,
                                params: p,
                                my_run_rate,
                                ..
                            } => format!(
                                "approach {target_gid:#010x} — bitfield {:#x} (CanCharge {}, FailWalk {}, UseFinalHeading {}, Sticky {}), distance_to_object {}, min {}, fail_distance {}, speed {}, walk_run_threshhold {}, desired_heading {}, my_run_rate {my_run_rate}, distance {:.2} m",
                                p.bitfield,
                                p.bitfield & 0x10 != 0,
                                p.bitfield & 0x20 != 0,
                                p.bitfield & 0x40 != 0,
                                p.bitfield & 0x80 != 0,
                                p.distance_to_object,
                                p.min_distance,
                                p.fail_distance,
                                p.speed,
                                p.walk_run_threshhold,
                                p.desired_heading,
                                target
                                    .as_ref()
                                    .map_or(f32::NAN, |t| self.driver.as_ref().expect(BODY).position().distance(&t.position)),
                            ),
                            ac_proto::movement::MovementBody::MoveToPosition { target, .. } =>
                                format!("move to {:?}", target.origin),
                            ac_proto::movement::MovementBody::TurnToHeading { params } =>
                                format!("turn to {}", params.desired_heading),
                            // Board defect 70. The heading is the payload's own field,
                            // not the params' — see `MoveDriver::apply_server_payload`
                            // for the corpus measurement that says so.
                            ac_proto::movement::MovementBody::TurnToObject {
                                target_gid,
                                desired_heading,
                                ..
                            } => {
                                // The (3) measurement: the heading the server
                                // names against the bearing from the body to
                                // where THIS client places the object — the
                                // create's position — and to where it draws it
                                // (the same frame, `scene::world_frame`).
                                let me = self.driver.as_ref().expect(BODY).position();
                                let placed = self
                                    .session
                                    .objects()
                                    .find(|o| o.gid.0 == *target_gid)
                                    .and_then(|o| o.position.as_ref().map(placed_position));
                                match placed {
                                    Some(p) => {
                                        let to = me.get_offset(&p);
                                        let bearing = me.heading(&p);
                                        let d = (bearing - desired_heading).rem_euclid(360.0);
                                        format!(
                                            "turn to face {target_gid:#010x} at {desired_heading:.1}°; \
                                             bearing from the body to that object's placed \
                                             origin {:#010x} ({:.2}, {:.2}, {:.2}) is {bearing:.1}° \
                                             ({:.1}° apart, {:.2} m away)",
                                            p.objcell.raw(),
                                            p.frame.origin.x,
                                            p.frame.origin.y,
                                            p.frame.origin.z,
                                            d.min(360.0 - d),
                                            to.truncate().length()
                                        )
                                    }
                                    None => format!(
                                        "turn to face {target_gid:#010x} at {desired_heading:.1}° \
                                         (object not placed on this client)"
                                    ),
                                }
                            }
                            ac_proto::movement::MovementBody::InterpretedState {
                                state, ..
                            } => format!(
                                "interpreted state style {:?} forward {:?} @ {}",
                                state.style_index,
                                state.forward_index,
                                state.forward_speed_or_default()
                            ),
                        }
                    ));
                    if let Some(e) = self.driver.as_mut().expect(BODY).take_apply_error() {
                        self.log(&format!("!! applying that movement failed: {e}"));
                    }
                }
            }
            // Item LC1: the drain's send is already in the step being emitted.
            Event::LoginCompleteRetried => {
                self.log("-> 0x00A1 LoginComplete — sent by the drain (§3.7.4.3)");
                // The notification succeeded: its `SetDisplayInventory` (item LI1).
                self.set_display_inventory();
            }
            Event::PlayerTeleport { .. } => {
                // `HandlePlayerTeleport` writes three words and NO stamp (`portalspace.md`
                // §3.2): the destination's newer `TELEPORT_TS` is what selects `TeleportPlayer`
                // (item SY1). `HandlePlayerTeleport`: `waiting_for_teleport = 1` (`portals.md` §3.3) — the
                // next destination position is `TeleportPlayer` (item SC1).
                self.sky_awaiting_teleport = true;
            }
            // `panels.md` §6.27.5: the title panel's three notices (item TI1).
            Event::Title { event, .. } => self.titles_notice(event),
            // `messages-inbound.md` §3.10.5 / `render/particles.md` §3.2: the server's spell
            // effects on objects (item SF1).
            Event::CastEffect { effect, .. } => self.cast_effect(effect),
            // `CM_Admin::DispatchUI_Environs` → `Handle_Admin__Environs` (§3.23, item SN4).
            Event::AdminEnvirons { v } => self.handle_admin_environs(*v),
            // `Handle_Character__QueryAgeResponse` (`ui/chat.md` §3.10.1, item CQ2).
            Event::QueryAge { name, age } => self.query_age_response(name, age),
            Event::Book(ev) => self.recv_book_event(ev),
            // `panels.md` §6.30: `RecvNotice_UpdateFriendsList` off the session's queue (FR1).
            Event::Friends { .. } => self.friends_drain(),
            // `panels.md` §6.7 / `messages-inbound.md` §3.17: the trade panel's notices (TR1).
            Event::Trade { event, applied, .. } => self.trade_notice(event, applied),
            // `messages-inbound.md` §3.8.3 (item OL1): `AddContentsToDestructionQueue` →
            // `CObjectMaint::AddObjectToBeDestroyed` per id, due 25 s from now; the due
            // delete is `Session::delete_object` (`objmaint::run`). [DERIVED — §3.8.3 says
            // "queued for destruction" without the call; the queue's one stated filer is
            // `AddObjectToBeDestroyed` (25.0 s), item FX6.]
            Event::DestructionQueued { ids } => {
                let now = self.now();
                for id in ids {
                    self.objmaint.add_object_to_be_destroyed(*id, now);
                }
            }
            // `messages-inbound.md` §3.8.6: `ServerSaysAttemptFailed`'s line (item CT3).
            Event::AttemptFailed {
                request,
                object,
                reason,
            } => self.server_says_attempt_failed(*request, *object, *reason),
            // `panels.md` §6.6.2 / `messages-inbound.md` §3.16.4: `OpenVendor` (item VW1).
            Event::Vendor { info, outcome, .. } => self.vendor_notice(info, outcome),
            // `panels.md` §6.4.1: the spell-added / spell-removed notices (item SP1).
            Event::Magic {
                spellbook: Some(change),
                ..
            } => self.spellbook_notice(*change),
            Event::Chat {
                received: Received::Line(l),
                ..
            } => {
                // `ui/chat.md` §3.8.1 side call 1: `0x023` / `0x037`–`0x039` →
                // `SetGroundObject(0, true)` BEFORE the line (item LT1).
                if let ac_social::Destination::Failure {
                    code: 0x023 | 0x037 | 0x038 | 0x039,
                } = l.to
                {
                    self.set_ground_object(0, true);
                }
                // `ui/chat.md` §3: every rendered line ends in the ONE funnel;
                // `0x0004 PopUpString` is a modal dialog and never the log (§3.10).
                if let Some(s) = &l.scroll {
                    let (text, chat_type, window) = (s.text.clone(), s.chat_type, s.window);
                    self.add_text_to_scroll(&text, chat_type, window);
                    // A case's further `AddTextToScroll` calls (§3.8.1's `0x53B`).
                    for a in l.also.clone() {
                        self.add_text_to_scroll(&a.text, a.chat_type, a.window);
                    }
                } else if l.to == ac_social::Destination::PopUp {
                    self.pop_up_string(&l.text.text());
                }
            }
            // `ui/chat.md` §5.4.1: the talk-focus mask's other writers — Allegiance (7)
            // from `0x0295`'s first word.
            Event::Chat {
                received: Received::RoomsUpdated(t),
                ..
            } => {
                self.recv_chat_room_tracker(t.rooms[0]);
            }
            // `gmSquelchUI::RefreshSquelchDisplay` → `UpdateButtons` (`panels.md` §6.29).
            Event::Chat {
                received: Received::SquelchInstalled,
                ..
            } => self.squelch_refresh(),
            // `chat.md` §3.8.1 side call 2: `0x4B8`–`0x4BA` → `gmAbuseUI`.
            Event::Chat {
                received: Received::Silent { code },
                ..
            } => self.abuse_report_response(*code),
            // Fellows (3) from the fellowship band.
            Event::Fellow {
                opcode,
                applied,
                event,
                ..
            } => {
                self.fellowship_talk_focus(*opcode, *applied);
                // `gmFellowshipUI`'s handlers → `Update` → `UpdateFellowSelection` (§6.5.1).
                self.fellowship_panel_hears(event, *applied);
            }
            // `0x027A AllegianceLoginNotification` → `gmAllegianceUI::RecvNotice_AllegianceLogin`
            // (`net/messages-inbound.md` §3.15.2, `ui/panels.md` §6.10.2 item 8, item OP5): the id
            // looked up in the STORED tree — nothing for a character the last `0x0020` did not
            // carry — and "<full name> is logged in." / "… has logged out." at chat type 0,
            // the full name `AllegianceData::GetFullName`'s rank title + name (§3.15.2.1,
            // item HSLIST1). No option is read (Show Allegiance Logons is the server's
            // filter); the `LoggedIn` bit is not refreshed.
            Event::Allegiance { opcode, event, .. } if *opcode == 0x027A => {
                if let ac_proto::allegianceevents::AllegianceEvent::LoginNotification {
                    character,
                    logged_in,
                } = event.as_ref()
                {
                    let name = self
                        .session
                        .allegiance()
                        .tree()
                        .and_then(|t| t.data(ac_types::ObjectId(*character)))
                        .map(|n| ac_social::allegiance_full_name(&n.data));
                    if let Some(name) = name {
                        let line = if *logged_in != 0 {
                            format!("{name} is logged in.")
                        } else {
                            format!("{name} has logged out.")
                        };
                        self.add_text_to_scroll(&line, 0, 0);
                    }
                }
            }
            // `0x027C AllegianceInfoResponse` → `Handle_Allegiance__AllegianceInfoResponseEvent`
            // (`net/messages-inbound.md` §3.15.2.1, A·R527, item HSLIST1): display-only — the
            // `@allegiance info` lines off the message's OWN profile, each through the funnel
            // at chat type 0; nothing when the asked character is not in it.
            Event::Allegiance { opcode, event, .. } if *opcode == 0x027C => {
                if let ac_proto::allegianceevents::AllegianceEvent::InfoResponse {
                    character,
                    profile,
                } = event.as_ref()
                {
                    let lines = ac_social::allegiance::info_response_lines(
                        ac_types::ObjectId(*character),
                        profile,
                    );
                    for line in lines {
                        self.add_text_to_scroll(&line, 0, 0);
                    }
                }
            }
            // Patron / Monarch / Vassals (4–6) from `gmAllegianceUI::Update` on `0x0020`.
            Event::Allegiance { opcode, .. } if *opcode == 0x0020 => {
                self.allegiance_ui_update();
            }
            // `0x0003 AllegianceUpdateAborted` → `RecvNotice_AllegianceUpdateAborted`
            // = `if (m_bAwaitingUpdate) Update()` (`ui/chat.md` §5.4.1, U79): the reason
            // word is dropped, and `Update` re-derives rows 4 / 5 / 6 from the profile
            // the allegiance system already holds (the last `0x0020`'s; the
            // constructor's empty one → all three false). An abort while nothing is
            // awaited does nothing.
            Event::Allegiance { opcode, .. } if *opcode == 0x0003 => {
                if self.allegiance_awaiting_update {
                    self.allegiance_ui_update();
                }
            }
            // `ClientUISystem::Handle_Character__ConfirmationRequest` type 1 →
            // `SendNotice_SwearAllegianceRequest(name, context)` (`panels.md` §6.5.2 item 6,
            // `types/enums.md` §10.5), and `0x0276`'s abort (§6.5.2 item 5) — item AL1.
            // Item EXT33: a host may answer the question first; then no dialog opens.
            Event::Interact { event, .. }
                if matches!(event.as_ref(), InteractEvent::ConfirmationRequest { kind, context, text }
                    if self.host_answers_confirmation(*kind, *context, &text.text())) => {}
            Event::Interact { event, .. } => match event.as_ref() {
                InteractEvent::ConfirmationRequest {
                    kind,
                    context,
                    text,
                } if *kind == crate::play::allegiance::ALLEGIANCE_SWEAR_CONFIRM => {
                    let name = text.text().to_string();
                    self.recv_swear_allegiance_request(&name, *context);
                }
                // Type 4 → `gmFellowshipUI::RecvNotice_FellowshipRequest` (`panels.md` §6.19.1
                // (c)) — item CD2. The text is the inviter's name.
                InteractEvent::ConfirmationRequest {
                    kind,
                    context,
                    text,
                } if *kind == ac_proto::interact::confirmation::FELLOWSHIP_RECRUIT => {
                    let name = text.text().to_string();
                    self.recv_fellowship_request(&name, *context);
                }
                // Types 2 / 3 / 5 / 6 / 7 → the five `CM_Character::SendNotice_*_Confirmation
                // Request` notices → `gmGamePlayUI::MakeGameplayConfirmationDialog`
                // (`panels.md` §6.19, §6.19.1 (b), `types/enums.md` §10.5) — items CD1 / CD2.
                InteractEvent::ConfirmationRequest {
                    kind,
                    context,
                    text,
                } if crate::play::confirm::is_gameplay_confirmation(*kind) => {
                    let text = text.text().to_string();
                    self.make_gameplay_confirmation(*kind, *context, &text);
                }
                // `0x0276` → `SendNotice_AbortConfirmationRequest`, whose two listeners are the
                // allegiance panel and `gmGamePlayUI` — never the fellowship panel
                // (`panels.md` §6.19.1 (a) / (d), item CD2).
                InteractEvent::ConfirmationDone { kind, context } => {
                    self.recv_abort_confirmation_request(*kind, *context);
                    self.gameplay_abort_confirmation(*kind, *context);
                }
                // `0x021D HouseProfile` → `SendNotice_UpdateHouseProfile` (notice `0x4DD229`)
                // → `gmSlumlordUI::RecvNotice_UpdateHouseProfile` (`ui/slumlord.md` §1) — the
                // ONLY thing that opens the slumlord panel (item HP1).
                InteractEvent::HouseProfile { slumlord, profile } => {
                    self.recv_update_house_profile(*slumlord, profile);
                }
                // `0x0226` / `0x0259` → one handler → `SendNotice_FailedHouseTransaction`
                // (`0x4DD226`): the panel re-queries the lord (`ui/slumlord.md` §8, HP1).
                // …and `gmMapUI::RecvNotice_FailedHouseTransaction` zeroes the house dot
                // (`ui/map.md` §3.4, item MP1).
                // …and `gmHouseUI::RecvNotice_FailedHouseTransaction` drops its copy: the
                // no-house page, whatever the value (`ui/house.md` §3.2, item HT1).
                InteractEvent::HouseStatus { status } => {
                    self.recv_failed_house_transaction(0x0226, *status);
                    self.map_failed_house_transaction();
                    self.house_recv_failed_house_transaction();
                }
                InteractEvent::HouseTransaction { result } => {
                    self.recv_failed_house_transaction(0x0259, *result);
                    self.map_failed_house_transaction();
                    self.house_recv_failed_house_transaction();
                }
                // `0x0225 HouseData` → `SendNotice_UpdateHouseData` (`0x4DD225`) →
                // `gmMapUI::RecvNotice_UpdateHouseData` (`ui/map.md` §3.4, item MP1) and
                // `gmHouseUI::RecvNotice_UpdateHouseData` (`ui/house.md` §3.2, item HT1).
                InteractEvent::HouseData(d) => {
                    self.map_update_house_data(d);
                    self.house_recv_update_house_data(d);
                }
                // `0x0227` / `0x0228` → `0x4DD227` / `0x4DD228`: the House page alone
                // (`ui/house.md` §3.1's table, item HT1).
                InteractEvent::UpdateRentTime { rent_time } => {
                    self.house_recv_update_rent_time(*rent_time);
                }
                InteractEvent::UpdateRentPayment { payments } => {
                    self.house_recv_update_rent_payment(payments);
                }
                // `0x0257 UpdateHAR` → `HAR::Dump(text, roommates = false)` → the wide
                // funnel `AddTextToScroll(text, 0, 1, 0)` (`physics/collision.md`
                // §3.16.8, item HB1) — the one piece of barrier text; a refusal prints
                // nothing.
                InteractEvent::UpdateHAR(har) => {
                    let text = ac_world_interact::interact::har_dump_text(har, false);
                    self.add_text_to_scroll(&text, 0, 0);
                }
                // `0x0271 AvailableHouses` → `Handle_House__Recv_AvailableHouses` →
                // `DisplayListOfCoords` (`net/messages-inbound.md` §3.18.7.1, A·R527, item
                // HSLIST1): the `@hslist` lines — the count from the TRAILING word, one
                // coordinate line per entry in wire order (none for apartments), the
                // 400-overflow line — each through the funnel at chat type 0.
                InteractEvent::AvailableHouses {
                    house_type,
                    houses,
                    num_available,
                } => {
                    let lines = ac_world_interact::interact::available_houses_lines(
                        *house_type,
                        houses,
                        *num_available,
                    );
                    for line in lines {
                        self.add_text_to_scroll(&line, 0, 0);
                    }
                }
                _ => {}
            },
            // Item NW1 — the session answers with its own `{0, 0}` and removes the slot on
            // the next pass (`net/session.md` §3.2 / §3.8); the removal is
            // `Event::ConnectionRemoved` (item NW2).
            Event::Disconnect { conn, reason } => {
                self.link.set_connected(false);
                self.log(&format!(
                    "disconnected [{conn:?}] stringID={:#x} tableID={}",
                    reason.string_id, reason.table_id
                ));
            }
            // Item NW2 — `RecvNotice_ServerDied` (`ui/frontend.md` §3.4.2): the slot the
            // server was on is gone → DISCONNECTED with *"The connection to the server has
            // been lost!"*, behind its guard.
            // [DERIVED — `ui/frontend.md` §3.4 (item NW2): `ClientNet::RemoveConnection` is a caller of
            // `RecvNotice_ServerDied`; its condition is not stated — ours raises it for the logon /
            // current server's slot (U144's `LogOffServer` condition).]
            Event::ConnectionRemoved { server_lost, .. } => {
                if *server_lost {
                    let text = self.connection_lost_text();
                    let queued = self.flow.recv_notice_server_died(text);
                    self.leave_for_disconnected(queued);
                }
            }
            // Item NW2 — `Handle_AccountBooted` (`messages-inbound.md` §3.5.3, `ui/frontend.md`
            // §3.4.2): DISCONNECTED with the text, unguarded; no net call, no reconnect.
            Event::AccountBooted { text } => {
                self.log(&format!("0xF7DC AccountBooted: {text}"));
                let queued = self
                    .flow
                    .queue_ui_mode_with_error(crate::flow::mode::DISCONNECTED, text.clone());
                self.leave_for_disconnected(queued);
            }
            // Item NW3 — `Handle_AccountBanned` (`messages-inbound.md` §3.5.3, A·R413): the same
            // queue with its own text; no net call, no reconnect.
            Event::AccountBanned { text } => {
                self.log(&format!("0xF7C1 AccountBanned: {text}"));
                let queued = self
                    .flow
                    .queue_ui_mode_with_error(crate::flow::mode::DISCONNECTED, text.clone());
                self.leave_for_disconnected(queued);
            }
            // Item NW1 — `Net_WorldConnectionError` (`session.md` §3.6): the referral gave up.
            Event::WorldConnectionError => {
                self.log("Net_WorldConnectionError: the world server never answered the referral");
            }
            Event::CharacterError { error } => {
                self.fatal = Some(format!("character error {error:#010x}"));
            }
            // §6.14 `RecvNotice_Ping`: the reply is empty, so the arrival time
            // IS the measurement — `now − m_lastPingRequestTime`.
            Event::ReturnPing => {
                let now = self.now();
                self.link_text.recv_ping(now);
            }
            // Item PSTORM1 — `ClientUISystem::Handle_Misc__PortalStorm*` (`messages-inbound.md`
            // §3.19): the level notice (§6.12's lamp: `Update` > 0 → 1 + the warning stamp,
            // else 0xD), then the handler's literal line at `0x1A`. `SendNotice_PlayerPortalStormed`
            // (0x02CB) has no listener the specs name. Item PSTORM2 (§3.19, A·R466): Brewing /
            // Imminent play `PS_PortalStorm` (0x73) on the player's own physics object at 0.0 /
            // 1.0 — skipped when there is none; the other two play nothing.
            // Item BARBER1 — `RecvNotice_StartBarberNotice` (`ui/barber.md` §1): the one thing
            // that shows the barber.
            Event::StartBarber(words) => self.barber_start(*words),
            Event::PortalStorm(notice) => {
                let level = notice.level();
                self.portal_storm_update(level);
                self.log(&format!("portal storm {notice:?}: level {level}"));
                if let (Some(intensity), Some(player)) =
                    (notice.script_intensity(), self.session.player_id())
                {
                    self.play_script_type(
                        player.0,
                        crate::PortalStormNotice::PS_PORTAL_STORM,
                        intensity,
                        "PS_PortalStorm",
                    );
                }
                self.add_text_to_scroll(notice.line(), crate::PortalStormNotice::CHAT_TYPE, 0);
            }
            // `CPlayerSystem::RecvNotice_ServerSaysMoveItem` re-enters the two
            // gestures that could not complete in one round trip: §3.14.5's
            // unblock cascade and §6.20.5's pick-up-then-shortcut.
            Event::ItemAnswer {
                answer,
                cleared_gate,
                ..
            } => {
                // The wire half of the placement diagnosis: `0x0022` is the only
                // answer that carries a slot index, and it is the one a drop into a
                // container comes back as.
                if let ac_proto::answers::ItemAnswer::ServerSaysContainId {
                    item,
                    container,
                    placement,
                    ..
                } = answer.as_ref()
                {
                    self.last_contain = Some((*item, *container, *placement));
                    self.log(&format!(
                        "<- 0x0022 {item:#010x} into {container:#010x} at placement {placement}"
                    ));
                    // `panels.md` §6.20.7 (d)/(e) (A·R322, item GS2): the notice's one
                    // `SetSelectedObject(0, 0)` — the selected item moved into a container
                    // that is neither the player's, the open ground container, nor the trade
                    // partner. A ground drop (`0x019A`, container 0), a wield and a move
                    // between the player's own packs keep the selection.
                    let partner = self
                        .session
                        .trade_window()
                        .map(|w| w.trade.partner)
                        .unwrap_or(0);
                    let (item, container) = (*item, *container);
                    let selected = self.selected.as_ref().map(|(g, _)| *g) == Some(item);
                    let player = self.session.player_id().map(|p| p.0).unwrap_or(0);
                    if selected
                        && container != 0
                        && container != player
                        && !self.owned_by_player(container)
                        && container != self.ground.window
                        && container != partner
                    {
                        self.log(&format!(
                            "selection {item:#010x} handed into {container:#010x} — cleared (§6.20.7 (d))"
                        ));
                        self.set_selected(None);
                    }
                }
                // `ui/panels.md` §6.20.8 clear item 3 (item GS3): `ACCWeenieObject::ServerSaysMoveItem`
                // / `ServerSaysAttemptFailed` zero the item's waiting flag and every list the move
                // (or the refusal) touches rebuilds — its pending cell goes with the flush.
                // Only for an object the client holds: a split's `0x0022` names the NEW stack
                // before its create, and `ServerSaysMoveItem` on no object does nothing.
                let held = |app: &Self, o: u32| app.session.inventory().get(o).is_some();
                {
                    use ac_proto::answers::ItemAnswer as A;
                    match answer.as_ref() {
                        A::ServerSaysContainId {
                            item, container, ..
                        } if held(self, *item) => {
                            self.set_waiting(*item, false);
                            self.rebuild_lists_for(*item, Some(*container));
                        }
                        A::WieldObject { item, .. } if held(self, *item) => {
                            self.set_waiting(*item, false);
                            self.rebuild_lists_for(*item, None);
                        }
                        // A removed object is gone from the model by now; its lists still flush.
                        A::RemoveObject { object } | A::PutObjectIn3D { object } => {
                            self.set_waiting(*object, false);
                            self.rebuild_lists_for(*object, None);
                        }
                        A::ServerSaveFailed { object, .. } if held(self, *object) => {
                            self.set_waiting(*object, false);
                            self.rebuild_lists_for(*object, Some(*object));
                        }
                        // `ServerSaysSetStackSize` clears the flag and redraws; no rebuild.
                        A::SetStackSize { object, .. } => self.set_waiting(*object, false),
                        _ => {}
                    }
                }
                // Item SL1: `ServerSaysRemove` is a bare `JMP` into
                // `ACCWeenieObject::Remove` (`panels.md` §6.21.5, §6.22.8).
                if let ac_proto::answers::ItemAnswer::RemoveObject { object } = answer.as_ref() {
                    self.selection_object_removed(*object);
                    self.slumlord_object_removed(*object);
                }
                // Item LT2 — `panels.md` §6.26.6: every `0x0196`'s contents leave the
                // destruction queue; the four moves reach the two ground listeners — and
                // the toolbar (item HOTDEL1): §6.22.9's four answers broadcast on EVERY
                // arrival, gate or no gate, so a give, a sale or a server-side move is heard.
                {
                    use ac_proto::answers::ItemAnswer as A;
                    match answer.as_ref() {
                        A::ViewContents {
                            container,
                            contents,
                        } => {
                            let ids: Vec<u32> = contents.items.iter().map(|c| c.iid).collect();
                            self.view_contents_unqueue(&ids);
                            // A diagnostic, once per new filing (process-wide is enough: one
                            // session per process).
                            static SEEN: std::sync::atomic::AtomicU32 =
                                std::sync::atomic::AtomicU32::new(0);
                            let n = self.session.inventory().contents_on_stand_in();
                            if SEEN.swap(n, std::sync::atomic::Ordering::Relaxed) != n {
                                self.log(&format!(
                                    "inventory: 0x0196 contents of {container:#x} ({} items) arrived before its create; filed on the stand-in (#{n})",
                                    ids.len()
                                ));
                            }
                        }
                        A::ServerSaysContainId {
                            item, container, ..
                        } => {
                            self.ground_move_notice(*item, *container);
                            self.sweep_lost_shortcuts(*item);
                        }
                        A::WieldObject { item, .. } => {
                            self.ground_move_notice(*item, 0);
                            self.sweep_lost_shortcuts(*item);
                        }
                        A::RemoveObject { object } | A::PutObjectIn3D { object } => {
                            self.ground_move_notice(*object, 0);
                            self.sweep_lost_shortcuts(*object);
                        }
                        // `panels.md` §6.34.7 (item SV1): the `0x02B4` printer.
                        A::SalvageOperationsResult {
                            skill,
                            not_salvagable,
                            results,
                            aug_bonus,
                        } => {
                            self.log(&format!(
                                "<- 0x02B4 SalvageOperationsResult skill {skill}, {} result(s),                                  {} not salvagable, aug {aug_bonus}",
                                results.items.len(),
                                not_salvagable.items.len()
                            ));
                            let (skill, aug) = (*skill, *aug_bonus);
                            let ns = not_salvagable.items.clone();
                            let rs = results.items.clone();
                            self.salvage_operations_result(skill, &ns, &rs, aug);
                        }
                        _ => {}
                    }
                }
                // §3.14.9's gate is on the BLOCKER's own move, so the notice has to
                // carry which object it is about — `clears_for` is that id.
                if *cleared_gate {
                    if let Some(object) = answer.clears_for() {
                        self.on_item_answer_settled(object);
                    }
                }
            }
            // Item DR1 — `physics/animation.md` §3.19 step 6: a re-create of a held
            // door whose movement passed the stamp gates is the door's new command,
            // played from where it stands (it is in a cell, so the link is kept).
            // Item PCRE2 — every held object (§3.10 ¶"Which path a carrier takes", the
            // in-place row): the player's through his driver's 6-arg `SetObjectMovement`
            // (both gates, an autonomous payload consumed), the answer DISCARDED — no
            // `LoseControlToServer`; a tracked creature's through her own queue, the same
            // `unpack_movement` body a `0xF74C` takes (gated in the session).
            Event::CreateMovement {
                gid,
                forward_index,
                event,
            } => {
                if let Some(event) = event {
                    let target = self.movement_target(&event.payload.body);
                    if my_create_movement {
                        // Item MV1 — `movement.md` §3.8.2 (c): the mover's own cylinder.
                        let me = self.part_array_of(*gid);
                        let d = self.driver.as_mut().expect(BODY);
                        d.sim.obj.part_array = me;
                        let r = d.on_in_place_movement(event, target);
                        self.log(&format!(
                            "in-place re-create movement (type {}): {r:?} — no LoseControlToServer (§3.10)",
                            event.payload.movement_type
                        ));
                    } else {
                        self.motions.on_movement(*gid, event, target);
                    }
                }
                if self
                    .doors
                    .movement(*gid, *forward_index, &mut self.dyn_records)
                {
                    self.log(&format!(
                        "door {gid:#010x}: the update arm's forward_command {forward_index:?} (§3.19 step 6)"
                    ));
                }
            }
            // §3.7.11: the ONLY notice a client gets that a door is opening.
            // No `0xF74B SetState` is ever sent for one, so if this is dropped
            // the leaf never moves and the body never gets through.
            Event::ObjectMovement {
                gid,
                forward_index,
                event,
            } => {
                // Item C4: a tracked creature takes the whole event through
                // her own queue (`movement.md` §3.10 row 0); a door keeps its
                // own path below. DG3c: resolve the TurnToObject/MoveToObject
                // target (the player or a create) so she faces the bearing to
                // it, not the packet's `desired_heading` (0.0 = north).
                let target = self.movement_target(&event.payload.body);
                self.motions.on_movement(*gid, event, target);
                if self
                    .doors
                    .movement(*gid, *forward_index, &mut self.dyn_records)
                {
                    // `--probe-door`'s (d): the ONLY notice that the door it
                    // used is opening, stamped where it arrives (item PUB2: the leg
                    // exists only with the `probes` feature).
                    #[cfg(feature = "probes")]
                    if self.door.object == Some(*gid) && self.door.opened_at.is_none() {
                        let used = self.door.used_at.unwrap_or(0.0);
                        self.door.opened_at = Some(self.now() - used);
                    }
                    let d = self.doors.get(*gid).expect("just moved");
                    self.log(&format!(
                        "door {gid:#010x}: {} (§3.7.11 forward_command {:#04x})",
                        if d.command == ac_world::seq::DOOR_ON {
                            "opening"
                        } else {
                            "closing"
                        },
                        forward_index.unwrap_or(0)
                    ));
                    self.door_slot_census(*gid, "movement");
                }
            }
            Event::ItemGateCleared {
                object,
                via_descriptor: true,
            } => self.on_item_answer_settled(object.0),
            // Item RJ1 — `messages-inbound.md` §3.7.10's apply on the body:
            // `set_velocity` then `set_omega`; the next quantum's leaving test
            // (`collision.md` §3.3), step 22's LeaveGround and §4.6 carry it.
            Event::VectorUpdate {
                gid,
                velocity,
                omega,
            } => {
                let (v, w) = (glam::Vec3::from(*velocity), glam::Vec3::from(*omega));
                self.motions.vector_update(gid.0, v, w);
                self.bodies.vector_update(gid.0, v, w);
            }
            _ => {}
        }
        match stat_page {
            Some(StatRefresh::Update) => self.stat_panels_update(),
            Some(StatRefresh::QualityChanged { stat, property }) => {
                self.stat_panels_quality_changed(stat, property)
            }
            None => {}
        }
        // §6.15 / §6.16 (item DD1 stage 2): `RecvNotice_EnchantmentsChanged` flags both
        // effects windows' rebuild; quality `0x81` (VitaeCpPool) runs the Vitae `Update`.
        if enchantments_changed(ev) {
            self.effects_enchantments_changed();
        }
        // `framework.md` §3.18.4: `CPlayerSystem::OnLoadChanged` — the player's Int 5 /
        // Attribute 1 / Int 230 quality changes and `EnchantmentsChanged`; the three load
        // subscribers' `PlayerDescReceived`. `gmCharacterInfoUI`'s Age handler (`0x7D`).
        match ev {
            Event::QualityUpdate {
                for_player: true,
                property,
                stat,
                outcome: ac_object::ApplyOutcome::Applied,
                ..
            } => {
                use ac_object::enums::StatType;
                if matches!(
                    (stat, *property),
                    (StatType::Int, 5) | (StatType::Attribute, 1) | (StatType::Int, 230)
                ) {
                    self.on_load_changed();
                }
                // [DERIVED — `ui/enlightenment.md` §7 (i): no handler is registered for
                // (Int, 390), and whether a StatType-wide one catches it is unread; a lone
                // `0x02CD 390` refreshes nothing here, the burst's next Age / load does.]
                if matches!((stat, *property), (StatType::Int, 0x7D)) {
                    self.char_info_update();
                }
            }
            Event::PlayerDescription { .. } => self.player_desc_received(),
            _ => {}
        }
        if enchantments_changed(ev) {
            self.on_load_changed();
        }
        // `widgets.md` §4.2.1 (b): `ItemAttributesChanged` for the object an item event names
        // (a move, a wield, a removal, a refusal, a stack size, a create, a re-dress, a gate).
        for o in item_notice_objects(ev) {
            self.notice_item_attributes(o);
        }
        // `ui/panels.md` §6.20.8 clear item 5 (item GS3): a create's placement
        // (`SetWeenieDesc` → `ServerSaysMoveItem`, notify on) rebuilds the list whose parent is
        // the object's container — how a split's new stack clears the source's pending cell.
        if let Event::DescriptorMovedItem { object, owned } = ev {
            // Item HOTDEL1 — the toolbar hears EVERY broadcast (§6.22.8), with the
            // ownership the notice was raised under: a held `0xF7DB`'s `Remove` notice
            // (not owned) clears the well although the create re-filed the item.
            self.toolbar_well_test(object.0, *owned);
            let container = self.session.inventory().parent_of(object.0);
            self.rebuild_lists_for(object.0, container);
        }
        // §6.6.5: `gmVendorUI::OnQualityChanged` of Int `0x14` (the coins) →
        // `UpdateTotalValue` (item DD1 stage 3).
        if let Event::QualityUpdate {
            for_player: true,
            property: 0x14,
            stat: ac_object::enums::StatType::Int,
            outcome: ac_object::ApplyOutcome::Applied,
            ..
        } = ev
        {
            self.vendor_update_total_value();
        }
        if let Event::QualityUpdate {
            for_player: true,
            property: 129,
            stat: ac_object::enums::StatType::Int,
            outcome: ac_object::ApplyOutcome::Applied,
            ..
        } = ev
        {
            self.vitae_update();
        }
        Ok(())
    }

    /// The social tree's shape off the live M10 stores + the PlayerModule
    /// option bits (`ac-social::vocab` ordinals 0x01/0x02/0x12/0x0F/0x11/0x27).
    pub fn social_sync(&self) -> SocialSync {
        let model = self.session.allegiance();
        let ab = bind::AllegiancePanelBindings { model };
        let tree = model.tree();
        let has_patron = tree.is_some_and(|t| t.patron(model.player_id()).is_some());
        let fellowship = self.session.fellowship();
        let opt = |ordinal: u32| {
            self.session
                .player_description()
                .and_then(|d| bind::player_option_value(&d.module, ordinal))
                .unwrap_or(false)
        };
        SocialSync {
            vassals: ab.vassals().len(),
            fellows: fellowship.len(),
            monarch_shown: ab.monarch_shown(),
            has_patron,
            patron_is_monarch: ab.patron_is_monarch(),
            may_break: model.may_break(),
            may_swear: {
                let sel = self.selected.as_ref().map_or(0, |(g, _)| *g);
                let is_player = self
                    .session
                    .objects()
                    .find(|o| o.gid.0 == sel)
                    .is_some_and(|o| {
                        crate::panels::blips::virt::is_player(self.session.object_bitfield(o.gid.0))
                    });
                sel != 0 && model.may_swear(ac_types::ObjectId(sel), is_player)
            },
            may_kick: self.vassal_selected.is_some(),
            in_fellowship: fellowship.fellowship().is_some(),
            appear_offline: opt(0x27),
        }
    }

    /// `Event_UpdateRequest(open)` — the raw `0x001F {open}` send.
    pub fn subscribe_allegiance(&mut self, open: bool) {
        let step = self
            .session
            .send_action(&ac_social::AllegianceModel::update_request(open));
        let _ = self.emit(&step);
    }

    /// `gmAllegianceUI`'s "ask for an update" (`ui/chat.md` §5.4.1, U79): the one
    /// body its three callers share — `PostInit` ([`crate::play::app::build_app`]),
    /// `OnVisibilityChanged(true)` ([`App::after_ui_change`]'s open edge) and
    /// `RecvNotice_PlayerDescReceived` ([`App::load_placements_if_due`]) — set
    /// `m_bAwaitingUpdate` with `ClientUISystem::IncrementBusyCount` and send
    /// `Event_UpdateRequest(1)`; and `OnQualityChanged` / `OnQualityRemoved` (the Patron /
    /// Monarch listener, `App::on_event`), whose law §5.4.1 states (A·R379): the flag and
    /// the busy count only when the flag was clear, the request EVERY time.
    ///
    /// [DERIVED — the other three callers share that guard; §5.4.1 states it for
    /// `OnQualityChanged` only and words theirs as "set (with `IncrementBusyCount`)".
    /// Wrong → a repeated open / login ask before an answer raises the busy count again,
    /// and `Update`'s single decrement leaves it high.]
    pub fn allegiance_request_update(&mut self) {
        if !self.allegiance_awaiting_update {
            self.allegiance_awaiting_update = true;
            self.session.increment_busy_count();
        }
        self.subscribe_allegiance(true);
    }

    /// The flag's clear, with `DecrementBusyCount` — by `Update` (the body every
    /// `0x0020` runs, [`App::allegiance_ui_update`]) and by `OnVisibilityChanged(false)`.
    /// Guarded on the flag like the set above (the same reading, one ledger row).
    pub fn allegiance_update_answered(&mut self) {
        if self.allegiance_awaiting_update {
            self.allegiance_awaiting_update = false;
            self.session.decrement_busy_count();
        }
    }

    /// `CPlayerModule::OnChanged` (§3.20.2) — the first change since the last save
    /// stamps the clock; every later one before that save is already covered.
    pub fn mark_module_dirty(&mut self) {
        if self.module_dirty_at.is_none() {
            self.module_dirty_at = Some(self.now());
        }
    }

    /// `0x00A1 LoginComplete` (A·R83, `messages-outbound.md` §3.7.4) — the message
    /// that ends world entry, on this client's one per-frame tick.
    ///
    /// All the rule lives in [`acre::Session::login_complete_tick`]; this is the
    /// call site and the log line. The log line matters more than it looks: the
    /// failure this fixes was **silent on our side and loud on the server's** —
    /// acre sent nothing, the shard wrote *"SetCharacterOptions before
    /// FirstEnterWorldDone, ignoring"* on every login for weeks, and no acre log
    /// said anything at all. Now ours says when it goes out, so the two can be read
    /// against each other.
    pub fn send_login_complete_if_due(&mut self, at_fade_end: bool) {
        // Item LC1: the tick acts only on the tick that consumes the arrival
        // latch (§3.7.4.3: one attempt per arrival), so the line below is
        // printed once per ARRIVAL — the login and every teleport — whichever
        // way it went. An instrument, not a test.
        //
        // **Item ARRIVE2 (5) / triage D8:** `at_fade_end` is the `+0x62D` site (the end
        // of `TAS_WORLD_FADE_IN`), which §3.7.4.2 does NOT gate on the arrival latch —
        // it sends through the §3.7.4.3 walk every arrival and then consumes the latch,
        // so a 2nd `0xF751` that cleared the latch in states 4–6 no longer drops this
        // arrival's send. The `+0x672` TAS_OFF site (and `--probe-ui`'s tick, its stand-in
        // with no event loop) keeps the latch gate; the teleport arm calls neither (OUTB1).
        let arrival = self.session.arrival_armed();
        let wait = self.session.contained_objects_wait();
        let step = if at_fade_end {
            self.session.login_complete_fade_end()
        } else {
            self.session.login_complete_tick()
        };
        if step.send.is_empty() {
            if arrival {
                self.log(&format!(
                    "0x00A1 NOT sent for this arrival — waiting on {wait} (§3.7.4.3: one \
                     attempt per arrival; the drain retries only until the session's first success)"
                ));
            }
            return;
        }
        self.log(&format!(
            "-> 0x00A1 LoginComplete — the arrival is complete, waiting on {wait} (§3.7.4)"
        ));
        let _ = self.emit(&step);
        // `SendLoginCompleteNotification` raised `SetDisplayInventory` (item LI1).
        self.set_display_inventory();
        // …and broadcasts global message 0xB (`framework.md` §4.1; item JN1).
        self.broadcast_global(0xB, 0);
    }

    /// `CPlayerModule::UseTime` @ 0x19A710 (§3.20.2): the bulk save goes out once
    /// `cur_time > m_timeFirstDirtied + c_timeUpdateInterval`, and that interval is
    /// a `double` **480.0 s**. Retail therefore emits `0x01A1` at most once per
    /// eight minutes of fiddling — a client that saved on every window drag would
    /// flood the server.
    pub fn save_module_if_due(&mut self) {
        let Some(since) = self.module_dirty_at else {
            return;
        };
        if self.now() > since + MODULE_SAVE_INTERVAL {
            self.save_module(false);
        }
    }

    /// `CPlayerModule::SaveToServer(force)` @ 0x19A660 (§3.20.2): send the whole
    /// packed `PlayerModule` as `0x01A1` when dirty, or when forced. It has exactly
    /// two callers in retail — the Options panel's **Apply** and
    /// `CPlayerSystem::LogOffCharacter` — plus the timer above.
    ///
    /// The placements are folded into `m_colGameplayOptions` first, because that is
    /// where §5.3.3 says every window's geometry lives; the rest of the module goes
    /// back exactly as it arrived.
    pub fn save_module(&mut self, force: bool) {
        if self.module_dirty_at.is_none() && !force {
            return;
        }
        let placements = self.placements.clone();
        let titles = self.chat.titles.clone();
        let Some(desc) = self.session.player_description_mut() else {
            return;
        };
        let n = write_placements(&mut desc.module, &placements);
        crate::play::hud::write_placement_titles(&mut desc.module, &titles);
        // **A refusal is never silent.** It used to be: an empty `Step` came back,
        // `sent` was false, and every line below was skipped -- so a refused save
        // and a save that never had anything to say looked identical, on a path
        // where the SERVER also says nothing because nothing reaches it. The A2
        // seam run found `window-placements-persist` red with no `0x01A1` line
        // anywhere in the log, and the log was the thing that should have named
        // the cause.
        let step = match self.session.save_player_module() {
            Ok(step) => step,
            Err(why) => {
                self.module_save_refusals += 1;
                self.log(&format!(
                    "0x01A1 PlayerModule save REFUSED ({n} window placements{}): {why}",
                    if force { ", forced" } else { "" }
                ));
                return;
            }
        };
        let _ = self.emit(&step);
        self.module_dirty_at = None;
        self.module_saves += 1;
        self.log(&format!(
            "-> 0x01A1 PlayerModule save ({n} window placements{})",
            if force { ", forced" } else { "" }
        ));
        // The saved gameplay-options archive, as bytes, and whether retail's reader would
        // take it whole (`types/qualities.md` §3.10.1 — the check re-read here from what was
        // just written): code 0 everywhere, every collection in ascending `key mod 11`.
        if let Some(a) = self
            .session
            .player_description()
            .and_then(|d| d.module.gameplay_options.as_ref())
        {
            let mut w = ac_proto::wire::Writer::new();
            a.write(&mut w);
            let bytes = w.into_inner();
            let verdict = match ac_object::module::PropertyArchive::retail_fault_of(&bytes) {
                Ok(None) => "retail reads it whole".to_string(),
                Ok(Some(f)) => format!("RETAIL WOULD STOP at {f:?}"),
                Err(e) => format!("unreadable: {e}"),
            };
            let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            self.log(&format!(
                "   0x01A1 gameplay options ({} bytes, {verdict}): {hex}",
                bytes.len()
            ));
        }
    }

    /// Every `--probe-ui` item action goes out through here, so a refusal by
    /// `messages-outbound.md` §3.8.10's send gate is COUNTED rather than merely
    /// logged.
    ///
    /// The gate is a hard serialiser with no timeout, cleared only by the
    /// server's answer for that same object id — so a single lost or slow
    /// answer refuses every later item action for the rest of the run. That is
    /// board defect 58's exact shape, and the reason it survived a whole round
    /// undiagnosed is that the probe observed the gate NOWHERE: each refusal
    /// turned into a downstream check failing for a reason it could not name,
    /// and the cause was never in the summary. The client's behaviour is
    /// unchanged and stays retail's — this is bookkeeping.
    pub fn send_item(&mut self, action: &ItemAction) -> Result<crate::Step, crate::ItemGateError> {
        let sent = self.session.send_item_action(action);
        if let Err(e) = &sent {
            self.gate_refusals.push(format!(
                "{} on {:#010x}: {e}",
                action.name(),
                action.acted_on().0
            ));
        }
        sent
    }

    /// `CM_Inventory::Event_UseEvent(object)` — `0x0036` (§3.8.5).
    pub fn send_use(&mut self, object: u32) {
        let name = self.object_name(object);
        let action = ItemAction::Use {
            object: ObjectId(object),
        };
        match self.send_item(&action) {
            Ok(step) => {
                let _ = self.emit(&step);
                self.last_use_sent = Some(object);
                self.log(&format!("-> Use {name}"));
            }
            Err(e) => self.log(&format!("use refused: {e}")),
        }
    }

    /// `CM_Inventory::Event_UseWithTargetEvent(source, target)` — `0x0035` (§3.8.5).
    pub fn send_use_with_target(&mut self, source: u32, target: u32) {
        let action = ItemAction::UseWithTarget {
            source: ObjectId(source),
            target: ObjectId(target),
        };
        match self.send_item(&action) {
            Ok(step) => {
                let _ = self.emit(&step);
                self.last_use_sent = Some(source);
                self.log(&format!(
                    "-> UseWithTarget {} on {}",
                    self.object_name(source),
                    self.object_name(target)
                ));
            }
            Err(e) => self.log(&format!("use refused: {e}")),
        }
    }

    /// `0x0004 PopUpString` → `DialogFactory::MakeDialogInCurrentUI` with the text
    /// (`ui/chat.md` §3.10): a modal dialog, never the log. [DERIVED — the dialog TYPE:
    /// §3.10 names the factory call and the text property and no type; a
    /// MessageDialog (one OK button) is what a notice with no answer to carry is.
    /// Wrong → retail's box has a different button set.]
    pub fn pop_up_string(&mut self, text: &str) {
        let req = ac_ui::dialog::DialogRequest::message(text)
            .queued_on(ac_ui::dialog::NON_QUEUED)
            .modal();
        match self.make_dialog(req) {
            Ok(ctx) => self.ui.fit_dialog(&mut self.dialogs, ctx),
            Err(e) => println!("PopUpString dialog: {e:?}"),
        }
    }
}

/// `Session::logoff`'s datagrams as the watchdog wants them.
///
/// It takes `&self`, so a leg can refresh this as often as it likes — and
/// should, rather than publishing once and hoping it stays valid. The send half
/// only (items EW2, FX4): a published farewell is not an exit, so it drops and marks nothing.
pub fn logoff_pairs(session: &Session) -> Vec<(SocketAddr, Vec<u8>)> {
    session
        .log_off_sends()
        .into_iter()
        .map(|o| (o.to, o.datagram))
        .collect()
}

/// Leave the WORLD, then drop the SESSION — `build_app`'s refusal path in one
/// place, because every exit path of a live leg owes both and inheriting one
/// from machinery the leg never runs is how an account gets held.
pub fn say_goodbye(socket: &UdpSocket, mut session: Session) {
    let step = session.log_off_character();
    let _ = send_step(socket, &step);
    for out in session.logoff() {
        let _ = send(socket, out.to, &out.datagram);
    }
}
