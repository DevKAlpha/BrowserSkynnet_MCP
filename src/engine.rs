//! The browser and its tabs, as the agents drive them.
//!
//! One browser serves every agent; each conversation has its own tabs and
//! sees no others. The browser starts with the first page an agent opens and
//! closes when there have been no tabs for a while, so an agent that never
//! browses costs nothing.
//!
//! Each tab lives in a window of its own, though none is ever on screen: in
//! one window only the tab in front is drawn, and the others could be neither
//! photographed nor watched.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::{sleep, sleep_until};

use crate::address;
use crate::cdp::{Cdp, Event};
use crate::chrome::{self, HEIGHT, WIDTH};
use crate::mcp::{Action, Reply};
use crate::page;
use crate::place::Place;

/// More would be more pages than one agent keeps track of.
const MAX_TABS_EACH: usize = 8;
const MAX_TABS: usize = 24;
/// How long a page may take to load before the agent is told it still is.
const LOAD_LIMIT: Duration = Duration::from_secs(10);
/// A page that can be read is not waited for longer than this, though some
/// picture or advertisement of it is still on its way.
const READABLE_LIMIT: Duration = Duration::from_secs(4);
/// The least time between frames: little while the agent does something, to
/// see it move, and more while the page moves alone, to make fewer.
const FRAME_AT_WORK: Duration = Duration::from_millis(22);
const FRAME_ALONE: Duration = Duration::from_millis(66);
/// Frames on their way at once: the next one is made while one is sent.
const FRAMES_AT_ONCE: u32 = 2;
/// What an action started goes on moving for a moment.
const STILL_AT_WORK: Duration = Duration::from_millis(800);
/// How long the pointer stays on its target before it presses, and how long
/// it presses, for whoever watches.
const PRESS: Duration = Duration::from_millis(70);
/// Whoever watches sees a text appear in this many pieces at most.
const TYPED_IN: usize = 30;
const TYPE_EVERY: Duration = Duration::from_millis(26);
/// A page nobody uses or watches for this long stops being drawn, as one in
/// a minimised window: what moves in it costs nothing.
const REST_AFTER: Duration = Duration::from_secs(5);
/// A tab nobody uses or watches closes after this many times what the
/// browser waits without tabs: agents rarely close theirs.
const FORGOTTEN: u32 = 6;
/// What the agents did last, for whoever starts to watch later.
const STEPS_KEPT: usize = 60;
/// Characters of text and elements an agent reads after an action, and when
/// it asks to read.
const AFTER_ACTION: (usize, usize) = (3000, 120);
const ON_REQUEST: (usize, usize) = (12000, 300);

/// What an agent reads when its tab is not there any more.
const GONE: &str = "Your tab was closed, or its page crashed. Open a new one with skynnet_open if you still need it.";

/// Who uses the browser: a conversation with an agent.
#[derive(Debug, Clone)]
pub struct Who {
    pub conversation: u64,
    pub name: String,
    pub colour: &'static str,
    /// The process that connected: whoever shows the tabs can tell the
    /// terminal it runs in.
    pub process: u32,
}

struct Tab {
    id: u32,
    /// The page for the browser: its target, which is also its main frame,
    /// and the session its commands go through.
    target: String,
    session: String,
    who: Who,
    url: String,
    title: String,
    loading: bool,
    /// What the agent does in it, for whoever watches.
    doing: Value,
    busy: bool,
    /// When its agent last did something in it, or someone watched it.
    used: Instant,
    /// It is in a window that is minimised.
    resting: bool,
    /// Its agent ended: it stays a while, to be looked at.
    left: bool,
    /// Where the agent's pointer is, in CSS pixels of the page.
    pointer: (f64, f64),
    /// When the live view may ask for another frame.
    next_frame: Instant,
    /// The world the scripts of this program run in, until the page changes.
    world: Option<i64>,
    /// What the agent must know and did not ask: a message the page showed,
    /// a download that was denied.
    notes: Vec<String>,
}

/// Something an agent did. What it types is never here, only where.
struct Step {
    /// They are numbered in order, from 1.
    number: u64,
    /// When, in milliseconds since 1970.
    at: u64,
    tab: u32,
    who: Who,
    doing: Value,
}

/// A picture of a tab, as it changes.
pub struct Frame {
    pub tab: u32,
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
}

/// The agent's pointer moved.
#[derive(Debug, Clone)]
pub struct Pointer {
    pub tab: u32,
    pub x: f64,
    pub y: f64,
    /// It presses there, now.
    pub click: bool,
    /// How long it takes to get there.
    pub time: Duration,
}

/// How long the pointer takes to go `far` pixels: a person's hand takes
/// longer to go further, but not as much longer.
fn glide_time(far: f64) -> Duration {
    Duration::from_millis((140.0 + far.max(0.0).sqrt() * 16.0).min(620.0) as u64)
}

/// Where a live view gets its frames: the newest one replaces the others.
pub type Frames = watch::Sender<Option<Arc<Frame>>>;

struct State {
    tabs: Vec<Tab>,
    last_id: u32,
    steps: VecDeque<Step>,
    last_step: u64,
    /// The tab each conversation works in.
    current: HashMap<u64, u32>,
    /// Conversations the user stopped.
    stopped: HashSet<u64>,
    /// The session of each page the browser has, by its target.
    sessions: HashMap<String, String>,
    /// The sessions of the pages that are set up.
    ready: HashSet<String>,
    /// The live views of each tab, by the link they came through.
    watchers: HashMap<u32, Vec<(u64, Frames)>>,
    /// How many hold the browser closed: the user is signing in.
    paused: usize,
    agents: usize,
    /// How many actions each conversation has under way.
    acting: HashMap<u64, usize>,
    /// When there was last an agent connected, and a tab open.
    last_agent: Instant,
    last_tab: Instant,
}

struct Running {
    cdp: Arc<Cdp>,
    process: chrome::Process,
    browser: &'static str,
}

pub struct Engine {
    place: Place,
    state: Mutex<State>,
    running: tokio::sync::Mutex<Option<Running>>,
    /// Held while a window is minimised or brought back, so that what is
    /// asked last is what stays.
    windows: tokio::sync::Mutex<()>,
    /// Goes up when the tabs change.
    changes: watch::Sender<u64>,
    pointers: broadcast::Sender<Pointer>,
}

/// An element of the page, found again.
struct Found {
    x: f64,
    y: f64,
    /// `select`, `file`, `value`, `field`, or `press` when nothing is typed there.
    kind: String,
    /// It has the keyboard, and takes what is typed.
    ready: bool,
    name: String,
}

impl Engine {
    pub fn new(place: Place) -> Arc<Self> {
        Arc::new(Self {
            place,
            state: Mutex::new(State {
                tabs: Vec::new(),
                last_id: 0,
                steps: VecDeque::new(),
                last_step: 0,
                current: HashMap::new(),
                stopped: HashSet::new(),
                sessions: HashMap::new(),
                ready: HashSet::new(),
                watchers: HashMap::new(),
                paused: 0,
                agents: 0,
                acting: HashMap::new(),
                last_agent: Instant::now(),
                last_tab: Instant::now(),
            }),
            running: tokio::sync::Mutex::new(None),
            windows: tokio::sync::Mutex::new(()),
            changes: watch::Sender::new(0),
            pointers: broadcast::Sender::new(16),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changed(&self) {
        self.changes.send_modify(|count| *count += 1);
    }

    /// Changes tab `id`, if it is still there, and tells whoever watches.
    fn update(&self, id: u32, change: impl FnOnce(&mut Tab)) {
        let found = {
            let mut state = self.state();
            state.tabs.iter_mut().find(|tab| tab.id == id).map(change)
        };
        if found.is_some() {
            self.changed();
        }
    }

    // ---- The browser ----

    /// The browser, started if it was not.
    async fn browser(self: &Arc<Self>) -> Result<Arc<Cdp>, String> {
        let mut running = self.running.lock().await;
        if self.state().paused > 0 {
            return Err("The user is signing in to a site in a window of this browser. Try again when they finish.".to_owned());
        }
        if let Some(running) = running.as_ref().filter(|each| !each.cdp.is_closed()) {
            return Ok(running.cdp.clone());
        }
        *running = None;
        let browser = chrome::find()?;
        let profile = self.place.profile(browser.name);
        let mut tries = 0;
        let (cdp, events, process) = loop {
            let headless = chrome::start_headless(&browser, &profile)
                .map_err(|error| format!("The browser did not start: {error}"))?;
            let (cdp, events) = Cdp::connect(headless.to_browser, headless.from_browser);
            match greet(&cdp).await {
                Ok(()) => break (cdp, events, headless.process),
                // One that ended a moment ago may still hold the profile, and
                // the new one leaves at once.
                Err(_) if cdp.is_closed() && tries < 3 => {
                    tries += 1;
                    sleep(Duration::from_millis(500)).await;
                }
                Err(error) => {
                    self.place
                        .log(&format!("{} did not start: {error}", browser.name));
                    return Err(format!("The browser did not start ({error}). If its profile is open in a window, close that window."));
                }
            }
        };
        self.place.log(&format!("{} started", browser.name));
        // The tab it was started for is about to open.
        self.state().last_tab = Instant::now();
        tokio::spawn(self.clone().listen(cdp.clone(), events));
        let (engine, resting) = (self.clone(), cdp.clone());
        tokio::spawn(async move {
            while tokio::time::timeout(REST_AFTER / 4, resting.closed())
                .await
                .is_err()
            {
                engine.rest(&resting).await;
            }
        });
        *running = Some(Running {
            cdp: cdp.clone(),
            process,
            browser: browser.name,
        });
        Ok(cdp)
    }

    /// Closes the browser and waits for it to save its profile.
    pub async fn close_browser(&self) {
        let mut running = self.running.lock().await;
        let Some(ending) = running.take() else {
            return;
        };
        ending.cdp.tell(None, "Browser.close", json!({}));
        let _ = tokio::time::timeout(Duration::from_secs(5), ending.cdp.closed()).await;
        let ended = tokio::task::spawn_blocking(move || {
            let clean = ending.process.wait(Duration::from_secs(5));
            if !clean {
                ending.process.end();
                // Its profile is free once it is gone.
                ending.process.wait(Duration::from_secs(5));
            }
            clean
        });
        let clean = ended.await.unwrap_or(false);
        self.place.log(if clean {
            "browser closed"
        } else {
            "browser ended by force"
        });
    }

    /// Keeps the browser closed until `resume`, for the user to sign in.
    pub async fn pause(&self) {
        self.state().paused += 1;
        self.close_browser().await;
    }

    pub fn resume(&self) {
        self.state().paused -= 1;
    }

    /// Hears what happens in the browser until it ends.
    async fn listen(self: Arc<Self>, cdp: Arc<Cdp>, mut events: mpsc::UnboundedReceiver<Event>) {
        while let Some(event) = events.recv().await {
            self.hear(&cdp, event);
        }
        {
            let mut state = self.state();
            state.tabs.clear();
            state.current.clear();
            state.sessions.clear();
            state.ready.clear();
            state.watchers.clear();
            state.last_tab = Instant::now();
        }
        self.changed();
    }

    /// What to do about `event`. It never waits: the next event may be the
    /// one it would wait for.
    fn hear(self: &Arc<Self>, cdp: &Arc<Cdp>, event: Event) {
        let params = &event.params;
        let text = |path: &str| {
            params
                .pointer(path)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        match event.method.as_str() {
            "Target.attachedToTarget" => {
                let session = text("/sessionId");
                self.adopt(
                    cdp,
                    text("/targetInfo/targetId"),
                    session.clone(),
                    &text("/targetInfo/openerId"),
                    text("/targetInfo/url"),
                );
                let (engine, cdp) = (self.clone(), cdp.clone());
                tokio::spawn(async move {
                    set_up(&cdp, &session).await;
                    engine.state().ready.insert(session);
                });
            }
            "Target.targetInfoChanged" => {
                let target = text("/targetInfo/targetId");
                let (url, title) = (text("/targetInfo/url"), text("/targetInfo/title"));
                if let Some(id) = self.tab_where(|tab| tab.target == target) {
                    self.update(id, |tab| {
                        tab.url = url;
                        tab.title = title.chars().take(200).collect();
                    });
                }
            }
            "Target.targetDestroyed" => self.forget(cdp, &text("/targetId")),
            "Target.targetCrashed" => {
                let target = text("/targetId");
                self.place.log("a page crashed");
                self.forget(cdp, &target);
                cdp.tell(None, "Target.closeTarget", json!({ "targetId": target }));
            }
            "Browser.downloadWillBegin" => {
                let frame = text("/frameId");
                let name: String = text("/suggestedFilename").chars().take(80).collect();
                if let Some(id) = self.tab_where(|tab| tab.target == frame) {
                    self.note(
                        id,
                        format!("The page offered to download \"{name}\". It was denied: this browser downloads nothing."),
                    );
                }
            }
            _ => {
                let Some(id) = event
                    .session
                    .and_then(|session| self.tab_where(|tab| tab.session == session))
                else {
                    return;
                };
                self.hear_page(cdp, id, &event.method, params);
            }
        }
    }

    fn hear_page(self: &Arc<Self>, cdp: &Arc<Cdp>, id: u32, method: &str, params: &Value) {
        let Some((target, session)) =
            self.with_tab(id, |tab| (tab.target.clone(), tab.session.clone()))
        else {
            return;
        };
        let main = params["frameId"].as_str() == Some(&target);
        match method {
            "Page.frameStartedLoading" if main => self.update(id, |tab| tab.loading = true),
            "Page.frameStoppedLoading" if main => self.update(id, |tab| tab.loading = false),
            "Page.frameNavigated" if params.pointer("/frame/parentId").is_none() => {
                self.update(id, |tab| tab.world = None);
            }
            "Page.javascriptDialogOpening" => {
                let kind = params["type"].as_str().unwrap_or("message");
                // Leaving the page is what the agent asked for.
                let leaving = kind == "beforeunload";
                cdp.tell(
                    Some(&session),
                    "Page.handleJavaScriptDialog",
                    json!({ "accept": leaving }),
                );
                if !leaving {
                    let said: String = params["message"]
                        .as_str()
                        .unwrap_or_default()
                        .chars()
                        .take(300)
                        .collect();
                    self.note(
                        id,
                        format!("The page showed a dialog ({kind}): \"{said}\". It was dismissed, which answers no."),
                    );
                }
            }
            "Page.fileChooserOpened" => self.note(
                id,
                "The page asked for a file. This browser uploads nothing.".to_owned(),
            ),
            "Page.screencastFrame" => self.show(cdp, id, &session, params),
            _ => {}
        }
    }

    /// A page the browser made: one that a tab opened belongs to the agent
    /// of that tab, and becomes its current one.
    fn adopt(
        self: &Arc<Self>,
        cdp: &Arc<Cdp>,
        target: String,
        session: String,
        opener: &str,
        url: String,
    ) {
        let mut state = self.state();
        state.sessions.insert(target.clone(), session.clone());
        let Some(who) = state
            .tabs
            .iter()
            .find(|tab| tab.target == opener)
            .map(|tab| tab.who.clone())
        else {
            return;
        };
        if state.room_for(&who).is_err() {
            drop(state);
            cdp.tell(None, "Target.closeTarget", json!({ "targetId": target }));
            return;
        }
        let id = state.add(target, session, who, url);
        let tab = state.tabs.last_mut().expect("just added");
        tab.notes.push(format!(
            "It opened in a new tab, {id}, which is your current tab now."
        ));
        drop(state);
        self.changed();
    }

    /// The page `target` is gone.
    fn forget(&self, cdp: &Cdp, target: &str) {
        {
            let mut state = self.state();
            if let Some(session) = state.sessions.remove(target) {
                state.ready.remove(&session);
                cdp.abandon(&session);
            }
            let Some(index) = state.tabs.iter().position(|tab| tab.target == target) else {
                return;
            };
            let tab = state.tabs.remove(index);
            state.watchers.remove(&tab.id);
            state.last_tab = Instant::now();
            let owner = tab.who.conversation;
            if state.current.get(&owner) == Some(&tab.id) {
                let last = state
                    .tabs
                    .iter()
                    .rev()
                    .find(|tab| tab.who.conversation == owner)
                    .map(|tab| tab.id);
                match last {
                    Some(last) => state.current.insert(owner, last),
                    None => state.current.remove(&owner),
                };
            }
        }
        self.changed();
    }

    fn note(&self, id: u32, note: String) {
        self.update(id, |tab| {
            // A page that never stops asking does not fill the answer.
            if tab.notes.len() < 5 {
                tab.notes.push(note);
            }
        });
    }

    fn tab_where(&self, which: impl Fn(&Tab) -> bool) -> Option<u32> {
        self.state()
            .tabs
            .iter()
            .find(|tab| which(tab))
            .map(|tab| tab.id)
    }

    /// Changes what only this program needs to know of tab `id`.
    fn with_tab_mut(&self, id: u32, change: impl FnOnce(&mut Tab)) {
        if let Some(tab) = self.state().tabs.iter_mut().find(|tab| tab.id == id) {
            change(tab);
        }
    }

    fn with_tab<T>(&self, id: u32, read: impl FnOnce(&Tab) -> T) -> Option<T> {
        self.state().tabs.iter().find(|tab| tab.id == id).map(read)
    }

    // ---- What an agent asks for ----

    /// Does `action` for `who`.
    pub async fn act(self: &Arc<Self>, who: &Who, action: Action) -> Reply {
        *self.state().acting.entry(who.conversation).or_default() += 1;
        let reply = self.run(who, action).await;
        {
            let mut guard = self.state();
            let state = &mut *guard;
            let still = state.acting.get_mut(&who.conversation).map(|acting| {
                *acting -= 1;
                *acting
            });
            if still == Some(0) {
                state.acting.remove(&who.conversation);
            }
            // All of them: what it did in one may have opened another.
            for tab in &mut state.tabs {
                if tab.who.conversation == who.conversation && tab.busy {
                    tab.busy = false;
                    tab.used = Instant::now();
                }
            }
        }
        self.changed();
        reply.unwrap_or_else(Reply::Failed)
    }

    async fn run(self: &Arc<Self>, who: &Who, action: Action) -> Result<Reply, String> {
        self.allowed(who)?;
        match action {
            Action::Open { url } => {
                let url = web_url(&url)?;
                self.state().room_for(who)?;
                let cdp = self.browser().await?;
                let id = self.open(&cdp, who).await?;
                self.go(&cdp, id, &url).await?;
                self.read(&cdp, id, 0, ON_REQUEST).await
            }
            Action::Navigate { url } => {
                let url = web_url(&url)?;
                let (cdp, id) = self.mine(who).await?;
                self.go(&cdp, id, &url).await?;
                self.read(&cdp, id, 0, ON_REQUEST).await
            }
            Action::Snapshot { from } => {
                let (cdp, id) = self.mine(who).await?;
                self.doing(id, json!({ "what": "read" }));
                self.read(&cdp, id, from, ON_REQUEST).await
            }
            Action::Click { target } => {
                let (cdp, id) = self.mine(who).await?;
                let found = self.find(&cdp, id, &target, false).await?;
                if found.kind == "select" {
                    return Err(format!(
                        "{target} is a list: choose an option with skynnet_type and its text."
                    ));
                }
                self.doing(id, json!({ "what": "click", "on": found.name }));
                let found = self.reach(&cdp, id, &target, found).await?;
                self.allowed(who)?;
                self.click(&cdp, id, &found).await?;
                self.settle(&cdp, id).await;
                self.after(&cdp, who, id, format!("Clicked {target}."))
                    .await
            }
            Action::Type {
                target,
                text,
                submit,
            } => {
                let (cdp, id) = self.mine(who).await?;
                let found = self.find(&cdp, id, &target, false).await?;
                // Before it is pressed: a link would take the agent elsewhere.
                if found.kind == "press" {
                    return Err(format!(
                        "{target} (\"{}\") is not a field: nothing was typed or clicked. The refs change each time the page is read: use the ones of the latest snapshot, or skynnet_click to press it.",
                        found.name
                    ));
                }
                self.doing(id, json!({ "what": "type", "on": found.name }));
                let found = self.reach(&cdp, id, &target, found).await?;
                self.allowed(who)?;
                match found.kind.as_str() {
                    "file" => {
                        return Err(
                            "That field takes a file, and this browser uploads nothing.".to_owned()
                        )
                    }
                    "select" | "value" => self.set_value(&cdp, id, &target, &text).await?,
                    _ => {
                        self.click(&cdp, id, &found).await?;
                        // Selected, so the text replaces what the field held.
                        if !self.find(&cdp, id, &target, true).await?.ready {
                            return Err(format!(
                                "{target} was clicked, but it takes no text: nothing was typed. Look at what the click did with skynnet_snapshot."
                            ));
                        }
                        self.write(&cdp, who, id, &text).await?;
                    }
                }
                if submit {
                    let enter = page::key("Enter").ok_or("no Enter key")?;
                    self.press(&cdp, id, &enter).await?;
                }
                self.settle(&cdp, id).await;
                self.after(&cdp, who, id, format!("Typed into {target}."))
                    .await
            }
            Action::PressKey { key } => {
                let (cdp, id) = self.mine(who).await?;
                let pressed =
                    page::key(&key).ok_or_else(|| format!("There is no key called {key}."))?;
                self.doing(id, json!({ "what": "press", "on": pressed.code }));
                self.press(&cdp, id, &pressed).await?;
                self.settle(&cdp, id).await;
                self.after(&cdp, who, id, format!("Pressed {key}.")).await
            }
            Action::Scroll { down, pages } => {
                let (cdp, id) = self.mine(who).await?;
                self.doing(id, json!({ "what": if down { "down" } else { "up" } }));
                let moved = self
                    .evaluate(
                        &cdp,
                        id,
                        page::SCROLL,
                        &json!({ "down": down, "pages": pages, "smooth": self.watched(id) }),
                    )
                    .await?;
                let note = match (moved["moved"].as_bool(), moved["bottom"].as_bool()) {
                    (Some(false), _) => "The page did not move: it is at its end.",
                    (_, Some(true)) => "Scrolled. This is the bottom of the page.",
                    _ => "Scrolled.",
                };
                self.settle(&cdp, id).await;
                self.after(&cdp, who, id, note.to_owned()).await
            }
            Action::Screenshot => {
                let (cdp, id) = self.mine(who).await?;
                self.doing(id, json!({ "what": "look" }));
                let shot = self
                    .call(
                        &cdp,
                        id,
                        "Page.captureScreenshot",
                        json!({ "format": "jpeg", "quality": 70 }),
                    )
                    .await?;
                Ok(Reply::Picture {
                    text: format!("What tab {id} shows now."),
                    jpeg_base64: shot["data"]
                        .as_str()
                        .ok_or("The picture could not be taken.")?
                        .to_owned(),
                })
            }
            Action::Back => {
                let (cdp, id) = self.mine(who).await?;
                let history = self
                    .call(&cdp, id, "Page.getNavigationHistory", json!({}))
                    .await?;
                let index = history["currentIndex"].as_u64().unwrap_or(0) as usize;
                // The empty page every tab starts from does not count.
                let entry = index
                    .checked_sub(1)
                    .and_then(|before| history["entries"].get(before))
                    .filter(|entry| entry["url"].as_str() != Some(address::BLANK))
                    .ok_or("There is no page before this one.")?;
                self.doing(id, json!({ "what": "back" }));
                self.call(
                    &cdp,
                    id,
                    "Page.navigateToHistoryEntry",
                    json!({ "entryId": entry["id"] }),
                )
                .await?;
                self.settle(&cdp, id).await;
                self.read(&cdp, id, 0, ON_REQUEST).await
            }
            Action::Wait { seconds } => {
                let (cdp, id) = self.mine(who).await?;
                self.doing(id, json!({ "what": "wait" }));
                sleep(Duration::from_secs_f64(seconds)).await;
                self.settle(&cdp, id).await;
                self.read(&cdp, id, 0, ON_REQUEST).await
            }
            Action::Tabs { select: None } => Ok(Reply::Text(self.list(who))),
            Action::Tabs { select: Some(id) } => {
                self.owned(who, id)?;
                let cdp = self.browser().await?;
                self.state().current.insert(who.conversation, id);
                self.wake(&cdp, id).await;
                // A tab that opened from another shares its window, and only
                // the one in front is drawn.
                self.call(&cdp, id, "Page.bringToFront", json!({})).await?;
                self.doing(id, json!({ "what": "read" }));
                self.read(&cdp, id, 0, ON_REQUEST).await
            }
            Action::Close { tab } => {
                let id = match tab {
                    Some(id) => id,
                    None => self.mine(who).await?.1,
                };
                self.owned(who, id)?;
                self.close_tab(id).await?;
                let left = self.state().current.get(&who.conversation).copied();
                Ok(Reply::Text(match left {
                    Some(left) => {
                        format!("Closed tab {id}. Your current tab is {left} now.")
                    }
                    None => format!("Closed tab {id}. You have no other tab."),
                }))
            }
        }
    }

    /// Whether the user lets `who` go on.
    fn allowed(&self, who: &Who) -> Result<(), String> {
        if self.state().stopped.contains(&who.conversation) {
            return Err(
                "The user stopped you from using the browser. Ask them before trying again."
                    .to_owned(),
            );
        }
        Ok(())
    }

    /// The tab `who` works in.
    async fn mine(self: &Arc<Self>, who: &Who) -> Result<(Arc<Cdp>, u32), String> {
        let id = self
            .state()
            .current
            .get(&who.conversation)
            .copied()
            .ok_or("You have no tab open. Open one with skynnet_open first.")?;
        let cdp = self.browser().await?;
        self.wake(&cdp, id).await;
        Ok((cdp, id))
    }

    fn owned(&self, who: &Who, id: u32) -> Result<(), String> {
        self.with_tab(id, |tab| tab.who.conversation == who.conversation)
            .filter(|mine| *mine)
            .map(drop)
            .ok_or_else(|| format!("You have no tab {id}. skynnet_tabs lists yours."))
    }

    fn list(&self, who: &Who) -> String {
        let state = self.state();
        let current = state.current.get(&who.conversation);
        let lines: String = state
            .tabs
            .iter()
            .filter(|tab| tab.who.conversation == who.conversation)
            .map(|tab| {
                let mark = if current == Some(&tab.id) {
                    " (current)"
                } else {
                    ""
                };
                format!("Tab {}{mark}: {} - {}\n", tab.id, tab.title, tab.url)
            })
            .collect();
        if lines.is_empty() {
            "You have no tab open.".to_owned()
        } else {
            page::between_marks(&lines)
        }
    }

    /// Says what the agent does, for whoever watches.
    fn doing(&self, id: u32, doing: Value) {
        {
            let mut guard = self.state();
            let state = &mut *guard;
            if let Some(tab) = state.tabs.iter().find(|tab| tab.id == id) {
                state.last_step += 1;
                state.steps.push_back(Step {
                    number: state.last_step,
                    at: SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |since| since.as_millis() as u64),
                    tab: id,
                    who: tab.who.clone(),
                    doing: doing.clone(),
                });
                if state.steps.len() > STEPS_KEPT {
                    state.steps.pop_front();
                }
            }
        }
        self.update(id, |tab| {
            tab.doing = doing;
            tab.busy = true;
        });
    }

    /// A new tab of `who`, empty.
    async fn open(self: &Arc<Self>, cdp: &Arc<Cdp>, who: &Who) -> Result<u32, String> {
        let made = cdp
            .call(
                None,
                "Target.createTarget",
                json!({ "url": address::BLANK, "newWindow": true }),
            )
            .await
            .map_err(|error| format!("The tab did not open: {error}."))?;
        let target = made["targetId"]
            .as_str()
            .ok_or("The tab did not open.")?
            .to_owned();
        let started = Instant::now();
        let session = loop {
            if let Some(session) = self.state().sessions.get(&target).cloned() {
                break session;
            }
            if started.elapsed() > Duration::from_secs(5) {
                return Err("The tab did not open in time.".to_owned());
            }
            sleep(Duration::from_millis(5)).await;
        };
        let id = self
            .state()
            .add(target, session, who.clone(), address::BLANK.to_owned());
        self.changed();
        Ok(id)
    }

    /// The window tab `id` is in.
    async fn window(&self, cdp: &Cdp, id: u32) -> Option<i64> {
        let target = self.with_tab(id, |tab| tab.target.clone())?;
        cdp.call(
            None,
            "Browser.getWindowForTarget",
            json!({ "targetId": target }),
        )
        .await
        .ok()?["windowId"]
            .as_i64()
    }

    /// Minimises a window or brings it back. A page that believes it is in
    /// use is drawn anyway, so its tabs are told too.
    async fn set_window(&self, cdp: &Cdp, window: i64, tabs: &[u32], rests: bool) -> bool {
        for id in tabs {
            let _ = self
                .call(
                    cdp,
                    *id,
                    "Emulation.setFocusEmulationEnabled",
                    json!({ "enabled": !rests }),
                )
                .await;
        }
        let how = if rests { "minimized" } else { "normal" };
        let set = cdp
            .call(
                None,
                "Browser.setWindowBounds",
                json!({ "windowId": window, "bounds": { "windowState": how } }),
            )
            .await
            .is_ok();
        for id in tabs {
            self.with_tab_mut(*id, |tab| tab.resting = rests && set);
        }
        set
    }

    /// Has tab `id` drawn again, if it was resting.
    async fn wake(&self, cdp: &Cdp, id: u32) {
        let _one_at_a_time = self.windows.lock().await;
        if self.with_tab(id, |tab| tab.resting) != Some(true) {
            return;
        }
        if let Some(window) = self.window(cdp, id).await {
            let tabs = self.tabs_by_window(cdp).await.remove(&window);
            self.set_window(cdp, window, &tabs.unwrap_or_default(), false)
                .await;
        }
    }

    /// Stops drawing the windows where no tab is used or watched.
    async fn rest(&self, cdp: &Cdp) {
        let _one_at_a_time = self.windows.lock().await;
        let ripe = self
            .state()
            .tabs
            .iter()
            .any(|tab| !tab.resting && tab.used.elapsed() >= REST_AFTER);
        if !ripe {
            return;
        }
        for (window, tabs) in self.tabs_by_window(cdp).await {
            let resting = |id: &u32| self.with_tab(*id, |tab| tab.resting) == Some(true);
            if tabs.iter().all(|id| self.unused(*id, REST_AFTER)) && !tabs.iter().all(resting) {
                self.set_window(cdp, window, &tabs, true).await;
            }
        }
    }

    /// The tabs in each window: one that opened from another shares its.
    async fn tabs_by_window(&self, cdp: &Cdp) -> HashMap<i64, Vec<u32>> {
        let tabs: Vec<u32> = self.state().tabs.iter().map(|tab| tab.id).collect();
        let mut windows: HashMap<i64, Vec<u32>> = HashMap::new();
        for id in tabs {
            if let Some(window) = self.window(cdp, id).await {
                windows.entry(window).or_default().push(id);
            }
        }
        windows
    }

    /// Whether nobody has used or watched tab `id` for `time`.
    fn unused(&self, id: u32, time: Duration) -> bool {
        let state = self.state();
        state.tabs.iter().any(|tab| {
            tab.id == id
                && tab.used.elapsed() >= time
                && !state.watchers.contains_key(&id)
                && !state.acting.contains_key(&tab.who.conversation)
        })
    }

    /// Takes tab `id` to `url`.
    async fn go(&self, cdp: &Arc<Cdp>, id: u32, url: &url::Url) -> Result<(), String> {
        self.doing(
            id,
            json!({ "what": "open", "on": url.host_str().unwrap_or_default() }),
        );
        let went = self
            .call(cdp, id, "Page.navigate", json!({ "url": url.as_str() }))
            .await?;
        match went["errorText"].as_str().filter(|error| !error.is_empty()) {
            // What a download answers: the note says so.
            Some("net::ERR_ABORTED") | None => {}
            Some(error) => return Err(format!("{url} did not open in tab {id}: {error}.")),
        }
        self.settle(cdp, id).await;
        Ok(())
    }

    pub async fn close_tab(&self, id: u32) -> Result<(), String> {
        let target = self
            .with_tab(id, |tab| tab.target.clone())
            .ok_or("The tab is gone.")?;
        let cdp = self.browser_now().await.ok_or("The tab is gone.")?;
        cdp.call(None, "Target.closeTarget", json!({ "targetId": target }))
            .await?;
        self.forget(&cdp, &target);
        Ok(())
    }

    /// Sends a command to the page of tab `id`.
    async fn call(&self, cdp: &Cdp, id: u32, method: &str, params: Value) -> Result<Value, String> {
        let session = self.with_tab(id, |tab| tab.session.clone()).ok_or(GONE)?;
        // A page that is told to go somewhere before it is set up crashes.
        let asked = Instant::now();
        while !self.state().ready.contains(&session) {
            if self.with_tab(id, |_| ()).is_none() {
                return Err(GONE.to_owned());
            }
            if asked.elapsed() > LOAD_LIMIT {
                return Err("The tab did not open in time.".to_owned());
            }
            sleep(Duration::from_millis(5)).await;
        }
        cdp.call(Some(&session), method, params).await
    }

    /// Runs `script`, one of those in `page`, in tab `id` and reads the JSON
    /// it gives back.
    async fn evaluate(
        &self,
        cdp: &Cdp,
        id: u32,
        script: &str,
        argument: &Value,
    ) -> Result<Value, String> {
        let expression = page::call(script, argument);
        let mut problem = String::new();
        // The page may change under the script: its world is made again.
        for _ in 0..4 {
            let (world, frame) = self
                .with_tab(id, |tab| (tab.world, tab.target.clone()))
                .ok_or(GONE)?;
            let world = match world {
                Some(world) => world,
                None => {
                    let made = self
                        .call(
                            cdp,
                            id,
                            "Page.createIsolatedWorld",
                            json!({ "frameId": frame, "worldName": "browser-skynnet" }),
                        )
                        .await?;
                    let world = made["executionContextId"]
                        .as_i64()
                        .ok_or("the page cannot be read")?;
                    self.update(id, |tab| tab.world = Some(world));
                    world
                }
            };
            let result = self
                .call(
                    cdp,
                    id,
                    "Runtime.evaluate",
                    json!({ "expression": expression, "contextId": world, "returnByValue": true, "awaitPromise": true }),
                )
                .await;
            match result {
                Err(error) if error.contains("context") || error.contains("navigated") => {
                    self.update(id, |tab| {
                        if tab.world == Some(world) {
                            tab.world = None;
                        }
                    });
                    problem = error;
                    sleep(Duration::from_millis(40)).await;
                }
                Err(error) => return Err(error),
                Ok(result) => {
                    if let Some(failed) = result.get("exceptionDetails") {
                        return Err(failed
                            .pointer("/exception/description")
                            .or_else(|| failed.get("text"))
                            .and_then(Value::as_str)
                            .unwrap_or("the script failed")
                            .to_owned());
                    }
                    let text = result
                        .pointer("/result/value")
                        .and_then(Value::as_str)
                        .ok_or("the page gave nothing back")?;
                    return serde_json::from_str(text).map_err(|error| error.to_string());
                }
            }
        }
        Err(problem)
    }

    /// Element `target` of the last snapshot, brought into view.
    async fn find(&self, cdp: &Cdp, id: u32, target: &str, select: bool) -> Result<Found, String> {
        let found = self
            .evaluate(
                cdp,
                id,
                page::TARGET,
                &json!({ "ref": target, "select": select, "smooth": self.watched(id) }),
            )
            .await?;
        if found["found"].as_bool() != Some(true) {
            return Err(format!(
                "There is no {target} on the page now. Read it again with skynnet_snapshot."
            ));
        }
        if found["disabled"].as_bool() == Some(true) {
            return Err(format!("{target} is disabled now."));
        }
        let kind = found["kind"].as_str().unwrap_or_default().to_owned();
        if let Some(over) = found["covered"]
            .as_str()
            .filter(|_| kind == "field" || kind == "press")
        {
            return Err(format!(
                "{target} cannot be reached: something on the page is on top of it (\"{over}\"). Close that first, or look with skynnet_screenshot."
            ));
        }
        Ok(Found {
            x: found["x"].as_f64().unwrap_or_default(),
            y: found["y"].as_f64().unwrap_or_default(),
            kind,
            ready: found["ready"].as_bool() == Some(true),
            name: found["name"].as_str().unwrap_or_default().to_owned(),
        })
    }

    /// Whether someone watches tab `id` now. What is only done to be seen is
    /// not done otherwise: the agent does not wait for it.
    fn watched(&self, id: u32) -> bool {
        self.state().watchers.contains_key(&id)
    }

    /// Takes the pointer to `target`, seen at `found`, and says where it is.
    /// Whoever watches sees the pointer arrive before anything is pressed.
    async fn reach(&self, cdp: &Cdp, id: u32, target: &str, found: Found) -> Result<Found, String> {
        if !self.watched(id) {
            self.move_pointer(id, &found, false, Duration::ZERO);
            return Ok(found);
        }
        self.glide(id, &found).await;
        // The page may have moved meanwhile: the pointer goes after it.
        let found = self.find(cdp, id, target, false).await?;
        self.glide(id, &found).await;
        Ok(found)
    }

    /// Takes the pointer to `to`, at the pace of a hand, and waits for it.
    async fn glide(&self, id: u32, to: &Found) {
        let Some((x, y)) = self.with_tab(id, |tab| tab.pointer) else {
            return;
        };
        let far = (to.x - x).hypot(to.y - y);
        if far >= 1.0 {
            let time = glide_time(far);
            self.move_pointer(id, to, false, time);
            sleep(time).await;
        }
    }

    /// Moves the pointer the live view shows.
    fn move_pointer(&self, id: u32, to: &Found, click: bool, time: Duration) {
        self.update(id, |tab| tab.pointer = (to.x, to.y));
        let _ = self.pointers.send(Pointer {
            tab: id,
            x: to.x,
            y: to.y,
            click,
            time,
        });
    }

    /// Puts `text` where the keyboard is: at once, or little by little for
    /// whoever watches, who can stop the agent halfway.
    async fn write(&self, cdp: &Cdp, who: &Who, id: u32, text: &str) -> Result<(), String> {
        let letters: Vec<char> = text.chars().collect();
        // A line end of two characters must not become two.
        let size = if self.watched(id) && !text.contains('\r') {
            letters.len().div_ceil(TYPED_IN).max(1)
        } else {
            letters.len().max(1)
        };
        if letters.len() <= size {
            self.call(cdp, id, "Input.insertText", json!({ "text": text }))
                .await?;
            return Ok(());
        }
        for piece in letters.chunks(size) {
            self.allowed(who)?;
            let piece: String = piece.iter().collect();
            self.call(cdp, id, "Input.insertText", json!({ "text": piece }))
                .await?;
            sleep(TYPE_EVERY).await;
        }
        Ok(())
    }

    /// A left click, as a person's.
    async fn click(&self, cdp: &Cdp, id: u32, at: &Found) -> Result<(), String> {
        let watched = self.watched(id);
        for (kind, button, buttons, count) in [
            ("mouseMoved", "none", 0, 0),
            ("mousePressed", "left", 1, 1),
            ("mouseReleased", "left", 0, 1),
        ] {
            if watched && kind != "mouseMoved" {
                sleep(PRESS).await;
            }
            if kind == "mousePressed" {
                self.move_pointer(id, at, true, Duration::ZERO);
            }
            self.call(
                cdp,
                id,
                "Input.dispatchMouseEvent",
                json!({ "type": kind, "x": at.x, "y": at.y, "button": button, "buttons": buttons, "clickCount": count }),
            )
            .await?;
        }
        Ok(())
    }

    /// One key, down and up.
    async fn press(&self, cdp: &Cdp, id: u32, key: &page::Key) -> Result<(), String> {
        let mut down = json!({
            "type": "keyDown",
            "key": key.key,
            "code": key.code,
            "windowsVirtualKeyCode": key.virtual_key,
            "nativeVirtualKeyCode": key.virtual_key,
        });
        if let Some(text) = &key.text {
            down["text"] = json!(text);
        }
        self.call(cdp, id, "Input.dispatchKeyEvent", down).await?;
        self.call(
            cdp,
            id,
            "Input.dispatchKeyEvent",
            json!({ "type": "keyUp", "key": key.key, "code": key.code, "windowsVirtualKeyCode": key.virtual_key }),
        )
        .await?;
        Ok(())
    }

    async fn set_value(&self, cdp: &Cdp, id: u32, target: &str, text: &str) -> Result<(), String> {
        let set = self
            .evaluate(
                cdp,
                id,
                page::SET_VALUE,
                &json!({ "ref": target, "text": text }),
            )
            .await?;
        if set["done"].as_bool() == Some(true) {
            return Ok(());
        }
        Err(match set["why"].as_str() {
            Some("option") => format!(
                "{target} has no option \"{text}\". It has: {}.",
                set["options"]
                    .as_array()
                    .map(|options| {
                        options
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(" | ")
                    })
                    .unwrap_or_default()
            ),
            Some("value") => format!(
                "{target} is a {} field and did not take \"{text}\". A date is written 2026-01-31, a time 13:45, a colour #aabbcc.",
                set["type"].as_str().unwrap_or("special")
            ),
            _ => format!("There is no {target} on the page now. Read it again with skynnet_snapshot."),
        })
    }

    /// Waits for the page to load, if it started to, and to stop changing.
    async fn settle(&self, cdp: &Cdp, id: u32) {
        let started = Instant::now();
        // A click takes a moment to begin a navigation.
        sleep(Duration::from_millis(60)).await;
        while started.elapsed() < LOAD_LIMIT {
            let Some(loading) = self.with_tab(id, |tab| tab.loading) else {
                return;
            };
            let ready = self
                .evaluate(cdp, id, page::STATE, &Value::Null)
                .await
                .ok()
                .and_then(|state| state["ready"].as_str().map(str::to_owned));
            let done = match ready.as_deref() {
                Some("complete") => !loading || started.elapsed() > READABLE_LIMIT,
                Some("interactive") => started.elapsed() > READABLE_LIMIT,
                _ => false,
            };
            if done {
                let quiet = self
                    .evaluate(
                        cdp,
                        id,
                        page::QUIET,
                        &json!({ "quiet": 150, "limit": 1200 }),
                    )
                    .await;
                let again = self.with_tab(id, |tab| tab.loading) == Some(true) && !loading;
                if quiet.is_ok() && !again {
                    return;
                }
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// The page after an action: the current tab, which may be one the action
    /// opened.
    async fn after(&self, cdp: &Cdp, who: &Who, id: u32, note: String) -> Result<Reply, String> {
        let current = self
            .state()
            .current
            .get(&who.conversation)
            .copied()
            .ok_or_else(|| format!("{note} That closed your only tab."))?;
        if current != id {
            self.settle(cdp, current).await;
        }
        let page = self.read(cdp, current, 0, AFTER_ACTION).await?;
        Ok(match page {
            Reply::Text(text) => Reply::Text(format!("{note} {text}")),
            other => other,
        })
    }

    /// The page of tab `id`, as the agent reads it.
    async fn read(
        &self,
        cdp: &Cdp,
        id: u32,
        from: usize,
        (text, elements): (usize, usize),
    ) -> Result<Reply, String> {
        let snapshot = self
            .evaluate(
                cdp,
                id,
                page::SNAPSHOT,
                &json!({ "maxText": text, "from": from, "maxElements": elements }),
            )
            .await?;
        let mut notes = Vec::new();
        self.update(id, |tab| {
            notes = std::mem::take(&mut tab.notes);
            // The browser may still say the ones from before the page loaded.
            tab.title = snapshot["title"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect();
            tab.url = snapshot["url"].as_str().unwrap_or_default().to_owned();
        });
        Ok(Reply::Text(format!(
            "Tab {id}. {}",
            page::describe(&snapshot, &notes)
        )))
    }

    // ---- Agents that come and go ----

    pub fn enter(&self) {
        self.state().agents += 1;
    }

    /// The conversation `id` ended: its tabs close after a while, in which
    /// the user can still see how they ended up.
    pub fn leave(self: &Arc<Self>, id: u64) {
        {
            let mut state = self.state();
            state.agents -= 1;
            state.last_agent = Instant::now();
            state.stopped.remove(&id);
            state.current.remove(&id);
            for tab in &mut state.tabs {
                tab.left |= tab.who.conversation == id;
            }
        }
        self.changed();
        let engine = self.clone();
        tokio::spawn(async move {
            sleep(engine.place.linger).await;
            while let Some(tab) = engine.tab_where(|tab| tab.who.conversation == id) {
                if engine.close_tab(tab).await.is_err() {
                    break;
                }
            }
        });
    }

    /// Closes the tabs nobody uses any more, and the browser when it has had
    /// none for a while. Returns when
    /// there have been no agents for a while: the daemon is not needed.
    pub async fn tend(&self) {
        let idle = self.place.idle;
        loop {
            sleep((idle / 3).clamp(Duration::from_millis(200), Duration::from_secs(20))).await;
            let (alone, no_tabs) = {
                let state = self.state();
                (
                    state.agents == 0 && state.paused == 0 && state.last_agent.elapsed() >= idle,
                    state.tabs.is_empty()
                        && state.acting.is_empty()
                        && state.last_tab.elapsed() >= idle,
                )
            };
            if alone {
                return;
            }
            if no_tabs {
                self.close_browser().await;
            }
            let tabs: Vec<u32> = self.state().tabs.iter().map(|tab| tab.id).collect();
            for id in tabs {
                if self.unused(id, idle * FORGOTTEN) {
                    let _ = self.close_tab(id).await;
                }
            }
        }
    }

    pub async fn status(&self) -> Value {
        let browser = self
            .running
            .lock()
            .await
            .as_ref()
            .filter(|running| !running.cdp.is_closed())
            .map(|running| json!({ "name": running.browser, "process": running.process.id }));
        let state = self.state();
        json!({
            "process": std::process::id(),
            "browser": browser,
            "agents": state.agents,
            "tabs": state.tabs.len(),
            "home": self.place.home.to_string_lossy(),
        })
    }

    // ---- What the live view asks for ----

    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    pub fn pointers(&self) -> broadcast::Receiver<Pointer> {
        self.pointers.subscribe()
    }

    /// Every tab, for whoever watches.
    pub fn tabs(&self) -> Value {
        let state = self.state();
        let tabs: Vec<Value> = state
            .tabs
            .iter()
            .map(|tab| {
                json!({
                    "id": tab.id,
                    "url": tab.url,
                    "title": tab.title,
                    "loading": tab.loading,
                    "agent": { "name": tab.who.name, "colour": tab.who.colour, "process": tab.who.process, "left": tab.left },
                    "doing": tab.doing,
                    "busy": tab.busy,
                    "stopped": state.stopped.contains(&tab.who.conversation),
                    "pointer": { "x": tab.pointer.0, "y": tab.pointer.1 },
                })
            })
            .collect();
        json!({ "tabs": tabs })
    }

    /// What the agents did after step `after`, and the number of the last one.
    pub fn steps(&self, after: u64) -> (Vec<Value>, u64) {
        let state = self.state();
        let steps = state
            .steps
            .iter()
            .filter(|step| step.number > after)
            .map(|step| {
                json!({
                    "number": step.number,
                    "at": step.at,
                    "tab": step.tab,
                    "agent": { "name": step.who.name, "colour": step.who.colour, "process": step.who.process },
                    "doing": step.doing,
                })
            })
            .collect();
        (steps, state.last_step)
    }

    /// Sends the frames of tab `id` to `frames`, for the live view `link`,
    /// which watches one tab at a time.
    pub fn watch(self: &Arc<Self>, link: u64, id: u32, frames: Frames) {
        self.unwatch(link);
        {
            let mut state = self.state();
            if !state.tabs.iter().any(|tab| tab.id == id) {
                return;
            }
            let watchers = state.watchers.entry(id).or_default();
            watchers.push((link, frames.clone()));
        }
        // Apart: the first picture takes a moment, and what the user asks
        // next does not wait for it.
        let engine = self.clone();
        tokio::spawn(async move { engine.film(id, frames).await });
    }

    /// Has tab `id` send its frames, and gives `frames` the first one.
    async fn film(&self, id: u32, frames: Frames) {
        let Some(cdp) = self.browser_now().await else {
            return;
        };
        self.wake(&cdp, id).await;
        let _ = self
            .call(
                &cdp,
                id,
                "Page.startScreencast",
                json!({ "format": "jpeg", "quality": 60, "maxWidth": WIDTH, "maxHeight": HEIGHT, "everyNthFrame": 1, "maxFramesInFlight": FRAMES_AT_ONCE, "sendLastFrame": true }),
            )
            .await;
        // A page where nothing moves may send no frame until something does.
        let shot = self
            .call(
                &cdp,
                id,
                "Page.captureScreenshot",
                json!({ "format": "jpeg", "quality": 60 }),
            )
            .await;
        let jpeg = shot
            .ok()
            .and_then(|shot| STANDARD.decode(shot["data"].as_str()?).ok());
        if let Some(jpeg) = jpeg {
            let first = Arc::new(Frame {
                tab: id,
                width: WIDTH,
                height: HEIGHT,
                jpeg,
            });
            frames.send_if_modified(|frame| {
                let none = frame.as_ref().is_none_or(|frame| frame.tab != id);
                if none {
                    *frame = Some(first);
                }
                none
            });
        }
    }

    /// The live view `link` no longer watches: with nobody left, the tab
    /// makes no more frames.
    pub fn unwatch(self: &Arc<Self>, link: u64) {
        let idle: Vec<u32> = {
            let mut state = self.state();
            let mut idle = Vec::new();
            state.watchers.retain(|id, watchers| {
                watchers.retain(|(each, _)| *each != link);
                if watchers.is_empty() {
                    idle.push(*id);
                }
                !watchers.is_empty()
            });
            for tab in &mut state.tabs {
                if idle.contains(&tab.id) {
                    tab.used = Instant::now();
                }
            }
            idle
        };
        if idle.is_empty() {
            return;
        }
        let engine = self.clone();
        tokio::spawn(async move {
            let Some(cdp) = engine.browser_now().await else {
                return;
            };
            for id in idle {
                // Someone may have come back meanwhile.
                if !engine.state().watchers.contains_key(&id) {
                    let _ = engine
                        .call(&cdp, id, "Page.stopScreencast", json!({}))
                        .await;
                }
            }
        });
    }

    /// The browser, if it runs.
    async fn browser_now(&self) -> Option<Arc<Cdp>> {
        self.running
            .lock()
            .await
            .as_ref()
            .map(|running| running.cdp.clone())
    }

    /// Hands a frame to whoever watches, and asks for the next one no sooner
    /// than needed.
    fn show(&self, cdp: &Arc<Cdp>, id: u32, session: &str, params: &Value) {
        let ack = json!({ "sessionId": params["sessionId"] });
        let (watchers, ask_at) = {
            let mut state = self.state();
            let watchers: Vec<Frames> = state
                .watchers
                .get(&id)
                .map(|watchers| watchers.iter().map(|(_, frames)| frames.clone()).collect())
                .unwrap_or_default();
            let now = Instant::now();
            let ask_at = state
                .tabs
                .iter_mut()
                .find(|tab| tab.id == id)
                .map_or(now, |tab| {
                    let at_work = tab.busy || tab.used.elapsed() < STILL_AT_WORK;
                    let every = if at_work { FRAME_AT_WORK } else { FRAME_ALONE };
                    let ask_at = tab.next_frame.max(now);
                    tab.next_frame = ask_at + every;
                    ask_at
                });
            (watchers, ask_at)
        };
        if watchers.is_empty() {
            cdp.tell(Some(session), "Page.stopScreencast", json!({}));
            return;
        }
        let side = |path: &str, usual: u32| {
            params
                .pointer(path)
                .and_then(Value::as_f64)
                .map_or(usual, |side| side.round() as u32)
        };
        if let Some(jpeg) = params["data"]
            .as_str()
            .and_then(|data| STANDARD.decode(data).ok())
        {
            let frame = Arc::new(Frame {
                tab: id,
                width: side("/metadata/deviceWidth", WIDTH),
                height: side("/metadata/deviceHeight", HEIGHT),
                jpeg,
            });
            for frames in watchers {
                let _ = frames.send(Some(frame.clone()));
            }
        }
        let (cdp, session) = (cdp.clone(), session.to_owned());
        tokio::spawn(async move {
            sleep_until(ask_at.into()).await;
            cdp.tell(Some(&session), "Page.screencastFrameAck", ack);
        });
    }

    /// The user stops the agent of tab `id`, or lets it go on.
    pub fn stop(&self, id: u32, stop: bool) {
        {
            let mut state = self.state();
            let Some(conversation) = state
                .tabs
                .iter()
                .find(|tab| tab.id == id)
                .map(|tab| tab.who.conversation)
            else {
                return;
            };
            if stop {
                state.stopped.insert(conversation);
            } else {
                state.stopped.remove(&conversation);
            }
        }
        self.changed();
    }
}

impl State {
    fn room_for(&self, who: &Who) -> Result<(), String> {
        let mine = self
            .tabs
            .iter()
            .filter(|tab| tab.who.conversation == who.conversation)
            .count();
        if mine >= MAX_TABS_EACH {
            return Err(format!(
                "You have {mine} tabs open, the most allowed. Close one with skynnet_close."
            ));
        }
        if self.tabs.len() >= MAX_TABS {
            return Err(
                "The agents have too many tabs open between them. Try again later.".to_owned(),
            );
        }
        Ok(())
    }

    /// A new tab of `who`, which becomes its current one.
    fn add(&mut self, target: String, session: String, who: Who, url: String) -> u32 {
        self.last_id += 1;
        let id = self.last_id;
        self.current.insert(who.conversation, id);
        self.last_tab = Instant::now();
        self.tabs.push(Tab {
            id,
            target,
            session,
            who,
            url,
            title: String::new(),
            loading: false,
            doing: Value::Null,
            busy: false,
            used: Instant::now(),
            resting: false,
            left: false,
            pointer: (f64::from(WIDTH) / 2.0, f64::from(HEIGHT) / 2.0),
            next_frame: Instant::now(),
            world: None,
            notes: Vec::new(),
        });
        id
    }
}

/// What the browser must know before its first page.
async fn greet(cdp: &Cdp) -> Result<(), String> {
    let only_pages = json!([{ "type": "page" }]);
    for (method, params) in [
        ("Browser.getVersion", json!({})),
        (
            "Browser.setDownloadBehavior",
            json!({ "behavior": "deny", "eventsEnabled": true }),
        ),
        (
            "Target.setDiscoverTargets",
            json!({ "discover": true, "filter": only_pages }),
        ),
        // Every page waits for this program to set it up before it runs.
        (
            "Target.setAutoAttach",
            json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true, "filter": only_pages }),
        ),
    ] {
        cdp.call(None, method, params).await?;
    }
    Ok(())
}

/// Prepares a page before it runs: nothing it does may open something on the
/// user's screen.
async fn set_up(cdp: &Cdp, session: &str) {
    let steps = [
        ("Page.enable", json!({})),
        // The dialog to choose a file is one of Windows.
        (
            "Page.setInterceptFileChooserDialog",
            json!({ "enabled": true, "cancel": true }),
        ),
        // And so is the one of Windows Hello, for passkeys.
        ("WebAuthn.enable", json!({ "enableUI": false })),
        (
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": WIDTH, "height": HEIGHT, "deviceScaleFactor": 1, "mobile": false }),
        ),
        // Every tab behaves as the one in use.
        (
            "Emulation.setFocusEmulationEnabled",
            json!({ "enabled": true }),
        ),
        ("Runtime.runIfWaitingForDebugger", json!({})),
    ];
    // Sent together, because some are only answered once the page runs.
    let sent: Vec<_> = steps
        .into_iter()
        .filter_map(|(method, params)| cdp.send(Some(session), method, params).ok())
        .collect();
    for step in sent {
        let _ = step.answer().await;
    }
}

fn web_url(text: &str) -> Result<url::Url, String> {
    address::web_address(text)
        .ok_or_else(|| format!("{text} is not a web address. Only http and https pages open."))
}
