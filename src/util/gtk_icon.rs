// gtk_icon.hpp — access to the default icon theme.
//
// The engine resolves icon names directly from the XDG icon directories, so
// the wrapper keeps the upstream mutex for callers that query from multiple
// threads and owns one lazily-created theme instance.

use std::cell::RefCell;
use std::sync::Mutex;

static DEFAULT_THEME_MUTEX: Mutex<()> = Mutex::new(());

thread_local! {
    static DEFAULT_THEME: RefCell<crate::ui::IconTheme> =
        RefCell::new(crate::ui::IconTheme::new());
}

pub struct DefaultGtkIconThemeWrapper;

impl DefaultGtkIconThemeWrapper {
    pub fn has_icon(value: &str) -> bool {
        let _lock = DEFAULT_THEME_MUTEX
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        DEFAULT_THEME.with(|theme| theme.borrow_mut().has_icon(value))
    }

    /// Looks `name` up in the default theme and wraps its file as an engine
    /// texture. GTK4's lookup substitutes `image-missing`, so a missing name
    /// is reported as `None` to preserve the upstream null-on-failure contract.
    pub fn load_icon(name: &str, _size: i32) -> Option<crate::ui::gdk::Texture> {
        let _lock = DEFAULT_THEME_MUTEX
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let path = DEFAULT_THEME.with(|theme| theme.borrow_mut().resolve(name))?;
        crate::ui::gdk::Texture::from_filename(&path).ok()
    }
}
