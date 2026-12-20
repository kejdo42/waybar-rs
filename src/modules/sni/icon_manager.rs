// sni/icon_manager.rs — icon theme lookup for SNI items.

/// Resolves an SNI icon name to a theme icon name, falling back to the
/// configured placeholder when the theme has no matching icon.
pub fn icon_name(
    theme: Option<&mut crate::ui::IconTheme>,
    requested: &str,
    fallback: &str,
) -> String {
    let chosen = if requested.is_empty() {
        fallback
    } else {
        requested
    };
    if theme.map(|theme| theme.has_icon(chosen)).unwrap_or(false) || chosen == fallback {
        chosen.to_string()
    } else {
        fallback.to_string()
    }
}

pub fn default_theme() -> crate::ui::IconTheme {
    crate::ui::IconTheme::new()
}
