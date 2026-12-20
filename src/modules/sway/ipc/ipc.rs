// sway/ipc/ipc.rs — sway/i3 IPC wire protocol (`i3-ipc` frames).

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

const MAGIC: &[u8; 6] = b"i3-ipc";

pub fn call(request_type: u32, payload: &str) -> anyhow::Result<serde_json::Value> {
    let socket = std::env::var("SWAYSOCK")
        .or_else(|_| std::env::var("I3SOCK"))
        .map_err(|err| anyhow::anyhow!("SWAYSOCK/I3SOCK is not set: {err}"))?;
    let mut stream = UnixStream::connect(socket)?;
    let length = payload.len() as u32;
    let mut frame = Vec::with_capacity(14 + payload.len());
    frame.extend_from_slice(MAGIC);
    frame.extend_from_slice(&length.to_ne_bytes());
    frame.extend_from_slice(&request_type.to_ne_bytes());
    frame.extend_from_slice(payload.as_bytes());
    stream.write_all(&frame)?;
    stream.flush()?;

    let mut header = [0u8; 14];
    stream.read_exact(&mut header)?;
    if &header[..6] != MAGIC {
        anyhow::bail!("invalid i3-ipc magic");
    }
    let reply_len = u32::from_ne_bytes(header[6..10].try_into().expect("14-byte header")) as usize;
    let mut body = vec![0u8; reply_len];
    stream.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}
