//! Where the browser keeps its things, and the name of its pipe.
//!
//! Everything is in `%LOCALAPPDATA%\BrowserSkynnet`: the profile, which is
//! this program's own (never the user's Chrome or Edge), and a short log.
//! `SKYNNET_HOME` names another folder, with a daemon of its own: tests use
//! it to stay away from the real one.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

/// How long the daemon stays with nobody connected, and the browser with no
/// tab open.
const IDLE: Duration = Duration::from_secs(5 * 60);
/// How long the tabs of an agent that left stay open.
const LINGER: Duration = Duration::from_secs(2 * 60);
/// The log starts again when it gets this big.
const MAX_LOG: u64 = 256 * 1024;

#[derive(Debug, Clone)]
pub struct Place {
    pub home: PathBuf,
    /// The name of the pipe, without what makes it this user's.
    suffix: String,
    pub idle: Duration,
    pub linger: Duration,
}

impl Place {
    pub fn find() -> Result<Self, String> {
        let idle = std::env::var("SKYNNET_IDLE_SECONDS")
            .ok()
            .and_then(|seconds| seconds.parse().ok())
            .map_or(IDLE, Duration::from_secs);
        if let Some(home) = std::env::var_os("SKYNNET_HOME") {
            return Ok(Self::at(PathBuf::from(home), idle));
        }
        let data = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is not set")?;
        Ok(Self {
            suffix: String::new(),
            ..Self::at(PathBuf::from(data).join("BrowserSkynnet"), idle)
        })
    }

    /// A place apart, in `home`, with a daemon of its own.
    pub fn at(home: PathBuf, idle: Duration) -> Self {
        Self {
            suffix: format!("-{:016x}", hash(&home.to_string_lossy().to_lowercase())),
            home,
            idle,
            linger: LINGER.min(idle),
        }
    }

    /// The pipe of the daemon of the user `sid`.
    pub fn pipe(&self, sid: &str) -> String {
        format!(r"\\.\pipe\browser-skynnet-{sid}{}", self.suffix)
    }

    /// The profile of the browser called `browser`: Chrome and Edge do not
    /// read each other's.
    pub fn profile(&self, browser: &str) -> PathBuf {
        self.home.join(format!("profile-{browser}"))
    }

    /// Writes a line in the log. Never an address or anything of a page: only
    /// how the daemon is doing.
    pub fn log(&self, line: &str) {
        let path = self.home.join("daemon.log");
        let big = std::fs::metadata(&path).is_ok_and(|data| data.len() > MAX_LOG);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .append(!big)
            .truncate(big)
            .open(path);
        if let Ok(mut file) = file {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |time| time.as_secs());
            let _ = writeln!(file, "{now} [{}] {line}", std::process::id());
        }
    }
}

/// FNV-1a: short, and the same in every build of the program.
fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_folder_has_another_pipe() {
        assert_eq!(hash(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(hash("a"), 0xaf63_dc4c_8601_ec8c);
        assert_ne!(hash("c:/one"), hash("c:/two"));
    }
}
