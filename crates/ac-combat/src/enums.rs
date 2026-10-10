//! The combat vocabularies — `specs/types/enums.md` §6, plus the two that live in the
//! message specs (`net/messages-inbound.md` §3.9.7's `BodyPart` and `AttackConditions`)
//! and the attack-bar constants of `net/messages-outbound.md` §3.9.3.
//!
//! ## What §6 makes non-obvious, and this module therefore makes explicit
//!
//! - **`ATTACK_HEIGHT` is a dense ordinal and the client cannot produce its zero.**
//!   The requested height has one writer with six call sites, every one pushing a
//!   literal from `{1, 2, 3}`. A client that initialises its own height to `0` sends a
//!   value retail never sent — so [`AttackHeight`] has no zero variant at all.
//! - **`DAMAGE_TYPE` is a singleton on one carrier and a mask on the other.** All
//!   1,587,996 captured notifications carry exactly one bit or zero; 26,193 of 209,520
//!   `WeaponProfile`s are multi-bit. One validator cannot serve both, so there are two
//!   ([`DamageType::is_singleton`], [`DamageType::is_valid_mask`]).
//! - **`BASE_DAMAGE_TYPE` is `0x10000000`**, far above the rest — a bound of `0x400`
//!   looks right against the notification census and is wrong about the enum.
//! - **`AttackType` is a mask, usually a two-bit one, and zero means unarmed.** The
//!   ready-position gate substitutes `Unarmed_AttackType` (`0x19`) when the property
//!   reads 0, and `0x19` is a value **retail itself never sends** — it has to come
//!   from here, not from the wire.
//! - **The missile ready-stance ids were renumbered between the two builds**, in the
//!   code *and* in the portal DAT together. This client targets 11.6096 and uses that
//!   build's pair; hard-coding the other silently refuses to fire an atlatl.
//! - **`0x41000003` is not a missile constant** — it is the default "standing" command
//!   of every style the human motion table declares, so the missile test reads *"in a
//!   missile stance and standing still"*.
//!
//! §6.6's three (`CombatStyle`, `COMBAT_USE`, `WeaponType`) are deliberately **not**
//! here: the spec marks all three DERIVED with **no retail carrier at all** — zero
//! occurrences of `PropertyInt` 46 and 353 over 2,800 captures, and `COMBAT_USE` never
//! on the wire — so there is nothing for a decoder to meet and nothing for this
//! milestone to do with them.

use std::fmt;

// --- the attack bar (`messages-outbound.md` §3.9.3) ----------------------------------

/// `ATTACK_POWERUP_TIME` — the seconds a full bar takes normally. A double in
/// `.rdata`, read out of **both** images.
pub const ATTACK_POWERUP_TIME: f64 = 1.0;
/// `DUAL_WIELD_POWERUP_TIME` — the same, in `DualWieldCombat` stance. Dual wield
/// charges faster.
pub const DUAL_WIELD_POWERUP_TIME: f64 = 0.8;
/// The classic UI's slider step: `m_rUIRequestedPower` moves in sixths, and the sent
/// value is the **larger** of the bar and the slider.
pub const UI_REQUESTED_POWER_STEP: f32 = 1.0 / 6.0;

/// `DualWieldCombat 0x80000046` — the INTERPRETED motion `current_style` that
/// selects `DUAL_WIELD_POWERUP_TIME` inside `GetPowerBarLevel` itself
/// (`physics/movement.md` §3.7.3: *stance*-selected, not mode-selected, so it
/// reaches the jump bar too). The caller syncs the model's stance from the
/// physics object's interpreted state ([`crate::CombatModel::set_style`]).
pub const DUAL_WIELD_COMBAT_STYLE: u32 = 0x8000_0046;

/// `PowerBarMode` (`ui/panels.md` §6.11.1, the PDB enum): every power-bar notice
/// carries one, and every handler drops a notice whose mode is not the one it is
/// showing — *"the mode is the routing key, not a decoration."*
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum PowerBarMode {
    #[default]
    Undef = 0,
    /// The classic attack bar — `gmCombatUI`'s own meter, **never** `gmPowerbarUI`
    /// (§6.11.1: `RecvNotice_BeginPowerbar` returns at once on it).
    Combat = 1,
    AdvancedCombat = 2,
    Jump = 3,
    Ddd = 4,
}

/// The three notices `ClientCombatSystem` sends `gmPowerbarUI` (§6.11.1) — the
/// only thing that shows, moves or hides the bar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PowerBarNotice {
    /// `SendNotice_BeginPowerbar(mode)`: the panel enters the mode's STATE, latches
    /// the mode, writes level 0.0 and shows itself.
    Begin(PowerBarMode),
    /// `SendNotice_SetPowerbarLevel(mode, level)`: written to the meter when `mode`
    /// is the latched one, ignored otherwise.
    SetLevel(PowerBarMode, f32),
    /// `SendNotice_FinishPowerbar(mode)`: when `mode` matches, clear the latch,
    /// write 0.0 and hide.
    Finish(PowerBarMode),
}

/// `clamp((now − build_start) / T, 0, 1)` — `GetPowerBarLevel`, with `T` selected by
/// stance. The whole `[0, 1]` range is legal.
pub fn power_bar_level(now: f64, build_start: f64, dual_wield: bool) -> f32 {
    let t = if dual_wield {
        DUAL_WIELD_POWERUP_TIME
    } else {
        ATTACK_POWERUP_TIME
    };
    (((now - build_start) / t).clamp(0.0, 1.0)) as f32
}

// --- ATTACK_HEIGHT (`types/enums.md` §6.1) -------------------------------------------

/// `UNDEF_ATTACK_HEIGHT`. Declared in the PDB enum and **not producible by the
/// client**: the one writer's six call sites push only `{1, 2, 3}`, in both builds,
/// which is *why* 0 of 1,509,383 captured attacks carry it — and why ACE's
/// `AttackHeight`, which has no zero member, is right about retail.
pub const UNDEF_ATTACK_HEIGHT: u32 = 0;
/// `NUM_ATTACK_HEIGHTS` — the member count, **not** a height.
pub const NUM_ATTACK_HEIGHTS: u32 = 4;

/// `ATTACK_HEIGHT` — a dense **ordinal**, not a bitmask (contrast `INVENTORY_LOC`).
/// The last value set by `SetRequestedAttackHeight` is what every subsequent attack
/// carries, which is why the corpus is 77 % `Low`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AttackHeight {
    High = 1,
    Medium = 2,
    Low = 3,
}

impl AttackHeight {
    /// `None` for anything outside `{1, 2, 3}` — including `UNDEF_ATTACK_HEIGHT` and
    /// `NUM_ATTACK_HEIGHTS`, neither of which is a height.
    pub fn from_wire(v: u32) -> Option<AttackHeight> {
        match v {
            1 => Some(AttackHeight::High),
            2 => Some(AttackHeight::Medium),
            3 => Some(AttackHeight::Low),
            _ => None,
        }
    }
    pub fn to_wire(self) -> u32 {
        self as u32
    }
    /// The PDB name.
    pub fn name(self) -> &'static str {
        match self {
            AttackHeight::High => "HIGH_ATTACK_HEIGHT",
            AttackHeight::Medium => "MEDIUM_ATTACK_HEIGHT",
            AttackHeight::Low => "LOW_ATTACK_HEIGHT",
        }
    }
}

// --- COMBAT_MODE (`types/enums.md` §6.2) ---------------------------------------------

/// `UNDEF_COMBAT_MODE` — unreachable as a state; the client's own name table prints
/// *"unknown"* for it.
pub const UNDEF_COMBAT_MODE: u32 = 0;
/// `COMBAT_COMBAT_MODE` — the three "weapon out" modes. A **mask**, never a state.
pub const COMBAT_COMBAT_MODE: u32 = 0xE;
/// `VALID_COMBAT_MODES` — all four. Also a mask, also never sent.
pub const VALID_COMBAT_MODES: u32 = 0xF;
/// The `PropertyInt` that carries the stance as a **quality** (§6.2 finding 3). Its
/// only reader hands it to `SetCombatMode(mode, notify = 0)`, so a stance the server
/// pushes is applied and **never echoed back**; a client that sends unconditionally
/// loops against the server.
pub const PROPERTY_INT_COMBAT_MODE: u32 = 40;

/// `COMBAT_MODE` — a four-bit flag enum of which exactly one bit is ever a state.
/// `0x0053 ChangeCombatMode` is the magic stance sender too: entering spellcasting is
/// `combat_mode = 8` on that same message, so M8 adds cast actions, not a stance
/// message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CombatMode {
    NonCombat = 1,
    Melee = 2,
    Missile = 4,
    Magic = 8,
}

impl CombatMode {
    pub fn from_wire(v: u32) -> Option<CombatMode> {
        match v {
            1 => Some(CombatMode::NonCombat),
            2 => Some(CombatMode::Melee),
            4 => Some(CombatMode::Missile),
            8 => Some(CombatMode::Magic),
            _ => None,
        }
    }
    pub fn to_wire(self) -> u32 {
        self as u32
    }
    /// The client's **own** name, as `CombatEnumMapper::CombatModeToString` prints it.
    pub fn name(self) -> &'static str {
        match self {
            CombatMode::NonCombat => "peace",
            CombatMode::Melee => "melee",
            CombatMode::Missile => "missile",
            CombatMode::Magic => "magic",
        }
    }
    /// Is this one of the three stances that hold a weapon out?
    pub fn is_combat(self) -> bool {
        self.to_wire() & COMBAT_COMBAT_MODE != 0
    }
    /// Melee or missile — the two `ExecuteAttack` can attack from, and the two in
    /// which `0x01B4` may retarget (`messages-inbound.md` §3.9.5).
    pub fn is_attacking_stance(self) -> bool {
        matches!(self, CombatMode::Melee | CombatMode::Missile)
    }
}

/// `CombatModeToString`'s law (§6.2 finding 1): the mapper reads the mode as a small
/// integer, not as a bitfield — **3, 5, 6 and 7 all print *unknown***, as does anything
/// outside 1…8. A composite mode has no name.
pub fn combat_mode_name(v: u32) -> &'static str {
    match CombatMode::from_wire(v) {
        Some(m) => m.name(),
        None => "unknown",
    }
}

/// §6.2 finding 4: a **single** bit inside [`VALID_COMBAT_MODES`]. All 174,237 captured
/// `0x0053` sends and all 21,861 quality values satisfy it; 0 are multi-bit or zero.
pub fn combat_mode_is_legal(v: u32) -> bool {
    v.count_ones() == 1 && v & !VALID_COMBAT_MODES == 0
}

// --- the ready-position gate (`types/enums.md` §6.3) ---------------------------------

/// The default ("standing") command of **every** style the human motion table declares
/// — all fourteen, in both portals. So the missile test reads *"in a missile stance
/// **and standing still**"*, not "with a special command" (§6.3 finding 4).
pub const DEFAULT_FORWARD_COMMAND: u32 = 0x4100_0003;

/// The six physics styles `PlayerInReadyPosition`'s missile branch accepts on
/// **11.6096**, the build this client targets: `BowCombat`, `CrossbowCombat`,
/// `SlingCombat`, `ThrownWeaponCombat`, `AtlatlCombat`, `ThrownShieldCombat`.
pub const MISSILE_READY_STANCES: [u32; 6] = [
    0x8000_003F,
    0x8000_0041,
    0x8000_0043,
    0x8000_0047,
    0x8000_013B,
    0x8000_013C,
];

/// The same set on **11.4186**. The 2015 build renumbered the last two in the code
/// *and* in the portal DAT together, and neither portal declares both pairs — so a
/// client that hard-codes one build's ids while reading the other's data **silently
/// refuses to fire an atlatl** (§6.3 findings 2 and 3). Exported so that mistake has a
/// name; nothing here uses it.
pub const MISSILE_READY_STANCES_11_4186: [u32; 6] = [
    0x8000_003F,
    0x8000_0041,
    0x8000_0043,
    0x8000_0047,
    0x8000_0138,
    0x8000_0139,
];

/// The missile half of the gate: a ready stance **and** standing still.
///
/// Note `0x80000043 SlingCombat` is in the client's ready set and in **no** motion
/// table, in either build — dead code for a weapon class retail never shipped (§6.3
/// finding 5). It is kept because the client keeps it.
pub fn missile_ready(physics_style: u32, forward_command: u32) -> bool {
    MISSILE_READY_STANCES.contains(&physics_style) && forward_command == DEFAULT_FORWARD_COMMAND
}

/// `ClientCombatSystem::PlayerInReadyPosition` — §6.3's whole table, with the melee
/// arm as `dat/combat.md` §3.2 reads it (A·R274, item CB3).
///
/// The caller supplies what the model cannot see: whether the physics object has
/// motions pending; whether the player's `PropertyDataId 4 CombatTable` names a
/// `CombatManeuverTable` that LOADS (no DID, or a DID that does not resolve → not
/// ready); whether the ask comes from the attack paths (`ExecuteAttack` / `UseTime`'s
/// build, argument true); and the physics style plus its interpreted forward command.
///
/// Melee: the table loading is the whole test — no row is looked up, no height or type
/// matched, and the `AttackType` read (0 → `0x19`) is dead (§3.2 step 1). From the
/// attack paths that is ready; from `SetCombatMode` / the deferred mode the answer is
/// "no motions pending", as NonCombat's.
pub fn player_in_ready_position(
    mode: CombatMode,
    motions_pending: bool,
    combat_table_loads: bool,
    attack_path: bool,
    physics_style: u32,
    forward_command: u32,
) -> bool {
    match mode {
        // One shared case in the client, and §6.3 asserts they stay shared.
        CombatMode::NonCombat | CombatMode::Magic => !motions_pending,
        CombatMode::Melee => combat_table_loads && (attack_path || !motions_pending),
        CombatMode::Missile => missile_ready(physics_style, forward_command),
    }
}

// --- AttackType (`types/enums.md` §6.5) ----------------------------------------------

/// `AttackType` — what kind of blow a weapon can throw. A **mask**, and usually a
/// two-bit one: 68.3 % of retail values are `Thrust | Slash`, an ordinary one-handed
/// weapon that can do either. The client sees the *set a weapon is capable of*, never a
/// single blow.
///
/// The client has **no name table for it at all**, so the labels below are `xref:` ACE
/// and no more — the *values* are the PDB's and are confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AttackType(pub u32);

impl AttackType {
    pub const UNDEF: AttackType = AttackType(0x0000);
    pub const PUNCH: AttackType = AttackType(0x0001);
    pub const THRUST: AttackType = AttackType(0x0002);
    pub const SLASH: AttackType = AttackType(0x0004);
    pub const KICK: AttackType = AttackType(0x0008);
    pub const OFFHAND_PUNCH: AttackType = AttackType(0x0010);
    pub const DOUBLE_SLASH: AttackType = AttackType(0x0020);
    pub const TRIPLE_SLASH: AttackType = AttackType(0x0040);
    pub const DOUBLE_THRUST: AttackType = AttackType(0x0080);
    pub const TRIPLE_THRUST: AttackType = AttackType(0x0100);
    pub const OFFHAND_THRUST: AttackType = AttackType(0x0200);
    pub const OFFHAND_SLASH: AttackType = AttackType(0x0400);
    pub const OFFHAND_DOUBLE_SLASH: AttackType = AttackType(0x0800);
    pub const OFFHAND_TRIPLE_SLASH: AttackType = AttackType(0x1000);
    pub const OFFHAND_DOUBLE_THRUST: AttackType = AttackType(0x2000);
    pub const OFFHAND_TRIPLE_THRUST: AttackType = AttackType(0x4000);

    /// `Unarmed_AttackType` — Punch + Kick + OffhandPunch, the named composite the
    /// ready gate substitutes for a zero property. **Retail never sends it**: `Kick`
    /// and `OffhandPunch` appear nowhere in the corpus, alone or in any mask, so this
    /// value has to come from the spec rather than from the wire (§6.5 finding 4).
    pub const UNARMED: AttackType = AttackType(0x0019);
    /// `MultiStrike_AttackType` — the six double/triple bits, both hands.
    pub const MULTI_STRIKE: AttackType = AttackType(0x79E0);
    /// The union of the fifteen singletons; every captured value is a subset.
    pub const SINGLETON_UNION: u32 = 0x7FFF;

    /// §6.5 finding 3: **an object with no `AttackType` punches.** 24,487 of the
    /// captured values are zero, and that is the unarmed default path, not an edge
    /// case.
    pub fn effective(self) -> AttackType {
        if self.0 == 0 {
            AttackType::UNARMED
        } else {
            self
        }
    }

    /// A validator must accept the **mask**, not a member list: retail uses only seven
    /// of the fifteen bits, and the whole offhand family is absent from the corpus.
    pub fn is_valid_mask(self) -> bool {
        self.0 & !AttackType::SINGLETON_UNION == 0
    }

    pub fn has(self, bit: AttackType) -> bool {
        self.0 & bit.0 != 0
    }
}

// --- DAMAGE_TYPE (`types/enums.md` §6.4) ---------------------------------------------

/// A `DAMAGE_TYPE` value — a twelve-bit flag enum plus one high bit.
///
/// **The enum declares no composites at all**, so every mask on the wire is one a
/// server assembled, and the same field has two shapes on two carriers: a **singleton**
/// on a combat notification, a **mask** on a weapon's appraisal. Validate with the one
/// that matches the carrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct DamageType(pub u32);

impl DamageType {
    /// `UNDEF_DAMAGE_TYPE` — legal on **both** carriers (864 notifications, 14,136
    /// weapon profiles). Both lookups return nothing and the sentence falls back to its
    /// plain form; a decoder must not reject zero.
    pub const UNDEF: DamageType = DamageType(0x0000_0000);
    pub const SLASH: DamageType = DamageType(0x0000_0001);
    pub const PIERCE: DamageType = DamageType(0x0000_0002);
    pub const BLUDGEON: DamageType = DamageType(0x0000_0004);
    pub const COLD: DamageType = DamageType(0x0000_0008);
    pub const FIRE: DamageType = DamageType(0x0000_0010);
    pub const ACID: DamageType = DamageType(0x0000_0020);
    pub const ELECTRIC: DamageType = DamageType(0x0000_0040);
    /// Has combat verbs but **no appraisal name**.
    pub const HEALTH: DamageType = DamageType(0x0000_0080);
    /// In **neither** client name table, and never on the wire.
    pub const STAMINA: DamageType = DamageType(0x0000_0100);
    /// In **neither** client name table, and never on the wire.
    pub const MANA: DamageType = DamageType(0x0000_0200);
    pub const NETHER: DamageType = DamageType(0x0000_0400);
    /// What retail called *Prismatic*. **`0x10000000`, far above the others** — a
    /// validator bounded at `NETHER` looks right against the notification census and is
    /// wrong about the enum. 800 weapon profiles carry it; no notification ever does.
    pub const BASE: DamageType = DamageType(0x1000_0000);

    /// Every bit the enum declares.
    pub const DECLARED_BITS: u32 = 0x1000_07FF;

    /// The **notification** law (`0x01B1` / `0x01B2`): zero, or exactly one declared
    /// bit. All 1,587,996 captured notifications satisfy it — the server resolves a
    /// weapon's damage-type *set* down to the type that actually landed before it
    /// reports a hit.
    pub fn is_singleton(self) -> bool {
        self.0 & !DamageType::DECLARED_BITS == 0 && self.0.count_ones() <= 1
    }

    /// The **weapon** law (`WeaponProfile.damage_type`): any subset of the declared
    /// bits. 26,193 of 209,520 captured profiles are multi-bit, so validating this
    /// carrier as a singleton rejects 12 % of weapons.
    pub fn is_valid_mask(self) -> bool {
        self.0 & !DamageType::DECLARED_BITS == 0
    }

    pub fn has(self, bit: DamageType) -> bool {
        self.0 & bit.0 != 0
    }

    /// The PDB name, for a singleton.
    pub fn name(self) -> Option<&'static str> {
        Some(match self {
            DamageType::UNDEF => "UNDEF_DAMAGE_TYPE",
            DamageType::SLASH => "SLASH_DAMAGE_TYPE",
            DamageType::PIERCE => "PIERCE_DAMAGE_TYPE",
            DamageType::BLUDGEON => "BLUDGEON_DAMAGE_TYPE",
            DamageType::COLD => "COLD_DAMAGE_TYPE",
            DamageType::FIRE => "FIRE_DAMAGE_TYPE",
            DamageType::ACID => "ACID_DAMAGE_TYPE",
            DamageType::ELECTRIC => "ELECTRIC_DAMAGE_TYPE",
            DamageType::HEALTH => "HEALTH_DAMAGE_TYPE",
            DamageType::STAMINA => "STAMINA_DAMAGE_TYPE",
            DamageType::MANA => "MANA_DAMAGE_TYPE",
            DamageType::NETHER => "NETHER_DAMAGE_TYPE",
            DamageType::BASE => "BASE_DAMAGE_TYPE",
            _ => return None,
        })
    }

    /// `AppraisalSystem::DamageTypeToString` — the appraisal panel's line. The mapper
    /// walks its **nine** bits in ascending order and joins the names with `/`, so a
    /// `0x3` weapon reads *Slashing/Piercing*. It never tests `HEALTH`/`STAMINA`/`MANA`,
    /// so those contribute nothing; an empty result is the plain form.
    pub fn appraisal_name(self) -> String {
        const NAMED: [(u32, &str); 9] = [
            (0x0000_0001, "Slashing"),
            (0x0000_0002, "Piercing"),
            (0x0000_0004, "Bludgeoning"),
            (0x0000_0008, "Cold"),
            (0x0000_0010, "Fire"),
            (0x0000_0020, "Acid"),
            (0x0000_0040, "Electrical"),
            (0x0000_0400, "Nether"),
            (0x1000_0000, "Prismatic"),
        ];
        let mut out = String::new();
        for (bit, name) in NAMED {
            if self.0 & bit != 0 {
                if !out.is_empty() {
                    out.push('/');
                }
                out.push_str(name);
            }
        }
        out
    }

    /// Does `InqCombatHitAdjectives` have verbs for this type? It dispatches on nine
    /// bits (`0x1`…`0x80`, `0x400`) and has nothing for `BASE` — so `HEALTH` has verbs
    /// but no appraisal name, `BASE` an appraisal name but no verbs, and `STAMINA` /
    /// `MANA` neither.
    pub fn has_combat_verbs(self) -> bool {
        self.0 != 0 && (self.0 & 0x0000_04FF) == self.0
    }
}

impl fmt::Display for DamageType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(n) => write!(f, "{n}"),
            None => write!(f, "DAMAGE_TYPE({:#x})", self.0),
        }
    }
}

// --- BodyPart (`net/messages-inbound.md` §3.9.7) -------------------------------------

/// The client's own `BodyPart` id, as `BodyPartEnumMapper::BodyPartToString` maps it.
///
/// **Its space is bigger than anyone's hit-location list.** The mapper covers 0…27 plus
/// `-1` (`UNDEFINED`) with holes at 11 and 14, and retail uses thirteen of them: 0…8
/// plus TORSO 16, ARM 18, LEG 19 and CLAW 20 — four that ACE's `DamageLocation` (which
/// stops at `Foot = 8`) cannot name. A client that took ACE's enum fails on 2,225
/// captured messages, so this one **accepts** every id in the table and names only the
/// thirteen the spec pins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct BodyPart(pub u32);

impl BodyPart {
    /// `UNDEFINED` — the mapper's `-1`, which on the wire is `0xFFFFFFFF`.
    pub const UNDEFINED: BodyPart = BodyPart(u32::MAX);
    /// The two holes in the mapper's 0…27 run.
    pub const HOLES: [u32; 2] = [11, 14];
    /// The highest labelled id.
    pub const MAX_LABEL: u32 = 27;

    /// Is this id inside the label table at all? Anything outside is a wire fact worth
    /// reporting — `cbt-event` gates that **nothing** outside it is ever sent.
    pub fn is_labelled(self) -> bool {
        self == BodyPart::UNDEFINED
            || (self.0 <= BodyPart::MAX_LABEL && !BodyPart::HOLES.contains(&self.0))
    }

    /// `BodyPartEnumMapper::BodyPartToString`'s label (`ui/chat.md` §3.13.7, A·R243: the
    /// 29-slot jump table). `None` for the two holes (11, 14) and anything outside the
    /// table — the mapper's `Unknown` arm, which [`Self::label`] spells.
    pub fn name(self) -> Option<&'static str> {
        Some(match self.0 {
            0 => "HEAD",
            1 => "CHEST",
            2 => "ABDOMEN",
            3 => "UPPER_ARM",
            4 => "LOWER_ARM",
            5 => "HAND",
            6 => "UPPER_LEG",
            7 => "LOWER_LEG",
            8 => "FOOT",
            9 => "HORN",
            10 => "FRONT_LEG",
            12 => "FRONT_FOOT",
            13 => "REAR_LEG",
            15 => "REAR_FOOT",
            16 => "TORSO",
            17 => "TAIL",
            18 => "ARM",
            19 => "LEG",
            20 => "CLAW",
            21 => "WINGS",
            22 => "BREATH",
            23 => "TENTACLE",
            24 => "UPPER_TENTACLE",
            25 => "LOWER_TENTACLE",
            26 => "CLOAK",
            27 => "NUM",
            u32::MAX => "UNDEFINED",
            _ => return None,
        })
    }

    /// `BodyPartToString` whole: every index has a label — [`Self::name`], else
    /// `Unknown` (§3.13.7), so the string is never empty.
    pub fn label(self) -> &'static str {
        self.name().unwrap_or("Unknown")
    }
}

impl fmt::Display for BodyPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(n) => write!(f, "{n}"),
            None => write!(f, "BodyPart({})", self.0),
        }
    }
}

// --- AttackConditions (`net/messages-inbound.md` §3.9.7 / §3.9.8) --------------------

/// `attackConditions` — the notifications' bitfield.
///
/// **Eight bytes on the wire and four bytes to the client**: both handlers read a `u32`
/// and `CDQ`-widen it while the server writes a `u64`. The high dword is 0 in all
/// 1,587,996 captured, but a decoder must still consume 8 (`ac-proto` does), so this
/// type is built from the whole `u64` and keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AttackConditions(pub u64);

impl AttackConditions {
    /// The defender's Critical Protection augmentation cancelled your crit.
    pub const CRITICAL_PROTECTION: u64 = 0x1;
    pub const RECKLESSNESS: u64 = 0x2;
    pub const SNEAK_ATTACK: u64 = 0x4;
    /// **2015-build only** (§3.9.8): the 2013 client parses these 137 messages
    /// identically and renders them without the *"Overpower! "* prefix.
    pub const OVERPOWER: u64 = 0x8;
    /// Every bit either notification handler tests.
    pub const KNOWN: u64 = 0xF;

    pub fn has(self, bit: u64) -> bool {
        self.0 & bit != 0
    }
    /// Every set bit inside [`Self::KNOWN`]? True of every captured value.
    pub fn is_known(self) -> bool {
        self.0 & !AttackConditions::KNOWN == 0
    }
    /// The half the client's own arithmetic throws away (§3.9.7).
    pub fn high_dword(self) -> u32 {
        (self.0 >> 32) as u32
    }
}

// --- the severity bands (`net/messages-inbound.md` §3.9.7, `enums.md` §6.4) ----------

/// The three thresholds `InqCombatHitAdjectives` compares `percent` against — read out
/// of both images as exactly `{0.1, 0.25, 0.5}`, each an INCLUSIVE `≤` (`ui/chat.md`
/// §3.13.5, A·R243), with `0.0` tested first.
pub const SEVERITY_THRESHOLDS: [f64; 3] = [0.1, 0.25, 0.5];

/// Which verb band a notification's `percent` falls in — e.g. for SLASH,
/// *scratch* ≤ 0.1 < *cut* ≤ 0.25 < *slash* ≤ 0.5 < *mangle* (`ui/chat.md` §3.13.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Slightest,
    Moderate,
    Heavy,
    Devastating,
}

/// `None` for a **negative** `percent` — the function compares against `0.0` first and
/// returns *no verb at all*, rather than the mildest one. The band is the first of
/// `≤ 0.1`, `≤ 0.25`, `≤ 0.5` that holds, else the fourth — so exactly `0.25` is band 2,
/// and a `NaN` (which fails every compare) falls to band 4 (§3.13.5).
pub fn severity(percent: f64) -> Option<Severity> {
    if percent < 0.0 {
        return None;
    }
    Some(if percent <= SEVERITY_THRESHOLDS[0] {
        Severity::Slightest
    } else if percent <= SEVERITY_THRESHOLDS[1] {
        Severity::Moderate
    } else if percent <= SEVERITY_THRESHOLDS[2] {
        Severity::Heavy
    } else {
        Severity::Devastating
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undef_attack_height_is_not_a_height_and_neither_is_the_count() {
        assert_eq!(AttackHeight::from_wire(UNDEF_ATTACK_HEIGHT), None);
        assert_eq!(AttackHeight::from_wire(NUM_ATTACK_HEIGHTS), None);
        for (v, h) in [
            (1, AttackHeight::High),
            (2, AttackHeight::Medium),
            (3, AttackHeight::Low),
        ] {
            assert_eq!(AttackHeight::from_wire(v), Some(h));
            assert_eq!(h.to_wire(), v);
        }
    }

    #[test]
    fn the_combat_mode_masks_are_masks_not_states() {
        // §6.2: 0xE and 0xF are `COMBAT_COMBAT_MODE` / `VALID_COMBAT_MODES`, and
        // neither is ever sent — a multi-bit word fails the law and has no name.
        for bad in [
            UNDEF_COMBAT_MODE,
            COMBAT_COMBAT_MODE,
            VALID_COMBAT_MODES,
            3,
            5,
            6,
            7,
            0x10,
        ] {
            assert!(!combat_mode_is_legal(bad), "{bad:#x}");
            assert_eq!(combat_mode_name(bad), "unknown", "{bad:#x}");
        }
        for (m, n) in [
            (CombatMode::NonCombat, "peace"),
            (CombatMode::Melee, "melee"),
            (CombatMode::Missile, "missile"),
            (CombatMode::Magic, "magic"),
        ] {
            assert!(combat_mode_is_legal(m.to_wire()));
            assert_eq!(CombatMode::from_wire(m.to_wire()), Some(m));
            assert_eq!(combat_mode_name(m.to_wire()), n);
        }
        assert!(!CombatMode::NonCombat.is_combat());
        assert!(CombatMode::Magic.is_combat());
        assert!(!CombatMode::Magic.is_attacking_stance());
        assert!(CombatMode::Missile.is_attacking_stance());
    }

    #[test]
    fn the_bar_is_time_over_a_constant_and_clamps() {
        assert_eq!(power_bar_level(10.0, 10.0, false), 0.0);
        assert_eq!(power_bar_level(10.5, 10.0, false), 0.5);
        assert_eq!(power_bar_level(11.0, 10.0, false), 1.0);
        assert_eq!(power_bar_level(99.0, 10.0, false), 1.0, "clamped above");
        assert_eq!(power_bar_level(9.0, 10.0, false), 0.0, "clamped below");
        // Dual wield charges faster: full at 0.8 s, and part-way in it is already
        // past where the normal bar would be.
        assert_eq!(power_bar_level(10.8, 10.0, true), 1.0);
        assert!(power_bar_level(10.4, 10.0, true) > power_bar_level(10.4, 10.0, false));
    }

    #[test]
    fn the_ready_gate_reads_its_three_branches_from_three_different_places() {
        // §6.3's table. NONCOMBAT and MAGIC share one case.
        for m in [CombatMode::NonCombat, CombatMode::Magic] {
            assert!(player_in_ready_position(m, false, false, false, 0, 0));
            assert!(!player_in_ready_position(m, true, true, true, 0, 0));
        }
        assert!(player_in_ready_position(
            CombatMode::Melee,
            true,
            true,
            true,
            0,
            0
        ));
        assert!(!player_in_ready_position(
            CombatMode::Melee,
            false,
            false,
            true,
            0,
            0
        ));
        // Missile: a ready stance AND standing still.
        assert!(missile_ready(0x8000_003F, DEFAULT_FORWARD_COMMAND));
        assert!(!missile_ready(0x8000_003F, 0x4100_0004));
        assert!(!missile_ready(0x8000_0100, DEFAULT_FORWARD_COMMAND));
        // The renumbered pair: this client targets 11.6096, so the 2013 ids are NOT
        // ready here — hard-coding the wrong build silently refuses an atlatl.
        assert!(missile_ready(0x8000_013B, DEFAULT_FORWARD_COMMAND));
        assert!(!missile_ready(0x8000_0138, DEFAULT_FORWARD_COMMAND));
        assert!(MISSILE_READY_STANCES_11_4186.contains(&0x8000_0138));
        assert_eq!(
            MISSILE_READY_STANCES[..4],
            MISSILE_READY_STANCES_11_4186[..4]
        );
    }

    #[test]
    fn damage_type_has_two_laws_because_it_has_two_carriers() {
        // §6.4 finding 1. A singleton on a notification, a mask on a weapon.
        for v in [
            0u32,
            0x1,
            0x2,
            0x4,
            0x8,
            0x10,
            0x20,
            0x40,
            0x80,
            0x100,
            0x200,
            0x400,
            0x1000_0000,
        ] {
            assert!(DamageType(v).is_singleton(), "{v:#x}");
            assert!(DamageType(v).is_valid_mask(), "{v:#x}");
        }
        // The four multi-bit weapon values retail actually sends.
        for v in [0x3u32, 0x42, 0x11, 0x14] {
            assert!(!DamageType(v).is_singleton(), "{v:#x}");
            assert!(DamageType(v).is_valid_mask(), "{v:#x}");
        }
        // Undeclared bits fail both.
        for v in [0x800u32, 0x2000_0000, 0xFFFF_FFFF] {
            assert!(!DamageType(v).is_singleton(), "{v:#x}");
            assert!(!DamageType(v).is_valid_mask(), "{v:#x}");
        }
        // §6.4 finding 4: BASE is 0x10000000, far above NETHER — which is why a bound
        // at NETHER passes the notification census and is still wrong about the enum.
        let bound_at_nether = |t: DamageType| t.0 <= DamageType::NETHER.0;
        assert!(!bound_at_nether(DamageType::BASE));
        assert!(DamageType::BASE.is_singleton());
    }

    #[test]
    fn neither_damage_type_name_table_covers_the_enum() {
        // §6.4 finding 2, as two predicates: HEALTH has verbs but no appraisal name,
        // BASE an appraisal name but no verbs, STAMINA and MANA neither.
        assert_eq!(DamageType::HEALTH.appraisal_name(), "");
        assert!(DamageType::HEALTH.has_combat_verbs());
        assert_eq!(DamageType::BASE.appraisal_name(), "Prismatic");
        assert!(!DamageType::BASE.has_combat_verbs());
        for t in [DamageType::STAMINA, DamageType::MANA] {
            assert_eq!(t.appraisal_name(), "");
            assert!(!t.has_combat_verbs());
        }
        // §6.4 finding 3: the names of a multi-type weapon, joined by `/` in ascending
        // bit order.
        assert_eq!(DamageType(0x3).appraisal_name(), "Slashing/Piercing");
        assert_eq!(DamageType(0x42).appraisal_name(), "Piercing/Electrical");
        assert_eq!(DamageType::UNDEF.appraisal_name(), "");
        assert_eq!(DamageType::SLASH.name(), Some("SLASH_DAMAGE_TYPE"));
    }

    #[test]
    fn an_object_with_no_attack_type_punches() {
        // §6.5 finding 3 + 4: zero substitutes `Unarmed`, a named composite retail
        // itself never sends.
        assert_eq!(AttackType::UNDEF.effective(), AttackType::UNARMED);
        assert_eq!(AttackType::SLASH.effective(), AttackType::SLASH);
        assert_eq!(
            AttackType::UNARMED.0,
            AttackType::PUNCH.0 | AttackType::KICK.0 | AttackType::OFFHAND_PUNCH.0
        );
        assert!(AttackType::UNARMED.is_valid_mask());
        // The mask law, not a member list: retail's ten values, including the
        // six-bit one, are all subsets of the singleton union.
        for v in [0x6u32, 0x4, 0x1, 0x0, 0x2, 0xA0, 0xA6, 0x1E6, 0x140, 0x82] {
            assert!(AttackType(v).is_valid_mask(), "{v:#x}");
        }
        assert!(!AttackType(0x8000).is_valid_mask());
        assert_eq!(
            AttackType::MULTI_STRIKE.0,
            AttackType::DOUBLE_SLASH.0
                | AttackType::TRIPLE_SLASH.0
                | AttackType::DOUBLE_THRUST.0
                | AttackType::TRIPLE_THRUST.0
                | AttackType::OFFHAND_DOUBLE_SLASH.0
                | AttackType::OFFHAND_TRIPLE_SLASH.0
                | AttackType::OFFHAND_DOUBLE_THRUST.0
                | AttackType::OFFHAND_TRIPLE_THRUST.0
        );
    }

    #[test]
    fn body_part_accepts_more_than_it_names() {
        // The four beyond ACE's `DamageLocation`, all named by §3.9.7.
        for (v, n) in [(16, "TORSO"), (18, "ARM"), (19, "LEG"), (20, "CLAW")] {
            assert_eq!(BodyPart(v).name(), Some(n));
            assert!(BodyPart(v).is_labelled());
        }
        // §3.13.7 labels the whole table.
        assert!(BodyPart(27).is_labelled());
        assert_eq!(BodyPart(27).name(), Some("NUM"));
        for v in [11, 14, 28, 1000] {
            assert!(!BodyPart(v).is_labelled(), "{v}");
        }
        assert!(BodyPart::UNDEFINED.is_labelled());
        assert_eq!(BodyPart::UNDEFINED.name(), Some("UNDEFINED"));
    }

    #[test]
    fn attack_conditions_keeps_the_high_dword_the_client_throws_away() {
        let c = AttackConditions(0x0000_0007_0000_000C);
        assert!(c.has(AttackConditions::SNEAK_ATTACK));
        assert!(c.has(AttackConditions::OVERPOWER));
        assert!(!c.has(AttackConditions::RECKLESSNESS));
        assert_eq!(c.high_dword(), 7);
        assert!(!c.is_known(), "a set high dword is outside the known bits");
        assert!(AttackConditions(0xC).is_known());
    }

    #[test]
    fn severity_bands_and_the_negative_hole() {
        assert_eq!(severity(-0.001), None, "a negative percent has no verb");
        assert_eq!(severity(f64::NAN), Some(Severity::Devastating));
        assert_eq!(severity(0.0), Some(Severity::Slightest));
        assert_eq!(severity(0.0999), Some(Severity::Slightest));
        assert_eq!(severity(0.1), Some(Severity::Slightest));
        assert_eq!(severity(0.25), Some(Severity::Moderate));
        assert_eq!(severity(0.5), Some(Severity::Heavy));
        assert_eq!(severity(1.0), Some(Severity::Devastating));
    }
}
