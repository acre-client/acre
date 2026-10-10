//! `world/inventory.md` §3.16 — `ACCWeenieObject::GetObjectName`, the ONE
//! accessor every place in the UI that spells an object goes through.
//!
//! It is not a field read: it **composes** a string, and the step that matters
//! most is the one no message carries — when the server sent no plural name,
//! the client makes one by appending `"s"` (or `"es"` after a trailing `'s'`).
//! That is where *"Pyreals"* comes from; retail servers send no plural on any
//! of the 38,839 coin rows in the retail corpus, so retail's own client reached
//! this append rule for every coin stack it ever drew.
//!
//! **It really is a fallback, not the rule.** Of the descriptors that *do*
//! carry a server plural, 76.9 % differ from what the append rule would produce
//! (*"Bread"* → *"Loaves of Bread"*). A client that always synthesises, or that
//! always trusts, is wrong on most of the corpus. Take the field when it is
//! non-empty; synthesise only when it is not.
//!
//! **The sibling rule in the qualities layer is DIFFERENT** —
//! `CACQualities::InqPluralNameString` (`types/qualities.md` §3.11) appends
//! `"es"` after `'s'` **or `'x'`** and answers the literal *"items"* with no
//! name at all. Two pluralisers, one client; this is §3.16's, the one the
//! toolbar's name line and the item-cell tooltip use.

/// §3.16's `NameType` — the PDB's own enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameType {
    Singular = 0,
    Plural = 1,
    /// Picks by `_stackSize`: a stack of 2+ spells the plural, anything else
    /// the singular. **The argument is rewritten**, which is what routes an
    /// `Appropriate` stack into the plural arm *and its fallback*.
    Appropriate = 2,
}

/// The descriptor fields §3.16 reads. `plural` is the wire's `_plural_name`:
/// a cleared `PluralName` header bit and a present-but-empty string are **the
/// same case** to the client — it never inspects the header, only the buffer.
#[derive(Debug, Clone, Copy, Default)]
pub struct NameParts<'a> {
    pub name: &'a str,
    pub plural: Option<&'a str>,
    /// `_stackSize`; 0 counts as "not a stack".
    pub stack_size: u32,
    /// `_bitfield` — bit `0x40` is half of step 4's `'+'` strip.
    pub bitfield: u32,
    /// `pwd._material_type` — step 3 runs only when it is > 0.
    pub material_type: u32,
    /// `AppraisalSystem::InqMaterialName(material_type)`, looked up by the caller (this crate
    /// reads no DAT): the `0x27000000` mapper's name with `_` → space, `None` when the id is
    /// not in the table.
    pub material: Option<&'a str>,
}

/// `pwd._bitfield` bit 0x40 — the object-description flag (`xref:` ACE names it
/// `HiddenAdmin`) that step 4's `'+'` strip requires. It is why the reference
/// character (an admin-flagged `+Name`) can appear without its plus.
pub const BF_STRIP_LEADING_PLUS: u32 = 0x40;

/// `ACCWeenieObject::GetObjectName(type, want_backpack = 0)` (§3.16).
///
/// All four steps. Step 3, the material rewrite, is [`material_rewrite`] (A·R333, item TS1).
///
/// Step 0 (`want_backpack`'s fixed English *"Backpack"*) is likewise absent:
/// every caller in the A·R41 set passes `want_backpack = 0`, so the path is
/// unreachable from anything this client does.
pub fn object_name(p: &NameParts, ty: NameType) -> String {
    // Step 1 — pick the spelling. `Appropriate` REWRITES its own argument, so a
    // stack of 2+ carrying no plural still lands in step 2's append.
    let mut ty = ty;
    if ty == NameType::Appropriate {
        ty = if p.stack_size < 2 {
            NameType::Singular
        } else {
            NameType::Plural
        };
    }
    let composed = match ty {
        NameType::Plural => match p.plural.filter(|s| !s.is_empty()) {
            // The server sent one: take it verbatim.
            Some(plural) => plural.to_string(),
            // Step 2 — THE FALLBACK, and it is what makes "Pyreals". The
            // singular copy runs with the requested type still `NAME_PLURAL`,
            // and the singular arm re-tests it.
            None => pluralise(p.name),
        },
        // `Singular` (and `Appropriate` below 2) never re-tests.
        _ => p.name.to_string(),
    };
    // The zero-length edge: an empty name returns at once, skipping steps 3 and 4.
    if composed.is_empty() {
        return composed;
    }
    // Step 3 — the material rewrite, after step 2 (so a material item pluralises on its noun).
    let composed = if p.material_type > 0 {
        material_rewrite(&composed, p.material)
    } else {
        composed
    };
    // Step 4 — the `'+'` strip. BOTH halves are required: an ordinary item
    // literally named "+something" keeps its plus.
    if p.bitfield & BF_STRIP_LEADING_PLUS != 0 {
        if let Some(rest) = composed.strip_prefix('+') {
            return rest.to_string();
        }
    }
    composed
}

/// §3.16 step 3, exactly (A·R333): the material string starts empty and `InqMaterialName` fills
/// it (its return is not read); `replace(name, material, "")`; the name is trimmed of edge
/// whitespace **only when that replace removed something**; then `"%s %s"`, material first.
/// *Salvage (3)* + Sapphire → *Sapphire Salvage (3)*, and the rewrite is idempotent.
///
/// [DERIVED — an id the table does not name leaves the material empty, and §3.16 states the
/// rewrite has NO defined output then (`replace` with an empty needle); ours keeps the composed
/// name as it stands (item TS1; the register's UNREACHABLE row)]
pub fn material_rewrite(name: &str, material: Option<&str>) -> String {
    let Some(material) = material.filter(|m| !m.is_empty()) else {
        return name.to_string();
    };
    let removed = name.contains(material);
    let rest = name.replace(material, "");
    let rest = if removed { rest.trim() } else { rest.as_str() };
    format!("{material} {rest}")
}

/// §3.16 step 2's append rule, alone: `'s'` → `"es"`, otherwise `"s"`.
///
/// One edge worth carrying: a **zero-length** singular returns the empty buffer
/// immediately, appending nothing (and, in the full accessor, skipping steps 3
/// and 4 entirely).
pub fn pluralise(name: &str) -> String {
    if name.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(name.len() + 2);
    out.push_str(name);
    if name.ends_with('s') {
        out.push_str("es");
    } else {
        out.push('s');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts<'a>(name: &'a str, plural: Option<&'a str>, stack: u32) -> NameParts<'a> {
        NameParts {
            name,
            plural,
            stack_size: stack,
            bitfield: 0,
            material_type: 0,
            material: None,
        }
    }

    /// §3.16 step 2 — the fallback that makes "Pyreals", and the `'s'` arm.
    #[test]
    fn a_missing_plural_is_synthesised_with_s_or_es() {
        assert_eq!(pluralise("Pyreal"), "Pyreals");
        assert_eq!(pluralise("Brass"), "Brasses");
        // The zero-length edge appends nothing.
        assert_eq!(pluralise(""), "");
    }

    /// The whole point of `NAME_APPROPRIATE`: it rewrites its own argument, so
    /// a stack of 2+ reaches the plural arm AND its fallback.
    #[test]
    fn appropriate_routes_by_stack_size_and_reaches_the_fallback() {
        let coin = parts("Pyreal", None, 25000);
        assert_eq!(object_name(&coin, NameType::Appropriate), "Pyreals");
        // Below 2 (0 included — 0 is "not a stack") it is the singular, with no
        // append at all.
        assert_eq!(
            object_name(&parts("Pyreal", None, 1), NameType::Appropriate),
            "Pyreal"
        );
        assert_eq!(
            object_name(&parts("Pyreal", None, 0), NameType::Appropriate),
            "Pyreal"
        );
    }

    /// It is a FALLBACK, not the rule: 76.9 % of the corpus's server plurals
    /// disagree with the append, so a non-empty field always wins.
    #[test]
    fn a_server_plural_wins_and_an_empty_one_is_the_same_as_none() {
        let bread = parts("Bread", Some("Loaves of Bread"), 4);
        assert_eq!(
            object_name(&bread, NameType::Appropriate),
            "Loaves of Bread"
        );
        // A present-but-EMPTY string is the same case as a cleared header bit.
        let empty = parts("Bread", Some(""), 4);
        assert_eq!(object_name(&empty, NameType::Appropriate), "Breads");
        // NAME_PLURAL asked for outright still falls back.
        assert_eq!(
            object_name(&parts("Orb", None, 1), NameType::Plural),
            "Orbs"
        );
        // NAME_SINGULAR never appends, whatever the stack says.
        assert_eq!(
            object_name(&parts("Orb", Some("Orbs"), 9), NameType::Singular),
            "Orb"
        );
    }

    /// Step 4 needs BOTH the leading '+' and bitfield 0x40.
    #[test]
    fn the_plus_strip_needs_both_halves() {
        let flagged = NameParts {
            name: "+Ashen Keeper",
            plural: None,
            stack_size: 1,
            bitfield: BF_STRIP_LEADING_PLUS,
            ..NameParts::default()
        };
        assert_eq!(object_name(&flagged, NameType::Appropriate), "Ashen Keeper");
        // The flag without a plus: unchanged.
        let no_plus = NameParts {
            name: "Ashen Keeper",
            ..flagged
        };
        assert_eq!(object_name(&no_plus, NameType::Appropriate), "Ashen Keeper");
        // The plus without the flag: an ordinary item keeps it.
        let no_flag = NameParts {
            bitfield: 0,
            ..flagged
        };
        assert_eq!(
            object_name(&no_flag, NameType::Appropriate),
            "+Ashen Keeper"
        );
    }
}
