//! The program that owns the browser, one for each user: it waits for links
//! at its pipe and ends when nobody has used it for a while.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::sync::Notify;

use crate::engine::{Engine, Who};
use crate::link::{self, Link, Security, PROTOCOL, VERSION};
use crate::mcp::{self, Reply};
use crate::place::Place;
use crate::view;

/// How often a daemon that has to retire looks if it can.
const RETIRE_LOOK: Duration = Duration::from_secs(1);

/// What the links say about the end of the daemon.
#[derive(Default)]
struct End {
    now: Notify,
    /// The links that keep the browser closed: the user is signing in.
    pauses: AtomicUsize,
}

/// Runs until nobody needs it. Returns the exit code.
pub fn run() -> i32 {
    let place = match Place::find() {
        Ok(place) => place,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    if let Err(error) = std::fs::create_dir_all(&place.home) {
        eprintln!("{}: {error}", place.home.display());
        return 1;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build();
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(error) => {
            place.log(&format!("did not start: {error}"));
            return 1;
        }
    };
    let code = match runtime.block_on(serve(place.clone())) {
        Ok(()) => 0,
        Err(error) => {
            place.log(&format!("stopped: {error}"));
            1
        }
    };
    runtime.shutdown_background();
    code
}

async fn serve(place: Place) -> Result<(), String> {
    let security = Security::for_this_user()?;
    let name = place.pipe(&link::user_sid()?);
    let Ok(mut waiting) = link::instance(&name, &security, true) else {
        // Another daemon was faster: it serves whoever started this one.
        return Ok(());
    };
    place.log(&format!("daemon {VERSION} started"));
    let engine = Engine::new(place.clone());
    let end = Arc::new(End::default());
    let idle = engine.tend();
    tokio::pin!(idle);
    let mut links = 0u64;
    loop {
        tokio::select! {
            connected = waiting.connect() => {
                let next = link::instance(&name, &security, false)
                    .map_err(|error| error.to_string())?;
                let pipe = std::mem::replace(&mut waiting, next);
                if connected.is_ok() {
                    links += 1;
                    tokio::spawn(answer(engine.clone(), place.clone(), pipe, links, end.clone()));
                }
            }
            () = &mut idle => break,
            () = end.now.notified() => break,
        }
    }
    // The pipe stays until the browser let go of its profile: a new daemon
    // cannot start before.
    engine.close_browser().await;
    place.log("daemon ended");
    Ok(())
}

/// Serves one link, whatever it is for.
async fn answer(engine: Arc<Engine>, place: Place, pipe: NamedPipeServer, id: u64, end: Arc<End>) {
    let process = link::client_process(&pipe);
    let mut link = Link::new(pipe);
    let Some(hello) = link::read_line(&mut link.reader)
        .await
        .and_then(|line| serde_json::from_str::<Value>(&line).ok())
    else {
        return;
    };
    let greeting = json!({ "version": VERSION, "protocol": PROTOCOL, "view": view::PROTOCOL });
    if !link::send(&mut link.writer, &greeting).await {
        return;
    }
    let what = hello["link"].as_str().unwrap_or_default();
    let same = hello["protocol"] == PROTOCOL;
    match what {
        "tools" if same => {
            let (name, colour) = mcp::agent_look(hello["agent"].as_str().unwrap_or_default());
            let who = Who {
                conversation: id,
                name,
                colour,
                process,
            };
            engine.enter();
            tools(&engine, &mut link, &who).await;
            engine.leave(id);
        }
        "view" => view::serve(engine, link, id).await,
        "status" => {
            let mut status = engine.status().await;
            status["version"] = VERSION.into();
            link::send(&mut link.writer, &status).await;
        }
        "stop" => {
            link::send(&mut link.writer, &json!({ "stopping": true })).await;
            end.now.notify_one();
        }
        "retire" => {
            let tabs = open_tabs(&engine).await;
            link::send(&mut link.writer, &json!({ "tabs": tabs })).await;
            drop(link);
            while open_tabs(&engine).await > 0 || end.pauses.load(Ordering::Relaxed) > 0 {
                tokio::time::sleep(RETIRE_LOOK).await;
            }
            place.log("a new version is installed");
            end.now.notify_one();
        }
        "pause" if same => {
            end.pauses.fetch_add(1, Ordering::Relaxed);
            engine.pause().await;
            if link::send(&mut link.writer, &json!({ "paused": true })).await {
                // Until the other side hangs up.
                let _ = link.reader.read_u8().await;
            }
            engine.resume();
            end.pauses.fetch_sub(1, Ordering::Relaxed);
        }
        _ => {}
    }
}

async fn open_tabs(engine: &Engine) -> u64 {
    engine.status().await["tabs"].as_u64().unwrap_or(0)
}

/// One agent's calls, in the order it makes them.
async fn tools(engine: &Arc<Engine>, link: &mut Link<NamedPipeServer>, who: &Who) {
    while let Some(line) = link::read_line(&mut link.reader).await {
        let call = serde_json::from_str::<Value>(&line).unwrap_or_default();
        let name = call["name"].as_str().unwrap_or_default();
        let reply = match mcp::parse_action(name, &call["arguments"]) {
            Ok(action) => engine.act(who, action).await,
            Err(problem) => Reply::Failed(problem),
        };
        if !link::send(&mut link.writer, &mcp::tool_result(reply)).await {
            break;
        }
    }
}
