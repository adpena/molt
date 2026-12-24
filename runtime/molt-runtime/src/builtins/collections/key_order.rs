//! The order of an `OrderedDict`: a doubly linked list beside the dict storage,
//! as in pinned CPython Objects/odictobject.c.
//!
//! The rows of the storage keep the insertion order of the plain dict, which
//! `dict.__iter__(od)` and the C-API show. A move changes the list alone. The
//! nodes lie in one array, and a node has the number of its key's row, so a key
//! lookup in the dict finds the node too (CPython's `od_fast_nodes`). A node
//! owns its key.
//!
//! A key stands for the node at its slot: the row that holds an equal key now, or
//! the next new row when no row holds it (CPython's `_odict_get_index_raw`). A
//! plain dict method that removes a key leaves its node in the list. A rebuild
//! of the storage puts that node at the next new row, so the next new key finds
//! a node there and gets none of its own. CPython does the same.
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

/// A node whose key object no row holds, and the row of an equal key.
pub(super) struct Stranger {
    pub(super) node: usize,
    pub(super) row: Option<usize>,
}

pub(super) struct KeyOrder {
    /// By slot. When two nodes have one slot, the last in the order has it and
    /// the other one lies after the last possible slot.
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

    /// The nodes whose key object no row holds, from the last to the first. An
    /// equal key can still hold a row for one. None means that memory ran out.
    pub(super) unsafe fn strangers(&self, dict: *mut u8) -> Option<Vec<Stranger>> {
        let mut found = Vec::new();
        let mut at = self.last;
        while at != NO_NODE {
            let Node {
                key,
                hash,
                previous,
                ..
            } = self.nodes[at];
            if unsafe { dict_identity_row(dict, key, hash) }.is_none() {
                found.try_reserve(1).ok()?;
                found.push(Stranger {
                    node: at,
                    row: None,
                });
            }
            at = previous;
        }
        Some(found)
    }

    /// Give every node the number of its slot in the present storage.
    /// `strangers` holds the row of each key that identity does not find. No
    /// Python code runs. None means that memory ran out, and nothing changed.
    pub(super) unsafe fn renumber(&mut self, dict: *mut u8, strangers: &[Stranger]) -> Option<()> {
        let layout = Some(unsafe { dict_layout_epoch(dict) });
        let (nodes, first, last) = unsafe { self.renumbered(dict, strangers) }?;
        let charged = size_of::<Self>() + nodes.capacity() * size_of::<Node>();
        if crate::resource::charge_allocation(charged).is_err() {
            return None;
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
        Some(())
    }

    /// From the last node to the first, so the last of two nodes with one slot
    /// gets it.
    unsafe fn renumbered(
        &self,
        dict: *mut u8,
        strangers: &[Stranger],
    ) -> Option<(Vec<Node>, usize, usize)> {
        let mut strangers = strangers.iter().peekable();
        let capacity = dict_keys::row_capacity(unsafe { dict_keys::slots(storage_keys(dict)) });
        let next_row = unsafe { dict_keys::extent(storage_keys(dict)) };
        let mut nodes: Vec<Node> = Vec::new();
        // The next new row of a full table is one past its last row.
        nodes.try_reserve_exact(capacity + 1).ok()?;
        let (mut first, mut last) = (NO_NODE, NO_NODE);
        let mut at = self.last;
        while at != NO_NODE {
            let node = self.nodes[at];
            let row = match strangers.next_if(|stranger| stranger.node == at) {
                Some(stranger) => stranger.row,
                None => unsafe { dict_identity_row(dict, node.key, node.hash) },
            };
            let slot = row.unwrap_or(next_row);
            let taken = nodes.get(slot).is_some_and(|node| node.previous != FREE);
            let target = if taken {
                nodes.len().max(capacity + 1)
            } else {
                slot
            };
            if nodes.len() <= target {
                nodes.try_reserve(target + 1 - nodes.len()).ok()?;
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
        Some((nodes, first, last))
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
