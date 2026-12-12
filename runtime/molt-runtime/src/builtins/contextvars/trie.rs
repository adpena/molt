//! Persistent identity-keyed Context storage. Every physical edge belongs to a
//! managed node; snapshots own one root. No host allocator or leaf boxes.
use crate::object::ObjectAuxPreselection;
use crate::object::builders::PtrDropGuard;
use crate::{MoltObject, PyToken, inc_ref_bits, obj_from_bits};
use molt_codegen_abi::{
    CONTEXT_TRIE_BITMAP_WORDS, CONTEXT_TRIE_BRANCH_BITS, CONTEXT_TRIE_BRANCH_MASK,
    CONTEXT_TRIE_CURSOR_DEPTH, CONTEXT_TRIE_FINAL_SHIFT, CONTEXT_TRIE_PREFIX_BYTES,
    ContextTrieBinding, ContextTrieBitmap, ContextTrieCollision, ContextTrieNodeKind,
    SEQUENCE_STORAGE_WORD_BYTES,
};

#[inline]
fn ptr(bits: u64) -> *mut u8 {
    obj_from_bits(bits).as_ptr().expect("context trie root")
}
#[inline]
unsafe fn words(p: *mut u8) -> *mut u64 {
    unsafe { p.add(CONTEXT_TRIE_PREFIX_BYTES).cast() }
}
#[inline]
fn binding_words(count: usize) -> usize {
    count * ContextTrieBinding::WORDS
}
#[inline]
unsafe fn binding_at(p: *mut u8, word_index: usize) -> *mut ContextTrieBinding {
    unsafe { words(p).add(word_index).cast() }
}
#[inline]
fn rank(bitmap: u32, bit: u32) -> usize {
    (bitmap & bit.wrapping_sub(1)).count_ones() as usize
}
#[inline]
fn bit(hash: u32, shift: u32) -> u32 {
    1 << ((hash >> shift) & CONTEXT_TRIE_BRANCH_MASK)
}
#[inline]
unsafe fn collision(p: *mut u8) -> bool {
    unsafe { crate::object::object_type_id(p) == ContextTrieNodeKind::Collision as u32 }
}

fn allocate(py: &PyToken<'_>, kind: ContextTrieNodeKind, len: usize) -> Option<*mut u8> {
    let Some(size) = len
        .checked_mul(SEQUENCE_STORAGE_WORD_BYTES)
        .and_then(|n| n.checked_add(CONTEXT_TRIE_PREFIX_BYTES))
        .and_then(|n| n.checked_add(std::mem::size_of::<crate::object::MoltHeader>()))
    else {
        crate::record_memory_error_without_allocation(py);
        return None;
    };
    let p = crate::object::alloc_object_zeroed_unpublished_with_aux(
        py,
        size,
        kind as u32,
        ObjectAuxPreselection::Default,
    );
    (!p.is_null()).then_some(p)
}
unsafe fn publish(py: &PyToken<'_>, p: *mut u8, len: usize) -> u64 {
    for i in 0..len {
        unsafe { inc_ref_bits(py, *words(p).add(i)) };
    }
    unsafe {
        (*crate::object::header_from_obj_ptr(p)).mark_contains_refs();
    }
    unsafe {
        crate::object::gc::gc_publish_initialized(py, p);
    }
    MoltObject::from_ptr(p).bits()
}
fn bitmap(py: &PyToken<'_>, data: u32, children: u32, values: &[u64]) -> Option<u64> {
    debug_assert_eq!(data & children, 0);
    debug_assert_eq!(
        values.len(),
        binding_words(data.count_ones() as usize) + children.count_ones() as usize
    );
    let p = allocate(py, ContextTrieNodeKind::Bitmap, values.len())?;
    unsafe {
        p.cast::<ContextTrieBitmap>()
            .write(ContextTrieBitmap { data, children });
        std::ptr::copy_nonoverlapping(values.as_ptr(), words(p), values.len());
        Some(publish(py, p, values.len()))
    }
}
fn retain(py: &PyToken<'_>, root: u64) -> u64 {
    if root != 0 {
        inc_ref_bits(py, root);
    }
    root
}
fn leaf(py: &PyToken<'_>, binding: ContextTrieBinding, hash: u32, shift: u32) -> Option<u64> {
    bitmap(py, bit(hash, shift), 0, &binding.words())
}

/// Caller owns/pins root for this callback-free borrow. ContextVar identity and
/// its immutable folded hash are the only comparison operations.
pub(super) fn lookup(mut root: u64, key: u64, hash: u32) -> Option<u64> {
    let mut shift = 0;
    while root != 0 {
        unsafe {
            let p = ptr(root);
            if collision(p) {
                let c = &*p.cast::<ContextTrieCollision>();
                if c.hash != hash {
                    return None;
                }
                for i in 0..c.len as usize {
                    let binding = binding_at(p, binding_words(i)).read();
                    if binding.key == key {
                        return Some(binding.value);
                    }
                }
                return None;
            }
            let b = &*p.cast::<ContextTrieBitmap>();
            let mask = bit(hash, shift);
            if b.data & mask != 0 {
                let binding = binding_at(p, binding_words(rank(b.data, mask))).read();
                return (binding.key == key).then_some(binding.value);
            }
            if b.children & mask == 0 {
                return None;
            }
            root =
                *words(p).add(binding_words(b.data.count_ones() as usize) + rank(b.children, mask));
            shift += CONTEXT_TRIE_BRANCH_BITS;
        }
    }
    None
}
fn merge_pairs(
    py: &PyToken<'_>,
    a: (ContextTrieBinding, u32),
    b: (ContextTrieBinding, u32),
    shift: u32,
) -> Option<u64> {
    if a.1 == b.1 {
        let len = 2;
        let word_count = binding_words(len);
        let p = allocate(py, ContextTrieNodeKind::Collision, word_count)?;
        unsafe {
            p.cast::<ContextTrieCollision>()
                .write(ContextTrieCollision {
                    hash: a.1,
                    len: len as u32,
                });
            binding_at(p, 0).write(a.0);
            binding_at(p, ContextTrieBinding::WORDS).write(b.0);
            return Some(publish(py, p, word_count));
        }
    }
    let am = bit(a.1, shift);
    let bm = bit(b.1, shift);
    if am != bm {
        let values = if am < bm {
            [a.0.words(), b.0.words()]
        } else {
            [b.0.words(), a.0.words()]
        };
        return bitmap(py, am | bm, 0, values.as_flattened());
    }
    let child = merge_pairs(py, a, b, shift + CONTEXT_TRIE_BRANCH_BITS)?;
    let _guard = PtrDropGuard::new(py, ptr(child));
    bitmap(py, 0, am, &[child])
}
fn merge_bucket(
    py: &PyToken<'_>,
    root: u64,
    old_hash: u32,
    key: u64,
    value: u64,
    hash: u32,
    shift: u32,
) -> Option<u64> {
    let a = bit(old_hash, shift);
    let b = bit(hash, shift);
    if a != b {
        let mut values = [root; ContextTrieBinding::WORDS + 1];
        values[..ContextTrieBinding::WORDS]
            .copy_from_slice(&ContextTrieBinding { key, value }.words());
        return bitmap(py, b, a, &values);
    }
    let child = merge_bucket(
        py,
        root,
        old_hash,
        key,
        value,
        hash,
        shift + CONTEXT_TRIE_BRANCH_BITS,
    )?;
    let _guard = PtrDropGuard::new(py, ptr(child));
    bitmap(py, 0, a, &[child])
}
/// Returns an owned new root, leaving the old root unchanged on every failure.
pub(super) fn assoc(py: &PyToken<'_>, root: u64, key: u64, value: u64, hash: u32) -> Option<u64> {
    insert(py, root, key, value, hash, 0)
}
fn insert(py: &PyToken<'_>, root: u64, key: u64, value: u64, hash: u32, shift: u32) -> Option<u64> {
    if root == 0 {
        return leaf(py, ContextTrieBinding { key, value }, hash, shift);
    }
    unsafe {
        let p = ptr(root);
        if collision(p) {
            let c = &*p.cast::<ContextTrieCollision>();
            if c.hash != hash {
                return merge_bucket(py, root, c.hash, key, value, hash, shift);
            }
            let old = c.len as usize;
            let index = (0..old).find(|&i| (*binding_at(p, binding_words(i))).key == key);
            if index.is_some_and(|i| (*binding_at(p, binding_words(i))).value == value) {
                return Some(retain(py, root));
            }
            let Some(len) = old
                .checked_add(usize::from(index.is_none()))
                .filter(|&n| n <= u32::MAX as usize && n <= usize::MAX / ContextTrieBinding::WORDS)
            else {
                crate::record_memory_error_without_allocation(py);
                return None;
            };
            let word_count = binding_words(len);
            let fresh = allocate(py, ContextTrieNodeKind::Collision, word_count)?;
            fresh
                .cast::<ContextTrieCollision>()
                .write(ContextTrieCollision {
                    hash,
                    len: len as u32,
                });
            std::ptr::copy_nonoverlapping(words(p), words(fresh), binding_words(old));
            let i = index.unwrap_or(old);
            binding_at(fresh, binding_words(i)).write(ContextTrieBinding { key, value });
            return Some(publish(py, fresh, word_count));
        }
        let b = &*p.cast::<ContextTrieBitmap>();
        let mask = bit(hash, shift);
        let nd = b.data.count_ones() as usize;
        let nc = b.children.count_ones() as usize;
        let mut values = [0u64; CONTEXT_TRIE_BITMAP_WORDS];
        let len = binding_words(nd) + nc;
        if b.data & mask != 0 {
            let i = binding_words(rank(b.data, mask));
            let old = binding_at(p, i).read();
            if old.key == key {
                if old.value == value {
                    return Some(retain(py, root));
                }
                std::ptr::copy_nonoverlapping(words(p), values.as_mut_ptr(), len);
                values[i + ContextTrieBinding::VALUE_WORD] = value;
                return bitmap(py, b.data, b.children, &values[..len]);
            }
            let child = merge_pairs(
                py,
                (old, super::var_hash(old.key)),
                (ContextTrieBinding { key, value }, hash),
                shift + CONTEXT_TRIE_BRANCH_BITS,
            )?;
            let _guard = PtrDropGuard::new(py, ptr(child));
            let ci = rank(b.children, mask);
            let data_len = binding_words(nd) - ContextTrieBinding::WORDS;
            std::ptr::copy_nonoverlapping(words(p), values.as_mut_ptr(), i);
            std::ptr::copy_nonoverlapping(
                words(p).add(i + ContextTrieBinding::WORDS),
                values.as_mut_ptr().add(i),
                data_len - i,
            );
            std::ptr::copy_nonoverlapping(
                words(p).add(binding_words(nd)),
                values.as_mut_ptr().add(data_len),
                ci,
            );
            values[data_len + ci] = child;
            std::ptr::copy_nonoverlapping(
                words(p).add(binding_words(nd) + ci),
                values.as_mut_ptr().add(data_len + ci + 1),
                nc - ci,
            );
            return bitmap(
                py,
                b.data ^ mask,
                b.children | mask,
                &values[..len - ContextTrieBinding::WORDS + 1],
            );
        }
        if b.children & mask != 0 {
            let i = binding_words(nd) + rank(b.children, mask);
            let old = *words(p).add(i);
            let child = insert(py, old, key, value, hash, shift + CONTEXT_TRIE_BRANCH_BITS)?;
            let _guard = PtrDropGuard::new(py, ptr(child));
            if child == old {
                return Some(retain(py, root));
            }
            std::ptr::copy_nonoverlapping(words(p), values.as_mut_ptr(), len);
            values[i] = child;
            return bitmap(py, b.data, b.children, &values[..len]);
        }
        let i = binding_words(rank(b.data, mask));
        std::ptr::copy_nonoverlapping(words(p), values.as_mut_ptr(), i);
        values[i..i + ContextTrieBinding::WORDS]
            .copy_from_slice(&ContextTrieBinding { key, value }.words());
        std::ptr::copy_nonoverlapping(
            words(p).add(i),
            values.as_mut_ptr().add(i + ContextTrieBinding::WORDS),
            len - i,
        );
        bitmap(
            py,
            b.data | mask,
            b.children,
            &values[..len + ContextTrieBinding::WORDS],
        )
    }
}
unsafe fn singleton(root: u64) -> Option<ContextTrieBinding> {
    if root == 0 {
        return None;
    }
    let p = ptr(root);
    if unsafe { collision(p) } {
        return None;
    }
    let b = unsafe { &*p.cast::<ContextTrieBitmap>() };
    if b.data.count_ones() == 1 && b.children == 0 {
        return Some(unsafe { binding_at(p, 0).read() });
    }
    None
}
pub(super) fn without(py: &PyToken<'_>, root: u64, key: u64, hash: u32) -> Option<u64> {
    remove(py, root, key, hash, 0)
}
fn remove(py: &PyToken<'_>, root: u64, key: u64, hash: u32, shift: u32) -> Option<u64> {
    if root == 0 {
        return Some(0);
    }
    unsafe {
        let p = ptr(root);
        if collision(p) {
            let c = &*p.cast::<ContextTrieCollision>();
            let len = c.len as usize;
            let Some(i) = (0..len).find(|&i| (*binding_at(p, binding_words(i))).key == key) else {
                return Some(retain(py, root));
            };
            let remaining = len - 1;
            if remaining == 1 {
                let j = binding_words(usize::from(i == 0));
                let binding = binding_at(p, j).read();
                return leaf(py, binding, hash, shift.min(CONTEXT_TRIE_FINAL_SHIFT));
            }
            let word_count = binding_words(remaining);
            let fresh = allocate(py, ContextTrieNodeKind::Collision, word_count)?;
            fresh
                .cast::<ContextTrieCollision>()
                .write(ContextTrieCollision {
                    hash: c.hash,
                    len: remaining as u32,
                });
            std::ptr::copy_nonoverlapping(words(p), words(fresh), binding_words(i));
            std::ptr::copy_nonoverlapping(
                words(p).add(binding_words(i + 1)),
                words(fresh).add(binding_words(i)),
                binding_words(remaining - i),
            );
            return Some(publish(py, fresh, word_count));
        }
        let b = &*p.cast::<ContextTrieBitmap>();
        let mask = bit(hash, shift);
        let nd = b.data.count_ones() as usize;
        let nc = b.children.count_ones() as usize;
        let len = binding_words(nd) + nc;
        let mut values = [0u64; CONTEXT_TRIE_BITMAP_WORDS];
        if b.data & mask != 0 {
            let i = binding_words(rank(b.data, mask));
            if (*binding_at(p, i)).key != key {
                return Some(retain(py, root));
            }
            if len == ContextTrieBinding::WORDS {
                return Some(0);
            }
            std::ptr::copy_nonoverlapping(words(p), values.as_mut_ptr(), i);
            std::ptr::copy_nonoverlapping(
                words(p).add(i + ContextTrieBinding::WORDS),
                values.as_mut_ptr().add(i),
                len - i - ContextTrieBinding::WORDS,
            );
            return bitmap(
                py,
                b.data ^ mask,
                b.children,
                &values[..len - ContextTrieBinding::WORDS],
            );
        }
        if b.children & mask == 0 {
            return Some(retain(py, root));
        }
        let ci = rank(b.children, mask);
        let i = binding_words(nd) + ci;
        let old = *words(p).add(i);
        let child = remove(py, old, key, hash, shift + CONTEXT_TRIE_BRANCH_BITS)?;
        let _guard = (child != 0).then(|| PtrDropGuard::new(py, ptr(child)));
        if child == old {
            return Some(retain(py, root));
        }
        if child == 0 {
            if len == 1 {
                return Some(0);
            }
            std::ptr::copy_nonoverlapping(words(p), values.as_mut_ptr(), i);
            std::ptr::copy_nonoverlapping(
                words(p).add(i + 1),
                values.as_mut_ptr().add(i),
                len - i - 1,
            );
            return bitmap(py, b.data, b.children ^ mask, &values[..len - 1]);
        }
        if let Some(binding) = singleton(child) {
            let di = binding_words(rank(b.data, mask));
            std::ptr::copy_nonoverlapping(words(p), values.as_mut_ptr(), di);
            values[di..di + ContextTrieBinding::WORDS].copy_from_slice(&binding.words());
            let child_start = binding_words(nd);
            let new_child_start = child_start + ContextTrieBinding::WORDS;
            std::ptr::copy_nonoverlapping(
                words(p).add(di),
                values.as_mut_ptr().add(di + ContextTrieBinding::WORDS),
                child_start - di,
            );
            std::ptr::copy_nonoverlapping(
                words(p).add(child_start),
                values.as_mut_ptr().add(new_child_start),
                ci,
            );
            std::ptr::copy_nonoverlapping(
                words(p).add(i + 1),
                values.as_mut_ptr().add(new_child_start + ci),
                nc - ci - 1,
            );
            return bitmap(
                py,
                b.data | mask,
                b.children ^ mask,
                &values[..len + ContextTrieBinding::WORDS - 1],
            );
        }
        std::ptr::copy_nonoverlapping(words(p), values.as_mut_ptr(), len);
        values[i] = child;
        bitmap(py, b.data, b.children, &values[..len])
    }
}
/// Nodes are immutable while shared. GC breaks cycles through the mutable
/// Context; only terminal destruction clears node edges.
pub(crate) unsafe fn visit(p: *mut u8, mut f: impl FnMut(u64)) {
    let len = unsafe {
        if collision(p) {
            binding_words((*p.cast::<ContextTrieCollision>()).len as usize)
        } else {
            let b = &*p.cast::<ContextTrieBitmap>();
            binding_words(b.data.count_ones() as usize) + b.children.count_ones() as usize
        }
    };
    for i in 0..len {
        f(unsafe { *words(p).add(i) });
    }
}
pub(crate) unsafe fn detach(
    p: *mut u8,
    sink: &mut crate::object::heap_lifecycle::DetachedEdgeSink,
) {
    unsafe {
        visit(p, |bits| sink.detach_if_heap(bits));
        p.cast::<u64>().write(0);
    }
}
molt_codegen_abi::define_context_trie_cursor!();
impl Cursor {
    pub(super) fn new(root: u64) -> Self {
        let mut out = Self {
            frames: [Frame { node: 0, next: 0 }; CONTEXT_TRIE_CURSOR_DEPTH],
            depth: u64::from(root != 0),
        };
        out.frames[0].node = root;
        out
    }
    pub(super) fn next(&mut self) -> Option<(u64, u64)> {
        while self.depth != 0 {
            unsafe {
                let frame = &mut self.frames[self.depth as usize - 1];
                let p = ptr(frame.node);
                let i = frame.next as usize;
                frame.next += 1;
                if collision(p) {
                    if i < (*p.cast::<ContextTrieCollision>()).len as usize {
                        let binding = binding_at(p, binding_words(i)).read();
                        return Some((binding.key, binding.value));
                    }
                } else {
                    let b = &*p.cast::<ContextTrieBitmap>();
                    let nd = b.data.count_ones() as usize;
                    let nc = b.children.count_ones() as usize;
                    if i < nd {
                        let binding = binding_at(p, binding_words(i)).read();
                        return Some((binding.key, binding.value));
                    }
                    if i < nd + nc {
                        let child = *words(p).add(binding_words(nd) + i - nd);
                        self.frames[self.depth as usize] = Frame {
                            node: child,
                            next: 0,
                        };
                        self.depth += 1;
                        continue;
                    }
                }
                self.depth -= 1;
            }
        }
        None
    }
}
