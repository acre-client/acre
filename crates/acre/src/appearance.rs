//! The wire `ObjDesc` (`net/messages-inbound.md` §3.7.3) as the runtime
//! appearance model (`dat/clothing.md` §3.5) — the one conversion a dressed
//! render needs before `ac_render::appearance::apply_obj_desc` can consume a
//! create's descriptor.
//!
//! The two forms differ ONLY in the subpalette scale: the wire carries
//! `offset/8` and `numcolors/8` as bytes, with a zero count meaning 256
//! units (clothing.md §3.5: "the wire ×8 shifts + 0→0x100"). Texture and
//! part changes cross as-is (packed DIDs already widened by `ac-proto`).
//! Confusing the two scales corrupts colours by a factor of 8 (§3.5's own
//! warning), so the scale itself lives once, on the model
//! ([`Subpalette::from_wire_units`]) — the CHAR_GEN record reads the same
//! bytes (`dat/chargen.md` §3.2) and would otherwise be a third copy. What
//! stays here is the rest of the conversion: the wire type, and adding
//! through the model's own §3.6 rules.

use ac_dat::clothing::{AnimPartChange, ObjDesc, Subpalette, TextureMapChange};
use ac_proto::objects as wire;
use ac_proto::objects::ObjDesc as WireObjDesc;
use ac_types::DataId;

/// A create's `ObjDesc` as the §3.5 runtime model. Entries are added through
/// the model's own `add_*` (the §3.6 supersede/replace rules), in wire order.
pub fn obj_desc_from_wire(w: &WireObjDesc) -> ObjDesc {
    let mut out = ObjDesc {
        palette_id: w.palette_id.map(DataId::new),
        ..Default::default()
    };
    for s in &w.subpalettes {
        out.add_subpalette(Subpalette::from_wire_units(
            DataId::new(s.sub_id),
            s.offset,
            s.numcolors,
        ));
    }
    for t in &w.tm_changes {
        out.add_texture_map_change(TextureMapChange {
            part_index: u32::from(t.part_index),
            old_tex: DataId::new(t.old_tex_id),
            new_tex: DataId::new(t.new_tex_id),
        });
    }
    for a in &w.ap_changes {
        out.add_anim_part_change(AnimPartChange {
            part_index: u32::from(a.part_index),
            part_id: DataId::new(a.part_id),
        });
    }
    out
}

/// `CPartArray::DoObjDescChangesFromDefault` on the **wire** descriptor —
/// `dat/clothing.md` §3.7 as CORRECTED by A·R101, and the whole of what an
/// in-session `0xF625 ObjDescEvent` (`net/messages-inbound.md` §3.7.9) does to
/// an object's appearance.
///
/// **The restore is PALETTES ONLY**, which is the correction: the body makes
/// exactly three calls — `RestorePalette` on every part, `DestroyPals`, then the
/// ordinary `DoObjDescChanges` — and *nothing puts a part model or a texture-map
/// override back*. So across two descriptors:
///
/// * every **palette** comes from the new descriptor and only from it. One the
///   previous descriptor named and this one does not is gone;
/// * a **part index** the previous descriptor named and this one does not
///   **keeps the previous model**;
/// * a **surface** whose texture override this descriptor does not name keeps the
///   previous one — *unless* its part was swapped, because
///   `CPhysicsPart::SetPart` → `SetGfxObjArray` calls `RestoreSurfaces` and
///   re-points the part at the new mesh's shared array. §3.7's apply order is
///   parts, then textures, then palettes, so the new descriptor's own overrides
///   for a swapped part still land.
///
/// It is expressed as a descriptor merge rather than as incremental state
/// because this client re-instantiates a model and dresses it **from default**
/// every time (`scene::dress_instance`). The merged descriptor applied from
/// default is the state retail's part array is left in; a client that simply
/// stored the new descriptor would strip every override the event did not
/// re-state, which is the failure §3.7.9 says retail hides — the server builds a
/// creature's ObjDesc from the base `ClothingBase` **plus** the equipped set, so
/// an unequipped slot arrives *named with its naked model* rather than absent.
///
/// **The merge walks the lists in ORDER and the last naming of a part wins**
/// (§3.6). That is not a detail: a real descriptor names the same part more than
/// once. A live login descriptor carries part 16 twice and eight other parts twice or three
/// times, and a merge that replaced the FIRST match in place — which this did
/// until it was measured on 2026-09-10 — dropped an un-equip's revert into a
/// slot a later stale duplicate then overrode. The helm stayed on the head.
///
/// **Wields hid it, and hid it for the wrong reason.** A re-wield event names
/// the part TWICE, so the second naming overwrote the same first slot with the
/// final value and happened to agree with the trailing duplicate; an un-equip
/// names it ONCE, so the duplicate won. That asymmetry — *"wields re-dress
/// live, removals do not"* — was the whole of the observed symptom.
///
/// `prev` of `None` (an object with no descriptor yet) makes this the identity.
pub fn apply_obj_desc_event(prev: Option<&WireObjDesc>, new: &WireObjDesc) -> WireObjDesc {
    let Some(prev) = prev else { return new.clone() };

    // **The lists are ORDERED and may name the same part twice, and the LAST
    // occurrence is the one that draws.** `dat/clothing.md` §3.6 resolves a
    // repeat by removing the first match and appending — which is what
    // `ObjDesc::add_anim_part_change` does — and `ac_render::appearance::
    // apply_obj_desc` walks the list overwriting, so both ends agree that the
    // last wins. Merging them as if they were sets keyed on `part_index` is
    // therefore wrong, and wrong in a way that only shows on a REVERT: see the
    // measured un-equip below.
    // Both lists are folded through the rule, `prev` included: the stored
    // descriptor is the WIRE list verbatim, so it can already carry duplicates
    // of its own (a live login descriptor names part 16 twice and eight other
    // parts twice or three times). Folding only `new` would leave the older of
    // prev's two namings in place to override the newer one.
    let mut ap_changes: Vec<_> = Vec::new();
    for a in prev.ap_changes.iter().chain(&new.ap_changes) {
        if let Some(i) = ap_changes
            .iter()
            .position(|p: &wire::AnimPartChange| p.part_index == a.part_index)
        {
            ap_changes.remove(i);
        }
        ap_changes.push(a.clone());
    }

    // Textures: the previous list minus every entry on a part this descriptor
    // SWAPS, then the new entries by the same §3.6 rule — keyed on
    // `(part, old)`, because `SetTextureMap` matches on
    // `GetOriginalTextureMapID()`, the base mesh's id and not the current
    // override, so two entries with the same pair are one retarget.
    let swapped: Vec<u8> = new.ap_changes.iter().map(|a| a.part_index).collect();
    let mut tm_changes: Vec<_> = prev
        .tm_changes
        .iter()
        .filter(|t| !swapped.contains(&t.part_index))
        .cloned()
        .collect();
    let kept: Vec<_> = std::mem::take(&mut tm_changes);
    for t in kept.iter().chain(&new.tm_changes) {
        if let Some(i) = tm_changes.iter().position(|p: &wire::TextureMapChange| {
            p.part_index == t.part_index && p.old_tex_id == t.old_tex_id
        }) {
            tm_changes.remove(i);
        }
        tm_changes.push(t.clone());
    }

    WireObjDesc {
        // The restore, in one line: palettes are the new descriptor's, whole.
        palette_id: new.palette_id,
        subpalettes: new.subpalettes.clone(),
        tm_changes,
        ap_changes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sub(id: u32) -> wire::Subpalette {
        wire::Subpalette {
            sub_id: id,
            offset: 1,
            numcolors: 2,
        }
    }
    fn tm(part: u8, old: u32, new: u32) -> wire::TextureMapChange {
        wire::TextureMapChange {
            part_index: part,
            old_tex_id: old,
            new_tex_id: new,
        }
    }
    fn ap(part: u8, gfx: u32) -> wire::AnimPartChange {
        wire::AnimPartChange {
            part_index: part,
            part_id: gfx,
        }
    }

    /// §3.7 CORRECTED: palettes REPLACE, parts and texture maps MERGE.
    #[test]
    fn palettes_replace_and_the_rest_survives() {
        let prev = WireObjDesc {
            palette_id: Some(0x0400_0067),
            subpalettes: vec![sub(0x0400_0AAA)],
            tm_changes: vec![tm(3, 0x0500_0001, 0x0500_0002)],
            ap_changes: vec![ap(3, 0x0100_0010), ap(9, 0x0100_0020)],
        };
        // A palette-only update: it names no part and no surface.
        let repaint = WireObjDesc {
            palette_id: Some(0x0400_0068),
            subpalettes: vec![sub(0x0400_0BBB)],
            ..Default::default()
        };
        let out = apply_obj_desc_event(Some(&prev), &repaint);
        // Replaced: the old subpalette is GONE, not merged.
        assert_eq!(out.palette_id, Some(0x0400_0068));
        assert_eq!(out.subpalettes, vec![sub(0x0400_0BBB)]);
        // Merged: both part swaps and the texture override survive an event
        // that does not name them.
        assert_eq!(out.ap_changes, vec![ap(3, 0x0100_0010), ap(9, 0x0100_0020)]);
        assert_eq!(out.tm_changes, vec![tm(3, 0x0500_0001, 0x0500_0002)]);

        // And an event with NO palettes at all leaves the object with none —
        // 233 of the captured 90,221 carry no palette (§3.7.9).
        let bare = WireObjDesc {
            ap_changes: vec![ap(9, 0x0100_0021)],
            ..Default::default()
        };
        let out = apply_obj_desc_event(Some(&prev), &bare);
        assert_eq!(out.palette_id, None);
        assert!(out.subpalettes.is_empty());
    }

    /// The hat going on: one part swapped, everything else standing.
    #[test]
    fn a_part_change_replaces_its_own_slot_and_clears_only_that_parts_textures() {
        let prev = WireObjDesc {
            palette_id: Some(0x0400_0067),
            subpalettes: vec![sub(0x0400_0AAA)],
            tm_changes: vec![
                tm(3, 0x0500_0001, 0x0500_0002),
                tm(9, 0x0500_0003, 0x0500_0004),
            ],
            ap_changes: vec![ap(3, 0x0100_0010), ap(9, 0x0100_0020)],
        };
        let hat = WireObjDesc {
            palette_id: Some(0x0400_0067),
            subpalettes: vec![sub(0x0400_0AAA)],
            ap_changes: vec![ap(3, 0x0100_00FF)],
            ..Default::default()
        };
        let out = apply_obj_desc_event(Some(&prev), &hat);
        // Part 3 takes the new model; part 9 keeps the old one. Asserted as
        // *which model draws* — §3.6's last naming — and not as list ORDER: the
        // rule appends, so a re-named part moves to the end, and an assertion on
        // position would be pinning an artefact of the implementation.
        let drawn = |d: &WireObjDesc, part: u8| -> Option<u32> {
            d.ap_changes
                .iter()
                .rfind(|a| a.part_index == part)
                .map(|a| a.part_id)
        };
        assert_eq!(drawn(&out, 3), Some(0x0100_00FF));
        assert_eq!(drawn(&out, 9), Some(0x0100_0020));
        assert_eq!(out.ap_changes.len(), 2, "two parts named, two entries");
        // Part 3's texture override went with its mesh (`RestoreSurfaces`);
        // part 9's — the surface this descriptor does not name — stands.
        assert_eq!(out.tm_changes, vec![tm(9, 0x0500_0003, 0x0500_0004)]);
    }

    /// Two retargets of the same original are one override, and the later wins;
    /// two on different originals are two.
    #[test]
    fn a_texture_retarget_is_keyed_on_the_original_id() {
        let prev = WireObjDesc {
            tm_changes: vec![tm(5, 0x0500_0001, 0x0500_0002)],
            ..Default::default()
        };
        let again = WireObjDesc {
            tm_changes: vec![
                tm(5, 0x0500_0001, 0x0500_0009), // same original -> replaces
                tm(5, 0x0500_00AA, 0x0500_00BB), // different original -> adds
            ],
            ..Default::default()
        };
        let out = apply_obj_desc_event(Some(&prev), &again);
        assert_eq!(
            out.tm_changes,
            vec![
                tm(5, 0x0500_0001, 0x0500_0009),
                tm(5, 0x0500_00AA, 0x0500_00BB)
            ]
        );
    }

    /// **The un-equip that was measured on the shard, 2026-09-10 — the shape
    /// every other fixture in this file lacked.**
    ///
    /// A live descriptor names part 16 TWICE (`0x010047F9` then
    /// `0x010004AE`), and §3.6 makes the LAST naming the one that draws. The
    /// server's un-equip then names part 16 ONCE with the bare head. A merge
    /// that replaces the first match in place puts the revert where the trailing
    /// duplicate overrides it, and the helm stays on — which is exactly what the
    /// live trace showed before this was fixed.
    ///
    /// The re-wield is in here too, because it is what made the defect look like
    /// it was not there: it names the part twice, so even the broken merge
    /// landed the final value. A gate with only the wield case passes over the
    /// bug.
    #[test]
    fn a_revert_survives_a_descriptor_that_names_the_same_part_twice() {
        const HELMED: u32 = 0x0100_04AE;
        const BARE: u32 = 0x0100_47F9;
        /// §3.6 / `apply_obj_desc`: what actually draws is the LAST naming.
        fn effective(d: &WireObjDesc, part: u8) -> Option<u32> {
            d.ap_changes
                .iter()
                .rfind(|a| a.part_index == part)
                .map(|a| a.part_id)
        }

        // The login descriptor, in the order the shard sent it.
        let login = WireObjDesc {
            ap_changes: vec![ap(16, BARE), ap(9, 0x0100_120D), ap(16, HELMED)],
            ..Default::default()
        };
        assert_eq!(
            effective(&login, 16),
            Some(HELMED),
            "the fixture must start helmed, or it is testing nothing"
        );

        // The un-equip: part 16 named ONCE, with the bare head.
        let unequip = WireObjDesc {
            ap_changes: vec![ap(16, BARE)],
            ..Default::default()
        };
        let off = apply_obj_desc_event(Some(&login), &unequip);
        assert_eq!(
            effective(&off, 16),
            Some(BARE),
            "the helm stayed on: a revert was merged into a slot that a later stale \
             duplicate of part 16 then overrode (the 2026-09-10 live finding)"
        );
        // The stale duplicate is GONE rather than merely outvoted.
        assert_eq!(
            off.ap_changes.iter().filter(|a| a.part_index == 16).count(),
            1,
            "§3.6 removes the first match and appends; it does not accumulate"
        );
        // A part the event never named keeps its model.
        assert_eq!(effective(&off, 9), Some(0x0100_120D));

        // The re-wield names it twice — the case that passed even when broken.
        let rewield = WireObjDesc {
            ap_changes: vec![ap(16, BARE), ap(16, HELMED)],
            ..Default::default()
        };
        let on = apply_obj_desc_event(Some(&off), &rewield);
        assert_eq!(effective(&on, 16), Some(HELMED));
        assert_eq!(effective(&on, 9), Some(0x0100_120D));
    }

    /// The same ordering law on the texture list: a retarget re-stated later
    /// wins, and the list does not grow a stale twin.
    #[test]
    fn a_repeated_texture_retarget_does_not_accumulate() {
        let prev = WireObjDesc {
            tm_changes: vec![
                tm(5, 0x0500_0001, 0x0500_0002),
                tm(5, 0x0500_0001, 0x0500_0003),
            ],
            ..Default::default()
        };
        let next = WireObjDesc {
            tm_changes: vec![tm(5, 0x0500_0001, 0x0500_0009)],
            ..Default::default()
        };
        let out = apply_obj_desc_event(Some(&prev), &next);
        assert_eq!(
            out.tm_changes
                .iter()
                .filter(|t| t.part_index == 5 && t.old_tex_id == 0x0500_0001)
                .count(),
            1
        );
        assert_eq!(out.tm_changes.last().unwrap().new_tex_id, 0x0500_0009);
    }

    /// No previous descriptor: the event is the whole appearance.
    #[test]
    fn no_previous_descriptor_is_the_identity() {
        let d = WireObjDesc {
            ap_changes: vec![ap(1, 0x0100_0001)],
            ..Default::default()
        };
        assert_eq!(apply_obj_desc_event(None, &d), d);
    }

    /// §3.5: wire bytes are 8-colour units; a zero count is the full 2048.
    /// The scale itself lives on the model now (03-CANON) and is round-tripped
    /// there; this pins that THIS conversion still calls it.
    #[test]
    fn subpalette_scale() {
        let scale = |o, n| {
            let s = Subpalette::from_wire_units(DataId::new(0x0400_0BEF), o, n);
            (s.offset, s.num_colors)
        };
        assert_eq!(scale(0, 0), (0, 0x800));
        assert_eq!(scale(1, 1), (8, 8));
        assert_eq!(scale(0x3F, 0x02), (0x1F8, 16));
    }

    #[test]
    fn converts_every_list_in_order() {
        let w = WireObjDesc {
            palette_id: Some(0x0400_007E),
            subpalettes: vec![
                wire::Subpalette {
                    sub_id: 0x0400_0BEF,
                    offset: 0,
                    numcolors: 0,
                },
                wire::Subpalette {
                    sub_id: 0x0400_0001,
                    offset: 2,
                    numcolors: 3,
                },
            ],
            tm_changes: vec![wire::TextureMapChange {
                part_index: 5,
                old_tex_id: 0x0500_0001,
                new_tex_id: 0x0500_0002,
            }],
            ap_changes: vec![wire::AnimPartChange {
                part_index: 5,
                part_id: 0x0100_0042,
            }],
        };
        let d = obj_desc_from_wire(&w);
        assert_eq!(d.palette_id, Some(DataId::new(0x0400_007E)));
        // A full-palette entry drops the partial that follows it (§3.6).
        assert_eq!(d.subpalettes.len(), 1);
        assert!(d.subpalettes[0].is_full_palette());
        assert_eq!(d.tm_changes.len(), 1);
        assert_eq!(d.tm_changes[0].part_index, 5);
        assert_eq!(d.tm_changes[0].new_tex, DataId::new(0x0500_0002));
        assert_eq!(d.ap_changes.len(), 1);
        assert_eq!(d.ap_changes[0].part_id, DataId::new(0x0100_0042));
    }
}
