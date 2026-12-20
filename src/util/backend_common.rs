// backend_common.hpp — shared bits for change-type and no-op callbacks.

/// No-op callback for constructors that take a completion handler.
pub fn noop() {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangeType {
    Increase,
    Decrease,
}
