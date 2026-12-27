//! The DevTools protocol, over two private pipes: JSON messages with a zero
//! byte after each. There is no port, so no other program can join.
//!
//! The pipes are read and written by a thread each, because anonymous pipes
//! only block; everyone else waits without holding a thread.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, watch};

/// How long the browser may take to answer one command.
const TIMEOUT: Duration = Duration::from_secs(15);

/// Something that happened in the browser.
#[derive(Debug)]
pub struct Event {
    /// The page it happened in, or none for the browser itself.
    pub session: Option<String>,
    pub method: String,
    pub params: Value,
}

type Answer = oneshot::Sender<Result<Value, String>>;

/// Who waits for each answer, and the page it asked.
type Waiting = HashMap<u64, (Option<String>, Answer)>;

/// A command that was sent, and its answer to come.
pub struct Sent<'a> {
    cdp: &'a Cdp,
    id: u64,
    answer: oneshot::Receiver<Result<Value, String>>,
}

impl Sent<'_> {
    pub async fn answer(self) -> Result<Value, String> {
        match tokio::time::timeout(TIMEOUT, self.answer).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err("the page or the browser closed".to_owned()),
            Err(_) => {
                if let Some(waiting) = self.cdp.waiting().as_mut() {
                    waiting.remove(&self.id);
                }
                Err("the page did not answer in time".to_owned())
            }
        }
    }
}

/// A connection to a browser.
pub struct Cdp {
    next: AtomicU64,
    /// `None` once the browser is gone.
    waiting: Arc<Mutex<Option<Waiting>>>,
    out: std::sync::mpsc::Sender<Vec<u8>>,
    closed: watch::Receiver<bool>,
}

impl Cdp {
    /// Talks through `to_browser` and `from_browser`. The events come through
    /// the receiver, which ends when the browser does.
    pub fn connect(
        mut to_browser: File,
        from_browser: File,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<Event>) {
        let (out, messages) = std::sync::mpsc::channel::<Vec<u8>>();
        let (events, heard) = mpsc::unbounded_channel();
        let (gone, closed) = watch::channel(false);
        let waiting = Arc::new(Mutex::new(Some(Waiting::new())));

        thread::spawn(move || {
            for message in messages {
                if to_browser.write_all(&message).is_err() {
                    break;
                }
            }
        });
        let answers = waiting.clone();
        thread::spawn(move || {
            let mut reader = BufReader::with_capacity(64 * 1024, from_browser);
            let mut bytes = Vec::new();
            loop {
                bytes.clear();
                match reader.read_until(0, &mut bytes) {
                    Ok(read) if read > 0 && bytes.last() == Some(&0) => {}
                    _ => break,
                }
                bytes.pop();
                if let Ok(message) = serde_json::from_slice::<Value>(&bytes) {
                    deliver(message, &answers, &events);
                }
            }
            // Whoever waits for an answer is told: the senders are dropped.
            drop(
                answers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take(),
            );
            let _ = gone.send(true);
        });
        let cdp = Arc::new(Self {
            next: AtomicU64::new(1),
            waiting,
            out,
            closed,
        });
        (cdp, heard)
    }

    /// Whether the browser is gone.
    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Waits until the browser is gone.
    pub async fn closed(&self) {
        let mut closed = self.closed.clone();
        let _ = closed.wait_for(|closed| *closed).await;
    }

    /// Sends `method` to the page `session`, or to the browser, and waits for
    /// its answer.
    pub async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.send(session, method, params)?.answer().await
    }

    /// Sends `method` to the page `session`, or to the browser. Its answer
    /// can be waited for later, with others under way.
    pub fn send(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Sent<'_>, String> {
        let (sender, answer) = oneshot::channel();
        let id = self.write(session, method, params, Some(sender))?;
        Ok(Sent {
            cdp: self,
            id,
            answer,
        })
    }

    /// The page `session` is gone: whoever waits for it stops waiting.
    pub fn abandon(&self, session: &str) {
        if let Some(waiting) = self.waiting().as_mut() {
            waiting.retain(|_, (page, _)| page.as_deref() != Some(session));
        }
    }

    fn waiting(&self) -> std::sync::MutexGuard<'_, Option<Waiting>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends `method` without waiting for what it answers.
    pub fn tell(&self, session: Option<&str>, method: &str, params: Value) {
        let _ = self.write(session, method, params, None);
    }

    fn write(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        sender: Option<Answer>,
    ) -> Result<u64, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        {
            let mut waiting = self.waiting();
            let waiting = waiting.as_mut().ok_or("the browser closed")?;
            if let Some(sender) = sender {
                waiting.insert(id, (session.map(str::to_owned), sender));
            }
        }
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        self.out
            .send(bytes)
            .map_err(|_| "the browser closed".to_owned())?;
        Ok(id)
    }
}

/// Hands an answer to whoever waits for it, and an event to everyone.
fn deliver(
    mut message: Value,
    waiting: &Mutex<Option<Waiting>>,
    events: &mpsc::UnboundedSender<Event>,
) {
    if let Some(id) = message.get("id").and_then(Value::as_u64) {
        let sender = waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
            .and_then(|waiting| waiting.remove(&id));
        if let Some((_, sender)) = sender {
            let _ = sender.send(match message.pointer("/error/message") {
                Some(problem) => Err(problem.as_str().unwrap_or("it failed").to_owned()),
                None => Ok(message["result"].take()),
            });
        }
        return;
    }
    if let Some(method) = message.get("method").and_then(Value::as_str) {
        let _ = events.send(Event {
            method: method.to_owned(),
            session: message
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_owned),
            params: message["params"].take(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_and_events_go_where_they_belong() {
        let (sender, mut answer) = oneshot::channel();
        let (failing, mut failure) = oneshot::channel();
        let waiting = Mutex::new(Some(Waiting::from([
            (7, (None, sender)),
            (8, (None, failing)),
        ])));
        let (events, mut heard) = mpsc::unbounded_channel();

        deliver(json!({ "id": 7, "result": { "a": 1 } }), &waiting, &events);
        assert_eq!(answer.try_recv().unwrap(), Ok(json!({ "a": 1 })));
        deliver(
            json!({ "id": 8, "error": { "code": -1, "message": "no such page" } }),
            &waiting,
            &events,
        );
        assert_eq!(failure.try_recv().unwrap(), Err("no such page".to_owned()));
        // An answer nobody waits for is dropped.
        deliver(json!({ "id": 99, "result": {} }), &waiting, &events);
        assert!(heard.try_recv().is_err());

        deliver(
            json!({ "method": "Page.x", "sessionId": "S", "params": { "b": 2 } }),
            &waiting,
            &events,
        );
        let event = heard.try_recv().unwrap();
        assert_eq!(event.method, "Page.x");
        assert_eq!(event.session.as_deref(), Some("S"));
        assert_eq!(event.params["b"], 2);
    }
}
