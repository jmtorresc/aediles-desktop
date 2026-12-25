//! Índices fraccionarios en base 62, compatibles con rocicorp/fractional-indexing y con las
//! implementaciones de la API (`Api/app/Support/FractionalIndex.php`) y de la web
//! (`Web/src/sync/fractionalIndex.ts`). Vectores de prueba en `docs/sincronizacion.md#posiciones`.

use std::cmp::Ordering;

const DIGITS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const ZERO: u8 = b'0';
const LAST: u8 = b'z';

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid fractional index: {0}")]
pub struct InvalidKey(String);

fn smallest_integer() -> String {
    format!("A{}", "0".repeat(26))
}

fn digit_index(c: u8) -> Option<usize> {
    DIGITS.iter().position(|&d| d == c)
}

fn integer_length(head: u8) -> Result<usize, InvalidKey> {
    match head {
        b'a'..=b'z' => Ok(usize::from(head - b'a') + 2),
        b'A'..=b'Z' => Ok(usize::from(b'Z' - head) + 2),
        _ => Err(InvalidKey(format!("head {}", head as char))),
    }
}

fn integer_part(key: &str) -> Result<&str, InvalidKey> {
    let head = *key.as_bytes().first().ok_or_else(|| InvalidKey(key.to_owned()))?;
    let length = integer_length(head)?;
    if length > key.len() {
        return Err(InvalidKey(key.to_owned()));
    }
    Ok(&key[..length])
}

fn validate(key: &str) -> Result<(), InvalidKey> {
    if key == smallest_integer() || key.bytes().any(|c| digit_index(c).is_none()) {
        return Err(InvalidKey(key.to_owned()));
    }
    let integer = integer_part(key)?;
    if key[integer.len()..].ends_with('0') {
        return Err(InvalidKey(key.to_owned()));
    }
    Ok(())
}

fn midpoint(a: &str, b: Option<&str>) -> Result<String, InvalidKey> {
    if let Some(b) = b
        && a >= b
    {
        return Err(InvalidKey(format!("{a} >= {b}")));
    }
    if a.ends_with('0') || b.is_some_and(|b| b.ends_with('0')) {
        return Err(InvalidKey("trailing zero".to_owned()));
    }
    let (ab, bb) = (a.as_bytes(), b.map(str::as_bytes));
    if let Some(bb) = bb {
        let mut n = 0;
        while n < bb.len() && ab.get(n).copied().unwrap_or(ZERO) == bb[n] {
            n += 1;
        }
        if n > 0 {
            let b = b.unwrap_or_default();
            let rest_a = if n < a.len() { &a[n..] } else { "" };
            return Ok(format!("{}{}", &b[..n], midpoint(rest_a, Some(&b[n..]))?));
        }
    }
    let digit_a = ab.first().and_then(|&c| digit_index(c)).unwrap_or(0);
    let digit_b = match bb {
        Some(bb) if !bb.is_empty() => digit_index(bb[0]).unwrap_or(DIGITS.len()),
        _ => DIGITS.len(),
    };
    if digit_b - digit_a > 1 {
        // Math.round(0.5 * (a + b)) de la implementación de referencia
        let mid = (digit_a + digit_b).div_ceil(2);
        return Ok((DIGITS[mid] as char).to_string());
    }
    if let Some(bb) = bb
        && bb.len() > 1
    {
        return Ok((bb[0] as char).to_string());
    }
    let rest = if a.len() > 1 { &a[1..] } else { "" };
    Ok(format!("{}{}", DIGITS[digit_a] as char, midpoint(rest, None)?))
}

fn increment(x: &str) -> Option<String> {
    let bytes = x.as_bytes();
    let head = bytes[0];
    let mut digits = bytes[1..].to_vec();
    let mut carry = true;
    for d in digits.iter_mut().rev() {
        if !carry {
            break;
        }
        let next = digit_index(*d).unwrap_or(0) + 1;
        if next == DIGITS.len() {
            *d = ZERO;
        } else {
            *d = DIGITS[next];
            carry = false;
        }
    }
    if !carry {
        return Some(format!("{}{}", head as char, String::from_utf8_lossy(&digits)));
    }
    match head {
        b'Z' => Some("a0".to_owned()),
        b'z' => None,
        _ => {
            let h = head + 1;
            if h > b'a' {
                digits.push(ZERO);
            } else {
                digits.pop();
            }
            Some(format!("{}{}", h as char, String::from_utf8_lossy(&digits)))
        }
    }
}

fn decrement(x: &str) -> Option<String> {
    let bytes = x.as_bytes();
    let head = bytes[0];
    let mut digits = bytes[1..].to_vec();
    let mut borrow = true;
    for d in digits.iter_mut().rev() {
        if !borrow {
            break;
        }
        match digit_index(*d).unwrap_or(0).checked_sub(1) {
            None => *d = LAST,
            Some(prev) => {
                *d = DIGITS[prev];
                borrow = false;
            }
        }
    }
    if !borrow {
        return Some(format!("{}{}", head as char, String::from_utf8_lossy(&digits)));
    }
    match head {
        b'a' => Some("Zz".to_owned()),
        b'A' => None,
        _ => {
            let h = head - 1;
            if h < b'Z' {
                digits.push(LAST);
            } else {
                digits.pop();
            }
            Some(format!("{}{}", h as char, String::from_utf8_lossy(&digits)))
        }
    }
}

/// Clave estrictamente entre `a` y `b` (`None` = extremo abierto).
pub fn key_between(a: Option<&str>, b: Option<&str>) -> Result<String, InvalidKey> {
    if let Some(a) = a {
        validate(a)?;
    }
    if let Some(b) = b {
        validate(b)?;
    }
    match (a, b) {
        (Some(a), Some(b)) if a >= b => Err(InvalidKey(format!("{a} >= {b}"))),
        (None, None) => Ok("a0".to_owned()),
        (None, Some(b)) => {
            let ib = integer_part(b)?;
            let fb = &b[ib.len()..];
            if ib == smallest_integer() {
                return Ok(format!("{ib}{}", midpoint("", Some(fb))?));
            }
            if ib < b {
                return Ok(ib.to_owned());
            }
            decrement(ib).ok_or_else(|| InvalidKey("cannot decrement".to_owned()))
        }
        (Some(a), None) => {
            let ia = integer_part(a)?;
            match increment(ia) {
                Some(i) => Ok(i),
                None => Ok(format!("{ia}{}", midpoint(&a[ia.len()..], None)?)),
            }
        }
        (Some(a), Some(b)) => {
            let ia = integer_part(a)?;
            let ib = integer_part(b)?;
            if ia == ib {
                return Ok(format!("{ia}{}", midpoint(&a[ia.len()..], Some(&b[ib.len()..]))?));
            }
            let i = increment(ia).ok_or_else(|| InvalidKey("cannot increment".to_owned()))?;
            if i.as_str() < b { Ok(i) } else { Ok(format!("{ia}{}", midpoint(&a[ia.len()..], None)?)) }
        }
    }
}

/// Posición entre dos vecinos; si chocan (inserciones simultáneas), justo después del anterior.
pub fn position_between(prev: Option<&str>, next: Option<&str>) -> String {
    key_between(prev, next).or_else(|_| key_between(prev, None)).unwrap_or_else(|_| "a0".to_owned())
}

/// Orden de las entidades posicionadas: como la base de datos (byte a byte) y por id al empatar.
pub fn compare_positioned(a: (&str, &str), b: (&str, &str)) -> Ordering {
    a.0.as_bytes().cmp(b.0.as_bytes()).then_with(|| a.1.cmp(b.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_shared_vectors() {
        let cases: &[(Option<&str>, Option<&str>, &str)] = &[
            (None, None, "a0"),
            (None, Some("a0"), "Zz"),
            (None, Some("Zz"), "Zy"),
            (Some("a0"), None, "a1"),
            (Some("a1"), None, "a2"),
            (Some("a0"), Some("a1"), "a0V"),
            (Some("a1"), Some("a2"), "a1V"),
            (Some("a0V"), Some("a1"), "a0l"),
            (Some("Zz"), Some("a0"), "ZzV"),
            (Some("Zz"), Some("a1"), "a0"),
            (None, Some("Y00"), "Xzzz"),
            (Some("bzz"), None, "c000"),
            (Some("a0"), Some("a0V"), "a0G"),
            (Some("a0"), Some("a0G"), "a08"),
            (Some("b125"), Some("b129"), "b127"),
            (Some("a0"), Some("a1V"), "a1"),
            (Some("Zz"), Some("a01"), "a0"),
            (None, Some("a0V"), "a0"),
            (None, Some("b999"), "b99"),
        ];
        for (a, b, expected) in cases {
            assert_eq!(key_between(*a, *b).as_deref(), Ok(*expected), "key_between({a:?}, {b:?})");
        }
    }

    #[test]
    fn rejects_invalid_keys() {
        assert!(key_between(Some("a00"), None).is_err());
        assert!(key_between(Some("a1"), Some("a0")).is_err());
        assert!(key_between(Some("@"), None).is_err());
        assert!(key_between(Some("b1"), None).is_err());
    }

    #[test]
    fn keeps_order_after_many_insertions() {
        let mut keys = vec![key_between(None, None).unwrap()];
        for _ in 0..50 {
            let first = keys[0].clone();
            keys.insert(0, key_between(None, Some(&first)).unwrap());
            let last = keys.last().unwrap().clone();
            keys.push(key_between(Some(&last), None).unwrap());
            // Siempre entre las dos mismas vecinas: las claves se alargan sin perder el orden
            let middle = keys.len() / 2;
            let (a, b) = (keys[middle - 1].clone(), keys[middle].clone());
            keys.insert(middle, key_between(Some(&a), Some(&b)).unwrap_or_else(|e| panic!("{a} {b}: {e}")));
        }
        assert_eq!(keys.len(), 151);
        let mut sorted = keys.clone();
        sorted.sort();
        assert_eq!(keys, sorted);
    }

    #[test]
    fn falls_back_after_collisions() {
        assert_eq!(position_between(Some("a1"), Some("a1")), "a2");
        assert_eq!(position_between(None, None), "a0");
    }
}
