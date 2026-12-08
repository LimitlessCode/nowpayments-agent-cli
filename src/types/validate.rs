//! Tiny pre-flight guards so obviously bad calls fail before a round trip.

pub(crate) fn check_code(field: &str, value: &str) -> Result<(), String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("{field} is empty"));
    }
    // Tickers look like btc, usdttrc20, usdc. Keep it loose but URL-safe.
    let ok = value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !ok {
        return Err(format!(
            "{field} {value:?} is not a currency ticker (expected something like \"btc\" or \"usdttrc20\")"
        ));
    }
    Ok(())
}

pub(crate) fn check_amount(field: &str, value: f64) -> Result<(), String> {
    if !value.is_finite() {
        return Err(format!("{field} must be a finite number"));
    }
    if value <= 0.0 {
        return Err(format!("{field} must be greater than zero"));
    }
    Ok(())
}

pub(crate) fn check_http_url(field: &str, value: &str) -> Result<(), String> {
    let value = value.trim();
    if !(value.starts_with("http://") || value.starts_with("https://")) {
        return Err(format!("{field} must start with http:// or https://"));
    }
    Ok(())
}

/// Turn a list of field problems into one readable sentence.
pub(crate) fn problems(issues: Vec<String>) -> String {
    issues.join("; ")
}
