//! One file from the web, through the HTTP client of Windows: it knows the
//! proxy and the certificates of this computer, and adds nothing to the
//! size of the program.

use std::ffi::c_void;
use std::ptr::{null, null_mut};

use url::Url;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

/// How this program presents itself. Nothing about the user or the computer.
const AGENT: &str = concat!("BrowserSkynnet/", env!("CARGO_PKG_VERSION"));
/// How long a server may take, in milliseconds: to be found, to be reached,
/// to take the request, and to send each part of the answer.
const LIMITS: [i32; 4] = [5_000, 5_000, 10_000, 20_000];

/// A handle of WinHTTP, closed when it is dropped.
struct Handle(*mut c_void);

impl Handle {
    fn new(handle: *mut c_void) -> Result<Self, String> {
        if handle.is_null() {
            Err(said(&windows::core::Error::from_thread()))
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is open, and nobody else has it.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// Windows has no text for the errors of WinHTTP, only a number.
fn said(error: &windows::core::Error) -> String {
    format!("sin conexión (código {})", error.code().0 & 0xffff)
}

/// Downloads `address`, of `most` bytes at most. Only `https`, except from a
/// server on this same computer: the tests have one.
pub fn get(address: &str, most: usize) -> Result<Vec<u8>, String> {
    let url = Url::parse(address).map_err(|error| error.to_string())?;
    let host = url.host_str().unwrap_or_default();
    let secure = url.scheme() == "https";
    if !secure && !(url.scheme() == "http" && host == "127.0.0.1") {
        return Err(format!("no es una dirección segura: {address}"));
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let path = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    let flags = if secure {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    // SAFETY: every string and buffer outlives the call that takes it, and
    // the handles close in the opposite order they were opened.
    unsafe {
        let session = Handle::new(WinHttpOpen(
            &HSTRING::from(AGENT),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        let [find, reach, send, receive] = LIMITS;
        WinHttpSetTimeouts(session.0, find, reach, send, receive).map_err(|e| said(&e))?;
        let server = Handle::new(WinHttpConnect(session.0, &HSTRING::from(host), port, 0))?;
        let request = Handle::new(WinHttpOpenRequest(
            server.0,
            w!("GET"),
            &HSTRING::from(path),
            PCWSTR::null(),
            PCWSTR::null(),
            null(),
            flags,
        ))?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|e| said(&e))?;
        WinHttpReceiveResponse(request.0, null_mut()).map_err(|e| said(&e))?;

        let mut status = 0u32;
        let mut size = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&raw mut status).cast::<c_void>()),
            &mut size,
            null_mut(),
        )
        .map_err(|e| said(&e))?;
        if status != 200 {
            return Err(format!("{host} respondió {status}"));
        }

        let mut file = Vec::new();
        let mut part = vec![0u8; 64 * 1024];
        loop {
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                part.as_mut_ptr().cast::<c_void>(),
                part.len() as u32,
                &mut read,
            )
            .map_err(|e| said(&e))?;
            if read == 0 {
                return Ok(file);
            }
            file.extend_from_slice(&part[..read as usize]);
            if file.len() > most {
                return Err(format!(
                    "el archivo es más grande de lo que debe: {address}"
                ));
            }
        }
    }
}
