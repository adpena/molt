//! The one storage block of every dictionary: narrow index cells, then
//! insertion-ordered rows, in one allocation (CPython's `PyDictKeysObject`,
//! `Objects/dictobject.c`; the compact-dict split of Hettinger's 2012 proposal).
//!
//! ```text
//!   DictKeys { slots, extent, width }       3 words, 8-aligned
//!   index cells   [slots] of u8/u16/u32/u64  0 = empty, MAX = tombstone,
//!                                            else row + 1; padded to 8
//!   rows          [dict_usable_capacity(slots)] DictEntry
//! ```
//!
//! Invariants:
//!
//! 1. A live dictionary's block pointer is never null. An empty dictionary
//!    with no table points at [`empty`], which is immutable: every insertion
//!    reserves a real block first, and [`free`] ignores it.
//! 2. A block's resource charge is [`block_bytes`] of its slot count, taken by
//!    [`allocate`] and returned by [`free`]; no charge word is stored.
//! 3. [`index`] and [`set_index`] keep the table protocol of the probe
//!    sequence (`0`, [`molt_codegen_abi::TABLE_TOMBSTONE`], `row + 1`) whatever
//!    the cell width.
//! 4. `extent` counts written rows, deleted ones included; a deleted row has
//!    no stored hash. Rows below `extent` are initialized.

use crate::DictEntry;
#[cfg(test)]
use molt_codegen_abi::TABLE_TOMBSTONE;
use molt_codegen_abi::{DICT_INDEX_LOAD_BYTES, DICT_MIN_SLOTS, DictIndexWidth, DictKeys};
use std::alloc::Layout;

const HEADER_BYTES: usize = std::mem::size_of::<DictKeys>();

/// Blocks at least this large are requested zeroed: past it the allocator
/// serves fresh, already-zero pages more often than reused ones, so a
/// calloc-style request avoids touching every page of the index.
const ZEROED_ALLOCATION_BYTES: usize = 64 * 1024;

static EMPTY: DictKeys = DictKeys {
    slots: 0,
    extent: 0,
    width: DictIndexWidth::for_slots(0),
};

/// The shared block of a dictionary that has no table.
#[inline(always)]
pub(crate) fn empty() -> *mut DictKeys {
    (&raw const EMPTY).cast_mut()
}

#[inline(always)]
const fn cell_bytes(slots: usize) -> usize {
    DictIndexWidth::for_slots(slots).bytes()
}

#[inline(always)]
fn index_region_bytes(slots: usize) -> Option<usize> {
    slots
        .checked_mul(cell_bytes(slots))?
        .checked_next_multiple_of(std::mem::align_of::<DictKeys>())
}

/// Rows a table of `slots` admits: two thirds of its slots.
#[inline(always)]
pub(crate) fn row_capacity(slots: usize) -> usize {
    crate::object::ops::dict_usable_capacity(slots)
}

/// The exact allocation (and resource charge) of a block of `slots`.
pub(crate) fn block_bytes(slots: usize) -> Option<usize> {
    let rows = row_capacity(slots).checked_mul(std::mem::size_of::<DictEntry>())?;
    HEADER_BYTES
        .checked_add(index_region_bytes(slots)?)?
        .checked_add(rows)
}

fn block_layout(slots: usize) -> Option<Layout> {
    Layout::from_size_align(block_bytes(slots)?, std::mem::align_of::<DictKeys>()).ok()
}

/// A fresh block of `slots` (a power of two, nonzero) with every index cell
/// empty and no rows, charged as one allocation; None, with nothing charged,
/// when the size overflows, the limit refuses it or the allocator fails.
pub(crate) fn allocate(slots: usize) -> Option<*mut DictKeys> {
    debug_assert!(slots.is_power_of_two() && slots >= DICT_MIN_SLOTS);
    let layout = block_layout(slots)?;
    if crate::resource::charge_allocation(layout.size()).is_err() {
        return None;
    }
    // A large block comes zeroed from the allocator, which skips the clear
    // on fresh pages instead of touching each one; a small block clears only
    // its index cells.
    let zeroed = layout.size() >= ZEROED_ALLOCATION_BYTES;
    let width = DictIndexWidth::for_slots(slots);
    // SAFETY: the layout is nonzero (it holds the header).
    let block = unsafe {
        if zeroed {
            std::alloc::alloc_zeroed(layout)
        } else {
            std::alloc::alloc(layout)
        }
    }
    .cast::<DictKeys>();
    if block.is_null() {
        crate::resource::release_allocation(layout.size());
        return None;
    }
    unsafe {
        block.write(DictKeys {
            slots,
            extent: 0,
            width,
        });
        if !zeroed {
            // The index cells, plus the first word of row 0: [`index`] loads
            // 8 bytes at the last cell, and they must be initialized bytes
            // even before row 0 is written.
            std::ptr::write_bytes(
                block.cast::<u8>().add(HEADER_BYTES),
                0,
                width.index_bytes(slots) + DICT_INDEX_LOAD_BYTES,
            );
        }
    }
    Some(block)
}

/// Free a block and return its charge. The rows' references are the caller's.
///
/// # Safety
/// `block` came from [`allocate`] (or is [`empty`]) and no view of it survives.
pub(crate) unsafe fn free(block: *mut DictKeys) {
    if block == empty() || block.is_null() {
        return;
    }
    unsafe {
        let layout = block_layout((*block).slots).unwrap_unchecked();
        std::alloc::dealloc(block.cast(), layout);
        crate::resource::release_allocation(layout.size());
    }
}

/// # Safety (every accessor below)
/// `block` is a live block from [`allocate`] or [`empty`].
#[inline(always)]
pub(crate) unsafe fn slots(block: *const DictKeys) -> usize {
    unsafe { (*block).slots }
}

#[inline(always)]
pub(crate) unsafe fn extent(block: *const DictKeys) -> usize {
    unsafe { (*block).extent }
}

/// The decoded index cell `slot`: 0, the shared tombstone or `row + 1`.
///
/// One 8-byte load and a mask at every width. Byte order is part of the
/// format, not of the target: [`set_index`] stores every cell little-endian
/// (`to_le`) and the load converts with `from_le`, so the cell's bytes are its
/// low bytes on every target (a no-op on arm64, x86-64 and wasm32, a swap on
/// a big-endian one). The load never leaves the block or reads an
/// uninitialized byte: the index region ends on an 8-byte boundary, at least
/// one row follows it ([`DICT_MIN_SLOTS`]), and [`allocate`] zeroes the first
/// [`DICT_INDEX_LOAD_BYTES`] after the last cell.
#[inline(always)]
pub(crate) unsafe fn index(block: *const DictKeys, slot: usize) -> usize {
    unsafe {
        let slots = (*block).slots;
        debug_assert!(slot < slots);
        (*block)
            .width
            .read(block.cast::<u8>().add(HEADER_BYTES), slot)
    }
}

/// Store a decoded index value into cell `slot`, little-endian.
#[inline(always)]
pub(crate) unsafe fn set_index(block: *mut DictKeys, slot: usize, value: usize) {
    unsafe {
        let slots = (*block).slots;
        debug_assert!(slot < slots);
        let cells = block.cast::<u8>().add(HEADER_BYTES);
        (*block).width.write(cells, slot, value);
    }
}

/// Copy every index cell of `source` into `target`, a block of the same size
/// (a clone keeps the source's probe positions and holes).
pub(crate) unsafe fn copy_index(target: *mut DictKeys, source: *const DictKeys) {
    unsafe {
        let slots = (*source).slots;
        assert_eq!((*target).slots, slots, "an index copy keeps the table size");
        if target.cast_const() == source || slots == 0 {
            return;
        }
        std::ptr::copy_nonoverlapping(
            source.cast::<u8>().add(HEADER_BYTES),
            target.cast::<u8>().add(HEADER_BYTES),
            (*source).width.index_bytes(slots),
        );
    }
}

#[inline(always)]
unsafe fn rows_ptr(block: *mut DictKeys) -> *mut DictEntry {
    unsafe {
        let index_bytes = (*block).width.index_bytes((*block).slots);
        block.cast::<u8>().add(HEADER_BYTES + index_bytes).cast()
    }
}

/// The written rows, in insertion order. No borrow may cross an operation
/// that can run Python code or mutate the dictionary.
#[inline(always)]
pub(crate) unsafe fn rows<'a>(block: *mut DictKeys) -> &'a mut [DictEntry] {
    unsafe { std::slice::from_raw_parts_mut(rows_ptr(block), (*block).extent) }
}

/// Append one row into admitted capacity; returns its row index. Every
/// caller admits the row first (insertion through `usable`, a rebuild
/// through its `usable >= live` assert, a copy through a block of the
/// source's size), so the bound is checked in debug builds only.
#[inline(always)]
pub(crate) unsafe fn push_row(block: *mut DictKeys, entry: DictEntry) -> usize {
    unsafe {
        let row = (*block).extent;
        debug_assert!(
            row < row_capacity((*block).slots),
            "dict row within capacity"
        );
        rows_ptr(block).add(row).write(entry);
        (*block).extent = row + 1;
        row
    }
}

/// Forget rows at and after `extent` (popitem's trailing hole).
#[inline(always)]
pub(crate) unsafe fn truncate(block: *mut DictKeys, extent: usize) {
    unsafe {
        if extent < (*block).extent {
            (*block).extent = extent;
        }
    }
}

/// A dictionary's rows: a slice of its written rows plus its row capacity.
/// It borrows the dictionary's current block; no handle may cross an
/// operation that can run Python code or replace the block.
pub(crate) struct DictRows(*mut DictKeys);

impl DictRows {
    #[inline(always)]
    pub(crate) unsafe fn of(block: *mut DictKeys) -> Self {
        Self(block)
    }

    /// Rows the current block admits, written ones included.
    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        unsafe { row_capacity(slots(self.0)) }
    }
}

impl std::ops::Deref for DictRows {
    type Target = [DictEntry];

    #[inline(always)]
    fn deref(&self) -> &[DictEntry] {
        unsafe { rows(self.0) }
    }
}

impl std::ops::DerefMut for DictRows {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [DictEntry] {
        unsafe { rows(self.0) }
    }
}

/// Exclusive custody of a block detached from its dictionary: its rows still
/// own their references, which the holder releases; dropping it frees the
/// block and returns its charge.
pub(crate) struct DetachedDictKeys(*mut DictKeys);

impl DetachedDictKeys {
    /// # Safety
    /// No dictionary refers to `block` any longer.
    pub(crate) unsafe fn new(block: *mut DictKeys) -> Self {
        Self(block)
    }

    /// Keep only live rows, in order (deleted rows own nothing).
    pub(crate) fn retain_live(&mut self) {
        unsafe {
            let rows = rows(self.0);
            let mut kept = 0;
            for index in 0..rows.len() {
                if rows[index].hash.is_some() {
                    rows[kept] = rows[index];
                    kept += 1;
                }
            }
            truncate(self.0, kept);
        }
    }
}

impl std::ops::Deref for DetachedDictKeys {
    type Target = [DictEntry];

    fn deref(&self) -> &[DictEntry] {
        unsafe { rows(self.0) }
    }
}

impl std::ops::DerefMut for DetachedDictKeys {
    fn deref_mut(&mut self) -> &mut [DictEntry] {
        unsafe { rows(self.0) }
    }
}

impl Drop for DetachedDictKeys {
    fn drop(&mut self) {
        unsafe { free(self.0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StoredHash;

    #[test]
    fn cell_width_names_every_row_and_keeps_a_tombstone() {
        for slots in [8usize, 128, 256, 512, 1 << 16, 1 << 17] {
            let width_max = match cell_bytes(slots) {
                1 => u8::MAX as usize,
                2 => u16::MAX as usize,
                4 => u32::MAX as usize,
                _ => usize::MAX,
            };
            assert!(row_capacity(slots) + 1 < width_max, "slots={slots}");
        }
        assert_eq!(cell_bytes(256), 1);
        assert_eq!(cell_bytes(257), 2);
        assert_eq!(cell_bytes(1 << 16), 2);
        assert_eq!(cell_bytes((1 << 16) + 1), 4);
    }

    #[test]
    fn index_cells_round_trip_the_probe_protocol_at_each_width() {
        for slots in [8usize, 256, 512, 1 << 17] {
            let block = allocate(slots).expect("block");
            unsafe {
                for slot in 0..slots {
                    assert_eq!(index(block, slot), 0);
                }
                let last_row = row_capacity(slots) - 1;
                set_index(block, 0, last_row + 1);
                set_index(block, slots - 1, TABLE_TOMBSTONE);
                set_index(block, 1, 1);
                assert_eq!(index(block, 0), last_row + 1);
                assert_eq!(index(block, slots - 1), TABLE_TOMBSTONE);
                assert_eq!(index(block, 1), 1);
                assert_eq!(index(block, 2), 0);
                // The stored format is little-endian on every target: cell 1
                // holds 1 in its first byte, the rest of the cell zero.
                let width = cell_bytes(slots);
                let cell = block.cast::<u8>().add(HEADER_BYTES + width);
                let bytes = std::slice::from_raw_parts(cell, width);
                assert_eq!(bytes[0], 1);
                assert!(bytes[1..].iter().all(|&byte| byte == 0));
                free(block);
            }
        }
    }

    #[test]
    fn rows_append_in_order_and_the_block_size_is_exact() {
        let block = allocate(8).expect("block");
        unsafe {
            assert_eq!(row_capacity(8), 5);
            assert_eq!(block_bytes(8), Some(HEADER_BYTES + 8 + 5 * 24));
            for key in 0..5u64 {
                let row = push_row(
                    block,
                    DictEntry {
                        key,
                        value: key * 2,
                        hash: StoredHash::new(key),
                    },
                );
                assert_eq!(row as u64, key);
            }
            assert_eq!(
                rows(block).iter().map(|r| r.key).collect::<Vec<_>>(),
                [0, 1, 2, 3, 4]
            );
            truncate(block, 3);
            assert_eq!(extent(block), 3);
            free(block);
        }
    }

    #[test]
    fn the_empty_block_has_no_table_and_is_never_freed() {
        unsafe {
            assert_eq!(slots(empty()), 0);
            assert_eq!(extent(empty()), 0);
            assert!(rows(empty()).is_empty());
            free(empty());
        }
    }
}
