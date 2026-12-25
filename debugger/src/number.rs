//! Arithmetic as C# does it.

use anyhow::{Result, bail};

use crate::units::prim::*;

pub fn is_number(kind: u8) -> bool {
    matches!(kind, CHAR..=R8 | INTPTR | UINTPTR)
}

pub fn is_float(kind: u8) -> bool {
    matches!(kind, R4 | R8)
}

fn is_unsigned(kind: u8) -> bool {
    matches!(kind, BOOL | CHAR | U1 | U2 | U4 | U8 | UINTPTR)
}

fn as_integer(kind: u8, bits: u64) -> i128 {
    if is_unsigned(kind) { bits as i128 } else { bits as i64 as i128 }
}

fn as_float(kind: u8, bits: u64) -> f64 {
    match kind {
        R4 => f32::from_bits(bits as u32) as f64,
        R8 => f64::from_bits(bits),
        _ => as_integer(kind, bits) as f64,
    }
}

fn from_integer(kind: u8, value: i128) -> u64 {
    match kind {
        I1 => value as i8 as i64 as u64,
        U1 => value as u8 as u64,
        I2 => value as i16 as i64 as u64,
        CHAR | U2 => value as u16 as u64,
        I4 => value as i32 as i64 as u64,
        U4 => value as u32 as u64,
        R4 => (value as f32).to_bits() as u64,
        R8 => (value as f64).to_bits(),
        _ => value as u64,
    }
}

/// A number as another kind of number.
pub fn cast(from: u8, bits: u64, to: u8) -> u64 {
    match (is_float(from), to) {
        _ if from == to => bits,
        (_, R4) if from == R8 => (f64::from_bits(bits) as f32).to_bits() as u64,
        (true, R8) => as_float(from, bits).to_bits(),
        (true, _) => from_integer(to, as_float(from, bits) as i128),
        (false, _) => from_integer(to, as_integer(from, bits)),
    }
}

/// Whether a constant can be used as a smaller kind of integer.
pub fn fits(from: u8, bits: u64, to: u8) -> bool {
    let whole = !is_float(from) && !is_float(to) && to != CHAR;
    whole && as_integer(to, cast(from, bits, to)) == as_integer(from, bits)
}

/// Whether a number can be another kind of number without being cut off.
pub fn holds(from: u8, bits: u64, to: u8) -> bool {
    match (is_float(from), is_float(to)) {
        (_, true) => true,
        (true, _) => {
            let whole = as_float(from, bits).trunc();
            whole.is_finite() && as_integer(to, from_integer(to, whole as i128)) as f64 == whole
        }
        _ => as_integer(to, cast(from, bits, to)) == as_integer(from, bits),
    }
}

/// Whether the result of a calculation is too big for its kind of number.
pub fn overflows(op: &str, kind: u8, a: u64, b: u64) -> bool {
    if is_float(kind) {
        return false;
    }
    let (a, b) = (as_integer(kind, a), as_integer(kind, b));
    let value = match op {
        "+" => Some(a + b),
        "-" => Some(a - b),
        "*" => a.checked_mul(b),
        _ => return false,
    };
    value.is_none_or(|value| as_integer(kind, from_integer(kind, value)) != value)
}

/// How far one kind of number is from another it turns into by itself.
pub fn widening(from: u8, to: u8) -> Option<u32> {
    let order: &[u8] = match from {
        I1 => &[I2, I4, INTPTR, I8, R4, R8],
        U1 => &[I2, U2, I4, U4, INTPTR, UINTPTR, I8, U8, R4, R8],
        I2 => &[I4, INTPTR, I8, R4, R8],
        U2 => &[I4, U4, INTPTR, UINTPTR, I8, U8, R4, R8],
        CHAR => &[U2, I4, U4, INTPTR, UINTPTR, I8, U8, R4, R8],
        I4 => &[INTPTR, I8, R4, R8],
        U4 => &[UINTPTR, I8, U8, R4, R8],
        INTPTR => &[I8, R4, R8],
        UINTPTR => &[U8, R4, R8],
        I8 | U8 => &[R4, R8],
        R4 => &[R8],
        _ => &[],
    };
    order.iter().position(|kind| *kind == to).map(|at| at as u32 + 1)
}

/// The kind in which two numbers meet.
pub fn meet(a: u8, b: u8) -> u8 {
    let has = |kind| a == kind || b == kind;
    let signed = |kind| matches!(kind, I1 | I2 | I4 | INTPTR | I8);
    match () {
        _ if has(R8) => R8,
        _ if has(R4) => R4,
        _ if has(U8) => U8,
        _ if has(I8) => I8,
        _ if has(UINTPTR) => UINTPTR,
        _ if has(INTPTR) => INTPTR,
        _ if has(U4) => {
            if signed(a) || signed(b) {
                I8
            } else {
                U4
            }
        }
        _ => I4,
    }
}

/// The value of an operator between two numbers of one kind, and its kind.
pub fn binary(op: &str, kind: u8, a: u64, b: u64) -> Result<(u8, u64)> {
    use std::cmp::Ordering::*;
    let order = match is_float(kind) {
        true => as_float(kind, a).partial_cmp(&as_float(kind, b)),
        false => Some(as_integer(kind, a).cmp(&as_integer(kind, b))),
    };
    let truth = match op {
        "==" => Some(order == Some(Equal)),
        "!=" => Some(order != Some(Equal)),
        "<" => Some(order == Some(Less)),
        "<=" => Some(matches!(order, Some(Less | Equal))),
        ">" => Some(order == Some(Greater)),
        ">=" => Some(matches!(order, Some(Greater | Equal))),
        _ => None,
    };
    if let Some(truth) = truth {
        return Ok((BOOL, truth as u64));
    }
    if is_float(kind) {
        let (a, b) = (as_float(kind, a), as_float(kind, b));
        let value = match op {
            "+" => a + b,
            "-" => a - b,
            "*" => a * b,
            "/" => a / b,
            "%" => a % b,
            _ => bail!("`{op}` needs whole numbers"),
        };
        return Ok((kind, if kind == R4 { (value as f32).to_bits() as u64 } else { value.to_bits() }));
    }
    let (a, b) = (as_integer(kind, a), as_integer(kind, b));
    if b == 0 && matches!(op, "/" | "%") {
        bail!("System.DivideByZeroException: Attempted to divide by zero.");
    }
    let value = match op {
        "+" => a + b,
        "-" => a - b,
        "*" => a.wrapping_mul(b),
        "/" => a / b,
        "%" => a % b,
        "&" => a & b,
        "|" => a | b,
        "^" => a ^ b,
        _ => bail!("`{op}` does not work with numbers"),
    };
    Ok((kind, from_integer(kind, value)))
}

/// Shifts keep the kind of what is shifted.
pub fn shift(op: &str, kind: u8, value: u64, by: u64) -> u64 {
    let wide = !matches!(kind, I4 | U4);
    let by = by as u32 & if wide { 63 } else { 31 };
    let whole = as_integer(kind, value);
    from_integer(
        kind,
        match op {
            "<<" => whole << by,
            ">>>" if wide => (value >> by) as i128,
            ">>>" => (value as u32 >> by) as i128,
            _ => whole >> by,
        },
    )
}

/// A whole or real literal: its kind and value. `m` is not for here.
pub fn literal(text: &str) -> Result<(u8, u64)> {
    let text = text.replace('_', "").to_ascii_lowercase();
    let (digits, radix) = match text.as_str() {
        t if t.starts_with("0x") => (&t[2..], 16),
        t if t.starts_with("0b") => (&t[2..], 2),
        t => (t, 10),
    };
    if radix == 10 {
        if let Some(digits) = digits.strip_suffix('f') {
            return Ok((R4, digits.parse::<f32>()?.to_bits() as u64));
        }
        let real = digits.strip_suffix('d');
        if real.is_some() || digits.contains(['.', 'e']) {
            return Ok((R8, real.unwrap_or(digits).parse::<f64>()?.to_bits()));
        }
    }
    let number = digits.trim_end_matches(['u', 'l']);
    let (long, unsigned) = (digits[number.len()..].contains('l'), digits[number.len()..].contains('u'));
    let value = u64::from_str_radix(number, radix)?;
    let kind = match () {
        _ if !long && !unsigned && value <= i32::MAX as u64 => I4,
        _ if !long && value <= u32::MAX as u64 => U4,
        _ if !unsigned && value <= i64::MAX as u64 => I8,
        _ => U8,
    };
    Ok((kind, value))
}

#[cfg(test)]
mod tests {
    #[test]
    fn numbers_that_get_too_big_are_noticed() {
        let max = i32::MAX as u64;
        assert!(super::overflows("+", super::I4, max, 1) && !super::overflows("+", super::I8, max, 1));
        assert!(super::overflows("-", super::U4, 0, 1) && super::overflows("*", super::U8, u64::MAX, u64::MAX));
        assert!(super::holds(super::I4, 200, super::U1) && !super::holds(super::I4, 300, super::U1));
        assert!(super::holds(super::R8, 2.9f64.to_bits(), super::U1) && !super::holds(super::R8, 1e10f64.to_bits(), super::I4));
    }

    use super::*;

    #[test]
    fn numbers_behave_like_in_csharp() {
        assert_eq!(literal("1_000").unwrap(), (I4, 1000));
        assert_eq!(literal("0xFFFFFFFF").unwrap(), (U4, 0xFFFF_FFFF));
        assert_eq!(literal("3000000000").unwrap(), (U4, 3_000_000_000));
        assert_eq!(literal("0x1F").unwrap(), (I4, 31));
        assert_eq!(literal("1.5f").unwrap(), (R4, 1.5f32.to_bits() as u64));
        assert_eq!(binary("+", I4, i32::MAX as u64, 1).unwrap(), (I4, i32::MIN as i64 as u64));
        assert_eq!(binary("/", I4, -7i64 as u64, 2).unwrap(), (I4, -3i64 as u64));
        assert!(binary("/", I4, 1, 0).is_err());
        assert_eq!(binary("<", U8, u64::MAX, 1).unwrap(), (BOOL, 0));
        assert_eq!(meet(I4, U4), I8);
        assert_eq!(shift(">>>", I4, -1i64 as u64, 28), 15);
        assert_eq!(cast(R8, (-1.9f64).to_bits(), I4), -1i64 as u64);
        assert!(fits(I4, 200, U1) && !fits(I4, 300, U1) && !fits(I4, -1i64 as u64, U1));
    }
}
