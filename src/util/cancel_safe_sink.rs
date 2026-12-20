// cancel_safe_sink.hpp — upstream wraps spdlog sinks so pthread cancellation
// cannot fire inside a log write. Rust workers are stopped cooperatively, so
// there is nothing to wrap; the hook is kept for structural parity.

pub fn make_logger_cancel_safe() {
    // no-op: no pthread_cancel in the Rust port
}
