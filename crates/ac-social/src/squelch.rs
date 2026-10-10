//! The squelch filter — `specs/net/messages-inbound.md` §3.13.5.
//!
//! **The client does not maintain its own squelch list.** It sends the three §3.12.3
//! modifications and the server answers with the **entire database**, which the client
//! installs wholesale. There is no delta message and no client-side edit: a client that
//! kept its own list would be the second source of truth the specs keep warning about,
//! and it would drift the first time a squelch was refused.
//!
//! What lives here is the *decision* — `gmCCommunicationSystem::CanHear` — over
//! [`ac_proto::chatevents::SquelchDb`]'s bytes. It is a **two-part filter** and both
//! parts have to be reproduced:
//!
//! 1. `sender_id == 0` → always heard.
//! 2. Otherwise, if `chat_type == 1` **or** `IsLegalChannel(chat_type)`, look the
//!    sender up: global info first, then the account table (**skipped entirely for
//!    `0x11 Spellcasting`**), then the character table. A hit means not heard.
//! 3. If not squelched, one more test: **beyond the radar radius the client does not
//!    render the message at all**, even though the server sent it.
//!
//! Step 3 needs the speaker's position and `CPlayerSystem::GetRadarRadius()`, neither of
//! which this crate has or should have — the same rule `ac-physics` follows: if a
//! decision needs something from the world, the caller passes it in. [`Audible::range`]
//! is that parameter, and [`CanHear::decide`] answers with which of the three gates
//! stopped the line so a caller can tell "muted" from "too far away".

use ac_proto::chatevents::SquelchDb;

use crate::vocab::is_legal_channel;

/// What the caller knows about the speaker's distance, which this crate cannot compute.
///
/// `Unknown` is the honest answer for a message whose speaker is not in the object
/// graph yet — an effect can legitimately arrive before the thing it plays on — and it
/// is treated as **audible**, because the alternative is silently dropping speech the
/// server sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Audible {
    /// Inside `GetRadarRadius()`, or a message with no position at all (a tell, a
    /// channel broadcast, a pop-up).
    #[default]
    InRange,
    /// Outside it: §3.13.5's third gate fires and nothing is rendered.
    OutOfRange,
    /// The speaker is not in the object graph. Treated as [`Audible::InRange`].
    Unknown,
}

/// Why a line was not rendered, or that it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hearing {
    /// Render it.
    Heard,
    /// The `SquelchDb` says no — a global, account or character entry matched.
    Squelched,
    /// Beyond the radar radius (§3.13.5's third gate).
    OutOfRange,
}

impl Hearing {
    pub fn is_heard(self) -> bool {
        self == Hearing::Heard
    }
}

/// The live squelch state: whatever the last `0x01F4 SetSquelchDB` carried, and nothing
/// else.
///
/// It starts **empty**, which is the state a client is in before the server has told it
/// anything, and every `0x01F4` replaces it whole — never merges. That is the message's
/// own semantics and it is why `Default` is a legitimate starting point rather than a
/// placeholder.
#[derive(Debug, Clone, Default)]
pub struct CanHear {
    db: SquelchDb,
    /// How many databases have been installed. A client that has received none is not
    /// the same as one whose player has squelched nobody, and a log line should be able
    /// to tell them apart.
    installed: u64,
}

impl CanHear {
    pub fn new() -> CanHear {
        CanHear::default()
    }

    /// Install a database — the whole of it, replacing whatever was there.
    pub fn install(&mut self, db: SquelchDb) {
        self.db = db;
        self.installed += 1;
    }

    pub fn database(&self) -> &SquelchDb {
        &self.db
    }

    /// How many `0x01F4` messages have been installed.
    pub fn installed(&self) -> u64 {
        self.installed
    }

    /// `CanHear(sender_id, chat_type)`, with the distance gate the caller supplies.
    ///
    /// `sender_account` is the speaker's account name when the caller can resolve one;
    /// `None` skips the account table, which is also what retail's own traffic does —
    /// the account table is empty in every one of the 1,762 captured databases.
    pub fn decide(
        &self,
        sender_id: u32,
        chat_type: u32,
        sender_account: Option<&[u8]>,
        range: Audible,
    ) -> Hearing {
        // 1. A message with no speaker is always heard. This is what carries server
        //    announcements, which have no object behind them.
        if sender_id == 0 {
            return Hearing::Heard;
        }
        // 2. Only a squelchable type — or the wildcard — is looked up at all.
        if (chat_type == 1 || is_legal_channel(chat_type))
            && self.db.is_squelched(sender_id, chat_type, sender_account)
        {
            return Hearing::Squelched;
        }
        // 3. The radar cut, which the caller measured.
        if range == Audible::OutOfRange {
            return Hearing::OutOfRange;
        }
        Hearing::Heard
    }

    /// The common case: `decide(...).is_heard()`.
    pub fn can_hear(&self, sender_id: u32, chat_type: u32, range: Audible) -> bool {
        self.decide(sender_id, chat_type, None, range).is_heard()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::chatevents::{SquelchInfo, VLong};
    use ac_proto::wire::PString;

    fn total_squelch() -> SquelchInfo {
        SquelchInfo {
            squelch_msgs: VLong {
                words: vec![u32::MAX; 4],
            },
            name: PString::new("Pest"),
            is_zone: 0,
        }
    }
    fn one_type(t: u32) -> SquelchInfo {
        let (w, b) = (t as usize / 32, t % 32);
        let mut words = vec![0u32; w + 1];
        words[w] = 1 << b;
        SquelchInfo {
            squelch_msgs: VLong { words },
            name: PString::new("Pest"),
            is_zone: 0,
        }
    }

    #[test]
    fn a_speakerless_message_is_always_heard() {
        let mut c = CanHear::new();
        c.install(SquelchDb {
            global: total_squelch(),
            ..SquelchDb::default()
        });
        assert!(c.can_hear(0, 0x02, Audible::InRange));
        assert_eq!(c.installed(), 1);
    }

    /// The character table, and the two-part shape: an unsquelchable chat type is not
    /// even looked up, so a total squelch does not silence, say, `0x0D Advancement`.
    #[test]
    fn only_squelchable_types_are_looked_up() {
        let mut c = CanHear::new();
        let mut db = SquelchDb::default();
        db.characters.push((0x5000_0002, total_squelch()));
        c.install(db);
        assert!(!c.can_hear(0x5000_0002, 0x02, Audible::InRange), "Speech");
        assert!(
            !c.can_hear(0x5000_0002, 0x11, Audible::InRange),
            "Spellcasting"
        );
        assert!(
            c.can_hear(0x5000_0002, 0x0D, Audible::InRange),
            "Advancement is not squelchable, so the table is never consulted"
        );
        assert!(
            c.can_hear(0x5000_0003, 0x02, Audible::InRange),
            "someone else"
        );
    }

    /// The wildcard needs **all 128 bits**; a single-type squelch does not answer it.
    #[test]
    fn the_wildcard_needs_every_bit() {
        let mut c = CanHear::new();
        let mut db = SquelchDb::default();
        db.characters.push((1, one_type(0x02)));
        db.characters.push((2, total_squelch()));
        c.install(db);
        assert_eq!(c.decide(1, 1, None, Audible::InRange), Hearing::Heard);
        assert_eq!(c.decide(2, 1, None, Audible::InRange), Hearing::Squelched);
    }

    /// §3.13.5: the account table is **skipped entirely for `0x11 Spellcasting`**.
    #[test]
    fn the_account_table_is_skipped_for_spellcasting() {
        let mut c = CanHear::new();
        let mut db = SquelchDb::default();
        db.accounts.push((b"pest".to_vec(), 1));
        c.install(db);
        let acct: Option<&[u8]> = Some(b"pest");
        assert_eq!(
            c.decide(0x5000_0002, 0x02, acct, Audible::InRange),
            Hearing::Squelched
        );
        assert_eq!(
            c.decide(0x5000_0002, 0x11, acct, Audible::InRange),
            Hearing::Heard,
            "an account squelch does not cover cast words"
        );
        assert_eq!(
            c.decide(0x5000_0002, 0x02, None, Audible::InRange),
            Hearing::Heard,
            "no account resolved means the table is not consulted"
        );
    }

    /// The third gate, and why it is a separate answer: "muted" and "too far away" look
    /// identical to a player and must not look identical to a log.
    #[test]
    fn the_radar_cut_is_its_own_verdict() {
        let c = CanHear::new();
        assert_eq!(
            c.decide(0x5000_0002, 0x02, None, Audible::OutOfRange),
            Hearing::OutOfRange
        );
        assert_eq!(
            c.decide(0x5000_0002, 0x02, None, Audible::Unknown),
            Hearing::Heard,
            "an unplaced speaker is heard, not silently dropped"
        );
    }

    /// A database replaces, never merges — the message carries the whole filter.
    #[test]
    fn installing_replaces_the_whole_database() {
        let mut c = CanHear::new();
        let mut first = SquelchDb::default();
        first.characters.push((1, total_squelch()));
        c.install(first);
        assert!(!c.can_hear(1, 0x02, Audible::InRange));
        c.install(SquelchDb::default());
        assert!(c.can_hear(1, 0x02, Audible::InRange));
        assert_eq!(c.installed(), 2);
    }
}
