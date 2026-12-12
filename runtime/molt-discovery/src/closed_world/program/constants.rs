//! Tuple identities shared by a source compilation unit. Children precede
//! parents, so the application materializes each object once in slot order.

use crate::facts::result::LiteralKey;
use crate::value::Scalar;
use crate::{Constant, Ctx, Node, NodeId, Tree};
use indexmap::IndexSet;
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

impl TupleConstants {
    pub fn at(&self, site: NodeId) -> Option<TupleId> {
        self.sites[site.index()]
    }

    pub fn rows(&self) -> &[Box<[TupleConstant]>] {
        &self.rows
    }

    pub(super) fn of(tree: &Tree) -> Self {
        let mut sites = vec![None; tree.len()];
        let mut rows = IndexSet::new();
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
            if let Some(tuple) = tuple {
                let (slot, _) = rows.insert_full(tuple);
                // One tuple per node at most. NodeId already bounds the tree.
                sites[index] = Some(TupleId(
                    NonZeroU32::new(u32::try_from(slot + 1).expect("source node count")).unwrap(),
                ));
            }
        }
        Self {
            sites: sites.into_boxed_slice(),
            rows: rows.into_iter().collect(),
        }
    }
}
