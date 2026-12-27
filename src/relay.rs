//! The program an agent starts as its MCP server: `browser-skynnet mcp`.
//!
//! Most of the agents that start it never browse, so it does little: it says
//! which tools there are by itself, and only joins the daemon (or starts it)
//! when the agent uses one.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{BufReader, Stdout};
use tokio::net::windows::named_pipe::NamedPipeClient;
use tokio::sync::{mpsc, Mutex};

use crate::link::{self, Link};
use crate::mcp::{self, Action, Answer, Conversation, Reply};
use crate::place::Place;

/// How long the calls under way may take once the agent closed its side.
const LAST_CALLS: Duration = Duration::from_secs(30);

struct Call {
    id: Value,
    action: Action,
    agent: String,
}

/// Runs until the agent closes its side. Returns the exit code.
pub fn run() -> i32 {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let (Ok(runtime), Ok(place)) = (runtime, Place::find()) else {
        eprintln!("browser-skynnet cannot start");
        return 1;
    };
    runtime.block_on(talk(place));
    // The thread that reads from the agent may still wait for it.
    runtime.shutdown_background();
    0
}

async fn talk(place: Place) {
    let mut from_agent = BufReader::new(tokio::io::stdin());
    let to_agent = Arc::new(Mutex::new(tokio::io::stdout()));
    let (calls, called) = mpsc::unbounded_channel();
    // Apart, so a page that takes long does not keep a ping waiting.
    let working = tokio::spawn(work(place, called, to_agent.clone()));
    let mut conversation = Conversation::default();
    while let Some(line) = link::read_line(&mut from_agent).await {
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Value>(&line) {
            Ok(message) => conversation.hear(&message),
            Err(_) => Answer::Now(mcp::parse_error()),
        };
        match answer {
            Answer::Nothing => {}
            Answer::Now(answer) => {
                if !link::send(&mut *to_agent.lock().await, &answer).await {
                    return;
                }
            }
            Answer::Call { id, action } => {
                let agent = conversation.agent().to_owned();
                let _ = calls.send(Call { id, action, agent });
            }
        }
    }
    drop(calls);
    let _ = tokio::time::timeout(LAST_CALLS, working).await;
}

/// Makes the calls, one after another: a click counts on what was typed
/// before it.
async fn work(
    place: Place,
    mut called: mpsc::UnboundedReceiver<Call>,
    to_agent: Arc<Mutex<Stdout>>,
) {
    let mut daemon = None;
    while let Some(Call { id, action, agent }) = called.recv().await {
        let result = hand_on(&place, &mut daemon, &action, &agent)
            .await
            .unwrap_or_else(|problem| mcp::tool_result(Reply::Failed(problem)));
        if !link::send(&mut *to_agent.lock().await, &mcp::result(id, result)).await {
            break;
        }
    }
}

/// Has the daemon do `action`, and gives back its result.
async fn hand_on(
    place: &Place,
    daemon: &mut Option<Link<NamedPipeClient>>,
    action: &Action,
    agent: &str,
) -> Result<Value, String> {
    let (name, arguments) = mcp::to_call(action);
    let call = json!({ "name": name, "arguments": arguments });
    // A link left from a daemon that ended breaks when it is written to:
    // nothing was done, so it is safe to ask another one.
    let sent = match daemon.as_mut() {
        Some(link) => link::send(&mut link.writer, &call).await,
        None => false,
    };
    if !sent {
        let link = daemon.insert(link::reach(place, "tools", agent).await?);
        if !link::send(&mut link.writer, &call).await {
            *daemon = None;
            return Err("The browser cannot be reached now. Try again.".to_owned());
        }
    }
    let answer = match daemon.as_mut() {
        Some(link) => link::read_line(&mut link.reader).await,
        None => None,
    };
    answer
        .and_then(|line| serde_json::from_str(&line).ok())
        .ok_or_else(|| {
            *daemon = None;
            "The browser stopped before it answered, and your tabs are gone. What you asked may have been done or not: check before you repeat it.".to_owned()
        })
}
