// Module registry — lets `CoalescingDispatcher` slots (which require
// `Send + Sync`) reach main-thread-only GTK modules by id.
//
// Upstream C++ captures a `shared_ptr` directly. Rust cannot send `Rc` across
// threads, so the slot captures only a `usize` key and resolves it on the
// main thread through this thread-local registry. No unsafe code is needed:
// every lookup and `update()` happens on the thread that iterated the glib
// main context (the GTK main thread).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use crate::a_module::IModule;

type ModuleRef = Rc<RefCell<Box<dyn IModule>>>;

thread_local! {
    static MODULES: RefCell<HashMap<usize, ModuleRef>> = RefCell::new(HashMap::new());
    static NEXT_ID: Cell<usize> = const { Cell::new(0) };
}

/// Registers a module and returns its stable key.
pub fn insert(module: ModuleRef) -> usize {
    let id = NEXT_ID.with(|next| {
        let id = next.get();
        next.set(id.wrapping_add(1));
        id
    });
    MODULES.with(|modules| {
        modules.borrow_mut().insert(id, module);
    });
    id
}

/// Runs `IModule::update` for a registered module on the main thread.
pub fn update(id: usize) {
    let module = MODULES.with(|modules| modules.borrow().get(&id).cloned());
    let Some(module) = module else {
        return;
    };
    let doc = {
        let Ok(module_ref) = module.try_borrow() else {
            return;
        };
        module_ref.base().event_box.doc()
    };
    match module.try_borrow_mut() {
        Ok(mut module_ref) => {
            crate::ui::with_current(doc, || module_ref.update());
        }
        Err(_) => log::warn!("module update reentered; skipping this tick"),
    };
}

/// Removes a module from the registry.
pub fn remove(id: usize) {
    MODULES.with(|modules| {
        modules.borrow_mut().remove(&id);
    });
}
