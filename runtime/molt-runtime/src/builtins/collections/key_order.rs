//! The order of an `OrderedDict`: a doubly linked list beside the dict storage,
//! as in pinned CPython Objects/odictobject.c.
//!
//! The rows of the storage keep the insertion order of the plain dict, which
//! `dict.__iter__(od)` and the C-API show. A move changes the list alone. A node
//! owns its key and keeps its number while it lives, so a walk can hold one
//! across Python code.
//!
//! The index is a cache (CPython's `od_fast_nodes`): it gives the node of a key
//! by the key's slot. The slot is the row that holds an equal key, or the next
//! new row when no row does (CPython's `_odict_get_index_raw`). The index is
//! valid for one layout of the storage, as CPython's is for one key table. A
//! plain insert or delete keeps it valid. A plain delete leaves the node of its
//! key in the list. The next rebuild puts that node at the next new row, so the
//! next new key finds a node there and gets none of its own, as in CPython.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum End {
    First,
    Last,
}

/// No node: the neighbour of an end, and the end of an empty order.
pub(super) const NO_NODE: usize = usize::MAX;
/// The `previous` of a node that is free. Its `next` is the next free node.
const FREE: usize = usize::MAX - 1;

#[derive(Clone, Copy)]
pub(super) struct Node {
    pub(super) key: u64,
    pub(super) hash: u64,
    previous: usize,
    next: usize,
}

pub(super) struct KeyOrder {
    nodes: Vec<Node>,
    free: usize,
    first: usize,
    last: usize,
    /// The node at each slot, or `NO_NODE`.
    index: Vec<usize>,
    /// The storage layout that `index` belongs to. None: the next use rebuilds.
    layout: Option<u64>,
    charged: usize,
}

impl Default for KeyOrder {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            free: NO_NODE,
            first: NO_NODE,
            last: NO_NODE,
            index: Vec::new(),
            layout: None,
            charged: 0,
        }
    }
}

impl Drop for KeyOrder {
    fn drop(&mut self) {
        crate::resource::release_allocation(self.charged);
    }
}

/// An index of `slots` empty places. None means that memory ran out.
pub(super) fn empty_index(slots: usize) -> Option<Vec<usize>> {
    let mut index = Vec::new();
    place(&mut index, slots.checked_sub(1)?, NO_NODE)?;
    Some(index)
}

/// Put `node` at `slot`. None means that memory ran out.
pub(super) fn place(index: &mut Vec<usize>, slot: usize, node: usize) -> Option<()> {
    if index.len() <= slot {
        index.try_reserve_exact(slot + 1 - index.len()).ok()?;
        index.resize(slot + 1, NO_NODE);
    }
    index[slot] = node;
    Some(())
}

impl KeyOrder {
    pub(super) fn end(&self, end: End) -> usize {
        match end {
            End::First => self.first,
            End::Last => self.last,
        }
    }

    pub(super) fn node(&self, node: usize) -> Node {
        self.nodes[node]
    }

    /// Whether `node` is still the node of this key object.
    pub(super) fn holds(&self, node: usize, key: u64) -> bool {
        self.live(node) && self.nodes[node].key == key
    }

    fn live(&self, node: usize) -> bool {
        self.nodes
            .get(node)
            .is_some_and(|node| node.previous != FREE)
    }

    /// The neighbour on the side of `end`.
    pub(super) fn toward(&self, node: usize, end: End) -> usize {
        match end {
            End::First => self.nodes[node].previous,
            End::Last => self.nodes[node].next,
        }
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = u64> + '_ {
        let mut at = self.first;
        std::iter::from_fn(move || {
            let node = self.nodes.get(at)?;
            at = node.next;
            Some(node.key)
        })
    }

    pub(super) fn layout(&self) -> Option<u64> {
        self.layout
    }

    /// Take a new index. None means that memory ran out, and nothing changed.
    pub(super) fn install(&mut self, index: Vec<usize>, layout: Option<u64>) -> Option<()> {
        let old = std::mem::replace(&mut self.index, index);
        if self.charge().is_none() {
            self.index = old;
            return None;
        }
        self.layout = layout;
        Some(())
    }

    fn charge(&mut self) -> Option<()> {
        let used = size_of::<Self>()
            + self.nodes.capacity() * size_of::<Node>()
            + self.index.capacity() * size_of::<usize>();
        if used > self.charged {
            crate::resource::charge_allocation(used - self.charged).ok()?;
        } else {
            crate::resource::release_allocation(self.charged - used);
        }
        self.charged = used;
        Some(())
    }

    pub(super) fn at(&self, slot: usize) -> Option<usize> {
        self.index
            .get(slot)
            .copied()
            .filter(|&node| self.live(node))
    }

    /// Add a node at the end and in the index at `slot`. The order takes a
    /// reference to `key` from the caller. A freed number is used again only
    /// when `reuse` is set. None means that memory ran out, and nothing changed.
    pub(super) fn append(&mut self, slot: usize, key: u64, hash: u64, reuse: bool) -> Option<()> {
        let free = Some(self.free).filter(|&free| reuse && free != NO_NODE);
        let node = free.unwrap_or(self.nodes.len());
        if free.is_none() {
            self.nodes.try_reserve(1).ok()?;
        }
        if self.index.len() <= slot {
            self.index
                .try_reserve_exact(slot + 1 - self.index.len())
                .ok()?;
        }
        self.charge()?;
        place(&mut self.index, slot, node)?;
        let entry = Node {
            key,
            hash,
            previous: FREE,
            next: NO_NODE,
        };
        if free.is_none() {
            self.nodes.push(entry);
        } else {
            self.free = self.nodes[node].next;
            self.nodes[node] = entry;
        }
        self.link(node, End::Last);
        Some(())
    }

    fn link(&mut self, node: usize, end: End) {
        let old = self.end(end);
        let (previous, next) = match end {
            End::First => (NO_NODE, old),
            End::Last => (old, NO_NODE),
        };
        self.nodes[node].previous = previous;
        self.nodes[node].next = next;
        match end {
            End::First => self.first = node,
            End::Last => self.last = node,
        }
        match (old, end) {
            (NO_NODE, _) => {
                self.first = node;
                self.last = node;
            }
            (_, End::First) => self.nodes[old].previous = node,
            (_, End::Last) => self.nodes[old].next = node,
        }
    }

    fn unlink(&mut self, node: usize) {
        let Node { previous, next, .. } = self.nodes[node];
        match previous {
            NO_NODE => self.first = next,
            previous => self.nodes[previous].next = next,
        }
        match next {
            NO_NODE => self.last = previous,
            next => self.nodes[next].previous = previous,
        }
    }

    pub(super) fn relink(&mut self, node: usize, end: End) {
        self.unlink(node);
        self.link(node, end);
    }

    /// Take the node at `slot` out of the order and the index. The caller
    /// receives its reference to the key.
    pub(super) fn remove(&mut self, slot: usize) -> Option<u64> {
        let node = self.at(slot)?;
        self.index[slot] = NO_NODE;
        self.unlink(node);
        self.nodes[node].previous = FREE;
        self.nodes[node].next = std::mem::replace(&mut self.free, node);
        Some(self.nodes[node].key)
    }
}
