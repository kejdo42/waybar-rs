// hex_checker.hpp — result of transforming 8-bit hex CSS colours.

/// CSS text plus whether any `#RRGGBBAA` code was replaced.
#[derive(Debug, Clone)]
pub struct TransformResult {
    pub css: String,
    pub was_transformed: bool,
}
