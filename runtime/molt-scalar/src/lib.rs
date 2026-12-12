#![no_std]

//! Exact builtin arithmetic, independent of representation and dispatch.
//! i64 inputs always have an exact i128 sum, difference and product. Narrow
//! only after evaluation: the runtime promotes, checked TIR branches, and
//! constant propagation may decline. Subclass and bigint dispatch stay outside.

use core::ops::{Add, Mul, Sub};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arithmetic {
    Add,
    Sub,
    Mul,
}

impl Arithmetic {
    #[inline]
    pub fn apply<T>(self, left: T, right: T) -> T
    where
        T: Add<Output = T> + Sub<Output = T> + Mul<Output = T>,
    {
        match self {
            Self::Add => left + right,
            Self::Sub => left - right,
            Self::Mul => left * right,
        }
    }

    #[inline]
    pub fn integer(self, left: i64, right: i64) -> i128 {
        self.apply(i128::from(left), i128::from(right))
    }

    /// Signed overflow flag alongside the low bits, including on overflow.
    #[inline]
    pub fn checked(self, left: i64, right: i64) -> (i64, bool) {
        let wide = self.integer(left, right);
        let low = wide as i64;
        (low, i128::from(low) != wide)
    }

    /// A pair of inline payloads is at most 47 bits per input.
    pub const fn inline_pair_fits_i64(self) -> bool {
        match self {
            Self::Add | Self::Sub => true,
            Self::Mul => false,
        }
    }
}
