//! How the daemon is reached: a named pipe of Windows, with no network
//! port. Only this user can open it (its access list names nobody else) and
//! no other machine can.
//!
//! The first line of each link says what it is for (`Hello`), and the
//! daemon answers with its version. After that:
//!
//! - `tools`: one JSON call per line, one JSON result per line.
//! - `view`: see `view.rs`.
//! - `status`, `stop`, `pause`, `retire`: the daemon answers one line.
//!   `pause` keeps the browser closed for as long as the link is open.
//!   `retire` ends the daemon once no agent has a page open.
//!
//! Two versions understand each other while their `PROTOCOL` is the same:
//! after an update, the agents that were open go on with the new daemon.

use std::ffi::c_void;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadHalf,
    WriteHalf,
};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, PROCESS_CREATION_FLAGS, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::place::Place;
use crate::update;

/// The version of this program.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The version of what goes through a link for `tools` or `pause`: both sides
/// must share it. It grows when an older program could no longer follow.
pub const PROTOCOL: u64 = 1;
/// The longest line taken. Calls and their results are small, pictures aside.
const MAX_LINE: u64 = 16 * 1024 * 1024;
/// Every instance of the pipe is taken: the next one is a moment away.
const PIPE_BUSY: i32 = 231;
/// How long the daemon may take to start.
const START_LIMIT: Duration = Duration::from_secs(10);

/// The next line, without its end. `None` when the other side hung up or
/// sent a line too long to be a message.
pub async fn read_line(reader: &mut (impl AsyncBufReadExt + Unpin)) -> Option<String> {
    let mut bytes = Vec::new();
    let read = reader
        .take(MAX_LINE)
        .read_until(b'\n', &mut bytes)
        .await
        .ok()?;
    if read == 0 || bytes.pop() != Some(b'\n') {
        return None;
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// Writes `message` as one line. `false` when the other side is gone.
pub async fn send(writer: &mut (impl AsyncWrite + Unpin), message: &Value) -> bool {
    let mut line = message.to_string();
    line.push('\n');
    writer.write_all(line.as_bytes()).await.is_ok() && writer.flush().await.is_ok()
}

// ---- The daemon's side ----

/// The access list of the pipe: this user, and nobody else.
pub struct Security(PSECURITY_DESCRIPTOR);

// SAFETY: the descriptor is plain memory, read by the system only.
unsafe impl Send for Security {}
// SAFETY: as above; nothing changes it after it is made.
unsafe impl Sync for Security {}

impl Security {
    pub fn for_this_user() -> Result<Self, String> {
        let sid = user_sid()?;
        let sddl = HSTRING::from(format!("D:P(A;;GA;;;{sid})"));
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the string outlives the call; the descriptor it gives is
        // freed in `drop`.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }
        .map_err(|error| error.message())?;
        Ok(Self(descriptor))
    }
}

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0 .0)));
        }
    }
}

/// The security id of the user this program runs as, as text.
pub fn user_sid() -> Result<String, String> {
    // SAFETY: every handle and buffer here is checked and freed before
    // returning; the buffer is aligned for TOKEN_USER.
    let sid = unsafe {
        (|| -> windows::core::Result<String> {
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
            let mut size = 0u32;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
            let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
            let read = GetTokenInformation(
                token,
                TokenUser,
                Some(buffer.as_mut_ptr().cast::<c_void>()),
                size,
                &mut size,
            );
            let _ = CloseHandle(token);
            read?;
            let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
            let mut text = PWSTR::null();
            ConvertSidToStringSidW(user.User.Sid, &mut text)?;
            let sid = text.to_string().unwrap_or_default();
            let _ = LocalFree(Some(HLOCAL(text.0.cast())));
            Ok(sid)
        })()
    };
    sid.map_err(|error| error.message())
}

/// A new instance of the pipe `name`, waiting for a client. The `first` one
/// fails when another program made the pipe before.
pub fn instance(name: &str, security: &Security, first: bool) -> std::io::Result<NamedPipeServer> {
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: security.0 .0,
        bInheritHandle: false.into(),
    };
    // SAFETY: the attributes and the descriptor they point to outlive the call.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, (&raw mut attributes).cast::<c_void>())
    }
}

/// The process at the other side of `pipe`.
pub fn client_process(pipe: &NamedPipeServer) -> u32 {
    let mut id = 0;
    // SAFETY: the handle belongs to `pipe`, alive for the call.
    let _ = unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut id) };
    id
}

// ---- The side of whoever connects ----

/// An open link to the daemon.
pub struct Link<S: AsyncRead + AsyncWrite> {
    pub reader: BufReader<ReadHalf<S>>,
    pub writer: WriteHalf<S>,
}

impl<S: AsyncRead + AsyncWrite> Link<S> {
    pub fn new(pipe: S) -> Self {
        let (reader, writer) = tokio::io::split(pipe);
        Self {
            reader: BufReader::new(reader),
            writer,
        }
    }
}

/// Connects to the daemon that runs, if one does, for `what`.
pub async fn connect(
    place: &Place,
    what: &str,
    agent: &str,
) -> Result<Option<Link<NamedPipeClient>>, String> {
    let name = place.pipe(&user_sid()?);
    let mut tries = 0;
    let pipe = loop {
        match ClientOptions::new().open(&name) {
            Ok(pipe) => break pipe,
            Err(error) if error.raw_os_error() == Some(PIPE_BUSY) && tries < 40 => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("the daemon cannot be reached: {error}")),
        }
    };
    check_server(&pipe)?;
    let mut link = Link::new(pipe);
    let hello = json!({ "link": what, "version": VERSION, "protocol": PROTOCOL, "agent": agent });
    if !send(&mut link.writer, &hello).await {
        return Ok(None);
    }
    let Some(line) = read_line(&mut link.reader).await else {
        // It was closing.
        return Ok(None);
    };
    let greeting: Value = serde_json::from_str(&line).unwrap_or_default();
    // Any version can be asked how it is, or to end and let the new one start.
    let any = matches!(what, "status" | "stop" | "retire");
    if !any && greeting["protocol"] != PROTOCOL {
        let theirs = greeting["version"].as_str().unwrap_or("unknown");
        return Err(if update::numbers(theirs) > update::numbers(VERSION) {
            format!("BrowserSkynnet was updated to {theirs} and this session still has {VERSION}: ask the user to start this agent again")
        } else {
            format!("another version of BrowserSkynnet is running ({theirs}): run `browser-skynnet stop` and try again")
        });
    }
    Ok(Some(link))
}

/// The pipe is of this very program, not of another that took its name. A
/// daemon that runs since before an update has another name by now, in the
/// same folder.
fn check_server(pipe: &NamedPipeClient) -> Result<(), String> {
    let mut id = 0;
    // SAFETY: the handle belongs to `pipe`, alive for the call.
    unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut id) }
        .map_err(|error| error.message())?;
    let theirs = program_of(id).map_err(|error| error.message())?;
    let ours = std::env::current_exe().map_err(|error| error.to_string())?;
    let same = match (theirs.canonicalize(), ours.canonicalize()) {
        (Ok(theirs), Ok(ours)) => theirs == ours || update::replaced(&theirs, &ours),
        _ => false,
    };
    if same {
        Ok(())
    } else {
        Err(format!(
            "the pipe of BrowserSkynnet belongs to another program: {}",
            theirs.display()
        ))
    }
}

/// The program that runs as process `id`.
fn program_of(id: u32) -> windows::core::Result<PathBuf> {
    let mut buffer = vec![0u16; 1024];
    let mut size = buffer.len() as u32;
    // SAFETY: the handle is closed before returning; `size` says how long the
    // buffer is.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id)?;
        let read = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut size,
        );
        let _ = CloseHandle(process);
        read?;
    }
    Ok(PathBuf::from(String::from_utf16_lossy(
        &buffer[..size as usize],
    )))
}

/// Connects to the daemon for `what`, and starts it first when none runs.
pub async fn reach(
    place: &Place,
    what: &str,
    agent: &str,
) -> Result<Link<NamedPipeClient>, String> {
    if let Some(link) = connect(place, what, agent).await? {
        return Ok(link);
    }
    start_daemon()?;
    let started = Instant::now();
    while started.elapsed() < START_LIMIT {
        tokio::time::sleep(Duration::from_millis(30)).await;
        if let Some(link) = connect(place, what, agent).await? {
            return Ok(link);
        }
    }
    Err(format!(
        "the daemon did not start: see {}",
        place.home.join("daemon.log").display()
    ))
}

/// Starts the daemon, out of the way of whoever starts it: no window, none
/// of its handles, and, when Windows allows it, out of its job, so that it
/// outlives the agent that needed it first.
fn start_daemon() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let args = ["daemon".to_owned()];
    let start =
        |flags: PROCESS_CREATION_FLAGS| crate::chrome::start(&exe, &args, flags, &[], false);
    start(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| start(CREATE_NO_WINDOW))
        .map(drop)
        .map_err(|error| format!("the daemon did not start: {}", error.message()))
}
