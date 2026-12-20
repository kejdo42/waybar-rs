// udev_deleter.hpp — RAII unref wrappers for libudev objects.

use std::ptr::NonNull;

macro_rules! udev_wrapper {
    ($name:ident, $ty:ty, $unref:path, $unref_name:literal) => {
        pub struct $name(NonNull<$ty>);

        impl $name {
            /// Take ownership of a libudev pointer. Returns `None` for null.
            ///
            /// # Safety
            /// `ptr` must be a valid, owned libudev object.
            pub unsafe fn from_raw(ptr: *mut $ty) -> Option<Self> {
                NonNull::new(ptr).map(Self)
            }

            pub fn as_ptr(&self) -> *mut $ty {
                self.0.as_ptr()
            }
        }

        impl Drop for $name {
            fn drop(&mut self) {
                // SAFETY: `self.0` is a non-null pointer owned by this wrapper;
                // unref releases that single reference.
                unsafe {
                    $unref(self.0.as_ptr());
                }
            }
        }

        // SAFETY: libudev objects are not thread-affine; ownership is moved, not
        // shared.
        unsafe impl Send for $name {}

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.debug_tuple($unref_name).field(&self.0).finish()
            }
        }
    };
}

udev_wrapper!(Udev, libudev_sys::udev, libudev_sys::udev_unref, "Udev");
udev_wrapper!(
    UdevDevice,
    libudev_sys::udev_device,
    libudev_sys::udev_device_unref,
    "UdevDevice"
);
udev_wrapper!(
    UdevEnumerate,
    libudev_sys::udev_enumerate,
    libudev_sys::udev_enumerate_unref,
    "UdevEnumerate"
);
udev_wrapper!(
    UdevMonitor,
    libudev_sys::udev_monitor,
    libudev_sys::udev_monitor_unref,
    "UdevMonitor"
);
