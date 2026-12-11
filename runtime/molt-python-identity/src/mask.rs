//! Fixed-width bit sets for the closed identity vocabularies.
//!
//! Python carries identity, member and effect masks as unbounded `int`s.
//! Each vocabulary here has a width fixed by its generated catalog
//! (`identity_generated.rs`), so a mask is a few machine words and set
//! algebra is a handful of instructions.

use std::fmt;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign, Not};

/// A set of bit positions below `64 * N`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Bits<const N: usize>(pub [u64; N]);

impl<const N: usize> Bits<N> {
    /// The empty set.
    pub const EMPTY: Self = Self([0; N]);

    /// The set holding only `bit`.
    ///
    /// Requires: `bit < 64 * N`.
    pub const fn bit(bit: u16) -> Self {
        let mut words = [0; N];
        words[(bit / 64) as usize] = 1 << (bit % 64);
        Self(words)
    }

    /// The union of `self` and `other`, usable in constants.
    pub const fn union(self, other: Self) -> Self {
        let mut words = self.0;
        let mut index = 0;
        while index < N {
            words[index] |= other.0[index];
            index += 1;
        }
        Self(words)
    }

    pub const fn is_empty(self) -> bool {
        let mut index = 0;
        while index < N {
            if self.0[index] != 0 {
                return false;
            }
            index += 1;
        }
        true
    }

    /// Whether the sets share a bit.
    pub const fn intersects(self, other: Self) -> bool {
        let mut index = 0;
        while index < N {
            if self.0[index] & other.0[index] != 0 {
                return true;
            }
            index += 1;
        }
        false
    }

    /// Whether every bit of `other` is in `self`.
    pub const fn contains(self, other: Self) -> bool {
        let mut index = 0;
        while index < N {
            if self.0[index] & other.0[index] != other.0[index] {
                return false;
            }
            index += 1;
        }
        true
    }

    /// The set's bit positions in ascending order.
    pub fn positions(self) -> impl Iterator<Item = u16> {
        (0..N).flat_map(move |word| {
            let mut bits = self.0[word];
            std::iter::from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let low = bits.trailing_zeros();
                bits &= bits - 1;
                Some((word as u16) * 64 + low as u16)
            })
        })
    }

    pub fn count(self) -> u32 {
        self.0.iter().map(|word| word.count_ones()).sum()
    }
}

impl<const N: usize> Default for Bits<N> {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl<const N: usize> BitOr for Bits<N> {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        self.union(other)
    }
}

impl<const N: usize> BitOrAssign for Bits<N> {
    fn bitor_assign(&mut self, other: Self) {
        *self = self.union(other);
    }
}

impl<const N: usize> BitAnd for Bits<N> {
    type Output = Self;
    fn bitand(mut self, other: Self) -> Self {
        for (word, other) in self.0.iter_mut().zip(other.0) {
            *word &= other;
        }
        self
    }
}

impl<const N: usize> BitAndAssign for Bits<N> {
    fn bitand_assign(&mut self, other: Self) {
        *self = *self & other;
    }
}

impl<const N: usize> Not for Bits<N> {
    type Output = Self;
    fn not(mut self) -> Self {
        for word in &mut self.0 {
            *word = !*word;
        }
        self
    }
}

impl<const N: usize> fmt::Debug for Bits<N> {
    /// The mask as one hexadecimal integer, most significant word first.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "0x")?;
        let mut started = false;
        for word in self.0.iter().rev() {
            if started {
                write!(formatter, "{word:016x}")?;
            } else if *word != 0 {
                write!(formatter, "{word:x}")?;
                started = true;
            }
        }
        if !started {
            write!(formatter, "0")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Bits;

    #[test]
    fn set_algebra_spans_words() {
        let a = Bits::<4>::bit(3) | Bits::bit(200);
        let b = Bits::<4>::bit(200);
        assert!(a.contains(b) && a.intersects(b) && !b.contains(a));
        assert_eq!(a.positions().collect::<Vec<_>>(), vec![3, 200]);
        assert_eq!((a & !b).positions().collect::<Vec<_>>(), vec![3]);
        assert_eq!(
            format!("{b:?}"),
            format!("0x{:x}{:016x}{:016x}{:016x}", 1u64 << 8, 0, 0, 0)
        );
        assert!(Bits::<4>::EMPTY.is_empty() && a.count() == 2);
    }
}
