//! New versions of this program, from its releases on GitHub.
//!
//! Each release carries the program and `latest.json`, which says the
//! version, what is new, where the program is and its signature. Only the
//! release marked as the latest one counts: a draft or a pre-release reaches
//! nobody. A program without the signature of BrowserSkynnet is thrown away,
//! and so is an old one that somebody offers as new: the signature says the
//! version too.
//!
//! The new program takes the place of this one while agents use it. Windows
//! lets a program that runs change its name: those that run keep the old file
//! until they end, and the next ones start from the new one.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use minisign_verify::{PublicKey, Signature};
use serde_json::{json, Value};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

use crate::link::{self, VERSION};
use crate::place::Place;
use crate::web;

/// Where the releases are.
const RELEASES: &str = "https://github.com/DevKAlpha/BrowserSkynnet_MCP/releases";
/// The public half of the key that signs the releases. `release.ps1` makes
/// both.
const KEY: &str = include_str!("../release.pub");
/// The largest `latest.json` and the largest program taken.
const MAX_LATEST: usize = 256 * 1024;
const MAX_PROGRAM: usize = 64 * 1024 * 1024;
/// How the name of a program that was replaced starts.
const OLD: &str = "browser-skynnet.old-";
/// How long the daemon may take to say that it will end.
const RETIRE_LIMIT: Duration = Duration::from_secs(5);

/// Where new versions come from, and who has to sign them.
pub struct Source {
    /// The address of the releases, as GitHub has them.
    pub releases: String,
    pub key: String,
}

impl Source {
    pub fn github() -> Self {
        Self {
            releases: RELEASES.to_owned(),
            key: KEY.trim().to_owned(),
        }
    }
}

/// A version that can be installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    /// What the release says about itself. Not signed: plain text to show.
    pub notes: String,
    url: String,
    signature: String,
}

/// The three numbers of a version, to compare it with another.
pub fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.').map(|part| part.parse().ok());
    let numbers = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(numbers)
}

/// What is signed along with a program: a signature is good for one version.
/// The program says the same of itself with `--version`.
pub fn signed_as(version: &str) -> String {
    format!("browser-skynnet {version}")
}

/// Reads a `latest.json`.
fn read(latest: &[u8]) -> Option<Release> {
    let latest: Value = serde_json::from_slice(latest).ok()?;
    let text = |name: &str| latest[name].as_str().map(str::to_owned);
    let release = Release {
        version: text("version")?,
        notes: text("notes").unwrap_or_default().trim().to_owned(),
        url: text("url")?,
        signature: text("signature")?,
    };
    numbers(&release.version).map(|_| release)
}

/// The latest release, when it is newer than `current`.
pub fn look(source: &Source, current: &str) -> Result<Option<Release>, String> {
    let address = format!("{}/latest/download/latest.json", source.releases);
    let latest = web::get(&address, MAX_LATEST)?;
    let release = read(&latest).ok_or("el último release no se anuncia como debe")?;
    Ok((numbers(&release.version) > numbers(current)).then_some(release))
}

/// Downloads `release` and puts it in the place of `exe`.
pub fn install(source: &Source, release: &Release, exe: &Path) -> Result<(), String> {
    let ours = format!("{}/download/", source.releases);
    if !release.url.starts_with(&ours) {
        return Err(format!("el programa no está en {}", source.releases));
    }
    let program = web::get(&release.url, MAX_PROGRAM)?;
    check(source, release, &program)?;
    let new = exe.with_file_name(format!("browser-skynnet.new-{}.exe", std::process::id()));
    let done = std::fs::write(&new, &program)
        .map_err(|error| format!("no se pudo guardar: {error}"))
        .and_then(|()| starts(&new, &release.version))
        .and_then(|()| swap(&new, exe));
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    done
}

/// `program` carries the signature of BrowserSkynnet for this version.
fn check(source: &Source, release: &Release, program: &[u8]) -> Result<(), String> {
    let refuse = |_| "la versión nueva no lleva la firma de BrowserSkynnet".to_owned();
    let key = PublicKey::from_base64(&source.key).map_err(refuse)?;
    let signature = Signature::decode(&release.signature).map_err(refuse)?;
    key.verify(program, &signature, false).map_err(refuse)?;
    if signature.trusted_comment() == signed_as(&release.version) {
        Ok(())
    } else {
        Err("la firma es de otra versión".to_owned())
    }
}

/// The new program works on this computer: seen before the old one goes.
fn starts(new: &Path, version: &str) -> Result<(), String> {
    let out = Command::new(new)
        .arg("--version")
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .map_err(|error| format!("la versión nueva no arranca: {error}"))?;
    if String::from_utf8_lossy(&out.stdout).trim() == signed_as(version) {
        Ok(())
    } else {
        Err("la versión nueva no arranca".to_owned())
    }
}

/// Puts `new` where `exe` is. The old one stays next to it while it runs.
fn swap(new: &Path, exe: &Path) -> Result<(), String> {
    forget_old(exe);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis());
    let old = exe.with_file_name(format!("{OLD}{now}.exe"));
    let failed = |error| format!("no se pudo reemplazar: {error}");
    std::fs::rename(exe, &old).map_err(failed)?;
    std::fs::rename(new, exe).map_err(|error| {
        // As it was: an old program is better than none.
        let _ = std::fs::rename(&old, exe);
        failed(error)
    })
}

/// `old` is a program that an update replaced with `exe`.
pub fn replaced(old: &Path, exe: &Path) -> bool {
    old.parent() == exe.parent()
        && old
            .file_name()
            .is_some_and(|name| is_old(&name.to_string_lossy()))
}

fn is_old(name: &str) -> bool {
    name.starts_with(OLD) && name.ends_with(".exe")
}

/// Deletes the programs replaced before. One that still runs cannot be
/// deleted: the next update does it.
fn forget_old(exe: &Path) {
    let Some(files) = exe.parent().and_then(|folder| folder.read_dir().ok()) else {
        return;
    };
    for file in files.flatten() {
        if is_old(&file.file_name().to_string_lossy()) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

// ---- What the user runs by hand, and the programs that show it ----

fn this_program() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|error| error.to_string())
}

/// Installs the latest version, when it is newer.
pub fn update() -> Result<(), String> {
    let source = Source::github();
    let Some(release) = look(&source, VERSION)? else {
        println!("Ya tienes la última versión: {VERSION}.");
        return Ok(());
    };
    println!("Descargando la versión {}…", release.version);
    install(&source, &release, &this_program()?)?;
    println!("BrowserSkynnet {} está instalado.", release.version);
    if retire() {
        println!("Un agente tiene páginas abiertas: las termina con la versión {VERSION}.");
    }
    Ok(())
}

/// Says in one line of JSON if there is a new version, for the programs that
/// tell the user, such as Terminal_Duck.
pub fn check_only() -> Result<(), String> {
    let new = look(&Source::github(), VERSION)?;
    println!("{}", answer(new.as_ref()));
    Ok(())
}

fn answer(new: Option<&Release>) -> Value {
    json!({
        "version": VERSION,
        "new": new.map(|new| json!({ "version": new.version, "notes": new.notes })),
    })
}

/// Tells whoever asks for the status that there is a new version. Says
/// nothing when it cannot know: that is not what they asked.
pub fn mention() {
    if std::env::var("SKYNNET_UPDATES").is_ok_and(|value| value == "off") {
        return;
    }
    if let Ok(Some(new)) = look(&Source::github(), VERSION) {
        println!();
        println!(
            "Hay una versión nueva, la {}. Instálala con: browser-skynnet update",
            new.version
        );
    }
}

/// Asks the daemon that runs, which is of the old version, to end once no
/// agent has a page open. `true` when one has.
fn retire() -> bool {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };
    let asked = async {
        let place = Place::find().ok()?;
        let mut link = link::connect(&place, "retire", "").await.ok()??;
        let line = link::read_line(&mut link.reader).await?;
        serde_json::from_str::<Value>(&line).ok()?["tabs"].as_u64()
    };
    runtime
        .block_on(async { tokio::time::timeout(RETIRE_LIMIT, asked).await })
        .ok()
        .flatten()
        .is_some_and(|tabs| tabs > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_by_their_numbers() {
        assert!(numbers("0.10.0") > numbers("0.9.9"));
        assert!(numbers("1.0.0") > numbers("0.99.0"));
        assert_eq!(numbers("0.4"), None);
        assert_eq!(numbers("0.4.0.1"), None);
        assert_eq!(numbers("0.4.0-beta"), None);
        assert!(numbers(VERSION).is_some());
    }

    #[test]
    fn a_release_says_all_it_has_to() {
        let good =
            json!({ "version": "0.5.0", "notes": " Cambios. ", "url": "u", "signature": "s" });
        let release = read(good.to_string().as_bytes()).unwrap();
        assert_eq!(release.notes, "Cambios.");
        for name in ["version", "url", "signature"] {
            let mut bad = good.clone();
            bad.as_object_mut().unwrap().remove(name);
            assert_eq!(read(bad.to_string().as_bytes()), None, "{name}");
        }
        assert_eq!(read(b"<html>"), None);
    }

    #[test]
    fn the_key_of_the_releases_is_a_key() {
        let key = PublicKey::from_base64(&Source::github().key);
        assert!(key.is_ok(), "make it with: release.ps1 -NewKey");
    }

    #[test]
    fn only_a_replaced_program_of_the_same_folder_counts_as_ours() {
        let exe = Path::new("C:/bin/browser-skynnet.exe");
        let is = |old: &str| replaced(Path::new(old), exe);
        assert!(is("C:/bin/browser-skynnet.old-17.exe"));
        assert!(!is("C:/other/browser-skynnet.old-17.exe"));
        assert!(!is("C:/bin/other.exe"));
    }

    #[test]
    fn other_programs_are_told_in_json() {
        assert_eq!(answer(None)["new"], Value::Null);
        let new = Release {
            version: "9.0.0".into(),
            notes: "Cambios".into(),
            url: String::new(),
            signature: String::new(),
        };
        let new = answer(Some(&new));
        assert_eq!(new["version"], VERSION);
        assert_eq!(
            new["new"],
            json!({ "version": "9.0.0", "notes": "Cambios" })
        );
    }
}
