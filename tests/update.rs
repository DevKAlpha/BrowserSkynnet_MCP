//! A new version takes the place of the old one: releases served from this
//! computer and signed with a key of the test.
#![cfg(windows)]

mod common;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use browser_skynnet::link::VERSION;
use browser_skynnet::update::{install, look, signed_as, Source};
use common::*;
use minisign::{sign, KeyAlgorithm, KeyPair};
use serde_json::json;

/// The releases of a test: files by their path.
struct Releases {
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    keys: KeyPair,
    source: Source,
}

impl Releases {
    fn new() -> Self {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let files = Arc::new(Mutex::new(HashMap::<String, Vec<u8>>::new()));
        let served = files.clone();
        thread::spawn(move || {
            for mut link in server.incoming().flatten() {
                let mut asked = String::new();
                let mut lines = BufReader::new(link.try_clone().unwrap());
                lines.read_line(&mut asked).unwrap();
                let mut header = String::new();
                while lines.read_line(&mut header).is_ok_and(|read| read > 2) {
                    header.clear();
                }
                let path = asked.split(' ').nth(1).unwrap_or_default();
                let file = served.lock().unwrap().get(path).cloned();
                let (status, body) = match file {
                    Some(file) => ("200 OK", file),
                    None => ("404 Not Found", Vec::new()),
                };
                let length = body.len();
                let _ = write!(
                    link,
                    "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
                );
                let _ = link.write_all(&body);
            }
        });
        let keys = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap();
        let source = Source {
            releases: format!("http://127.0.0.1:{port}/releases"),
            key: keys.pk.to_base64(),
        };
        Self {
            files,
            keys,
            source,
        }
    }

    fn put(&self, path: &str, file: Vec<u8>) {
        let mut files = self.files.lock().unwrap();
        files.insert(format!("/releases{path}"), file);
    }

    /// Publishes `program` as `version`, with a signature that says `signed`.
    fn publish(&self, version: &str, program: &[u8], signed: &str) {
        let signature = sign(None, &self.keys.sk, program, Some(signed), None).unwrap();
        let path = format!("/download/v{version}/browser-skynnet.exe");
        self.put(&path, program.to_vec());
        let latest = json!({
            "version": version,
            "notes": "Cambios",
            "url": format!("{}{path}", self.source.releases),
            "signature": signature.into_string(),
        });
        self.put(
            "/latest/download/latest.json",
            latest.to_string().into_bytes(),
        );
    }

    /// Looks for the release as an older version would, and installs it.
    fn update(&self, exe: &Path) -> Result<(), String> {
        let release = look(&self.source, "0.0.1")?.expect("a new version");
        install(&self.source, &release, exe)
    }
}

/// The program in a folder of its own, as it is when installed.
fn installed(home: &Path) -> PathBuf {
    let exe = home.join("bin").join("browser-skynnet.exe");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::copy(EXE, &exe).unwrap();
    exe
}

fn program() -> Vec<u8> {
    std::fs::read(EXE).unwrap()
}

/// The names in the folder of `exe`, in order.
fn beside(exe: &Path) -> Vec<String> {
    let mut names: Vec<String> = exe
        .parent()
        .unwrap()
        .read_dir()
        .unwrap()
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn only_a_newer_version_is_news() {
    let releases = Releases::new();
    assert!(look(&releases.source, "0.4.0").unwrap_err().contains("404"));
    releases.publish("0.5.0", b"program", &signed_as("0.5.0"));
    let new = look(&releases.source, "0.4.9").unwrap().unwrap();
    assert_eq!((&*new.version, &*new.notes), ("0.5.0", "Cambios"));
    assert_eq!(look(&releases.source, "0.5.0"), Ok(None));
    assert_eq!(look(&releases.source, "0.10.0"), Ok(None));
}

#[test]
fn a_program_that_is_not_what_was_signed_changes_nothing() {
    let home = home("refused");
    let exe = installed(&home);
    let releases = Releases::new();
    let refused = |why: &str| {
        let error = releases.update(&exe).unwrap_err();
        assert!(error.contains(why), "{error}");
        assert_eq!(beside(&exe), ["browser-skynnet.exe"]);
        assert_eq!(std::fs::read(&exe).unwrap(), program());
    };

    // Changed after it was signed.
    releases.publish(VERSION, &program(), &signed_as(VERSION));
    let mut changed = program();
    *changed.last_mut().unwrap() ^= 1;
    let path = format!("/download/v{VERSION}/browser-skynnet.exe");
    releases.put(&path, changed);
    refused("no lleva la firma");

    // An old program, with its own good signature, offered as a new one.
    releases.publish("9.0.0", &program(), &signed_as(VERSION));
    refused("de otra versión");

    // Signed, but it does not start, or says it is another.
    releases.publish("9.0.0", b"not a program", &signed_as("9.0.0"));
    refused("no arranca");
    releases.publish("9.0.0", &program(), &signed_as("9.0.0"));
    refused("no arranca");

    // Somebody else's signature.
    let others = Releases::new();
    others.publish(VERSION, &program(), &signed_as(VERSION));
    let source = Source {
        releases: others.source.releases.clone(),
        key: releases.source.key.clone(),
    };
    let release = look(&source, "0.0.1").unwrap().unwrap();
    let error = install(&source, &release, &exe).unwrap_err();
    assert!(error.contains("no lleva la firma"), "{error}");

    // The program is somewhere else.
    let error = install(&releases.source, &release, &exe).unwrap_err();
    assert!(error.contains("no está en"), "{error}");
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn agents_go_on_while_the_program_changes() {
    let home = home("replaced");
    let exe = installed(&home);
    let releases = Releases::new();
    releases.publish(VERSION, &program(), &signed_as(VERSION));

    let mut open = Agent::start_from(&exe, &home, "claude-code", 60);
    open.does("open", json!({ "url": format!("{}/form", site()) }));
    let (before, _) = processes_from(&exe, &home);
    assert!(before.is_some());
    releases.update(&exe).unwrap();
    assert_eq!(beside(&exe).len(), 2, "{:?}", beside(&exe));

    // The page of the agent is still there, and a new agent joins it.
    assert!(open.does("snapshot", json!({})).contains("Page: Form"));
    let mut new = Agent::start_from(&exe, &home, "codex", 60);
    new.does("open", json!({ "url": format!("{}/late", site()) }));
    assert_eq!(processes_from(&exe, &home).0, before);

    // The daemon of the old version ends after the last page closes.
    assert_eq!(retire(&home), json!({ "tabs": 2 }));
    open.does("close", json!({}));
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(processes_from(&exe, &home).0, before);
    new.does("close", json!({}));
    let started = Instant::now();
    while processes_from(&exe, &home).0 == before {
        assert!(started.elapsed() < Duration::from_secs(15));
        thread::sleep(Duration::from_millis(100));
    }

    // Both go on with the next one, which runs from the new file.
    for agent in [&mut open, &mut new] {
        agent.does("open", json!({ "url": format!("{}/form", site()) }));
    }
    let after = processes_from(&exe, &home).0;
    assert!(after.is_some() && after != before);
    open.end();
    new.end();
    let said = order_from(&exe, &home, &["stop"]);
    assert!(said.contains("se detuvo"), "{said}");
    let _ = std::fs::remove_dir_all(&home);
}
