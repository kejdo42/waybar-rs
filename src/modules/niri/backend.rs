// niri/backend — JSON-line IPC over NIRI_SOCKET.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

pub struct Backend {
    socket: String,
}

impl Backend {
    pub fn new(socket: &str) -> Self {
        Self {
            socket: socket.to_string(),
        }
    }

    pub fn query(&self, request: &str) -> Option<serde_json::Value> {
        let mut stream = UnixStream::connect(&self.socket).ok()?;
        let payload = serde_json::json!({ "method": request });
        writeln!(stream, "{payload}").ok()?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        (reader.read_line(&mut line).ok()? > 0)
            .then(|| serde_json::from_str(&line).ok())
            .flatten()
    }
}
