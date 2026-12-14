/// Python floor quotient and divisor-signed remainder for bounded integer operands.
/// None preserves explicit zero/representation-overflow admission boundaries.
pub const fn python_integer_divmod(a: i128, b: i128) -> Option<(i128, i128)> {
    let Some(mut q) = a.checked_div(b) else {
        return None;
    };
    let Some(mut r) = a.checked_rem(b) else {
        return None;
    };
    if r != 0 && (r < 0) != (b < 0) {
        q -= 1;
        r += b;
    }
    Some((q, r))
}

/// CPython-compatible fmod-derived floor quotient and divisor-signed remainder.
/// The zero divisor remains a typed caller-owned exception boundary.
pub fn python_float_divmod(a: f64, b: f64) -> Option<(f64, f64)> {
    if b == 0.0 {
        return None;
    }
    let mut remainder = a % b;
    let mut quotient = (a - remainder) / b;
    if remainder != 0.0 {
        if (remainder < 0.0) != (b < 0.0) {
            remainder += b;
            quotient -= 1.0;
        }
    } else {
        remainder = 0.0f64.copysign(b);
    }
    let floor = if quotient != 0.0 {
        let q = quotient.floor();
        if quotient - q > 0.5 { q + 1.0 } else { q }
    } else {
        0.0f64.copysign(a / b)
    };
    Some((floor, remainder))
}
