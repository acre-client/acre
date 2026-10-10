//! **Item MO1 — the tree's node store, its ONE write path, and its revision.**
//!
//! The client's draw keeps a snapshot of the objects standing in the world and re-takes
//! it on the frame after any write it can read (`world/objects.md` §3.8.1: retail has one
//! resident store, so a write is visible on the next draw). What the snapshot reads off a
//! node is its SHAPE — `created`, `parent`, `children`, `placement_id`, `in_world`, and
//! the weenie's `container_id` / `location` (`PositionState`). The map is private to this
//! module, so every write goes through [`Nodes::get_mut`] (a guard that compares the shape
//! when it drops), [`Nodes::insert`] or [`Nodes::remove`] — a write that bypasses them does
//! not compile. A write that leaves the shape alone (a position's cell, a stamp, a
//! velocity) is not a revision.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};

use crate::object::{ChildLink, ObjectNode};

/// What the dynamics snapshot reads off a node.
#[derive(PartialEq)]
struct Shape {
    created: bool,
    parent: Option<u32>,
    children: Vec<ChildLink>,
    placement_id: Option<u32>,
    in_world: bool,
    container_id: u32,
    location: u32,
}

impl Shape {
    fn of(n: &ObjectNode) -> Shape {
        Shape {
            created: n.created,
            parent: n.parent,
            children: n.children.clone(),
            placement_id: n.placement_id,
            in_world: n.in_world,
            container_id: n.weenie.container_id,
            location: n.weenie.location,
        }
    }
}

/// The tree's nodes by id.
#[derive(Debug, Default)]
pub struct Nodes {
    map: HashMap<u32, ObjectNode>,
    revision: u64,
}

/// A write to one node: bumps the store's revision on drop iff the node's shape changed.
pub struct NodeMut<'a> {
    node: &'a mut ObjectNode,
    revision: &'a mut u64,
    before: Shape,
}

impl Deref for NodeMut<'_> {
    type Target = ObjectNode;
    fn deref(&self) -> &ObjectNode {
        self.node
    }
}

impl DerefMut for NodeMut<'_> {
    fn deref_mut(&mut self) -> &mut ObjectNode {
        self.node
    }
}

impl Drop for NodeMut<'_> {
    fn drop(&mut self) {
        if Shape::of(self.node) != self.before {
            *self.revision += 1;
        }
    }
}

impl Nodes {
    /// Bumped by every write that changes a node's shape, adds or removes one.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn get(&self, id: &u32) -> Option<&ObjectNode> {
        self.map.get(id)
    }

    pub fn contains_key(&self, id: &u32) -> bool {
        self.map.contains_key(id)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn keys(&self) -> impl Iterator<Item = &u32> {
        self.map.keys()
    }

    pub fn values(&self) -> impl Iterator<Item = &ObjectNode> {
        self.map.values()
    }

    pub fn insert(&mut self, id: u32, node: ObjectNode) -> Option<ObjectNode> {
        self.revision += 1;
        self.map.insert(id, node)
    }

    pub fn remove(&mut self, id: &u32) -> Option<ObjectNode> {
        self.revision += 1;
        self.map.remove(id)
    }

    /// `entry(id).or_insert_with(f)` through the one write path: an insert is a revision,
    /// and the node is handed back as a guarded write.
    pub fn get_or_insert_with(&mut self, id: u32, f: impl FnOnce() -> ObjectNode) -> NodeMut<'_> {
        if !self.map.contains_key(&id) {
            self.revision += 1;
            self.map.insert(id, f());
        }
        self.get_mut(&id).expect("inserted above")
    }

    pub fn get_mut(&mut self, id: &u32) -> Option<NodeMut<'_>> {
        let node = self.map.get_mut(id)?;
        let before = Shape::of(node);
        Some(NodeMut {
            node,
            revision: &mut self.revision,
            before,
        })
    }

    /// A raw write for the crate's tests: always a revision.
    #[cfg(test)]
    pub fn get_mut_raw(&mut self, id: &u32) -> Option<&mut ObjectNode> {
        self.revision += 1;
        self.map.get_mut(id)
    }
}
