//! Number formatting that reproduces Python's `str(float)` and `'%.nf'`,
//! so that values shown to the user are identical to the Python app.

/// Python `repr(float)` / `str(float)` (Python 3).
pub fn py_float_str(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if x == 0.0 {
        return if x.is_sign_negative() {
            "-0.0".into()
        } else {
            "0.0".into()
        };
    }
    // Shortest round-trip digits, scientific form: "d.ddde[-]x"
    // Shortest digits from Rust, then re-rounded in exact mode (half-even), which is
    // how Python breaks ties between equally short round-tripping candidates.
    let shortest = format!("{:e}", x);
    let ndigits = shortest
        .split('e')
        .next()
        .unwrap()
        .chars()
        .filter(|c| c.is_ascii_digit())
        .count();
    let exact = format!("{:.*e}", ndigits.saturating_sub(1), x);
    let sci = if exact.parse::<f64>().ok() == Some(x) {
        exact
    } else {
        shortest
    };
    let (mant, exp) = sci.split_once('e').expect("scientific format");
    let exp: i32 = exp.parse().expect("exponent");
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let sign = if neg { "-" } else { "" };

    if (-4..16).contains(&exp) {
        // fixed notation
        let point = exp + 1; // position of decimal point in digits
        let s = if point <= 0 {
            format!("0.{}{}", "0".repeat((-point) as usize), digits)
        } else if point as usize >= digits.len() {
            format!("{}{}.0", digits, "0".repeat(point as usize - digits.len()))
        } else {
            let (a, b) = digits.split_at(point as usize);
            format!("{}.{}", a, b)
        };
        format!("{sign}{s}")
    } else {
        let m = if digits.len() == 1 {
            digits.clone()
        } else {
            format!("{}.{}", &digits[..1], &digits[1..])
        };
        let esign = if exp < 0 { '-' } else { '+' };
        format!("{sign}{m}e{esign}{:02}", exp.abs())
    }
}

/// Python `'%.{prec}f' % x`.
pub fn py_fixed(x: f64, prec: usize) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf".into() } else { "-inf".into() };
    }
    format!("{:.*}", prec, x)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[allow(clippy::excessive_precision)]
    fn repr_matches_python() {
        assert_eq!(py_float_str(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(py_float_str(1.5), "1.5");
        assert_eq!(py_float_str(-0.0001), "-0.0001");
        assert_eq!(py_float_str(0.00001), "1e-05");
        assert_eq!(py_float_str(1e16), "1e+16");
        assert_eq!(py_float_str(1.25e17), "1.25e+17");
        assert_eq!(py_float_str(123456789012345.6), "123456789012345.6");
        assert_eq!(py_float_str(100.0), "100.0");
        assert_eq!(py_float_str(807053121405.78125), "807053121405.7812");
    }
}
