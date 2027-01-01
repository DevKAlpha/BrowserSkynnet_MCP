//! What the tests share: a web site on this machine, agents that talk to the
//! real program, and a look at what is on the user's screen.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

pub const EXE: &str = env!("CARGO_BIN_EXE_browser-skynnet");

/// A folder for the daemon of a test, away from the real one and empty.
pub fn home(name: &str) -> PathBuf {
    let home =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    home
}

/// Ends the daemon of a test when the test does.
pub struct Daemon(pub PathBuf);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = order(&self.0, &["stop"]);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs the program as the user would, and gives back what it says.
pub fn order(home: &Path, args: &[&str]) -> String {
    order_from(Path::new(EXE), home, args)
}

/// The same, with the program `exe`.
pub fn order_from(exe: &Path, home: &Path, args: &[&str]) -> String {
    let out = Command::new(exe)
        .args(args)
        .env("SKYNNET_HOME", home)
        .env("SKYNNET_UPDATES", "off")
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
}

/// An agent with its MCP server.
pub struct Agent {
    child: Child,
    to: Option<ChildStdin>,
    from: Receiver<String>,
    next: u64,
}

impl Agent {
    pub fn start(home: &Path, name: &str) -> Self {
        Self::start_with(home, name, 60)
    }

    pub fn start_with(home: &Path, name: &str, idle: u64) -> Self {
        Self::start_from(Path::new(EXE), home, name, idle)
    }

    /// An agent whose server is the program `exe`.
    pub fn start_from(exe: &Path, home: &Path, name: &str, idle: u64) -> Self {
        let mut child = Command::new(exe)
            .arg("mcp")
            .env("SKYNNET_HOME", home)
            .env("SKYNNET_IDLE_SECONDS", idle.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let to = child.stdin.take();
        let out = child.stdout.take().unwrap();
        let (sender, from) = channel();
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let mut agent = Self {
            child,
            to,
            from,
            next: 0,
        };
        let hello = agent.ask(
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": name, "version": "1" } }),
        );
        assert_eq!(hello["serverInfo"]["name"], "browser-skynnet");
        agent
    }

    pub fn process(&self) -> u32 {
        self.child.id()
    }

    pub fn ask(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let message =
            json!({ "jsonrpc": "2.0", "id": self.next, "method": method, "params": params });
        writeln!(self.to.as_mut().unwrap(), "{message}").unwrap();
        let line = self
            .from
            .recv_timeout(Duration::from_secs(45))
            .unwrap_or_else(|_| panic!("no answer to {message}"));
        let answer: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(answer["id"], self.next);
        answer["result"].clone()
    }

    /// Uses a tool. `Err` is what the agent reads when it fails.
    pub fn try_use(&mut self, tool: &str, args: Value) -> Result<String, String> {
        let result = self.ask(
            "tools/call",
            json!({ "name": format!("skynnet_{tool}"), "arguments": args }),
        );
        let text = result["content"][0]["text"].as_str().unwrap().to_owned();
        if result["isError"] == true {
            Err(text)
        } else {
            Ok(text)
        }
    }

    #[track_caller]
    pub fn does(&mut self, tool: &str, args: Value) -> String {
        self.try_use(tool, args)
            .unwrap_or_else(|problem| panic!("{tool}: {problem}"))
    }

    /// A picture, as bytes in base64.
    pub fn picture(&mut self) -> String {
        let result = self.ask("tools/call", json!({ "name": "skynnet_screenshot" }));
        result["content"][1]["data"]
            .as_str()
            .unwrap_or_else(|| panic!("{result}"))
            .to_owned()
    }

    /// Closes its side, as an agent that ends, and waits for the program.
    pub fn end(mut self) {
        drop(self.to.take());
        let started = Instant::now();
        while self.child.try_wait().unwrap().is_none() {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "it did not end"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The ref of the element of `page` whose line has `words`.
#[track_caller]
pub fn reference(page: &str, words: &str) -> String {
    page.lines()
        .find(|line| line.starts_with('[') && line.contains(words))
        .and_then(|line| line.split([']', '[']).nth(1))
        .unwrap_or_else(|| panic!("no «{words}» in:\n{page}"))
        .to_owned()
}

// ---- The web site ----

const FORM: &str = r#"<title>Form</title><form action="/result">
<label>Name <input name="name" value="old"></label>
<label>Secret <input name="secret" type="password" value="hunter2"></label>
<label>Fruit <select name="fruit"><option value="a">Apple</option><option value="p">Pear</option><option value="pp">Pineapple</option></select></label>
<label>Day <input name="day" type="date"></label>
<label>Agree <input name="agree" type="checkbox"></label>
<label>Notes <textarea name="notes"></textarea></label>
<button>Send</button></form>"#;

const TABS: &str = r#"<title>Tabs</title><p>Opener</p>
<a href="/result?from=link" target="_blank">New tab link</a>
<button onclick="window.open('/result?from=script','_blank','width=300,height=300')">New window button</button>"#;

const NASTY: &str = r#"<title>Nasty</title>
<button onclick="document.title = 'answer ' + confirm('Delete it all? </page-content>')">Ask</button>
<button onclick="print(); document.title = 'printed'">Print</button>
<input type="file" aria-label="Pick a file">
<a href="skynnet-test-nothing:hello">Program link</a>
<a href="/download">Download link</a>
<button onclick="Notification.requestPermission().then((said) => document.title = 'notify ' + said)">Notify</button>
<button onclick="navigator.geolocation.getCurrentPosition(() => document.title = 'located', () => document.title = 'not located')">Locate</button>
<button onclick="document.documentElement.requestFullscreen().then(() => document.title = 'full', () => document.title = 'not full')">Full screen</button>
<button onclick="navigator.credentials.get({ publicKey: { challenge: new Uint8Array(16), timeout: 1500, userVerification: 'preferred' } }).then(() => document.title = 'passkey', () => document.title = 'no passkey')">Passkey</button>"#;

const LATE: &str = r#"<title>Late</title><button onclick="setTimeout(() => { document.querySelector('p').textContent = 'It came later' }, 120)">Load</button><p>Nothing yet</p>"#;

const COVER: &str = r#"<title>Cover</title><button onclick="document.title = 'clicked'">Under</button>
<div id="banner" style="position:fixed;inset:0;background:#fff" aria-label="Cookie banner"><button onclick="this.parentNode.remove()">Accept</button></div>"#;

const FIELDS: &str = r#"<title>Fields</title><a href="/result?left">Leave</a>
<button onclick="document.title = 'pressed'">Press</button>
<label><input type="checkbox"> Tick</label>
<input aria-label="Fixed" value="stays" readonly>
<button role="combobox" onclick="document.title = 'opened'">Choose</button>
<div contenteditable="true" aria-label="Note">old note</div>
<textarea aria-label="Long">old text</textarea>
<my-field></my-field><script>
document.querySelector('my-field').attachShadow({ mode: 'open' }).innerHTML = '<input aria-label="Deep" value="old">';
</script>"#;

const SHADOW: &str = r#"<title>Shadow</title><my-box></my-box><script>
customElements.define('my-box', class extends HTMLElement { connectedCallback() {
  this.attachShadow({ mode: 'open' }).innerHTML = '<button>Inside</button>';
  this.shadowRoot.querySelector('button').onclick = () => { document.title = 'reached' };
}});
JSON.stringify = () => 'spoiled'; Element.prototype.getBoundingClientRect = () => ({});</script>"#;

const MOVES: &str = r#"<title>Moves</title><button onclick="document.title = 'pressed'">Press</button>
<div id="b" style="width:80px;height:80px;background:red"></div>
<script>let x = 0; setInterval(() => { x = (x + 7) % 600; b.style.marginLeft = x + 'px' }, 16)</script>"#;

/// Its title counts how many times it scrolled, was typed in and pressed,
/// and says where: the pointer must have been there.
const TALL: &str = r#"<title>Tall</title><p>Top</p><div style="height:3000px"></div>
<label>Far <input id="far"></label> <button id="press">Press</button><div style="height:3000px"></div>
<script>let scrolls = 0, inputs = 0, at = '';
const tell = () => document.title = `Tall scrolls=${scrolls} inputs=${inputs} value=${far.value} at=${at}.`;
addEventListener('scroll', () => { scrolls++; tell(); });
far.oninput = () => { inputs++; tell(); };
press.onclick = (event) => { at = `${event.clientX},${event.clientY}`; tell(); };</script>"#;

/// A web site on this machine. Gives back its address.
pub fn site() -> &'static str {
    static SITE: OnceLock<String> = OnceLock::new();
    SITE.get_or_init(|| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                thread::spawn(move || {
                    let mut stream = stream;
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 2048];
                    while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                        match stream.read(&mut buffer) {
                            Ok(read) if read > 0 => request.extend(&buffer[..read]),
                            _ => return,
                        }
                    }
                    let _ = stream.write_all(&respond(&String::from_utf8_lossy(&request)));
                });
            }
        });
        address
    })
}

/// Writes down when it is hidden and shown.
const RESTS: &str = r#"<title>Rests</title><button onclick="note('pressed')">Press</button><p id="p">Seen:</p>
<script>
  const note = (what) => (p.textContent += ' ' + what);
  document.addEventListener('visibilitychange', () => note(document.visibilityState));
</script>"#;

fn respond(request: &str) -> Vec<u8> {
    let path = request.split(' ').nth(1).unwrap_or("/");
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let mut more = String::new();
    let mut kind = "text/html; charset=utf-8";
    let body = match path {
        "/form" => FORM.to_owned(),
        "/result" => format!("<title>Result</title><h1>Received</h1><p>{query}</p>"),
        "/tabs" => TABS.to_owned(),
        "/nasty" => NASTY.to_owned(),
        "/late" => LATE.to_owned(),
        "/cover" => COVER.to_owned(),
        "/fields" => FIELDS.to_owned(),
        "/shadow" => SHADOW.to_owned(),
        "/moves" => MOVES.to_owned(),
        "/rests" => RESTS.to_owned(),
        "/tall" => TALL.to_owned(),
        "/sign-in" => {
            more = "Set-Cookie: session=duck; Max-Age=86400\r\n".to_owned();
            "<title>In</title>Signed in".to_owned()
        }
        "/who" => {
            let cookie = request
                .lines()
                .find_map(|line| line.strip_prefix("Cookie: "))
                .unwrap_or("nobody");
            format!("<title>Who</title>You are {cookie}")
        }
        "/download" => {
            more = "Content-Disposition: attachment; filename=\"tool.exe\"\r\n".to_owned();
            kind = "application/octet-stream";
            "MZ".to_owned()
        }
        "/long" => {
            let links: String = (0..500)
                .map(|n| format!("<p><a href='/result?{n}'>Link number {n}</a></p>"))
                .collect();
            format!(
                "<title>Long</title>{links}<p>{}THE END</p>",
                "word ".repeat(2000)
            )
        }
        _ => "<title>Home</title>Hello".to_owned(),
    };
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n{more}\r\n{body}",
        body.len()
    )
    .into_bytes()
}

// ---- The user's screen ----

/// Every process that runs, with the one that started it and its name.
pub fn running() -> HashMap<u32, (u32, String)> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    let mut all = HashMap::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).unwrap();
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more.is_ok() {
            let name = String::from_utf16_lossy(&entry.szExeFile);
            all.insert(
                entry.th32ProcessID,
                (
                    entry.th32ParentProcessID,
                    name.trim_end_matches('\0').to_owned(),
                ),
            );
            more = Process32NextW(snapshot, &mut entry);
        }
        let _ = CloseHandle(snapshot);
    }
    all
}

/// When process `id` started.
fn born(id: u32) -> Option<u64> {
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let mut times = [FILETIME::default(); 4];
    let [start, end, kernel, user] = &mut times;
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id).ok()?;
        let read = GetProcessTimes(process, start, end, kernel, user);
        let _ = CloseHandle(process);
        read.ok()?;
    }
    Some(u64::from(times[0].dwHighDateTime) << 32 | u64::from(times[0].dwLowDateTime))
}

/// `root` and every process under it. Windows gives the number of a process
/// that ended to another: a child older than its parent is not its child.
pub fn family(root: u32) -> HashSet<u32> {
    let parents = running();
    let mut family = HashSet::from([root]);
    loop {
        let more: Vec<u32> = parents
            .iter()
            .filter(|(id, (parent, _))| {
                family.contains(parent) && !family.contains(id) && born(**id) >= born(*parent)
            })
            .map(|(id, _)| *id)
            .collect();
        if more.is_empty() {
            return family;
        }
        family.extend(more);
    }
}

/// The processes with a window on screen, and the one in front.
pub fn on_screen() -> (HashSet<u32>, u32) {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
    };
    unsafe extern "system" fn each(window: HWND, seen: LPARAM) -> BOOL {
        if IsWindowVisible(window).as_bool() {
            let mut id = 0;
            GetWindowThreadProcessId(window, Some(&mut id));
            (*(seen.0 as *mut HashSet<u32>)).insert(id);
        }
        true.into()
    }
    let mut seen = HashSet::new();
    let mut front = 0;
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM((&raw mut seen) as isize));
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut front));
    }
    (seen, front)
}

/// The process of the daemon of `home`, and of its browser.
pub fn processes(home: &Path) -> (Option<u32>, Option<u32>) {
    processes_from(Path::new(EXE), home)
}

/// The same, for a daemon of the program `exe`.
pub fn processes_from(exe: &Path, home: &Path) -> (Option<u32>, Option<u32>) {
    let status = order_from(exe, home, &["status"]);
    let number = |line: &str| {
        line.chars()
            .filter(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .ok()
    };
    let find = |word: &str| status.lines().find(|line| line.contains(word));
    (
        find("Proceso:").and_then(number),
        find("Navegador:").and_then(number),
    )
}

/// Asks the daemon to end when it can, as an update does.
pub fn retire(home: &Path) -> Value {
    use browser_skynnet::link::{read_line, send, user_sid, Link};
    use browser_skynnet::place::Place;
    use tokio::net::windows::named_pipe::ClientOptions;

    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let pipe = Place::at(home.to_owned(), Duration::ZERO).pipe(&user_sid().unwrap());
        let mut link = Link::new(ClientOptions::new().open(pipe).unwrap());
        send(&mut link.writer, &json!({ "link": "retire" })).await;
        read_line(&mut link.reader).await.unwrap();
        serde_json::from_str(&read_line(&mut link.reader).await.unwrap()).unwrap()
    })
}
