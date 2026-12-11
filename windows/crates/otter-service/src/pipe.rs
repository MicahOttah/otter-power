//! The named pipe the unprivileged UI talks to.
//!
//! One JSON request per connection, one JSON response back. The pipe's DACL grants
//! full control to LocalSystem, to Administrators and to interactively logged-on
//! users: the service runs as LocalSystem and the tray app runs as the person at the
//! keyboard, so both need access and service accounts on the network do not.

use std::io::{BufRead, BufReader, Write};
use std::os::windows::io::FromRawHandle;

use otter_core::proto::{Request, Response};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
};

use crate::backend;

/// The pipe's security descriptor.
const SDDL: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;IU)";

/// Run the pipe server until the process is stopped.
pub fn run() -> Result<(), String> {
    let attributes = security_attributes()?;
    let name = wide(otter_core::PIPE_NAME);

    // There is always one instance waiting for a client.
    //
    // The obvious way to write this (make an instance, serve it, make
    // another) leaves a gap in between, and a client that opens the pipe
    // inside that gap is told the pipe does not exist. The tray app opens
    // the pipe with a plain `CreateFileW`, which gives up at once rather
    // than waiting for the pipe to turn up, so the gap was not a rare
    // nuisance: it cost the panel its capabilities every time the app
    // asked two questions in a row, and the cards went blank.
    //
    // So the next instance is made first, and the current one is served
    // while it waits.
    let mut handle = create_pipe(&name, &attributes)?;
    loop {
        let next = create_pipe(&name, &attributes)?;

        unsafe {
            // A client that connects between Create and Connect shows up as an error
            // that is really a success.
            let _ = ConnectNamedPipe(handle, None);
        }

        // `serve` takes the handle over and closes it when it is done.
        serve(handle);
        handle = next;
    }
}

/// Make one instance of the pipe.
fn create_pipe(name: &[u16], attributes: &SECURITY_ATTRIBUTES) -> Result<HANDLE, String> {
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR::from_raw(name.as_ptr()),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            8,
            64 * 1024,
            64 * 1024,
            0,
            Some(attributes),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let code = unsafe { windows::Win32::Foundation::GetLastError().0 };
        return Err(format!("CreateNamedPipeW failed: {code}"));
    }
    Ok(handle)
}

/// Handle one connection.
fn serve(handle: HANDLE) {
    // The file owns the handle from here on, so it is closed (and the client
    // told that the answer is complete) when this function returns.
    let mut file = unsafe { std::fs::File::from_raw_handle(handle.0) };

    // One request per connection, terminated by a newline. Reading a line rather
    // than to the end of the pipe keeps the client from having to shut its
    // writing side down before it can read the answer.
    let mut reader = BufReader::new(&mut file);
    let mut request_text = String::new();
    if reader.read_line(&mut request_text).is_err() || request_text.trim().is_empty() {
        eprintln!("pipe: empty or unreadable request");
        return;
    }

    let response = match serde_json::from_str::<Request>(request_text.trim()) {
        Ok(request) => dispatch(request),
        Err(e) => Response::error(format!("bad request: {e}")),
    };

    if let Ok(text) = serde_json::to_string(&response) {
        let _ = file.write_all(text.as_bytes());
        let _ = file.write_all(b"\n");
        let _ = file.flush();
    }
}

/// Turn a request into a response.
pub fn dispatch(request: Request) -> Response {
    match request {
        Request::Ping => Response::Pong,
        Request::Snapshot { gpu, force } => {
            Response::Snapshot(Box::new(backend::snapshot(gpu, force)))
        }
        Request::Capabilities => Response::Capabilities(Box::new(backend::capabilities())),
        Request::SetProfile { profile } => match backend::set_profile(profile) {
            Ok(()) => Response::Ok,
            Err(e) => Response::error(e),
        },
        Request::SetEpp { epp } => match backend::set_epp(epp) {
            Ok(()) => Response::Ok,
            Err(e) => Response::error(e),
        },
        Request::SetPowerLimits { limits } => match backend::set_limits(limits) {
            Ok(()) => Response::Ok,
            Err(e) => Response::error(e),
        },
        Request::SetBoostMode { mode } => match backend::set_boost_mode(mode) {
            Ok(()) => Response::Ok,
            Err(e) => Response::error(e),
        },
        Request::SetGpuClock { mhz } => {
            let outcome = match mhz {
                Some(mhz) => crate::gpu::lock_clock(mhz),
                None => crate::gpu::reset_clock(),
            };
            match outcome {
                Ok(()) => Response::Ok,
                Err(e) => Response::error(e),
            }
        }
        Request::SetGpuPowerLimit { watts } => {
            let outcome = match watts {
                Some(watts) => crate::gpu::set_power_limit(watts),
                None => crate::gpu::reset_power_limit(),
            };
            match outcome {
                Ok(()) => Response::Ok,
                Err(e) => Response::error(e),
            }
        }
        Request::SetPanelText { mode } => {
            backend::set_panel_text(mode);
            Response::Ok
        }
        Request::Reapply => {
            let notes = backend::reapply();
            if notes.is_empty() {
                Response::Ok
            } else {
                Response::error(notes.join("; "))
            }
        }
    }
}

/// Build the `SECURITY_ATTRIBUTES` for the pipe.
fn security_attributes() -> Result<SECURITY_ATTRIBUTES, String> {
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
        let text = wide(SDDL);
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR::from_raw(text.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
        .map_err(|e| format!("could not build the pipe security descriptor: {e}"))?;

        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0 as *mut core::ffi::c_void,
            bInheritHandle: false.into(),
        };

        // The descriptor must outlive every pipe instance, so it is deliberately
        // never freed; the process owns it for its whole life.
        let _owned = descriptor;
        Ok(attributes)
    }
}

/// A null terminated UTF-16 buffer.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
