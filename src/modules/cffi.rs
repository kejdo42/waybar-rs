// cffi.rs — CFFI module host. On X11 builds the ABI is exposed but no
// Wayland-only foreign module is loaded.
//
// Upstream CFFI libraries hand Waybar a GTK3 `GtkWidget*`; this port uses its
// own renderer, so a binary-compatible adapter cannot exist. The module is
// still parsed and reported as disabled instead of failing the whole bar.

pub type CffiInit = unsafe extern "C" fn() -> *mut std::ffi::c_void;

pub struct Cffi {
    pub name: String,
    pub module_path: String,
    handle: *mut std::ffi::c_void,
}

impl Cffi {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            module_path: String::new(),
            handle: std::ptr::null_mut(),
        }
    }

    /// Parse `cffi/<name>` configuration. `module_path` is read so configs
    /// fail only at the point where the (GTK3-only) library would be needed.
    pub fn from_config(name: &str, config: &serde_json::Value) -> Self {
        Self {
            name: name.to_string(),
            module_path: config
                .get("module_path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            handle: std::ptr::null_mut(),
        }
    }

    pub fn is_loaded(&self) -> bool {
        !self.handle.is_null()
    }
}
