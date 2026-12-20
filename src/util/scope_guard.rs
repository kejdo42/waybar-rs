// scope_guard.hpp — run a closure on drop.

pub struct ScopeGuard<F: FnMut()> {
    f: Option<F>,
}

impl<F: FnMut()> ScopeGuard<F> {
    pub fn new(f: F) -> Self {
        Self { f: Some(f) }
    }

    /// Disarm the guard without running it.
    pub fn dismiss(mut self) {
        self.f = None;
    }
}

impl<F: FnMut()> Drop for ScopeGuard<F> {
    fn drop(&mut self) {
        if let Some(f) = self.f.as_mut() {
            f();
        }
    }
}
