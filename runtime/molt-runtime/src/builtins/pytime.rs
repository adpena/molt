// === FILE: runtime/molt-runtime/src/builtins/pytime.rs ===
//! CPython `_PyTime` conversions (Python/pytime.c): the one authority for
//! intrinsics that take a seconds object (`time.sleep`, thread timeouts,
//! `signal.setitimer`).
//!
//! `_PyTime_FromSecondsObject` counts nanoseconds in a signed 64-bit
//! `PyTime_t`. Each caller names CPython's rounding mode; the target Python
//! minor selects the argument protocol and messages (`PyTimeRules`).

use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
use crate::{PyToken, obj_from_bits, raise_exception};

const NANOS_PER_SECOND: i64 = 1_000_000_000;
const NANOS_PER_MICRO: i64 = 1_000;
const MICROS_PER_SECOND: i64 = 1_000_000;

/// CPython `_PyTime_round_t`, restricted to the modes Molt callers use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PyTimeRound {
    /// `_PyTime_ROUND_FLOOR`: toward -inf (`time.gmtime`, `time.localtime`).
    Floor,
    /// `_PyTime_ROUND_CEILING`: toward +inf (`signal.setitimer`).
    Ceiling,
    /// `_PyTime_ROUND_TIMEOUT` (= `_PyTime_ROUND_UP`): away from zero, so a
    /// positive sub-unit wait never becomes zero (`time.sleep`, lock waits).
    Timeout,
}

impl PyTimeRound {
    fn round(self, value: f64) -> f64 {
        match self {
            Self::Floor => value.floor(),
            Self::Ceiling => value.ceil(),
            Self::Timeout if value >= 0.0 => value.ceil(),
            Self::Timeout => value.floor(),
        }
    }

    /// CPython `_PyTime_Divide`: `value / unit` in this rounding mode.
    pub(crate) fn divide(self, value: i64, unit: i64) -> i64 {
        debug_assert!(unit > 0);
        let quotient = value / unit;
        let remainder = value % unit;
        match self {
            Self::Floor if remainder < 0 => quotient - 1,
            Self::Ceiling if remainder > 0 => quotient + 1,
            Self::Timeout if remainder > 0 => quotient + 1,
            Self::Timeout if remainder < 0 => quotient - 1,
            _ => quotient,
        }
    }
}

/// How CPython's `pytime_from_object` reads a seconds object on one target
/// minor (Python/pytime.c in each release).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PyTimeRules {
    /// 3.15 tries `__index__` first, then `PyFloat_AsDouble` (which also
    /// accepts `__float__`). Earlier minors read only an actual float, then
    /// `PyLong_AsLongLong` (`__index__`).
    index_first: bool,
    /// The TypeError for an object neither path accepts.
    refusal: PyTimeRefusal,
    /// 3.13 replaced both range messages with one `PyTime_t` message.
    integer_overflow: &'static str,
    float_overflow: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PyTimeRefusal {
    /// 3.12-3.13: `PyLong_AsLongLong`'s `__index__` message.
    Integer,
    /// 3.14: "'%T' object cannot be interpreted as an integer or float".
    IntegerOrFloat,
    /// 3.15: `PyFloat_AsDouble`'s "must be real number, not %T".
    RealNumber,
}

const PYTIME_RANGE: &str = "timestamp out of range for C PyTime_t";

impl PyTimeRules {
    fn for_minor(minor: i64) -> Self {
        Self {
            index_first: minor >= 15,
            refusal: match minor {
                ..=13 => PyTimeRefusal::Integer,
                14 => PyTimeRefusal::IntegerOrFloat,
                _ => PyTimeRefusal::RealNumber,
            },
            integer_overflow: if minor >= 13 {
                PYTIME_RANGE
            } else {
                "timestamp too large to convert to C _PyTime_t"
            },
            float_overflow: if minor >= 13 {
                PYTIME_RANGE
            } else {
                "timestamp out of range for platform time_t"
            },
        }
    }
}

/// CPython `_PyTime_FromSecondsObject`: seconds as signed nanoseconds.
pub(crate) fn nanoseconds_from_seconds_object(
    py: &PyToken<'_>,
    bits: u64,
    round: PyTimeRound,
) -> Result<i64, u64> {
    use crate::builtins::numbers::{float_as_double, has_index_protocol};
    let rules = PyTimeRules::for_minor(crate::object::ops_sys::runtime_target_minor(py));
    let pending = || crate::MoltObject::none().bits();
    if rules.index_first {
        if has_index_protocol(py, bits).map_err(|()| pending())? {
            return integer_nanoseconds(py, bits, rules);
        }
        let seconds = float_as_double(py, bits).ok_or_else(pending)?;
        return float_nanoseconds(py, seconds, round, rules);
    }
    match crate::as_float_extended(obj_from_bits(bits)) {
        Some(seconds) => float_nanoseconds(py, seconds, round, rules),
        None => integer_nanoseconds(py, bits, rules),
    }
}

fn float_nanoseconds(
    py: &PyToken<'_>,
    seconds: f64,
    round: PyTimeRound,
    rules: PyTimeRules,
) -> Result<i64, u64> {
    if seconds.is_nan() {
        return Err(invalid_nan(py));
    }
    // Round in nanoseconds, then check the signed range before any cast.
    let nanos = round.round(seconds * NANOS_PER_SECOND as f64);
    if !(nanos >= i64::MIN as f64 && nanos < i64::MAX as f64) {
        return Err(raise_exception::<u64>(
            py,
            BuiltinExc::OverflowError,
            rules.float_overflow,
        ));
    }
    Ok(nanos as i64)
}

fn integer_nanoseconds(py: &PyToken<'_>, bits: u64, rules: PyTimeRules) -> Result<i64, u64> {
    use num_traits::ToPrimitive;
    let message = crate::builtins::numbers::LazyMessage(|| {
        let form = match rules.refusal {
            PyTimeRefusal::Integer => TypeNameForm::TpName200,
            PyTimeRefusal::IntegerOrFloat | PyTimeRefusal::RealNumber => TypeNameForm::FullName,
        };
        let name = object_type_name(py, form, bits);
        match rules.refusal {
            PyTimeRefusal::Integer => {
                format!("'{name}' object cannot be interpreted as an integer")
            }
            PyTimeRefusal::IntegerOrFloat => {
                format!("'{name}' object cannot be interpreted as an integer or float")
            }
            // 3.15 reaches this path only for `__index__` objects.
            PyTimeRefusal::RealNumber => format!("must be real number, not {name}"),
        }
    });
    let Some(seconds) = crate::builtins::numbers::index_bigint_from_obj(py, bits, message) else {
        return Err(crate::MoltObject::none().bits());
    };
    seconds
        .to_i64()
        .and_then(|value| value.checked_mul(NANOS_PER_SECOND))
        .ok_or_else(|| {
            raise_exception::<u64>(py, BuiltinExc::OverflowError, rules.integer_overflow)
        })
}

/// CPython `_PyTime_ObjectToTime_t`: seconds as a `time_t`, a fraction rounded
/// in `round`.
pub(crate) fn time_t_from_object(
    py: &PyToken<'_>,
    bits: u64,
    round: PyTimeRound,
) -> Result<i64, u64> {
    use crate::builtins::numbers::{float_as_double, has_index_protocol};
    use num_traits::ToPrimitive;
    let rules = PyTimeRules::for_minor(crate::object::ops_sys::runtime_target_minor(py));
    let pending = || crate::MoltObject::none().bits();
    let out_of_range = || {
        let message = "timestamp out of range for platform time_t";
        raise_exception::<u64>(py, BuiltinExc::OverflowError, message)
    };
    let (min, max) = crate::object::ops_sys::time_t_bounds();
    let float = if !rules.index_first {
        crate::as_float_extended(obj_from_bits(bits))
    } else if has_index_protocol(py, bits).map_err(|()| pending())? {
        None
    } else {
        Some(float_as_double(py, bits).ok_or_else(pending)?)
    };
    let Some(seconds) = float else {
        let message = crate::builtins::numbers::not_an_integer(py, bits);
        let seconds = crate::builtins::numbers::index_bigint_from_obj(py, bits, message)
            .ok_or_else(pending)?;
        return seconds
            .to_i64()
            .filter(|&value| (min..=max).contains(&i128::from(value)))
            .ok_or_else(out_of_range);
    };
    if seconds.is_nan() {
        return Err(invalid_nan(py));
    }
    let seconds = round.round(seconds);
    // `-min` is `max + 1`, which a double holds exactly.
    if !(seconds >= min as f64 && seconds < -(min as f64)) {
        return Err(out_of_range());
    }
    Ok(seconds as i64)
}

fn invalid_nan(py: &PyToken<'_>) -> u64 {
    raise_exception::<u64>(
        py,
        BuiltinExc::ValueError,
        "Invalid value NaN (not a number)",
    )
}

/// CPython `_PyTime_AsTimeval`: nanoseconds as a `timeval`, the
/// microseconds rounded in `round` and normalized into `0..1_000_000`.
#[cfg(all(unix, not(target_arch = "wasm32")))]
pub(crate) fn timeval_from_nanoseconds(
    py: &PyToken<'_>,
    nanos: i64,
    round: PyTimeRound,
) -> Result<libc::timeval, u64> {
    let micros = round.divide(nanos, NANOS_PER_MICRO);
    let seconds = micros.div_euclid(MICROS_PER_SECOND);
    let micros = micros.rem_euclid(MICROS_PER_SECOND);
    // Infallible where time_t is 64 bits; a 32-bit time_t can refuse.
    let tv_sec = libc::time_t::try_from(seconds).map_err(|_| {
        raise_exception::<u64>(
            py,
            BuiltinExc::OverflowError,
            "timestamp out of range for platform time_t",
        )
    })?;
    Ok(libc::timeval {
        tv_sec,
        // 0..1_000_000 fits every suseconds_t.
        tv_usec: micros as libc::suseconds_t,
    })
}

#[cfg(test)]
mod tests {
    use super::{PYTIME_RANGE, PyTimeRefusal, PyTimeRound, PyTimeRules};

    #[test]
    fn rules_follow_each_cpython_release() {
        let rules = PyTimeRules::for_minor;
        assert!(!rules(12).index_first && !rules(14).index_first && rules(15).index_first);
        assert_eq!(rules(12).refusal, PyTimeRefusal::Integer);
        assert_eq!(rules(13).refusal, PyTimeRefusal::Integer);
        assert_eq!(rules(14).refusal, PyTimeRefusal::IntegerOrFloat);
        assert_eq!(rules(15).refusal, PyTimeRefusal::RealNumber);
        assert_eq!(
            rules(12).integer_overflow,
            "timestamp too large to convert to C _PyTime_t"
        );
        assert_eq!(
            rules(12).float_overflow,
            "timestamp out of range for platform time_t"
        );
        for minor in 13..=15 {
            assert_eq!(rules(minor).integer_overflow, PYTIME_RANGE);
            assert_eq!(rules(minor).float_overflow, PYTIME_RANGE);
        }
    }

    #[test]
    fn divide_matches_cpython_rounding() {
        // (value, ceiling, timeout) for unit 1_000.
        for (value, ceiling, timeout) in [
            (0, 0, 0),
            (1, 1, 1),
            (999, 1, 1),
            (1_000, 1, 1),
            (1_001, 2, 2),
            (-1, 0, -1),
            (-999, 0, -1),
            (-1_000, -1, -1),
            (-1_001, -1, -2),
            (i64::MAX, i64::MAX / 1_000 + 1, i64::MAX / 1_000 + 1),
            (i64::MIN, i64::MIN / 1_000, i64::MIN / 1_000 - 1),
        ] {
            assert_eq!(
                PyTimeRound::Ceiling.divide(value, 1_000),
                ceiling,
                "{value}"
            );
            assert_eq!(
                PyTimeRound::Timeout.divide(value, 1_000),
                timeout,
                "{value}"
            );
        }
    }
}
