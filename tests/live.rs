//! The live view, as Terminal_Duck uses it.
#![cfg(windows)]

mod common;

use std::path::Path;
use std::time::Duration;

use browser_skynnet::link::{read_line, send, user_sid, Link};
use browser_skynnet::place::Place;
use browser_skynnet::view::{FRAME, JSON, PROTOCOL};
use common::*;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use tokio::runtime::Runtime;
use tokio::time::timeout;

struct Viewer {
    runtime: Runtime,
    link: Link<NamedPipeClient>,
}

/// A frame: its tab, its width and the picture.
type Seen = (u32, u32, Vec<u8>);

enum Packet {
    Json(Value),
    Frame { tab: u32, width: u32, jpeg: Vec<u8> },
}

impl Viewer {
    fn connect(home: &Path) -> Self {
        let runtime = Runtime::new().unwrap();
        let pipe = Place::at(home.to_owned(), Duration::ZERO).pipe(&user_sid().unwrap());
        let link = runtime.block_on(async {
            let mut link = Link::new(ClientOptions::new().open(pipe).unwrap());
            send(&mut link.writer, &json!({ "link": "view" })).await;
            let hello: Value =
                serde_json::from_str(&read_line(&mut link.reader).await.unwrap()).unwrap();
            assert_eq!(hello["view"], PROTOCOL);
            link
        });
        Self { runtime, link }
    }

    fn say(&mut self, what: Value) {
        assert!(self.runtime.block_on(send(&mut self.link.writer, &what)));
    }

    /// The next packet, if one comes in time.
    fn next(&mut self, wait: u64) -> Option<Packet> {
        let reader = &mut self.link.reader;
        self.runtime.block_on(async {
            let kind = timeout(Duration::from_millis(wait), reader.read_u8())
                .await
                .ok()?
                .unwrap();
            let length = reader.read_u32_le().await.unwrap();
            let mut rest = vec![0; length as usize];
            reader.read_exact(&mut rest).await.unwrap();
            let number = |at: usize| u32::from_le_bytes(rest[at..at + 4].try_into().unwrap());
            Some(match kind {
                JSON => Packet::Json(serde_json::from_slice(&rest).unwrap()),
                FRAME => Packet::Frame {
                    tab: number(0),
                    width: number(4),
                    jpeg: rest[12..].to_vec(),
                },
                other => panic!("{other}"),
            })
        })
    }

    /// Whether a frame comes, however slow the computer is.
    fn sees(&mut self) -> bool {
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_secs(8) {
            if let Some(Packet::Frame { .. }) = self.next(1000) {
                return true;
            }
        }
        false
    }

    /// What comes in `wait` milliseconds: messages, and frames.
    fn during(&mut self, wait: u64) -> (Vec<Value>, Vec<Seen>) {
        let end = std::time::Instant::now() + Duration::from_millis(wait);
        let (mut said, mut frames) = (Vec::new(), Vec::new());
        while let Some(left) = end
            .checked_duration_since(std::time::Instant::now())
            .filter(|left| !left.is_zero())
        {
            match self.next(left.as_millis() as u64 + 1) {
                Some(Packet::Json(json)) => said.push(json),
                Some(Packet::Frame { tab, width, jpeg }) => frames.push((tab, width, jpeg)),
                None => break,
            }
        }
        (said, frames)
    }
}

fn tabs(said: &[Value]) -> &Vec<Value> {
    said.iter()
        .rev()
        .find_map(|json| json["tabs"].as_array())
        .expect("no tabs were told")
}

#[test]
fn whoever_watches_sees_the_agent_work() {
    let home = home("live");
    let _daemon = Daemon(home.clone());
    let mut agent = Agent::start(&home, "claude-code");
    let page = agent.does("open", json!({ "url": format!("{}/moves", site()) }));

    let mut viewer = Viewer::connect(&home);
    let (said, frames) = viewer.during(400);
    let tab = &tabs(&said)[0];
    assert_eq!(tab["title"], "Moves");
    assert_eq!(tab["agent"]["name"], "Claude Code");
    assert_eq!(tab["agent"]["process"], agent.process());
    assert_eq!(tab["stopped"], false);
    assert!(frames.is_empty(), "nobody asked for frames yet");
    let id = tab["id"].as_u64().unwrap() as u32;

    viewer.say(json!({ "do": "watch", "tab": id }));
    assert!(viewer.sees(), "no first frame");
    let (_, frames) = viewer.during(1500);
    // The page moves all the time: there is video, but no more than needed.
    assert!((2..=24).contains(&frames.len()), "{} frames", frames.len());
    for (tab, width, jpeg) in &frames {
        assert_eq!((*tab, *width), (id, 1280));
        assert_eq!(jpeg[..2], [0xff, 0xd8]);
    }

    agent.does("click", json!({ "ref": reference(&page, "Press") }));
    let (said, _) = viewer.during(300);
    let pointer = said
        .iter()
        .find_map(|json| json.get("pointer"))
        .expect("no pointer");
    assert_eq!(pointer["tab"], id);
    assert_eq!(pointer["click"], true);
    assert!(pointer["x"].as_f64().unwrap() > 0.0);
    let tab = &tabs(&said)[0];
    assert_eq!(tab["doing"], json!({ "what": "click", "on": "Press" }));
    assert_eq!(tab["busy"], false);

    // Every step is told, in order, and never what was typed.
    let mut late = Viewer::connect(&home);
    let (said, _) = late.during(400);
    let steps: Vec<_> = said
        .iter()
        .filter_map(|json| json["steps"].as_array())
        .flatten()
        .map(|step| {
            (
                step["number"].as_u64().unwrap(),
                step["doing"]["what"].clone(),
            )
        })
        .collect();
    assert_eq!(steps, [(1, json!("open")), (2, json!("click"))]);
    agent.does("snapshot", json!({}));
    let (said, _) = late.during(400);
    let steps: Vec<_> = said
        .iter()
        .filter_map(|json| json["steps"].as_array())
        .flatten()
        .collect();
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!(steps[0]["number"], 3);
    assert_eq!(steps[0]["agent"]["name"], "Claude Code");
    drop(late);

    viewer.say(json!({ "do": "unwatch" }));
    viewer.during(300);
    let (_, frames) = viewer.during(500);
    assert!(frames.is_empty(), "{} frames nobody wants", frames.len());

    // The user stops the agent, and lets it go on.
    viewer.say(json!({ "do": "stop", "tab": id }));
    let (said, _) = viewer.during(200);
    assert_eq!(tabs(&said)[0]["stopped"], true);
    let stopped = agent.try_use("snapshot", json!({})).unwrap_err();
    assert!(stopped.contains("The user stopped you"), "{stopped}");
    viewer.say(json!({ "do": "resume", "tab": id }));
    viewer.during(200);
    agent.does("snapshot", json!({}));

    viewer.say(json!({ "do": "close", "tab": id }));
    let (said, _) = viewer.during(500);
    assert!(tabs(&said).is_empty());
    let gone = agent.try_use("snapshot", json!({})).unwrap_err();
    assert!(gone.contains("no tab open"), "{gone}");
}

#[test]
fn a_still_page_is_seen_right_away() {
    let home = home("still");
    let _daemon = Daemon(home.clone());
    let mut agent = Agent::start(&home, "codex");
    agent.does("open", json!({ "url": format!("{}/form", site()) }));
    let mut viewer = Viewer::connect(&home);
    let (said, _) = viewer.during(200);
    let id = tabs(&said)[0]["id"].clone();
    viewer.say(json!({ "do": "watch", "tab": id }));
    assert!(viewer.sees(), "no first frame");

    // A second viewer gets its first frame too, though nothing moves.
    let mut second = Viewer::connect(&home);
    second.say(json!({ "do": "watch", "tab": id }));
    assert!(second.sees(), "no first frame");
}

#[test]
fn a_page_nobody_uses_rests_until_someone_does() {
    let home = home("rests");
    let _daemon = Daemon(home.clone());
    let mut agent = Agent::start(&home, "claude-code");
    let page = agent.does("open", json!({ "url": format!("{}/rests", site()) }));
    assert!(!page.contains("hidden"), "{page}");
    let mut viewer = Viewer::connect(&home);
    viewer.during(8000);

    // It wakes for its agent, which works in it as ever.
    let page = agent.does("click", json!({ "ref": reference(&page, "Press") }));
    assert!(page.contains("Seen: hidden visible pressed"), "{page}");

    // And for who watches, as long as they do.
    let (said, _) = viewer.during(8000);
    let id = tabs(&said)[0]["id"].clone();
    viewer.say(json!({ "do": "watch", "tab": id }));
    assert!(
        !viewer.during(7000).1.is_empty(),
        "no frame of a resting page"
    );
    let page = agent.does("snapshot", json!({}));
    assert_eq!(page.matches("hidden").count(), 2, "{page}");

    // An agent that ended leaves its page for a while, and it says so.
    assert_eq!(tabs(&said)[0]["agent"]["left"], false);
    agent.end();
    let (said, _) = viewer.during(500);
    assert_eq!(tabs(&said)[0]["agent"]["left"], true);
}
