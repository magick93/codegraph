//! Rust literals written into generated source.

/// `text` escaped for the inside of a Rust string literal.
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out
}

/// `text` as a Rust string literal.
pub(crate) fn string(text: &str) -> String {
    format!("\"{}\"", escape(text))
}

/// `value` as a float literal that keeps its decimal point (`3.0`, not `3`).
/// SQL reads the same spelling.
pub(crate) fn float(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value}.0")
    } else {
        format!("{value}")
    }
}
