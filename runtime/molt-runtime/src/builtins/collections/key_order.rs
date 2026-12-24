//! The order of an `OrderedDict`: a doubly linked list beside the dict storage,
//! as in pinned CPython Objects/odictobject.c.
//!
//! The rows of the storage keep the insertion order of the plain dict, which
//! `dict.__iter__(od)` and the C-API show. A move changes the list alone. The
//! nodes lie in one array, and a node has the number of its key's row, so a key
//! lookup in the dict finds the node too (CPython's `od_fast_nodes`). A node
//! owns its key.
//!
//! A key stands for the node at the row that holds the key now. A plain dict
//! method that removes a key leaves its node in the list. The node then stands
//! for nothing, and a new row for the same key gets a new node.
use crate::dict_keys as storage_keys;
use crate::object::dict_keys;
use crate::object::ops::{dict_identity_row, dict_layout_epoch};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum End {
    First,
    Last,
}

/// No node: the neighbour of an end, and the end of an empty order.
pub(super) const NO_NODE: usize = usize::MAX;
/// The `previous` of a row that has no node.
const FREE: usize = usize::MAX - 1;

#[derive(Clone, Copy)]
pub(super) struct Node {
    pub(super) key: u64,
    pub(super) hash: u64,
    previous: usize,
    next: usize,
}

const FREE_NODE: Node = Node {
    key: 0,
    hash: 0,
    previous: FREE,
    next: NO_NODE,
};

/// Why the order cannot follow the storage. Nothing changed.
pub(super) enum Unfollowed {
    Memory,
    /// A plain dict method removed the key of a node before the storage was
    /// rebuilt. CPython's `_odict_resize` refuses this too, without an error of
    /// its own, and no key has a node from then on.
    LostKey,
}

pub(super) struct KeyOrder {
    /// By row. When two nodes have one key, the last in the order has the row and
    /// the other one lies after the last possible row.
    nodes: Vec<Node>,
    charged: usize,
    /// The storage layout that gave the row numbers.
    layout: Option<u64>,
    first: usize,
    last: usize,
}

impl Default for KeyOrder {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            charged: 0,
            layout: None,
            first: NO_NODE,
            last: NO_NODE,
        }
    }
}

impl Drop for KeyOrder {
    fn drop(&mut self) {
        crate::resource::release_allocation(self.charged);
    }
}

impl KeyOrder {
    pub(super) fn layout(&self) -> Option<u64> {
        self.layout
    }

    pub(super) fn end(&self, end: End) -> usize {
        match end {
            End::First => self.first,
            End::Last => self.last,
        }
    }

    pub(super) fn node(&self, node: usize) -> Node {
        self.nodes[node]
    }

    /// The neighbour on the side of `end`.
    pub(super) fn toward(&self, node: usize, end: End) -> usize {
        match end {
            End::First => self.nodes[node].previous,
            End::Last => self.nodes[node].next,
        }
    }

    pub(super) fn has(&self, row: usize) -> bool {
        self.nodes
            .get(row)
            .is_some_and(|node| node.previous != FREE)
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = u64> + '_ {
        let mut at = self.first;
        std::iter::from_fn(move || {
            let node = self.nodes.get(at)?;
            at = node.next;
            Some(node.key)
        })
    }

    /// The node `passed` steps after the first.
    pub(super) fn nth(&self, passed: usize) -> usize {
        let mut at = self.first;
        for _ in 0..passed {
            if at == NO_NODE {
                break;
            }
            at = self.nodes[at].next;
        }
        at
    }

    /// Give every node the number of its row in the present storage. No Python
    /// code runs.
    pub(super) unsafe fn follow(&mut self, dict: *mut u8) -> Result<(), Unfollowed> {
        let layout = Some(unsafe { dict_layout_epoch(dict) });
        if self.layout == layout {
            return Ok(());
        }
        let (nodes, first, last) = unsafe { self.renumbered(dict) }?;
        let charged = size_of::<Self>() + nodes.capacity() * size_of::<Node>();
        if crate::resource::charge_allocation(charged).is_err() {
            return Err(Unfollowed::Memory);
        }
        crate::resource::release_allocation(self.charged);
        *self = {
            self.charged = 0;
            Self {
                nodes,
                charged,
                layout,
                first,
                last,
            }
        };
        Ok(())
    }

    /// From the last node to the first, so the last of two nodes with one key
    /// gets its row.
    unsafe fn renumbered(&self, dict: *mut u8) -> Result<(Vec<Node>, usize, usize), Unfollowed> {
        let capacity = dict_keys::row_capacity(unsafe { dict_keys::slots(storage_keys(dict)) });
        let mut nodes: Vec<Node> = Vec::new();
        let memory = |_| Unfollowed::Memory;
        nodes.try_reserve_exact(capacity).map_err(memory)?;
        let (mut first, mut last) = (NO_NODE, NO_NODE);
        let mut at = self.last;
        while at != NO_NODE {
            let node = self.nodes[at];
            let row = unsafe { dict_identity_row(dict, node.key, node.hash) };
            let row = row.ok_or(Unfollowed::LostKey)?;
            let taken = nodes.get(row).is_some_and(|node| node.previous != FREE);
            let target = if taken {
                nodes.len().max(capacity)
            } else {
                row
            };
            if nodes.len() <= target {
                nodes
                    .try_reserve(target + 1 - nodes.len())
                    .map_err(memory)?;
                nodes.resize(target + 1, FREE_NODE);
            }
            nodes[target] = Node {
                previous: NO_NODE,
                next: first,
                ..node
            };
            if first == NO_NODE {
                last = target;
            } else {
                nodes[first].previous = target;
            }
            first = target;
            at = node.previous;
        }
        Ok((nodes, first, last))
    }

    /// Put a node for `row` at one end. The order takes a reference to `key`
    /// from the caller. The order follows the storage already, so the array has
    /// room for each of its rows.
    pub(super) fn insert(&mut self, row: usize, key: u64, hash: u64, end: End) {
        if self.nodes.len() <= row {
            self.nodes.resize(row + 1, FREE_NODE);
        }
        let old = self.end(end);
        let (previous, next) = match end {
            End::First => (NO_NODE, old),
            End::Last => (old, NO_NODE),
        };
        self.nodes[row] = Node {
            key,
            hash,
            previous,
            next,
        };
        let (near, far) = match end {
            End::First => (&mut self.first, &mut self.last),
            End::Last => (&mut self.last, &mut self.first),
        };
        *near = row;
        if old == NO_NODE {
            *far = row;
        } else {
            match end {
                End::First => self.nodes[old].previous = row,
                End::Last => self.nodes[old].next = row,
            }
        }
    }

    /// Take a node out. The caller receives its reference to the key.
    pub(super) fn remove(&mut self, node: usize) -> Node {
        let taken = std::mem::replace(&mut self.nodes[node], FREE_NODE);
        match taken.previous {
            NO_NODE => self.first = taken.next,
            previous => self.nodes[previous].next = taken.next,
        }
        match taken.next {
            NO_NODE => self.last = taken.previous,
            next => self.nodes[next].previous = taken.previous,
        }
        taken
    }
}
