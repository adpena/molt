//! Tuple identities shared by a source compilation unit. Children precede
//! parents, so the application materializes each object once in slot order.

use crate::facts::result::LiteralKey;
use crate::value::Scalar;
use crate::{Constant, Ctx, Node, NodeId, Tree};
use std::collections::{HashMap, hash_map::Entry};
use std::num::NonZeroU32;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct TupleId(NonZeroU32);

impl TupleId {
    pub fn index(self) -> u32 {
        self.0.get() - 1
    }
}

#[derive(Debug, Eq, PartialEq, Hash)]
pub enum TupleConstant {
    Scalar(LiteralKey),
    Ellipsis,
    Tuple(TupleId),
}

pub struct TupleConstants {
    sites: Box<[Option<TupleId>]>,
    rows: Box<[Box<[TupleConstant]>]>,
}

// A direct module statement evaluates its immediate value at most once.
// Keep that object at its use site unless another occurrence needs its
// identity. A tuple inside another constant is always a dependency and
// must have a slot before its parent.
fn single_evaluation(tree: &Tree, site: NodeId) -> bool {
    let Some(statement) = tree.parent(site) else {
        return false;
    };
    tree.parent(statement) == Some(Tree::ROOT)
        && matches!(
            tree.node(statement),
            Node::Assign { value, .. }
                | Node::AnnAssign { value: Some(value), .. }
                | Node::AugAssign { value, .. }
                | Node::Expr { value } if *value == site
        )
}

enum Placement {
    Local(NodeId),
    Shared(TupleId),
}

impl TupleConstants {
    pub fn at(&self, site: NodeId) -> Option<TupleId> {
        self.sites[site.index()]
    }

    pub fn rows(&self) -> &[Box<[TupleConstant]>] {
        &self.rows
    }

    pub(super) fn of(tree: &Tree) -> Self {
        let mut sites = vec![None; tree.len()];
        let mut placements = HashMap::new();
        let mut rows = Vec::new();
        // The syntax arena reserves a parent before lowering its children.
        // Reverse arena order resolves every nested tuple without allocating a walk.
        for (index, node) in tree.nodes.iter().enumerate().rev() {
            let element = |&id: &NodeId| match tree.node(id) {
                Node::Constant {
                    value: Constant::Ellipsis,
                } => Some(TupleConstant::Ellipsis),
                Node::Constant { value } => value
                    .scalar()
                    .map(|scalar| TupleConstant::Scalar(LiteralKey(scalar))),
                Node::Tuple { .. } => sites[id.index()].map(TupleConstant::Tuple),
                _ => None,
            };
            let tuple: Option<Box<[_]>> = match node {
                Node::Tuple {
                    elts,
                    ctx: Ctx::Load,
                } => elts.iter().map(element).collect(),
                Node::Arguments { defaults, .. } if !defaults.is_empty() => {
                    defaults.iter().map(element).collect()
                }
                Node::ImportFrom { names, .. } => names
                    .iter()
                    .map(|&alias| {
                        let Node::Alias { name, .. } = tree.node(alias) else {
                            return None;
                        };
                        Some(TupleConstant::Scalar(LiteralKey(Scalar::Str(
                            name.as_ref().into(),
                        ))))
                    })
                    .collect(),
                _ => continue,
            };
            let Some(tuple) = tuple else { continue };
            let site = NodeId(u32::try_from(index).expect("source node count"));
            let mut entry = match placements.entry(tuple) {
                Entry::Vacant(new) if single_evaluation(tree, site) => {
                    new.insert(Placement::Local(site));
                    continue;
                }
                Entry::Occupied(entry) => entry,
                Entry::Vacant(new) => new.insert_entry(Placement::Local(site)),
            };
            let slot = match *entry.get() {
                Placement::Shared(slot) => slot,
                Placement::Local(first) => {
                    // One tuple per node at most. NodeId already bounds the tree.
                    let id = u32::try_from(rows.len() + 1).expect("source node count");
                    let slot = TupleId(NonZeroU32::new(id).unwrap());
                    rows.push(Box::default());
                    sites[first.index()] = Some(slot);
                    entry.insert(Placement::Shared(slot));
                    slot
                }
            };
            sites[index] = Some(slot);
        }
        for (row, placement) in placements {
            if let Placement::Shared(slot) = placement {
                rows[slot.index() as usize] = row;
            }
        }
        Self {
            sites: sites.into_boxed_slice(),
            rows: rows.into_boxed_slice(),
        }
    }
}
