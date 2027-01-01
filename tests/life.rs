//! How the daemon and its browser come and go.
#![cfg(windows)]

mod common;

use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use browser_skynnet::link::{read_line, send, user_sid, Link, PROTOCOL};
use browser_skynnet::place::Place;
use common::*;
use serde_json::json;
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use tokio::runtime::Runtime;

fn at(path: &str) -> serde_json::Value {
    json!({ "url": format!("{}{path}", site()) })
}

/// Waits for `done`, at most `seconds`.
fn soon(seconds: u64, done: impl Fn() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(seconds) {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    done()
}

/// Which of `processes` still run, by name.
fn alive<'a>(processes: impl IntoIterator<Item = &'a u32>) -> Vec<String> {
    let running = running();
    processes
        .into_iter()
        .filter_map(|id| running.get(id).map(|(_, name)| format!("{name} {id}")))
        .collect()
}

#[test]
fn a_session_outlives_the_daemon() {
    let home = home("session");
    let _daemon = Daemon(home.clone());
    let mut agent = Agent::start(&home, "claude-code");
    agent.does("open", at("/sign-in"));
    let said = order(&home, &["stop"]);
    assert!(said.contains("se detuvo"), "{said}");
    assert_eq!(processes(&home), (None, None));

    // The same agent goes on, with a new daemon.
    let page = agent.does("open", at("/who"));
    assert!(page.contains("You are session=duck"), "{page}");
}

#[test]
fn it_ends_when_nobody_needs_it_and_leaves_nothing() {
    let home = home("idle");
    let mut agent = Agent::start_with(&home, "claude-code", 1);
    agent.does("open", at("/form"));
    let (daemon, browser) = processes(&home);
    let all: Vec<u32> = family(browser.unwrap()).into_iter().chain(daemon).collect();
    assert!(all.len() > 2, "{all:?}");
    agent.end();
    assert!(soon(25, || alive(&all).is_empty()), "{:?}", alive(&all));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn the_browser_ends_with_a_daemon_that_is_killed() {
    let home = home("killed");
    let mut agent = Agent::start(&home, "claude-code");
    agent.does("open", at("/form"));
    let (daemon, browser) = processes(&home);
    let all = family(browser.unwrap());
    let killed = Command::new("taskkill")
        .args(["/F", "/PID", &daemon.unwrap().to_string()])
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(killed.success());
    assert!(soon(25, || alive(&all).is_empty()), "{:?}", alive(&all));

    // The agent is told, and can go on.
    let lost = agent.try_use("snapshot", json!({}));
    assert!(lost.is_err(), "{lost:?}");
    let page = agent.does("open", at("/form"));
    assert!(page.contains("Page: Form"));
    let _daemon = Daemon(home);
}

#[test]
fn agents_that_start_together_share_one_browser() {
    let home = home("together");
    let _daemon = Daemon(home.clone());
    let agents: Vec<_> = ["claude-code", "codex", "gemini-cli"]
        .into_iter()
        .zip(["/form", "/late", "/tabs"])
        .map(|(name, path)| {
            let home = home.clone();
            thread::spawn(move || {
                let mut agent = Agent::start(&home, name);
                agent.does("open", at(path));
                (agent, path)
            })
        })
        .collect();
    let agents: Vec<_> = agents
        .into_iter()
        .map(|agent| agent.join().unwrap())
        .collect();
    let status = order(&home, &["status"]);
    assert!(status.contains("Agentes:    3"), "{status}");
    assert!(status.contains("Pestañas:   3"), "{status}");
    for (mut agent, path) in agents {
        let list = agent.does("tabs", json!({}));
        assert_eq!(list.matches("(current)").count(), 1, "{list}");
        assert_eq!(list.matches("http://").count(), 1, "{list}");
        assert!(list.contains(path), "{list}");
    }
}

#[test]
fn agents_wait_while_the_user_signs_in() {
    let home = home("paused");
    let _daemon = Daemon(home.clone());
    let mut agent = Agent::start(&home, "claude-code");
    agent.does("open", at("/form"));

    let paused = pause(&home);
    // The profile is free: no browser has it.
    assert_eq!(processes(&home).1, None);
    let waits = agent.try_use("open", at("/form")).unwrap_err();
    assert!(waits.contains("signing in"), "{waits}");
    drop(paused);
    assert!(soon(5, || order(&home, &["status"]).contains("Proceso")));
    thread::sleep(Duration::from_millis(100));
    agent.does("open", at("/form"));
}

#[test]
fn an_update_waits_for_the_user_who_signs_in() {
    let home = home("retired");
    let _daemon = Daemon(home.clone());
    let mut agent = Agent::start(&home, "claude-code");
    agent.does("open", at("/form"));
    let paused = pause(&home);
    let daemon = processes(&home).0;
    assert!(daemon.is_some());
    assert_eq!(retire(&home), json!({ "tabs": 0 }));
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(processes(&home).0, daemon);

    // Then it ends, and the next one serves the same agent.
    drop(paused);
    assert!(soon(10, || processes(&home).0 != daemon));
    agent.does("open", at("/form"));
}

/// Keeps the browser closed until it is dropped, as `login` does.
fn pause(home: &Path) -> (Link<NamedPipeClient>, Runtime) {
    let runtime = Runtime::new().unwrap();
    let link = runtime.block_on(async {
        let pipe = Place::at(home.to_owned(), Duration::ZERO).pipe(&user_sid().unwrap());
        let mut link = Link::new(ClientOptions::new().open(pipe).unwrap());
        send(
            &mut link.writer,
            &json!({ "link": "pause", "protocol": PROTOCOL }),
        )
        .await;
        read_line(&mut link.reader).await.unwrap();
        assert!(read_line(&mut link.reader)
            .await
            .unwrap()
            .contains("paused"));
        link
    });
    (link, runtime)
}
