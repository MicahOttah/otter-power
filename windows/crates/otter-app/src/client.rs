//! Talking to the helper service.
//!
//! The tray app is unprivileged; everything that needs Administrator rights
//! happens in `otter-powerd`, which listens on a named pipe. One JSON request
//! per connection, one JSON response back.

use std::io::{Read, Write};
use std::os::windows::io::FromRawHandle;

use otter_core::proto::{Request, Response};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

/// Send one request and read the answer.
pub fn send(request: &Request) -> Result<Response, String> {
    let name = wide(otter_core::PIPE_NAME);
    let handle = unsafe {
        CreateFileW(
            PCWSTR::from_raw(name.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|e| format!("could not reach the Otter Power helper service: {e}"))?;

    let mut file = unsafe { std::fs::File::from_raw_handle(handle.0) };

    let mut text = serde_json::to_string(request).map_err(|e| e.to_string())?;
    text.push('\n');
    file.write_all(text.as_bytes())
        .map_err(|e| format!("could not talk to the helper service: {e}"))?;
    file.flush()
        .map_err(|e| format!("could not talk to the helper service: {e}"))?;

    let mut reply = String::new();
    file.read_to_string(&mut reply)
        .map_err(|e| format!("could not read the helper service's answer: {e}"))?;

    serde_json::from_str::<Response>(reply.trim())
        .map_err(|e| format!("could not read the helper service's answer: {e}"))
}

/// A null terminated UTF-16 buffer.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
