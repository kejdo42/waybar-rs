// Main-thread GTK window registry. Allows `Send + Sync` dispatcher slots to
// queue a redraw without capturing a non-Send `crate::ui::Window`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

thread_local! {
    static WINDOWS: RefCell<HashMap<usize, crate::ui::Window>> = RefCell::new(HashMap::new());
    static NEXT_ID: Cell<usize> = const { Cell::new(0) };
}

/// Registers a window and returns its key.
pub fn insert(window: crate::ui::Window) -> usize {
    let id = NEXT_ID.with(|next| {
        let id = next.get();
        next.set(id.wrapping_add(1));
        id
    });
    WINDOWS.with(|windows| {
        windows.borrow_mut().insert(id, window);
    });
    id
}

/// Invalidates a registered window from the main loop.
pub fn queue_draw(id: usize) {
    WINDOWS.with(|windows| {
        if let Some(window) = windows.borrow().get(&id) {
            window.queue_draw();
        }
    });
}

pub fn remove(id: usize) {
    WINDOWS.with(|windows| {
        windows.borrow_mut().remove(&id);
    });
}
