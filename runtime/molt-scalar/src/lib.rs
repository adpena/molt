#![no_std]

//! Exact builtin operations, independent of representation and dispatch.
//! i64 inputs always have an exact i128 sum, difference and product. Narrow
//! only after evaluation: the runtime promotes, checked TIR branches, and
//! constant propagation may decline. Subclass and bigint dispatch stay outside.

// Cargo tracks the host compiler's admitted package generation even
// across a preserved-mtime edit.
const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_SCALAR");

pub mod comparison;
mod rich_compare_generated;

use core::ops::{Add, BitAnd, BitOr, BitXor, Mul, Sub};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arithmetic {
    Add,
    Sub,
    Mul,
}

impl Arithmetic {
    #[inline]
    pub fn apply<L, R, Output>(self, left: L, right: R) -> Output
    where
        L: Add<R, Output = Output> + Sub<R, Output = Output> + Mul<R, Output = Output>,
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
}

/// Boolean and signed integer bit operations. The result is Boolean
/// exactly when both operands are Boolean. Bitwise operations on signed
/// words preserve sign extension, so an i64 pair can never overflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bitwise {
    And,
    Or,
    Xor,
}

impl Bitwise {
    #[inline]
    pub const fn preserves_bool(left_is_bool: bool, right_is_bool: bool) -> bool {
        left_is_bool && right_is_bool
    }

    #[inline]
    pub fn apply<T>(self, left: T, right: T) -> T
    where
        T: BitAnd<Output = T> + BitOr<Output = T> + BitXor<Output = T>,
    {
        match self {
            Self::And => left & right,
            Self::Or => left | right,
            Self::Xor => left ^ right,
        }
    }
}
