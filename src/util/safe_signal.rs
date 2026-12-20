// SafeSignal.hpp — thread-safe signal: events from worker threads are queued
// and delivered on the main thread; events from the main thread run inline.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;

use crate::util::coalescing_dispatcher::CoalescingDispatcher;

type Slot<T> = Arc<dyn Fn(T) + Send + Sync>;

pub struct SafeSignal<T: Clone + Send + 'static> {
    slots: Arc<Mutex<Vec<Slot<T>>>>,
    queue: Arc<Mutex<VecDeque<T>>>,
    max_queued: Arc<AtomicUsize>,
    main_thread: ThreadId,
    dp: CoalescingDispatcher,
}

impl<T: Clone + Send + 'static> Clone for SafeSignal<T> {
    fn clone(&self) -> Self {
        Self {
            slots: Arc::clone(&self.slots),
            queue: Arc::clone(&self.queue),
            max_queued: Arc::clone(&self.max_queued),
            main_thread: self.main_thread,
            dp: self.dp.clone(),
        }
    }
}

impl<T: Clone + Send + 'static> SafeSignal<T> {
    pub fn new() -> Self {
        let slots: Arc<Mutex<Vec<Slot<T>>>> = Arc::new(Mutex::new(Vec::new()));
        let queue: Arc<Mutex<VecDeque<T>>> = Arc::new(Mutex::new(VecDeque::new()));
        let dp = CoalescingDispatcher::new(false);

        {
            let slots = Arc::clone(&slots);
            let queue = Arc::clone(&queue);
            dp.connect(move || {
                let slots = slots.lock().unwrap().clone();
                loop {
                    let value = {
                        let mut q = queue.lock().unwrap();
                        match q.pop_front() {
                            Some(v) => v,
                            None => break,
                        }
                    };
                    for slot in &slots {
                        slot(value.clone());
                    }
                }
            });
        }

        Self {
            slots,
            queue,
            max_queued: Arc::new(AtomicUsize::new(4096)),
            main_thread: std::thread::current().id(),
            dp,
        }
    }

    pub fn set_max_queued_events(&self, max: usize) {
        self.max_queued.store(max, Ordering::SeqCst);
        self.trim_queue();
    }

    fn trim_queue(&self) {
        let max = self.max_queued.load(Ordering::SeqCst);
        if max == 0 {
            return;
        }
        let mut q = self.queue.lock().unwrap();
        while q.len() > max {
            q.pop_front();
        }
    }

    pub fn emit(&self, value: T) {
        if std::thread::current().id() == self.main_thread {
            let slots = self.slots.lock().unwrap().clone();
            for slot in slots {
                slot(value.clone());
            }
        } else {
            {
                let max = self.max_queued.load(Ordering::SeqCst);
                let mut q = self.queue.lock().unwrap();
                if max != 0 && q.len() >= max {
                    q.pop_front();
                }
                q.push_back(value);
            }
            self.dp.emit();
        }
    }

    pub fn connect<F>(&self, slot: F)
    where
        F: Fn(T) + Send + Sync + 'static,
    {
        self.slots.lock().unwrap().push(Arc::new(slot));
    }
}

impl<T: Clone + Send + 'static> Default for SafeSignal<T> {
    fn default() -> Self {
        Self::new()
    }
}
