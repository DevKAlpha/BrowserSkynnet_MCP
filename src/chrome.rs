//! Finding Chrome or Edge, and starting it: without a window for the agents,
//! or with one for the user to sign in.

use std::ffi::c_void;
use std::fs::File;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PRIORITY_CLASS,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList, ResumeThread,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject, BELOW_NORMAL_PRIORITY_CLASS,
    CREATE_SUSPENDED, EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, STARTUPINFOEXW,
};

/// The size of the pages, in CSS pixels.
pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 800;

/// A browser installed in this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Browser {
    /// `chrome` or `edge`: its profile is named after it.
    pub name: &'static str,
    pub exe: PathBuf,
}

/// The browser to use: the one `SKYNNET_BROWSER` names, Chrome, or Edge,
/// which comes with Windows.
pub fn find() -> Result<Browser, String> {
    if let Some(exe) = std::env::var_os("SKYNNET_BROWSER").map(PathBuf::from) {
        if !exe.is_file() {
            return Err(format!(
                "SKYNNET_BROWSER names {}, which is not there",
                exe.display()
            ));
        }
        let edge = exe
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("msedge.exe"));
        return Ok(Browser {
            name: if edge { "edge" } else { "chrome" },
            exe,
        });
    }
    let folders: Vec<PathBuf> = ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
        .iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .collect();
    [
        ("chrome", r"Google\Chrome\Application\chrome.exe"),
        ("edge", r"Microsoft\Edge\Application\msedge.exe"),
    ]
    .into_iter()
    .find_map(|(name, path)| {
        folders
            .iter()
            .map(|folder| folder.join(path))
            .find(|exe| exe.is_file())
            .map(|exe| Browser { name, exe })
    })
    .ok_or_else(|| "neither Google Chrome nor Microsoft Edge is installed".to_owned())
}

/// A program this one started.
pub struct Process {
    handle: OwnedHandle,
    pub id: u32,
    /// Ends the program, and those it started, when it is dropped.
    job: Option<OwnedHandle>,
}

impl Process {
    /// Waits until it ends, at most `limit`. Says whether it did.
    pub fn wait(&self, limit: Duration) -> bool {
        let limit = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: the handle is open for as long as `self`.
        unsafe { WaitForSingleObject(HANDLE(self.handle.as_raw_handle()), limit) == WAIT_OBJECT_0 }
    }

    /// Ends it, and everything it started, without asking.
    pub fn end(&self) {
        if let Some(job) = &self.job {
            // SAFETY: the job is open for as long as `self`.
            let _ = unsafe { TerminateJobObject(HANDLE(job.as_raw_handle()), 1) };
        }
    }
}

/// `args` as the one line Windows passes to a program.
pub fn command_line(exe: &Path, args: &[String]) -> String {
    let mut line = format!("\"{}\"", exe.display());
    for arg in args {
        line.push(' ');
        if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
            line.push_str(arg);
            continue;
        }
        line.push('"');
        let mut slashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => slashes += 1,
                '"' => {
                    // The slashes before a quote count double, and it needs one.
                    line.extend(std::iter::repeat_n('\\', slashes + 1));
                    slashes = 0;
                }
                _ => slashes = 0,
            }
            line.push(c);
        }
        line.extend(std::iter::repeat_n('\\', slashes));
        line.push('"');
    }
    line
}

/// Starts `exe` with `args`. It gets the handles in `share` and no other:
/// one that slipped through would keep open the pipes of whoever started
/// this program. With `tied`, it ends when the `Process` is dropped, and
/// runs with less priority than what the user does.
pub fn start(
    exe: &Path,
    args: &[String],
    flags: PROCESS_CREATION_FLAGS,
    share: &[HANDLE],
    tied: bool,
) -> windows::core::Result<Process> {
    let program = HSTRING::from(exe.as_os_str());
    let mut line: Vec<u16> = command_line(exe, args)
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    let mut flags = flags | EXTENDED_STARTUPINFO_PRESENT;
    if tied {
        // Held until it is in the job, so nothing it starts escapes.
        flags |= CREATE_SUSPENDED;
    }
    let mut info = PROCESS_INFORMATION::default();

    // SAFETY: the strings, the attribute list and the handles it points to
    // outlive the call that reads them; every handle that comes back is owned
    // right away.
    unsafe {
        let mut size = 0usize;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        let mut buffer = vec![0u64; size.div_ceil(8)];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(buffer.as_mut_ptr().cast::<c_void>());
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)?;
        let shared = if share.is_empty() {
            Ok(())
        } else {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(share.as_ptr().cast::<c_void>()),
                size_of_val(share),
                None,
                None,
            )
        };
        startup.lpAttributeList = list;
        let started = shared.and_then(|()| {
            CreateProcessW(
                PCWSTR(program.as_ptr()),
                Some(PWSTR(line.as_mut_ptr())),
                None,
                None,
                !share.is_empty(),
                flags,
                None,
                PCWSTR::null(),
                &startup.StartupInfo,
                &mut info,
            )
        });
        DeleteProcThreadAttributeList(list);
        started?;

        let handle = OwnedHandle::from_raw_handle(info.hProcess.0);
        let thread = OwnedHandle::from_raw_handle(info.hThread.0);
        let job = if tied {
            match tie(info.hProcess) {
                Ok(job) => {
                    ResumeThread(HANDLE(thread.as_raw_handle()));
                    Some(job)
                }
                Err(error) => {
                    let _ = TerminateProcess(info.hProcess, 1);
                    return Err(error);
                }
            }
        } else {
            None
        };
        Ok(Process {
            handle,
            id: info.dwProcessId,
            job,
        })
    }
}

/// Puts `process` in a job that ends with this program, whatever way this
/// program ends.
///
/// # Safety
/// `process` is an open handle.
unsafe fn tie(process: HANDLE) -> windows::core::Result<OwnedHandle> {
    let job = CreateJobObjectW(None, PCWSTR::null())?;
    let owned = OwnedHandle::from_raw_handle(job.0);
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_PRIORITY_CLASS;
    limits.BasicLimitInformation.PriorityClass = BELOW_NORMAL_PRIORITY_CLASS.0;
    SetInformationJobObject(
        job,
        JobObjectExtendedLimitInformation,
        (&raw const limits).cast::<c_void>(),
        size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
    )?;
    AssignProcessToJobObject(job, process)?;
    Ok(owned)
}

/// A pipe whose two ends another program may get.
fn pipe() -> windows::core::Result<(OwnedHandle, OwnedHandle)> {
    let shareable = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: true.into(),
    };
    let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
    // SAFETY: both handles are owned right after they are made.
    unsafe {
        CreatePipe(&mut read, &mut write, Some(&shareable), 256 * 1024)?;
        Ok((
            OwnedHandle::from_raw_handle(read.0),
            OwnedHandle::from_raw_handle(write.0),
        ))
    }
}

/// A browser without a window, and the pipes to drive it.
pub struct Headless {
    pub process: Process,
    pub to_browser: File,
    pub from_browser: File,
}

/// Starts `browser` without a window, on the profile in `profile`.
pub fn start_headless(browser: &Browser, profile: &Path) -> Result<Headless, String> {
    std::fs::create_dir_all(profile).map_err(|error| error.to_string())?;
    let start = || -> windows::core::Result<Headless> {
        let (its_input, to_browser) = pipe()?;
        let (from_browser, its_output) = pipe()?;
        let share = [
            HANDLE(its_input.as_raw_handle()),
            HANDLE(its_output.as_raw_handle()),
        ];
        let mut args: Vec<String> = [
            "--headless=new",
            "--no-first-run",
            "--no-default-browser-check",
            "--no-startup-window",
            "--disable-background-mode",
            "--mute-audio",
            // Nobody is there to answer: a page that asks is told no.
            "--deny-permission-prompts",
            // Less to run: what a person would use from the menus. Casting to
            // other devices also makes Windows ask about its firewall.
            "--disable-extensions",
            "--disable-component-extensions-with-background-pages",
            "--disable-sync",
            "--disable-breakpad",
            "--disable-features=MediaRouter,Translate,OptimizationHints,GlobalMediaControls",
            // Its tabs are all at work, whichever is in front.
            "--disable-background-timer-throttling",
            "--disable-backgrounding-occluded-windows",
            "--disable-renderer-backgrounding",
            "--remote-debugging-pipe",
        ]
        .map(str::to_owned)
        .to_vec();
        args.push(format!(
            "--remote-debugging-io-pipes={},{}",
            share[0].0 as usize, share[1].0 as usize
        ));
        args.push(format!("--window-size={WIDTH},{HEIGHT}"));
        args.push(format!("--user-data-dir={}", profile.display()));
        let process = start(
            &browser.exe,
            &args,
            PROCESS_CREATION_FLAGS::default(),
            &share,
            true,
        )?;
        Ok(Headless {
            process,
            to_browser: File::from(to_browser),
            from_browser: File::from(from_browser),
        })
        // The browser's ends close here: its own copies are what is left, so
        // the pipes end when it does.
    };
    start().map_err(|error| error.message())
}

/// Opens `browser` in a window, on the same profile, for the user to sign in
/// at `address`.
pub fn start_window(browser: &Browser, profile: &Path, address: &str) -> Result<Process, String> {
    std::fs::create_dir_all(profile).map_err(|error| error.to_string())?;
    let args = [
        format!("--user-data-dir={}", profile.display()),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--disable-background-mode".to_owned(),
        address.to_owned(),
    ];
    start(
        &browser.exe,
        &args,
        PROCESS_CREATION_FLAGS::default(),
        &[],
        false,
    )
    .map_err(|error| error.message())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_with_spaces_and_quotes_stay_whole() {
        let line = command_line(
            Path::new(r"C:\Program Files\x.exe"),
            &[
                "--plain".to_owned(),
                r"--dir=C:\a b\".to_owned(),
                r#"say "hi""#.to_owned(),
                String::new(),
            ],
        );
        assert_eq!(
            line,
            r#""C:\Program Files\x.exe" --plain "--dir=C:\a b\\" "say \"hi\"" """#
        );
    }
}
