//! The single float-format authority for `repr(float)` / `str(float)`.
//!
//! Reproduces CPython's `float_repr` (`Objects/floatobject.c`) exactly:
//!
//! ```c
//! buf = PyOS_double_to_string(PyFloat_AS_DOUBLE(v), 'r', 0,
//!                             Py_DTSF_ADD_DOT_0, NULL);
//! ```
//!
//! which routes through `format_float_short` in `Python/pystrtod.c` with
//! `format_code == 'r'`:
//!
//! * digits come from `_Py_dg_dtoa(d, mode=0, precision=0, ...)` — the
//!   *shortest* decimal string that round-trips to the same `f64`, with
//!   correct rounding (round-half-to-**even** on exact ties);
//! * the fixed-vs-scientific decision is `use_exp = (decpt <= -4 || decpt > 16)`
//!   where `decpt` is the position of the decimal point (the first digit has
//!   place value `10^(decpt-1)`);
//! * scientific form uses `exp = decpt - 1` and formats the exponent as
//!   `e%+.02d` (sign always present, minimum two exponent digits);
//! * `Py_DTSF_ADD_DOT_0` appends `.0` to integer-valued floats in fixed form
//!   (`repr(1.0) == "1.0"`), but never in scientific form (`repr(1e16) ==
//!   "1e+16"`, not `"1.0e+16"`);
//! * NaNs use `nan` regardless of sign. Infinity and zero keep their sign.
//!
//! In Python 3, `float.__str__` is `float.__repr__`, so this single function is
//! the authority for runtime `repr`/`str`, finite serializer tokens, and ABI
//! projections.
//!
//! Ryū supplies correctly rounded shortest digits. This module applies
//! CPython's choice of notation and exponent spelling.

/// The single authority for `repr(float)` / `str(float)`.
pub fn repr_float(f: f64) -> String {
    let mut output = String::with_capacity(24);
    write_float(f, |part| output.push_str(part));
    output
}

/// Give the parts of `repr(f)` in order, for a caller that owns the storage.
pub fn write_float(f: f64, mut write: impl FnMut(&str)) {
    if f.is_nan() {
        return write("nan");
    }
    if f.is_infinite() {
        return write(if f.is_sign_negative() { "-inf" } else { "inf" });
    }

    let mut buffer = ryu::Buffer::new();
    let rendered = buffer.format_finite(f);
    if let Some((mantissa, exponent)) = rendered.split_once('e') {
        write(mantissa);
        let (sign, digits) = exponent
            .strip_prefix('-')
            .map_or(("e+", exponent), |digits| ("e-", digits));
        write(sign);
        if digits.len() < 2 {
            write("0");
        }
        return write(digits);
    }

    let (sign, magnitude) = rendered
        .strip_prefix('-')
        .map_or(("", rendered), |s| ("-", s));
    if let Some(digits) = magnitude.strip_prefix("0.0000") {
        // Ryū uses fixed notation one decade below CPython's 1e-4 cutoff.
        write(sign);
        write(&digits[..1]);
        if digits.len() > 1 {
            write(".");
            write(&digits[1..]);
        }
        return write("e-05");
    }

    write(rendered);
}

#[cfg(test)]
mod tests {
    use super::repr_float;

    /// The task's calibrated edge-case table, verified against CPython 3.12
    /// `repr(float)`.
    #[test]
    fn edge_case_table_matches_cpython() {
        let cases: &[(f64, &str)] = &[
            (0.1, "0.1"),
            (0.2, "0.2"),
            (0.3, "0.3"),
            (1.0, "1.0"),
            (100.0, "100.0"),
            (1e16, "1e+16"),
            (9999999999999998.0, "9999999999999998.0"),
            (1e-4, "0.0001"),
            (1e-5, "1e-05"),
            (1234567890123456.0, "1234567890123456.0"),
            (1.5e300, "1.5e+300"),
            (2.5e-300, "2.5e-300"),
            (f64::INFINITY, "inf"),
            (f64::NEG_INFINITY, "-inf"),
            (123.456, "123.456"),
            (0.0001, "0.0001"),
            (1e100, "1e+100"),
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (12345.6789, "12345.6789"),
            (1e15, "1000000000000000.0"),
            (5e-324, "5e-324"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (-1.5, "-1.5"),
            (2.0, "2.0"),
            (-0.0001, "-0.0001"),
            // Round-half-to-even ties that Rust std gets wrong on its own.
            (137839762462415.62, "137839762462415.62"),
            (255615187364188.12, "255615187364188.12"),
        ];
        for (v, want) in cases {
            assert_eq!(&repr_float(*v), want, "repr_float({v:?})");
        }
    }

    #[test]
    fn binary_powers_and_neighbors_match_cpython() {
        let reported = crate::float_bits::pow2(-24).to_bits();
        assert_eq!(
            repr_float(f64::from_bits(reported)),
            "5.960464477539063e-08"
        );

        // CPython 3.12 repr, newline-delimited, ordered by exponent, then
        // predecessor/power/successor, then positive/negative sign.
        let mut digest = crc32fast::Hasher::new();
        for power in -1074..=1023 {
            let bits = if power < -1022 {
                1u64 << (power + 1074)
            } else {
                ((power + 1023) as u64) << 52
            };
            for magnitude in [bits - 1, bits, bits + 1] {
                for sign in [0, 1u64 << 63] {
                    let value = f64::from_bits(magnitude | sign);
                    let text = repr_float(value);
                    let recovered = text.parse::<f64>().expect("finite float");
                    assert_eq!(recovered.to_bits(), value.to_bits(), "{text}");
                    digest.update(text.as_bytes());
                    digest.update(b"\n");
                }
            }
        }
        assert_eq!(digest.finalize(), 0x750d_c96c);
    }

    #[test]
    fn nan_matches_cpython() {
        assert_eq!(repr_float(f64::NAN), "nan");
        // CPython prints "nan" for negative-NaN too.
        assert_eq!(repr_float(-f64::NAN), "nan");
    }

    #[test]
    fn negative_zero_preserved() {
        assert_eq!(repr_float(-0.0), "-0.0");
        assert_eq!(repr_float(0.0), "0.0");
    }

    #[test]
    fn exponent_is_min_two_digits_with_sign() {
        assert_eq!(repr_float(1e-5), "1e-05");
        assert_eq!(repr_float(1e5), "100000.0");
        assert_eq!(repr_float(1e100), "1e+100");
        assert_eq!(repr_float(1e-300), "1e-300");
    }

    #[test]
    fn fixed_scientific_threshold_boundaries() {
        // decpt == 16 -> fixed; decpt == 17 -> scientific.
        assert_eq!(repr_float(1e15), "1000000000000000.0");
        assert_eq!(repr_float(1e16), "1e+16");
        // decpt == -3 -> fixed; decpt == -4 -> scientific.
        assert_eq!(repr_float(1e-4), "0.0001");
        assert_eq!(repr_float(1e-5), "1e-05");
    }
}
