// mango/backend — IPC client used by the Wayland-only mango modules.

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

    pub fn query(&self, request: &str) -> Option<String> {
        let mut stream = UnixStream::connect(&self.socket).ok()?;
        writeln!(stream, "{request}").ok()?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        (reader.read_line(&mut line).ok()? > 0).then_some(line)
    }
}
