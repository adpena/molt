//! The order of an `OrderedDict`: a doubly linked list beside the dict storage,
//! as in pinned CPython Objects/odictobject.c.
//!
//! The rows of the storage keep the insertion order of the plain dict, which
//! `dict.__iter__(od)` and the C-API show. A move changes the list alone. The
//! nodes lie in one array, and a node has the number of its key's row, so a key
//! lookup in the dict finds the node too (CPython's `od_fast_nodes`). A node
//! owns its key.
use crate::object::dict_keys;
use crate::object::ops::{dict_identity_row, dict_layout_epoch};
use crate::{PyToken, dict_entries, dict_keys as storage_keys};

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

pub(super) struct KeyOrder {
    /// By row. A key that left the dict through a plain dict method has its node
    /// after the last possible row.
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

    /// The node that had number `node` under `layout`. A rebuild of the storage
    /// without a change of the order is rare, so the search is linear.
    pub(super) fn find(&self, node: usize, layout: Option<u64>, key: u64) -> usize {
        if layout == self.layout {
            return node;
        }
        let mut at = self.first;
        while at != NO_NODE && self.nodes[at].key != key {
            at = self.nodes[at].next;
        }
        at
    }

    /// The row that holds the node's key now, or None after a plain dict method
    /// removed it.
    pub(super) unsafe fn row(&self, dict: *mut u8, node: usize) -> Option<usize> {
        let Node { key, hash, .. } = self.nodes[node];
        let same = unsafe { dict_entries(dict) }
            .get(node)
            .is_some_and(|row| row.key == key && row.hash.is_some());
        if same {
            Some(node)
        } else {
            unsafe { dict_identity_row(dict, key, hash) }
        }
    }

    /// Give every node the number of its row in the present storage. No Python
    /// code runs. False means that memory ran out, and nothing changed.
    pub(super) unsafe fn follow(&mut self, py: &PyToken<'_>, dict: *mut u8) -> bool {
        let layout = Some(unsafe { dict_layout_epoch(dict) });
        if self.layout == layout {
            return true;
        }
        let Some((nodes, first, last)) = (unsafe { self.renumbered(dict) }) else {
            crate::record_memory_error_without_allocation(py);
            return false;
        };
        let charged = size_of::<Self>() + nodes.capacity() * size_of::<Node>();
        if crate::resource::charge_allocation(charged).is_err() {
            crate::record_memory_error_without_allocation(py);
            return false;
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
        true
    }

    unsafe fn renumbered(&self, dict: *mut u8) -> Option<(Vec<Node>, usize, usize)> {
        let capacity = dict_keys::row_capacity(unsafe { dict_keys::slots(storage_keys(dict)) });
        let mut nodes: Vec<Node> = Vec::new();
        nodes.try_reserve_exact(capacity).ok()?;
        let (mut first, mut last) = (NO_NODE, NO_NODE);
        let mut at = self.first;
        while at != NO_NODE {
            let node = self.nodes[at];
            let row = unsafe { dict_identity_row(dict, node.key, node.hash) }
                .filter(|&row| nodes.get(row).is_none_or(|node| node.previous == FREE));
            let target = match row {
                Some(row) => row,
                None => {
                    let target = nodes.len().max(capacity);
                    nodes.try_reserve(target + 1 - nodes.len()).ok()?;
                    target
                }
            };
            if nodes.len() <= target {
                nodes.resize(target + 1, FREE_NODE);
            }
            nodes[target] = Node {
                previous: last,
                next: NO_NODE,
                ..node
            };
            if last == NO_NODE {
                first = target;
            } else {
                nodes[last].next = target;
            }
            last = target;
            at = node.next;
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
