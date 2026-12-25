//! Versiones de la aplicación y del servidor (docs/personalizacion.md#versiones-de-las-aplicaciones).

/// Partes numéricas de una versión `X.Y.Z` (lo que sigue a un guion o un `+` se ignora; las
/// partes que faltan valen 0). `None` si no es una versión.
fn parts(version: &str) -> Option<[u64; 3]> {
    let core = version.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut parts = [0u64; 3];
    let mut count = 0;
    for (i, part) in core.split('.').enumerate() {
        if i >= 3 {
            return None;
        }
        parts[i] = part.parse().ok()?;
        count += 1;
    }
    (count > 0).then_some(parts)
}

/// Si `version` es anterior a `minimum`. Si alguna no se entiende, no se da por antigua: un
/// valor raro del servidor no debe bloquear a nadie.
pub fn is_older(version: &str, minimum: &str) -> bool {
    match (parts(version), parts(minimum)) {
        (Some(version), Some(minimum)) => version < minimum,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::is_older;

    #[test]
    fn compares_versions_by_their_numbers() {
        assert!(is_older("0.2.0", "0.3.0"));
        assert!(is_older("0.9.9", "0.10.0"));
        assert!(is_older("1.2", "1.2.1"));
        assert!(!is_older("0.3.0", "0.3.0"));
        assert!(!is_older("0.10.0", "0.9.0"));
        assert!(!is_older("1.0.0-beta", "1.0.0"));
        assert!(!is_older("v2.0.0", "1.9.9"));
    }

    #[test]
    fn does_not_block_on_unknown_versions() {
        assert!(!is_older("0.1.0", "nueva"));
        assert!(!is_older("desarrollo", "0.3.0"));
        assert!(!is_older("0.1.0", ""));
        assert!(!is_older("1.2.3.4", "9.0.0"));
    }
}
