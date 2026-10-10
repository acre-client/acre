//! Full-desc resolution and incorporation — `framework.md` §3.3/§3.4.
//!
//! A desc with `m_type != 0` IS its full desc. A type-0 desc is a base
//! reference: (`base_layout`, `base_element`) name the real description,
//! bases can chain, and every level's overrides fold on top, outermost
//! last. A reference cycle fails cleanly through the add-unique guard.

use ac_dat::uilayout::{BaseProperty, ElementDesc, LayoutDesc, StateDesc};

use crate::layout::{anchored_box, Rect};

#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    #[error("layout 0x{0:08X} is not loaded")]
    MissingLayout(u32),
    #[error("element 0x{element:08X} not in layout 0x{layout:08X}")]
    MissingElement { layout: u32, element: u32 },
    #[error("base-reference cycle at (layout 0x{layout:08X}, element 0x{element:08X}) (§3.3: add_unique guard)")]
    Cycle { layout: u32, element: u32 },
}

/// **The UI's DAT bootstrap** (item DP2 — the one copy of what was written in
/// every UI caller): `MASTER_PROPERTY` (`0x39000001`) off the portal DAT, then
/// every UI_LAYOUT record of the local DAT parsed against it (`uilayout.md` §4: a
/// parse dependency) and every STRING_TABLE record. The caller opens the two
/// containers (which local DAT, any identity check, is its policy).
pub struct UiDats {
    pub mp: ac_dat::uilayout::MasterProperty,
    pub set: LayoutSet,
    pub strings: crate::draw::StringTables,
}

impl UiDats {
    pub fn load<P, L>(
        portal: &mut ac_dat::container::Container<P>,
        local: &mut ac_dat::container::Container<L>,
    ) -> Result<UiDats, String>
    where
        P: std::io::Read + std::io::Seek,
        L: std::io::Read + std::io::Seek,
    {
        use ac_dat::did::{range_of, DB_TYPE_STRING_TABLE, DB_TYPE_UI_LAYOUT};
        let mp_entry = portal
            .lookup(ac_types::DataId(0x3900_0001))
            .map_err(|e| e.to_string())?
            .ok_or("MASTER_PROPERTY missing")?;
        let mp_bytes = portal.read(&mp_entry).map_err(|e| e.to_string())?;
        let mp = ac_dat::uilayout::MasterProperty::parse(&mp_bytes).map_err(|e| e.to_string())?;
        let (layouts, tables) = (range_of(DB_TYPE_UI_LAYOUT), range_of(DB_TYPE_STRING_TABLE));
        let mut set = LayoutSet::new();
        set.bounds = crate::tree::SizeBounds::from_master(&mp);
        set.input = crate::input::InputProps::from_master(&mp);
        let mut strings = crate::draw::StringTables::new();
        let entries = local.entries().map_err(|e| e.to_string())?;
        for e in &entries {
            let raw = e.id.raw();
            if layouts.contains(&raw) {
                let bytes = local.read(e).map_err(|err| err.to_string())?;
                let ld = LayoutDesc::parse(&bytes, &mp)
                    .map_err(|err| format!("layout 0x{raw:08X}: {err}"))?;
                set.insert(raw, ld);
            } else if tables.contains(&raw) {
                let bytes = local.read(e).map_err(|err| err.to_string())?;
                let st = ac_dat::stringtable::StringTable::parse(&bytes)
                    .map_err(|err| format!("string table 0x{raw:08X}: {err}"))?;
                strings.insert(raw, st);
            }
        }
        Ok(UiDats { mp, set, strings })
    }
}

/// Which reading of `m_uiReadOrder` a resolution uses (§3.4 steps 4–5).
///
/// [`ReadOrder::Namespaced`] is the law and the only value the client ever
/// runs; [`ReadOrder::Flat`] suppresses the shift, reproducing what a reader
/// that never noticed steps 4–5 builds. It exists so the parity census can
/// state what the law fixes — a count of the retail parents whose children
/// collide on (z, read order) either way — and for nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReadOrder {
    #[default]
    Namespaced,
    Flat,
}

/// The loaded UI_LAYOUT records a resolution runs against. The client fills
/// this from `ac-dat` (the fetch-by-DID half of `CreateRootElementByDataID`);
/// keeping it a plain map keeps I/O policy out of this crate.
#[derive(Default)]
pub struct LayoutSet {
    layouts: std::collections::HashMap<u32, LayoutDesc>,
    /// The four `UICore_Element_min/max_width/height` name ids, resolved against the
    /// MASTER_PROPERTY the layouts were parsed with — what `UIElement::ResizeTo` clamps by on
    /// every call, the attach-time mapping included (`framework.md` §3.15.6 item 3, item PBAR1).
    pub bounds: crate::tree::SizeBounds,
    /// The §3.11–§3.15 property names resolved against the same MASTER_PROPERTY — what a
    /// tree built from this set reads for `GetShouldBeMouseVisible`'s base rule at a
    /// `UIElement_ListBox::SetState` (`framework.md` §3.12.5.1, A·R504; item PN2). A test's
    /// empty set names none.
    pub input: crate::input::InputProps,
}

impl LayoutSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, did: u32, layout: LayoutDesc) {
        self.layouts.insert(did, layout);
    }

    pub fn get(&self, did: u32) -> Option<&LayoutDesc> {
        self.layouts.get(&did)
    }

    /// `LayoutDesc::AccessElementDesc` — element lookup in a layout's hash
    /// (§3.1; miss is a failure, not a default).
    pub fn access_element(&self, layout: u32, element: u32) -> Result<&ElementDesc, ResolveError> {
        let ld = self
            .layouts
            .get(&layout)
            .ok_or(ResolveError::MissingLayout(layout))?;
        ld.elements
            .get(element)
            .ok_or(ResolveError::MissingElement { layout, element })
    }

    /// `LayoutDesc::InqFullDesc` (§3.3): resolve a desc to its full desc.
    /// The per-(layout, element) cache the client keeps is an optimization
    /// the spec notes as switchable; this implementation resolves directly
    /// (101 retail layouts make it cheap) — same result, no second copy.
    pub fn inq_full_desc(&self, d: &ElementDesc) -> Result<ElementDesc, ResolveError> {
        self.inq_full_desc_with(d, ReadOrder::Namespaced)
    }

    /// [`LayoutSet::inq_full_desc`] under a chosen reading of the read order.
    /// Only the census passes anything but [`ReadOrder::Namespaced`].
    pub fn inq_full_desc_with(
        &self,
        d: &ElementDesc,
        mode: ReadOrder,
    ) -> Result<ElementDesc, ResolveError> {
        let mut seen: Vec<(u32, u32)> = Vec::new();
        self.inq_full_desc_inner(d, &mut seen, mode)
    }

    fn inq_full_desc_inner(
        &self,
        d: &ElementDesc,
        seen: &mut Vec<(u32, u32)>,
        mode: ReadOrder,
    ) -> Result<ElementDesc, ResolveError> {
        if d.etype != 0 {
            return Ok(d.clone());
        }
        let key = (d.base_element, d.base_layout);
        // §3.3: fail unless the pair adds UNIQUELY to `seen`.
        if seen.contains(&key) {
            return Err(ResolveError::Cycle {
                layout: d.base_layout,
                element: d.base_element,
            });
        }
        seen.push(key);
        let base = self.access_element(d.base_layout, d.base_element)?;
        let mut out = self.inq_full_desc_inner(base, seen, mode)?;
        let old = (out.width, out.height);
        incorporate_element_with(&mut out, d, mode);
        let new = (out.width, out.height);
        if old != new {
            self.reanchor_children(&mut out, Some(d), old, new);
        }
        Ok(out)
    }

    /// `StateDesc::UpdateSizeAndPosition` on descs (`widgets.md` §3.6): a
    /// base reference whose override resizes the base (a 300×600 panel root
    /// hosted in a 300×362 tab; a 79-px button template instanced 88 wide)
    /// re-anchors the base's CHILDREN by their edge words from the base's
    /// authored span to the override's — the same law the element tree runs,
    /// applied at desc level so the children's authored boxes are already in
    /// the override's space when they attach. A child that is itself a base
    /// reference is resolved to find its authored box; the anchored box is
    /// written back as that child's own override (flags 0x1E), so its own
    /// children re-anchor in turn when IT resolves.
    ///
    /// `framework.md` §3.4 step 6 (A·R266): only what the override `o` did NOT author
    /// moves — a child whose id is in `o`'s child hash is skipped whole, positioned or
    /// not — and `ElementDesc::UpdateSizeAndPosition` recurses: a moved child re-lays
    /// ITS OWN children from its before-box to its after-box, a base reference's own
    /// child list included (item VW4 — before it, a reference child's box moved and its
    /// children stayed in the base's span: the vendor's Buy buttons at x 732 in a
    /// 600-wide panel). The recursion below the top level has no override to skip.
    /// A base with no authored span at all (the size-less shared Button template)
    /// anchors nothing — its instance's children are the authored ones.
    fn reanchor_children(
        &self,
        out: &mut ElementDesc,
        o: Option<&ElementDesc>,
        old: (i32, i32),
        new: (i32, i32),
    ) {
        if old.0 <= 0 || old.1 <= 0 {
            return;
        }
        for (id, c) in out.children.entries.iter_mut() {
            if o.is_some_and(|o| o.children.get(*id).is_some()) {
                continue;
            }
            let authored = if c.etype != 0 {
                Rect {
                    x: c.x,
                    y: c.y,
                    w: c.width,
                    h: c.height,
                }
            } else {
                match self.inq_full_desc(c) {
                    Ok(f) => Rect {
                        x: f.x,
                        y: f.y,
                        w: f.width,
                        h: f.height,
                    },
                    Err(_) => continue,
                }
            };
            let nb = anchored_box(c.edges, authored, authored, old, new);
            if nb == authored {
                continue;
            }
            c.x = nb.x;
            c.y = nb.y;
            c.width = nb.w;
            c.height = nb.h;
            c.base.flags |= 0x1E;
            if (nb.w, nb.h) != (authored.w, authored.h) {
                self.reanchor_children(c, None, (authored.w, authored.h), (nb.w, nb.h));
            }
        }
    }
}

/// `ElementDesc::Incorporate` (§3.4): fold the overriding ref `o` onto the
/// resolved base. `etype`/`base_element`/`base_layout` stay the base's —
/// which is what terminates resolution with a concrete widget type.
///
/// **A read order is namespaced per override (§3.4, A·R30), and steps 4–5 are
/// what carries the namespace.** The DAT numbers an override's children from 1
/// in the *override's own* list, so read flat they collide with the base's own
/// 1..n. Step 4 counts the base children the override does NOT name (`n`);
/// step 5 adds `n` to the `read_order` of every child the override contributes
/// **whole**, so the override's list sorts after everything it merely inherits.
/// Two consequences a client must not blur:
///
/// - an **overridden** child (id present in both hashes) takes the override's
///   read order by step 2 with **no** shift — the recursion returns before the
///   shift site;
/// - the shift lands on the added child only, **never** on its descendants: a
///   subtree arrives with its own internal numbering intact.
///
/// The worked example is the world map (`framework.md` §3.4): `classic_map`'s
/// body is a reference to the shared scroll-frame template, whose five
/// nine-slice children are read orders 1–5 (the **opaque parchment centre is
/// 3**); the override adds one content region numbered 1, and `n = 5` makes it
/// **6** — last in the z = 0 band, painted over the parchment. Read flat it is
/// 1 and the frame paints over the map, which is the panel that proved it.
pub fn incorporate_element(base: &mut ElementDesc, o: &ElementDesc) {
    incorporate_element_with(base, o, ReadOrder::Namespaced)
}

/// [`incorporate_element`] under a chosen reading of the read order — the
/// census's entry point, and the only caller that ever passes
/// [`ReadOrder::Flat`].
pub fn incorporate_element_with(base: &mut ElementDesc, o: &ElementDesc, mode: ReadOrder) {
    // The element's own base state merges first...
    incorporate_state_pos(base, o);
    // ...then o's id fields copy UNCONDITIONALLY.
    base.element_id = o.element_id;
    base.default_state = o.default_state;
    base.edges = o.edges;
    base.read_order = o.read_order;
    // Per state in o's hash: merge into the matching base state, or add whole.
    for (k, os) in &o.states.entries {
        match base.states.entries.iter_mut().find(|(bk, _)| bk == k) {
            Some((_, bs)) => incorporate_state(bs, os),
            None => base.states.add_head(*k, os.clone()),
        }
    }
    // Step 4: the count of INHERITED-ONLY children — the base's children whose
    // id the override does not carry. One stack slot in the original, complete
    // before step 5 runs.
    let n = match mode {
        ReadOrder::Namespaced => base
            .children
            .entries
            .iter()
            .filter(|(bk, _)| o.children.get(*bk).is_none())
            .count() as u32,
        ReadOrder::Flat => 0,
    };
    // Step 5: per child in o's hash — recurse into the matching base child, or
    // add it whole with the read order shifted past the inherited ones. The add
    // is `IntrusiveHashTable::add`, a HEAD insert into the key's own bucket
    // (§3.4.1), which is what fixes construction order for an exact tie.
    for (k, oc) in &o.children.entries {
        match base.children.entries.iter_mut().find(|(bk, _)| bk == k) {
            Some((_, bc)) => incorporate_element_with(bc, oc, mode),
            None => {
                let mut c = oc.clone();
                c.read_order += n;
                base.children.add_head(*k, c);
            }
        }
    }
}

/// `StateDesc::Incorporate` (§3.4) for the element's embedded base state,
/// including the position fields that live on the element in the parsed
/// model (ElementDesc IS-A StateDesc on the wire; the flags mask governs
/// which of the six values copy).
fn incorporate_state_pos(base: &mut ElementDesc, o: &ElementDesc) {
    let f = o.base.flags;
    base.base.flags |= f;
    if f & 0x01 != 0 {
        base.base.pass_to_children = o.base.pass_to_children;
    }
    if f & 0x02 != 0 {
        base.x = o.x;
    }
    if f & 0x04 != 0 {
        base.y = o.y;
    }
    if f & 0x08 != 0 {
        base.width = o.width;
    }
    if f & 0x10 != 0 {
        base.height = o.height;
    }
    if f & 0x20 != 0 {
        base.z_level = o.z_level;
    }
    merge_media_props(&mut base.base, &o.base);
}

/// `StateDesc::Incorporate` (§3.4) for a state hash entry. A v1 state
/// carries no positions (its flags position bits are gated zero by the
/// parser's caller), so only the flag OR, pass-to-children, media and
/// properties apply.
fn incorporate_state(base: &mut StateDesc, o: &StateDesc) {
    base.flags |= o.flags;
    if o.flags & 0x01 != 0 {
        base.pass_to_children = o.pass_to_children;
    }
    merge_media_props(base, o);
}

/// §3.4: concatenate media (o's list appended); o's properties replace
/// same-name entries, new ones are added.
fn merge_media_props(base: &mut StateDesc, o: &StateDesc) {
    base.media.extend(o.media.iter().cloned());
    for (k, op) in &o.properties.entries {
        match base.properties.entries.iter_mut().find(|(bk, _)| bk == k) {
            Some((_, bp)) => *bp = op.clone(),
            None => base.properties.entries.push((*k, op.clone())),
        }
    }
}

/// The §3.6 property chain's last two probes, shared by `tree`: a state's
/// collection is one hash find.
pub(crate) fn state_property(st: &StateDesc, name: u32) -> Option<&BaseProperty> {
    st.properties.get(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::uilayout::IHash;

    fn ih<V>(entries: Vec<(u32, V)>) -> IHash<V> {
        IHash {
            bucket_index: 0,
            entries,
        }
    }

    fn el(id: u32, etype: u32, base_layout: u32, base_element: u32) -> ElementDesc {
        ElementDesc {
            base: StateDesc {
                state_id: 0,
                pass_to_children: false,
                flags: 0,
                properties: ih(vec![]),
                media: vec![],
            },
            read_order: 0,
            element_id: id,
            etype,
            base_element,
            base_layout,
            default_state: 0,
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            z_level: 0,
            edges: [0; 4],
            states: ih(vec![]),
            children: ih(vec![]),
        }
    }

    fn layout(did: u32, elements: Vec<ElementDesc>) -> LayoutDesc {
        LayoutDesc {
            did,
            display_width: 800,
            display_height: 600,
            elements: ih(elements.into_iter().map(|e| (e.element_id, e)).collect()),
        }
    }

    #[test]
    fn non_zero_type_is_its_own_full_desc() {
        let set = LayoutSet::new();
        let d = el(1, 7, 0, 0);
        assert_eq!(set.inq_full_desc(&d).unwrap().etype, 7);
    }

    #[test]
    fn chain_resolves_to_deepest_type_with_ref_identity() {
        // A -> B -> concrete: the resolved desc has the CONCRETE type but the
        // OUTERMOST ref's element id (§3.4: id copies unconditionally).
        let mut set = LayoutSet::new();
        let mut concrete = el(0x10, 0xC, 0, 0);
        concrete.x = 5;
        concrete.base.flags = 0x02;
        let mid = el(0x20, 0, 0x2100_0001, 0x10);
        set.insert(0x2100_0001, layout(0x2100_0001, vec![concrete]));
        set.insert(0x2100_0002, layout(0x2100_0002, vec![mid]));
        let outer = el(0x30, 0, 0x2100_0002, 0x20);
        let full = set.inq_full_desc(&outer).unwrap();
        assert_eq!(full.etype, 0xC);
        assert_eq!(full.element_id, 0x30);
        assert_eq!(full.x, 5); // base's position survives (outer set no bits)
    }

    #[test]
    fn a_resizing_override_reanchors_the_base_children() {
        // §3.6 on descs: a 100×25 tab template (left cap 17 fixed, mid
        // stretching [1,1,1,2], right cap docked [2,1,1,2]) instanced 72
        // wide → mid 38 wide, right cap at x=55; a 600-tall panel root
        // hosted 362 tall → a bottom-docked button [1,2,2,1] at y=562 moves
        // to 299 (600→337 is Δ −263), a [1,1,1,1] sub-panel at (0,25) 575 tall becomes 337.
        let mut set = LayoutSet::new();
        let mut tmpl = el(0x10, 0xC, 0, 0);
        tmpl.base.flags = 0x1E;
        tmpl.width = 100;
        tmpl.height = 25;
        let mut left = el(0x11, 3, 0, 0);
        left.base.flags = 0x1E;
        left.width = 17;
        left.height = 25;
        left.edges = [1, 1, 2, 2];
        let mut mid = el(0x12, 3, 0, 0);
        mid.base.flags = 0x1E;
        mid.x = 17;
        mid.width = 66;
        mid.height = 25;
        mid.edges = [1, 1, 1, 2];
        let mut right = el(0x13, 3, 0, 0);
        right.base.flags = 0x1E;
        right.x = 83;
        right.width = 17;
        right.height = 25;
        right.edges = [2, 1, 1, 2];
        tmpl.children = ih(vec![(0x11, left), (0x12, mid), (0x13, right)]);
        set.insert(0x2100_0001, layout(0x2100_0001, vec![tmpl]));
        let mut tab = el(0x20, 0, 0x2100_0001, 0x10);
        tab.base.flags = 0x1E;
        tab.width = 72;
        tab.height = 25;
        let full = set.inq_full_desc(&tab).unwrap();
        let boxes: Vec<(u32, i32, i32)> = full
            .children
            .entries
            .iter()
            .map(|(k, c)| (*k, c.x, c.width))
            .collect();
        assert_eq!(boxes, vec![(0x11, 0, 17), (0x12, 17, 38), (0x13, 55, 17)]);

        // The tall-panel case, with the child itself a base reference.
        let mut root = el(0x30, 8, 0, 0);
        root.base.flags = 0x1E;
        root.width = 300;
        root.height = 600;
        let mut sub_ref = el(0x31, 0, 0x2100_0002, 0x40);
        sub_ref.base.flags = 0x1E;
        sub_ref.y = 25;
        sub_ref.width = 300;
        sub_ref.height = 575;
        sub_ref.edges = [1, 1, 1, 1];
        root.children = ih(vec![(0x31, sub_ref)]);
        let mut sub = el(0x40, 8, 0, 0);
        sub.base.flags = 0x1E;
        sub.width = 300;
        sub.height = 600;
        let mut button = el(0x41, 1, 0, 0);
        button.base.flags = 0x1E;
        button.x = 9;
        button.y = 562;
        button.width = 88;
        button.height = 33;
        button.edges = [1, 2, 2, 1];
        sub.children = ih(vec![(0x41, button)]);
        set.insert(0x2100_0002, layout(0x2100_0002, vec![root, sub]));
        let mut tab = el(0x50, 0, 0x2100_0002, 0x30);
        tab.base.flags = 0x1E;
        tab.width = 300;
        tab.height = 362;
        let full = set.inq_full_desc(&tab).unwrap();
        let sub_ref = &full.children.entries[0].1;
        assert_eq!((sub_ref.y, sub_ref.height), (25, 337));

        // The shared Button template: a size-less concrete base (0×0), a
        // 79×32 reference that authors the three caps ITSELF, and an 88×33
        // instance. The caps re-anchor once, 79→88 (mid 15→24, right cap
        // 47→56) — never from the base's empty span.
        let base_btn = el(0x60, 1, 0, 0);
        let mut tmpl = el(0x61, 0, 0x2100_0003, 0x60);
        tmpl.base.flags = 0x1E;
        tmpl.width = 79;
        tmpl.height = 32;
        let cap = |id: u32, x: i32, w: i32, edges: [u32; 4]| {
            let mut c = el(id, 3, 0, 0);
            c.base.flags = 0x1E;
            c.x = x;
            c.width = w;
            c.height = 32;
            c.edges = edges;
            c
        };
        tmpl.children = ih(vec![
            (0x62, cap(0x62, 0, 32, [1, 1, 2, 1])),
            (0x63, cap(0x63, 32, 15, [1, 1, 1, 1])),
            (0x64, cap(0x64, 47, 32, [2, 1, 1, 1])),
        ]);
        set.insert(0x2100_0003, layout(0x2100_0003, vec![base_btn, tmpl]));
        let mut inst = el(0x70, 0, 0x2100_0003, 0x61);
        inst.base.flags = 0x1E;
        inst.width = 88;
        inst.height = 33;
        let full = set.inq_full_desc(&inst).unwrap();
        // By id, not by list position: §3.4.1's head insert puts an added
        // child at the front of its own BUCKET, so the merged hash's order is
        // the engine's, not the override's stored order.
        let caps: Vec<(i32, i32, i32)> = [0x62, 0x63, 0x64]
            .iter()
            .map(|id| {
                let c = full.children.get(*id).unwrap();
                (c.x, c.width, c.height)
            })
            .collect();
        assert_eq!(caps, vec![(0, 32, 33), (32, 24, 33), (56, 32, 33)]);
        // Resolving the (now 337-tall) sub reference re-anchors ITS children.
        let sub_full = set.inq_full_desc(sub_ref).unwrap();
        let b = &sub_full.children.entries[0].1;
        assert_eq!((b.x, b.y, b.width, b.height), (9, 299, 88, 33));
    }

    #[test]
    fn cycle_fails_cleanly() {
        // A references B references A.
        let mut set = LayoutSet::new();
        let a = el(0x10, 0, 0x2100_0001, 0x20);
        let b = el(0x20, 0, 0x2100_0001, 0x10);
        set.insert(0x2100_0001, layout(0x2100_0001, vec![a.clone(), b]));
        assert!(matches!(
            set.inq_full_desc(&a),
            Err(ResolveError::Cycle { .. })
        ));
    }

    #[test]
    fn override_masks_and_property_replacement() {
        use ac_dat::uilayout::{BaseProperty, PropValue};
        let mut set = LayoutSet::new();
        let mut base = el(0x10, 1, 0, 0);
        base.base.flags = 0x1E;
        base.x = 1;
        base.y = 2;
        base.width = 3;
        base.height = 4;
        base.base.properties = ih(vec![
            (
                7,
                BaseProperty {
                    name: 7,
                    value: Some(PropValue::Integer(1)),
                },
            ),
            (
                8,
                BaseProperty {
                    name: 8,
                    value: Some(PropValue::Integer(2)),
                },
            ),
        ]);
        set.insert(0x2100_0001, layout(0x2100_0001, vec![base]));
        let mut o = el(0x99, 0, 0x2100_0001, 0x10);
        o.base.flags = 0x02; // only x present in the override
        o.x = 42;
        o.y = 999; // bit not set: must NOT copy
        o.base.properties = ih(vec![
            (
                7,
                BaseProperty {
                    name: 7,
                    value: Some(PropValue::Integer(100)),
                },
            ),
            (
                9,
                BaseProperty {
                    name: 9,
                    value: Some(PropValue::Integer(3)),
                },
            ),
        ]);
        let full = set.inq_full_desc(&o).unwrap();
        assert_eq!((full.x, full.y, full.width, full.height), (42, 2, 3, 4));
        assert_eq!(full.base.flags, 0x1E); // OR of 0x1E | 0x02
                                           // Property 7 replaced, 8 kept, 9 added.
        let get = |n: u32| match &full.base.properties.get(n).unwrap().value {
            Some(PropValue::Integer(v)) => *v,
            _ => panic!(),
        };
        assert_eq!((get(7), get(8), get(9)), (100, 2, 3));
    }

    /// §3.4 steps 4–5 (A·R30), on the panel that proved it. The shared
    /// scroll-frame template supplies five nine-slice children at read orders
    /// 1–5 (the opaque parchment centre is 3); `classic_map`'s override adds
    /// ONE child, the content region, numbered 1 in its own namespace. The
    /// override overrides none of the five, so `n = 5` and the content region
    /// becomes **6** — last in the z = 0 band, so `AddChild` puts it after the
    /// parchment and it is painted over it, not under.
    #[test]
    fn an_added_child_is_shifted_past_the_inherited_ones() {
        const FRAME: [u32; 5] = [
            0x1000_0117,
            0x1000_0118,
            0x1000_0110,
            0x1000_0119,
            0x1000_011A,
        ];
        let mut set = LayoutSet::new();
        let mut tmpl = el(0x1000_0116, 0x03, 0, 0);
        tmpl.children = ih(FRAME
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let mut c = el(*id, 0x03, 0, 0);
                c.read_order = i as u32 + 1;
                (*id, c)
            })
            .collect());
        set.insert(0x2100_0019, layout(0x2100_0019, vec![tmpl]));

        let mut body = el(0x1000_01E9, 0, 0x2100_0019, 0x1000_0116);
        let mut content = el(0x1000_01EA, 0x03, 0, 0);
        content.read_order = 1;
        // A descendant of the added child keeps its OWN numbering.
        let mut caption = el(0x1000_01EC, 0x03, 0, 0);
        caption.read_order = 1;
        content.children = ih(vec![(0x1000_01EC, caption)]);
        body.children = ih(vec![(0x1000_01EA, content)]);

        let full = set.inq_full_desc(&body).unwrap();
        let ro = |id: u32| full.children.get(id).unwrap().read_order;
        assert_eq!(ro(0x1000_0110), 3, "the parchment centre keeps its 3");
        assert_eq!(
            ro(0x1000_01EA),
            6,
            "1 in the override's namespace, 6 merged"
        );
        // The shift does NOT reach descendants.
        assert_eq!(
            full.children
                .get(0x1000_01EA)
                .unwrap()
                .children
                .get(0x1000_01EC)
                .unwrap()
                .read_order,
            1
        );
    }

    /// The other half of the same law: a child the override NAMES (its id is
    /// in both hashes) takes the override's number **unshifted**, because the
    /// recursion returns before the shift site.
    #[test]
    fn an_overridden_child_is_not_shifted() {
        let mut set = LayoutSet::new();
        let mut tmpl = el(0x10, 0x03, 0, 0);
        let mut a = el(0x11, 0x03, 0, 0);
        a.read_order = 1;
        let mut b = el(0x12, 0x03, 0, 0);
        b.read_order = 2;
        let mut c = el(0x13, 0x03, 0, 0);
        c.read_order = 3;
        tmpl.children = ih(vec![(0x11, a), (0x12, b), (0x13, c)]);
        set.insert(0x2100_0001, layout(0x2100_0001, vec![tmpl]));

        let mut o = el(0x20, 0, 0x2100_0001, 0x10);
        // Overrides 0x12 (read order 1 in its own list) and adds 0x14 (2).
        let mut ob = el(0x12, 0, 0, 0);
        ob.read_order = 1;
        let mut od = el(0x14, 0x03, 0, 0);
        od.read_order = 2;
        o.children = ih(vec![(0x12, ob), (0x14, od)]);

        let full = set.inq_full_desc(&o).unwrap();
        let ro = |id: u32| full.children.get(id).unwrap().read_order;
        // n = 2 (0x11 and 0x13 are inherited-only).
        assert_eq!(
            ro(0x12),
            1,
            "an overridden child keeps the override's number"
        );
        assert_eq!(ro(0x14), 4, "an added child is shifted by n = 2");
        assert_eq!((ro(0x11), ro(0x13)), (1, 3));
    }

    /// §3.4.1: the add is `IntrusiveHashTable::add`, a HEAD insert into the
    /// key's own bucket — so the merged hash iterates buckets ascending, and
    /// inside one bucket the override's additions come first, in REVERSE of
    /// the override's own stored order. That walk is construction order, which
    /// is what an exact (z, read order) tie falls through to.
    #[test]
    fn an_added_child_head_inserts_into_its_own_bucket() {
        // bucket_index 0 -> 11 buckets. Base keys 11 (bucket 0) and 13
        // (bucket 2); the override adds 24 and 2, both bucket 2.
        let mut set = LayoutSet::new();
        let mut tmpl = el(0x10, 0x03, 0, 0);
        tmpl.children = ih(vec![(11, el(11, 0x03, 0, 0)), (13, el(13, 0x03, 0, 0))]);
        set.insert(0x2100_0001, layout(0x2100_0001, vec![tmpl]));
        let mut o = el(0x20, 0, 0x2100_0001, 0x10);
        o.children = ih(vec![(24, el(24, 0x03, 0, 0)), (2, el(2, 0x03, 0, 0))]);
        let full = set.inq_full_desc(&o).unwrap();
        let order: Vec<u32> = full.children.entries.iter().map(|(k, _)| *k).collect();
        assert_eq!(order, vec![11, 2, 24, 13]);
    }

    /// §3.4 step 2, and the engine law A·R104 settled from it: a type-0
    /// reference's `default_state` comes off the **OVERRIDE**, never off the
    /// base, and the copy is UNCONDITIONAL — one straight line of `MOV` pairs
    /// with no branch in it, byte-identical in both images.
    ///
    /// This is the shape that produced the creator's grey-row question and it
    /// is worth pinning exactly: the skill row's four Texts are references to
    /// base `0x100002FE`, which authors `default_state` **1**; the row
    /// template's own child entries author **0**; and 0 is what the resolved
    /// child gets. So nothing the DAT authors ever puts a row Text into state
    /// 1 — the page's own `SetState(1)` does (`ui/frontend.md` §6.9.1 part 4
    /// step 0), which is why the seed is a page behaviour and not a ListBox
    /// one.
    ///
    /// Wrong → the override's 0 is discarded, every reference silently inherits
    /// its base's state, and a client "explains" the grey rows with a mechanism
    /// retail does not have.
    #[test]
    fn a_reference_takes_its_default_state_from_the_override_not_the_base() {
        let mut set = LayoutSet::new();
        // The base authors default_state 1 — 0x100002FE's shape.
        let mut base = el(0xFE, 0x0C, 0, 0);
        base.default_state = 1;
        set.insert(0x2100_004C, layout(0x2100_004C, vec![base]));

        // …and the reference that overrides it authors 0, as the row
        // template's four children do.
        let mut child = el(0x301, 0, 0x2100_004C, 0xFE);
        child.default_state = 0;
        assert_eq!(
            set.inq_full_desc(&child).unwrap().default_state,
            0,
            "the override's 0 wins over the base's 1"
        );

        // …and the copy is unconditional in BOTH directions: a reference that
        // authors a non-zero state over a base that authors 0 keeps its own.
        let mut zero_base = el(0xFD, 0x0C, 0, 0);
        zero_base.default_state = 0;
        set.insert(0x2100_004D, layout(0x2100_004D, vec![zero_base]));
        let mut other = el(0x302, 0, 0x2100_004D, 0xFD);
        other.default_state = 6;
        assert_eq!(
            set.inq_full_desc(&other).unwrap().default_state,
            6,
            "the copy is a copy, not a max or a non-zero-wins"
        );
    }
}
