//! The live view: what the agents do, for a program that shows it.
//!
//! After the greeting (see `link.rs`), whoever watches sends one JSON object
//! per line:
//!
//! - `{"do":"watch","tab":3}`: send the frames of tab 3, and of no other.
//! - `{"do":"unwatch"}`: send no more frames.
//! - `{"do":"stop","tab":3}` and `{"do":"resume","tab":3}`: stop the agent of
//!   tab 3, or let it go on.
//! - `{"do":"close","tab":3}`: close tab 3.
//!
//! The daemon sends packets: a byte that says the kind, the length of the
//! rest in four bytes (little endian), and the rest.
//!
//! - Kind 1, JSON: `{"tabs":[…]}` when it connects and whenever they change,
//!   or `{"pointer":{"tab":3,"x":10,"y":20,"click":false,"ms":340}}`: the
//!   pointer goes there in that time, slow at both ends, or with `click` it
//!   presses there now. The agent of a tab is `left` when it ended and the
//!   tab is about to close. Also
//!   `{"steps":[{"number":7,"at":…,"tab":3,"agent":{…},"doing":{…}}]}`: what
//!   the agents did, the last ones when it connects and then each new one.
//! - Kind 2, a frame: the tab, the width and the height of the page in CSS
//!   pixels (four bytes each, little endian), and a JPEG.
//!
//! With nobody watching a tab there are no frames of it.

use std::sync::Arc;

use serde_json::{json, Value};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::sync::{broadcast, mpsc, watch};

use crate::engine::{Engine, Frame};
use crate::link::{read_line, Link};

/// The version of what is described above.
pub const PROTOCOL: u32 = 1;

pub const JSON: u8 = 1;
pub const FRAME: u8 = 2;

/// `json` as a packet.
pub fn json_packet(json: &Value) -> Vec<u8> {
    packet(JSON, &[json.to_string().as_bytes()])
}

/// `frame` as a packet.
pub fn frame_packet(frame: &Frame) -> Vec<u8> {
    packet(
        FRAME,
        &[
            &frame.tab.to_le_bytes(),
            &frame.width.to_le_bytes(),
            &frame.height.to_le_bytes(),
            &frame.jpeg,
        ],
    )
}

fn packet(kind: u8, parts: &[&[u8]]) -> Vec<u8> {
    let length: usize = parts.iter().map(|part| part.len()).sum();
    let mut out = Vec::with_capacity(length + 5);
    out.push(kind);
    out.extend((length as u32).to_le_bytes());
    for part in parts {
        out.extend(*part);
    }
    out
}

/// Serves the live view `id` until it hangs up.
pub async fn serve(engine: Arc<Engine>, link: Link<NamedPipeServer>, id: u64) {
    let Link {
        mut reader,
        mut writer,
    } = link;
    // Read apart: a line half read would be lost each time a frame comes.
    let (sender, mut asked) = mpsc::channel::<String>(16);
    let reading = tokio::spawn(async move {
        while let Some(line) = read_line(&mut reader).await {
            if sender.send(line).await.is_err() {
                break;
            }
        }
    });

    let mut changes = engine.changes();
    let mut pointers = engine.pointers();
    let (frames, mut frame) = watch::channel::<Option<Arc<Frame>>>(None);
    changes.mark_changed();
    let mut told = 0;
    loop {
        let packet = tokio::select! {
            line = asked.recv() => {
                let Some(line) = line else { break };
                let Ok(line) = serde_json::from_str::<Value>(&line) else { continue };
                obey(&engine, id, &line, &frames).await;
                continue;
            }
            Ok(()) = changes.changed() => {
                changes.mark_unchanged();
                let mut packets = json_packet(&engine.tabs());
                let (steps, last) = engine.steps(told);
                told = last;
                if !steps.is_empty() {
                    packets.extend(json_packet(&json!({ "steps": steps })));
                }
                packets
            }
            Ok(()) = frame.changed() => {
                let Some(frame) = frame.borrow_and_update().clone() else { continue };
                frame_packet(&frame)
            }
            pointer = pointers.recv() => match pointer {
                Ok(at) => json_packet(&json!({
                    "pointer": { "tab": at.tab, "x": at.x, "y": at.y, "click": at.click, "ms": at.time.as_millis() as u64 }
                })),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            },
        };
        if !write(&mut writer, &packet).await {
            break;
        }
    }
    reading.abort();
    engine.unwatch(id);
}

async fn write(writer: &mut (impl AsyncWrite + Unpin), packet: &[u8]) -> bool {
    writer.write_all(packet).await.is_ok() && writer.flush().await.is_ok()
}

async fn obey(
    engine: &Arc<Engine>,
    id: u64,
    line: &Value,
    frames: &watch::Sender<Option<Arc<Frame>>>,
) {
    let what = line["do"].as_str().unwrap_or_default();
    if what == "unwatch" {
        engine.unwatch(id);
        return;
    }
    let Some(tab) = line["tab"].as_u64().and_then(|tab| u32::try_from(tab).ok()) else {
        return;
    };
    match what {
        "watch" => engine.watch(id, tab, frames.clone()),
        "stop" => engine.stop(tab, true),
        "resume" => engine.stop(tab, false),
        "close" => {
            let _ = engine.close_tab(tab).await;
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_say_their_kind_and_length() {
        assert_eq!(json_packet(&json!([])), [1, 2, 0, 0, 0, b'[', b']']);
        let frame = Frame {
            tab: 3,
            width: 1280,
            height: 800,
            jpeg: vec![9, 9],
        };
        assert_eq!(
            frame_packet(&frame),
            [2, 14, 0, 0, 0, 3, 0, 0, 0, 0, 5, 0, 0, 32, 3, 0, 0, 9, 9]
        );
    }
}
