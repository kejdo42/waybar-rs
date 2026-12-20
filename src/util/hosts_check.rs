// hosts_check.cpp — restrict a module to a set of hostnames.

use serde_json::Value;

/// Returns false when `config["hosts"]` is an array and the current hostname is
/// not in it.
pub fn valid_host(config: &Value) -> bool {
    if let Some(hosts) = config.get("hosts").and_then(Value::as_array) {
        let hostname = hostname();
        if !hosts
            .iter()
            .any(|h| h.as_str().map(|s| s == hostname).unwrap_or(false))
        {
            return false;
        }
    }
    true
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is a valid writable buffer of the given length.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}
