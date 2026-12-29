//! Agents that use pages, all at once and with one daemon: that they do not
//! get in each other's way is part of the test.
#![cfg(windows)]

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use serde_json::json;

/// The daemon every test of this file uses. The last one to end leaves it to
/// end by itself, soon.
fn shared() -> &'static std::path::Path {
    static HOME: OnceLock<std::path::PathBuf> = OnceLock::new();
    HOME.get_or_init(|| home("pages"))
}

fn agent(name: &str) -> Agent {
    Agent::start_with(shared(), name, 6)
}

fn at(path: &str) -> serde_json::Value {
    json!({ "url": format!("{}{path}", site()) })
}

#[test]
fn a_form_is_filled_and_sent() {
    let mut agent = agent("claude-code");
    let page = agent.does("open", at("/form"));
    assert!(page.contains("text field \"Name\" value=\"old\""), "{page}");
    // A password is never read.
    assert!(
        page.contains("password field \"Secret\" (filled)"),
        "{page}"
    );
    assert!(!page.contains("hunter2"), "{page}");
    assert!(page.contains("options: Apple | Pear | Pineapple"), "{page}");

    let page = agent.does(
        "type",
        json!({ "ref": reference(&page, "\"Name\""), "text": "Ana Pérez" }),
    );
    assert!(page.contains("value=\"Ana Pérez\""), "{page}");
    let wrong = agent
        .try_use(
            "type",
            json!({ "ref": reference(&page, "\"Fruit\""), "text": "Melon" }),
        )
        .unwrap_err();
    assert!(wrong.contains("Apple | Pear | Pineapple"), "{wrong}");
    let page = agent.does(
        "type",
        json!({ "ref": reference(&page, "\"Fruit\""), "text": "pear" }),
    );
    let page = agent.does(
        "type",
        json!({ "ref": reference(&page, "\"Day\""), "text": "2026-12-31" }),
    );
    let page = agent.does("click", json!({ "ref": reference(&page, "\"Agree\"") }));
    assert!(page.contains("\"Agree\" (checked)"), "{page}");
    let page = agent.does("click", json!({ "ref": reference(&page, "\"Send\"") }));
    assert!(page.contains("Received"), "{page}");
    assert!(
        page.contains("name=Ana+P%C3%A9rez&secret=hunter2&fruit=p&day=2026-12-31&agree=on"),
        "{page}"
    );

    let page = agent.does("back", json!({}));
    assert!(page.contains("Page: Form"), "{page}");
    let page = agent.does(
        "type",
        json!({ "ref": reference(&page, "\"Name\""), "text": "Luis", "submit": true }),
    );
    assert!(page.contains("name=Luis"), "{page}");
}

#[test]
fn three_tabs_work_at_once() {
    let mut agent = agent("codex");
    for path in ["/moves", "/form", "/late"] {
        agent.does("open", at(path));
    }
    let list = agent.does("tabs", json!({}));
    let ids: Vec<u32> = list
        .lines()
        .filter_map(|line| {
            line.strip_prefix("Tab ")?
                .split([' ', ':'])
                .next()?
                .parse()
                .ok()
        })
        .collect();
    assert_eq!(ids.len(), 3, "{list}");
    assert!(
        list.contains(&format!("Tab {} (current)", ids[2])),
        "{list}"
    );
    // The first tab, which is behind the others, is seen and clicked.
    let page = agent.does("tabs", json!({ "select": ids[0] }));
    assert!(page.contains("Page: Moves"), "{page}");
    assert!(agent.picture().len() > 1000);
    let page = agent.does("click", json!({ "ref": reference(&page, "\"Press\"") }));
    assert!(page.contains("Page: pressed"), "{page}");

    let closed = agent.does("close", json!({}));
    assert!(
        closed.contains(&format!("Your current tab is {}", ids[2])),
        "{closed}"
    );
    let not_mine = agent
        .try_use("tabs", json!({ "select": 9999 }))
        .unwrap_err();
    assert!(not_mine.contains("no tab 9999"), "{not_mine}");
}

#[test]
fn new_windows_become_tabs_of_the_agent() {
    let mut agent = agent("gemini-cli");
    let page = agent.does("open", at("/tabs"));
    let opened = agent.does("click", json!({ "ref": reference(&page, "New tab link") }));
    assert!(opened.contains("opened in a new tab"), "{opened}");
    assert!(opened.contains("from=link"), "{opened}");
    assert!(agent.picture().len() > 1000);

    agent.does("close", json!({}));
    let page = agent.does("snapshot", json!({}));
    let opened = agent.does(
        "click",
        json!({ "ref": reference(&page, "New window button") }),
    );
    assert!(opened.contains("from=script"), "{opened}");
}

#[test]
fn a_page_is_read_once_its_content_is_there() {
    let mut agent = agent("opencode");
    let page = agent.does("open", at("/late"));
    assert!(page.contains("Nothing yet"));
    let page = agent.does("click", json!({ "ref": reference(&page, "Load") }));
    assert!(page.contains("It came later"), "{page}");
}

#[test]
fn text_only_goes_into_fields() {
    let mut agent = agent("claude-code");
    let mut page = agent.does("open", at("/fields"));
    let mut refused = |page: &str, name: &str| {
        agent
            .try_use(
                "type",
                json!({ "ref": reference(page, name), "text": "duck", "submit": true }),
            )
            .unwrap_err()
    };
    // Nothing is pressed when it cannot be a field.
    for name in ["\"Leave\"", "\"Press\"", "\"Tick\""] {
        let wrong = refused(&page, name);
        assert!(wrong.contains("is not a field"), "{wrong}");
    }
    // These look like one, and take nothing.
    for name in ["\"Fixed\"", "\"Choose\""] {
        let wrong = refused(&page, name);
        assert!(wrong.contains("nothing was typed"), "{wrong}");
    }
    page = agent.does("snapshot", json!({}));
    assert!(page.contains("Page: opened"), "{page}");
    assert!(page.contains("/fields"), "{page}");
    assert!(page.contains("\"Tick\" (not checked)"), "{page}");
    assert!(page.contains("value=\"stays\""), "{page}");

    for (name, text) in [
        ("\"Note\"", "new note"),
        ("\"Long\"", "new text"),
        ("\"Deep\"", "new depth"),
    ] {
        page = agent.does(
            "type",
            json!({ "ref": reference(&page, name), "text": text }),
        );
        assert!(page.contains(text), "{page}");
    }
    assert!(!page.contains("old"), "{page}");
}

#[test]
fn what_is_covered_is_not_clicked() {
    let mut agent = agent("copilot");
    let page = agent.does("open", at("/cover"));
    let covered = agent
        .try_use("click", json!({ "ref": reference(&page, "Under") }))
        .unwrap_err();
    assert!(covered.contains("on top of it (\"Accept\")"), "{covered}");
    let page = agent.does("click", json!({ "ref": reference(&page, "Accept") }));
    let page = agent.does("click", json!({ "ref": reference(&page, "Under") }));
    assert!(page.contains("Page: clicked"), "{page}");
}

#[test]
fn a_page_cannot_spoil_how_it_is_read() {
    let mut agent = agent("mystery");
    let page = agent.does("open", at("/shadow"));
    let page = agent.does("click", json!({ "ref": reference(&page, "Inside") }));
    assert!(page.contains("Page: reached"), "{page}");
}

#[test]
fn a_long_page_is_read_in_parts() {
    let mut agent = agent("claude-code");
    let page = agent.does("open", at("/long"));
    assert!(page.contains("200 more elements further down"), "{page}");
    assert!(!page.contains("THE END"));
    let from: usize = page
        .split("from=")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .unwrap()
        .parse()
        .unwrap();
    let rest = agent.does("snapshot", json!({ "from": from }));
    assert!(
        rest.contains("THE END") || rest.contains("more characters"),
        "{rest}"
    );
    let page = agent.does("scroll", json!({ "pages": 10 }));
    // What is listed starts from what is on screen.
    assert!(!page.contains("\"Link number 0\""), "{page}");
}

#[test]
fn only_web_pages_open() {
    let mut agent = agent("claude-code");
    for url in [
        "file:///C:/Windows/win.ini",
        "chrome://settings",
        "ms-settings:privacy",
    ] {
        let refused = agent.try_use("open", json!({ "url": url })).unwrap_err();
        assert!(refused.contains("not a web address"), "{refused}");
    }
    let refused = agent
        .try_use("open", json!({ "url": "http://127.0.0.1:1/" }))
        .unwrap_err();
    assert!(refused.contains("net::ERR_"), "{refused}");
}

#[test]
fn nothing_a_page_does_reaches_the_screen() {
    let mut agent = agent("claude-code");
    let mut page = agent.does("open", at("/nasty"));
    let (daemon, browser) = processes(shared());
    let (daemon, browser) = (daemon.unwrap(), browser.unwrap());
    let watching = Arc::new(AtomicBool::new(true));
    let still = watching.clone();
    let watcher = thread::spawn(move || {
        let mut looks = 0;
        while still.load(Ordering::Relaxed) {
            let (seen, front) = on_screen();
            let mut ours = family(browser);
            ours.insert(daemon);
            assert!(!ours.contains(&front), "it took the focus");
            assert!(ours.is_disjoint(&seen), "it opened a window");
            looks += 1;
            thread::sleep(Duration::from_millis(40));
        }
        looks
    });

    page = agent.does("click", json!({ "ref": reference(&page, "\"Ask\"") }));
    assert!(page.contains("showed a dialog (confirm)"), "{page}");
    assert!(page.contains("Page: answer false"), "{page}");
    assert_eq!(page.matches("</page-content>").count(), 1, "{page}");
    page = agent.does("click", json!({ "ref": reference(&page, "\"Print\"") }));
    assert!(page.contains("Page: printed"), "{page}");
    let file = agent
        .try_use(
            "type",
            json!({ "ref": reference(&page, "Pick a file"), "text": "C:\\secret.txt" }),
        )
        .unwrap_err();
    assert!(file.contains("uploads nothing"), "{file}");
    page = agent.does("click", json!({ "ref": reference(&page, "Pick a file") }));
    assert!(page.contains("asked for a file"), "{page}");
    page = agent.does("click", json!({ "ref": reference(&page, "Program link") }));
    page = agent.does("click", json!({ "ref": reference(&page, "Download link") }));
    assert!(page.contains("offered to download \"tool.exe\""), "{page}");
    for (button, title) in [
        ("\"Notify\"", "notify denied"),
        ("\"Locate\"", "not located"),
        ("\"Full screen\"", ""),
        ("\"Passkey\"", ""),
    ] {
        page = agent.does("click", json!({ "ref": reference(&page, button) }));
        if !page.contains(title) {
            page = agent.does("wait", json!({ "seconds": 1 }));
        }
        assert!(page.contains(title), "{button}: {page}");
    }
    watching.store(false, Ordering::Relaxed);
    assert!(watcher.join().expect("the screen was touched") > 10);
}

#[test]
fn an_agent_that_never_browses_starts_nothing() {
    let home = home("quiet");
    let mut agent = Agent::start(&home, "claude-code");
    let tools = agent.ask("tools/list", json!({}));
    assert_eq!(tools["tools"].as_array().unwrap().len(), 12);
    assert_eq!(processes(&home), (None, None));
    let started = Instant::now();
    agent.end();
    assert!(started.elapsed() < Duration::from_secs(2));
}
