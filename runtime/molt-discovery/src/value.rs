//! Python's immutable scalar values, with CPython's semantics.
//!
//! The binding analysis folds constants (`static_truth.py`): it adds strings
//! and integers, compares numbers across `bool`, `int` and `float`, tests
//! membership and slices strings. These operations follow CPython exactly:
//! integers are unbounded, `int == float` compares exact values, strings
//! index by code point, and `NaN` is unequal to itself.

use std::cmp::Ordering;
use std::fmt;

use molt_obj_model::float_repr::repr_float;
use molt_obj_model::scalar_repr::{repr_bytes, repr_complex, repr_text};
use molt_obj_model::unicode::UnicodeData;
use num_bigint::BigInt;
use num_traits::ToPrimitive;

use crate::PythonString;

/// A Python `int`: a machine word when it fits, else a big integer.
/// Normalized: `Big` never holds a value that fits in `i64`.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum PyInt {
    Small(i64),
    Big(Box<BigInt>),
}

impl PyInt {
    pub fn from_big(value: BigInt) -> Self {
        match value.to_i64() {
            Some(small) => Self::Small(small),
            None => Self::Big(Box::new(value)),
        }
    }

    pub fn to_big(&self) -> BigInt {
        match self {
            Self::Small(value) => BigInt::from(*value),
            Self::Big(value) => (**value).clone(),
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Small(value) => Some(*value),
            Self::Big(_) => None,
        }
    }

    pub fn is_zero(&self) -> bool {
        matches!(self, Self::Small(0))
    }

    pub fn is_negative(&self) -> bool {
        match self {
            Self::Small(value) => *value < 0,
            Self::Big(value) => value.sign() == num_bigint::Sign::Minus,
        }
    }

    /// `int.bit_length()`.
    pub fn bit_length(&self) -> u64 {
        match self {
            Self::Small(value) => u64::from(64 - value.unsigned_abs().leading_zeros()),
            Self::Big(value) => value.bits(),
        }
    }

    pub fn add(&self, other: &Self) -> Self {
        if let (Self::Small(left), Self::Small(right)) = (self, other)
            && let Some(sum) = left.checked_add(*right)
        {
            return Self::Small(sum);
        }
        Self::from_big(self.to_big() + other.to_big())
    }

    pub fn neg(&self) -> Self {
        match self {
            Self::Small(value) => value
                .checked_neg()
                .map_or_else(|| Self::from_big(-BigInt::from(*value)), Self::Small),
            Self::Big(value) => Self::from_big(-(**value).clone()),
        }
    }

    /// `~x == -x - 1`.
    pub fn invert(&self) -> Self {
        match self {
            Self::Small(value) => Self::Small(!value),
            Self::Big(value) => Self::from_big(!(**value).clone()),
        }
    }

    /// Parse a literal token as CPython's tokenizer spells it: decimal or a
    /// `0x`/`0o`/`0b` prefix, with `_` separators.
    pub fn parse_literal(token: &str) -> Option<Self> {
        let digits: String = token.chars().filter(|c| *c != '_').collect();
        let lower = digits.to_ascii_lowercase();
        let (radix, body) = if let Some(rest) = lower.strip_prefix("0x") {
            (16, rest)
        } else if let Some(rest) = lower.strip_prefix("0o") {
            (8, rest)
        } else if let Some(rest) = lower.strip_prefix("0b") {
            (2, rest)
        } else {
            (10, lower.as_str())
        };
        BigInt::parse_bytes(body.as_bytes(), radix).map(Self::from_big)
    }

    /// Exact comparison with a float: CPython's `int` and `float` ordering.
    /// `None` when `other` is NaN (every ordering is false).
    fn cmp_float(&self, other: f64) -> Option<Ordering> {
        if other.is_nan() {
            return None;
        }
        if other.is_infinite() {
            return Some(if other > 0.0 {
                Ordering::Less
            } else {
                Ordering::Greater
            });
        }
        if let Self::Small(value) = self
            && value.unsigned_abs() < (1 << 53)
        {
            // Exactly representable: the float comparison is exact.
            return (*value as f64).partial_cmp(&other);
        }
        let floor = other.floor();
        match self.to_big().cmp(&big_from_float(floor)) {
            Ordering::Equal if other > floor => Some(Ordering::Less),
            ordering => Some(ordering),
        }
    }
}

/// The exact integer value of an integral float.
fn big_from_float(value: f64) -> BigInt {
    let bits = value.to_bits();
    let negative = bits >> 63 == 1;
    let exponent = ((bits >> 52) & 0x7ff) as i64;
    let mantissa = if exponent == 0 {
        (bits & ((1 << 52) - 1)) << 1
    } else {
        (bits & ((1 << 52) - 1)) | (1 << 52)
    };
    let shift = exponent - 1075;
    let magnitude = if shift >= 0 {
        BigInt::from(mantissa) << shift
    } else {
        BigInt::from(mantissa >> (-shift).min(63))
    };
    if negative { -magnitude } else { magnitude }
}

impl fmt::Debug for PyInt {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Small(value) => write!(formatter, "{value}"),
            Self::Big(value) => write!(formatter, "{value}"),
        }
    }
}

/// An immutable Python scalar (`StaticExpressionResult.value`).
#[derive(Clone, Debug)]
pub enum Scalar {
    None,
    Bool(bool),
    Int(PyInt),
    Float(f64),
    Complex(f64, f64),
    Str(PythonString),
    Bytes(Box<[u8]>),
}

impl Scalar {
    /// `type(value).__name__`.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::None => "NoneType",
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Complex(..) => "complex",
            Self::Str(_) => "str",
            Self::Bytes(_) => "bytes",
        }
    }

    /// `bool(value)`.
    pub fn truth(&self) -> bool {
        match self {
            Self::None => false,
            Self::Bool(value) => *value,
            Self::Int(value) => !value.is_zero(),
            Self::Float(value) => *value != 0.0,
            Self::Complex(real, imag) => *real != 0.0 || *imag != 0.0,
            Self::Str(value) => !value.is_empty(),
            Self::Bytes(value) => !value.is_empty(),
        }
    }

    /// `len(value)` for `str` (code points) and `bytes`.
    pub fn sequence_len(&self) -> Option<u64> {
        match self {
            Self::Str(value) => Some(value.len() as u64),
            Self::Bytes(value) => Some(value.len() as u64),
            _ => None,
        }
    }

    pub fn has_nan(&self) -> bool {
        match self {
            Self::Float(value) => value.is_nan(),
            Self::Complex(real, imag) => real.is_nan() || imag.is_nan(),
            _ => false,
        }
    }

    /// The numeric view of `bool`, `int` and `float` values.
    fn real(&self) -> Option<Real<'_>> {
        match self {
            Self::Bool(value) => Some(Real::Int(PyInt::Small(i64::from(*value)))),
            Self::Int(value) => Some(Real::IntRef(value)),
            Self::Float(value) => Some(Real::Float(*value)),
            _ => None,
        }
    }

    /// Python `==` between two scalars (no user callbacks exist for them).
    pub fn py_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::None, Self::None) => true,
            (Self::Str(left), Self::Str(right)) => left == right,
            (Self::Bytes(left), Self::Bytes(right)) => left == right,
            (Self::Complex(lr, li), Self::Complex(rr, ri)) => lr == rr && li == ri,
            (Self::Complex(real, imag), other) | (other, Self::Complex(real, imag)) => {
                *imag == 0.0 && other.real().is_some_and(|value| value.eq_float(*real))
            }
            _ => match (self.real(), other.real()) {
                (Some(left), Some(right)) => left.cmp(&right) == Some(Ordering::Equal),
                _ => false,
            },
        }
    }

    /// Python ordering for the pairs that cannot raise or call back:
    /// `bool`/`int`/`float` with each other, and like `str` or `bytes`.
    /// `None` for any other pair, or when a NaN makes every ordering false.
    pub fn py_cmp(&self, other: &Self) -> Option<Ordering> {
        match (self, other) {
            (Self::Str(left), Self::Str(right)) => Some(left.cmp(right)),
            (Self::Bytes(left), Self::Bytes(right)) => Some(left.as_ref().cmp(right.as_ref())),
            _ => self.real()?.cmp(&other.real()?),
        }
    }

    /// `repr(value)`, as the target's tables print it.
    pub fn repr(&self, unicode: &UnicodeData) -> String {
        match self {
            Self::None => "None".to_owned(),
            Self::Bool(true) => "True".to_owned(),
            Self::Bool(false) => "False".to_owned(),
            Self::Int(value) => value.to_big().to_string(),
            Self::Float(value) => repr_float(*value),
            Self::Complex(real, imag) => repr_complex(*real, *imag),
            Self::Str(value) => repr_text(unicode, value.as_surrogatepass_bytes()),
            Self::Bytes(value) => repr_bytes(value),
        }
    }

    /// Whether `literal_identity_key` would key both alike: same type, same
    /// value, floats compared by bits.
    pub fn same_literal(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::None, Self::None) => true,
            (Self::Bool(left), Self::Bool(right)) => left == right,
            (Self::Int(left), Self::Int(right)) => left == right,
            (Self::Float(left), Self::Float(right)) => left.to_bits() == right.to_bits(),
            (Self::Complex(lr, li), Self::Complex(rr, ri)) => {
                lr.to_bits() == rr.to_bits() && li.to_bits() == ri.to_bits()
            }
            (Self::Str(left), Self::Str(right)) => left == right,
            (Self::Bytes(left), Self::Bytes(right)) => left == right,
            _ => false,
        }
    }
}

enum Real<'a> {
    Int(PyInt),
    IntRef(&'a PyInt),
    Float(f64),
}

impl Real<'_> {
    fn int(&self) -> Option<&PyInt> {
        match self {
            Self::Int(value) => Some(value),
            Self::IntRef(value) => Some(value),
            Self::Float(_) => None,
        }
    }

    fn eq_float(&self, other: f64) -> bool {
        self.cmp(&Real::Float(other)) == Some(Ordering::Equal)
    }

    fn cmp(&self, other: &Real<'_>) -> Option<Ordering> {
        match (self.int(), other.int(), self, other) {
            (Some(left), Some(right), ..) => Some(compare_ints(left, right)),
            (Some(left), None, _, Real::Float(right)) => left.cmp_float(*right),
            (None, Some(right), Real::Float(left), _) => {
                right.cmp_float(*left).map(Ordering::reverse)
            }
            (_, _, Real::Float(left), Real::Float(right)) => left.partial_cmp(right),
            _ => None,
        }
    }
}

fn compare_ints(left: &PyInt, right: &PyInt) -> Ordering {
    match (left, right) {
        (PyInt::Small(left), PyInt::Small(right)) => left.cmp(right),
        _ => left.to_big().cmp(&right.to_big()),
    }
}

#[cfg(test)]
mod tests {
    use super::{PyInt, Scalar};
    use std::cmp::Ordering;

    fn int(value: &str) -> Scalar {
        Scalar::Int(PyInt::parse_literal(value).expect("literal"))
    }

    #[test]
    fn int_and_float_compare_exactly() {
        let near = int("9007199254740993"); // 2**53 + 1
        assert!(!near.py_eq(&Scalar::Float(9007199254740992.0)));
        assert_eq!(
            near.py_cmp(&Scalar::Float(9007199254740992.0)),
            Some(Ordering::Greater)
        );
        assert!(int("10").py_eq(&Scalar::Float(10.0)) && Scalar::Bool(true).py_eq(&int("1")));
        assert_eq!(int("1").py_cmp(&Scalar::Float(f64::NAN)), None);
        assert!(!Scalar::Float(f64::NAN).py_eq(&Scalar::Float(f64::NAN)));
        let huge = int("0x1_0000_0000_0000_0000_0000");
        assert_eq!(huge.py_cmp(&Scalar::Float(1e30)), Some(Ordering::Less));
        assert_eq!(
            huge.py_cmp(&Scalar::Float(f64::INFINITY)),
            Some(Ordering::Less)
        );
        assert_eq!(int("-3").py_cmp(&Scalar::Float(-2.5)), Some(Ordering::Less));
        assert_eq!(int("2").py_cmp(&Scalar::Float(2.5)), Some(Ordering::Less));
        assert!(Scalar::Complex(1.0, 0.0).py_eq(&int("1")));
    }

    #[test]
    fn integer_literals_and_arithmetic() {
        assert_eq!(PyInt::parse_literal("0b1_01"), Some(PyInt::Small(5)));
        let max = PyInt::Small(i64::MAX);
        assert_eq!(max.add(&PyInt::Small(1)).bit_length(), 64);
        assert_eq!(PyInt::Small(i64::MIN).neg().bit_length(), 64);
        assert_eq!(PyInt::Small(5).invert(), PyInt::Small(-6));
        assert!(!Scalar::Float(9.5).same_literal(&Scalar::Float(9.25)));
        assert!(!Scalar::Float(0.0).same_literal(&Scalar::Float(-0.0)));
    }
}
