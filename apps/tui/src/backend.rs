//! The network side of the app: a tokio task that owns the room's [`Node`] and the LAN
//! [`Browser`], carries out the UI's [`Request`]s and reports [`Update`]s back over
//! channels, so the UI loop never waits on the network. A room code lookup runs as its own
//! task beside the requests, so a leave (or a new create or join) aborts it at once.

use std::time::Duration;

use cipher_cards_core::{DisplayName, RoomSettings};
use cipher_cards_net::{
    fresh_key, Address, Browser, InternetConfig, Invite, NetConfig, NetError, Node, NodeEvent,
    NodeSetup, RoomCode, RoomFound, Snapshot,
};
use cipher_cards_protocol::{RoomId, RoomInput};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::task::{JoinError, JoinHandle};

/// How often the room is refreshed without events (rejoin waits, a late invite).
pub const REFRESH: Duration = Duration::from_millis(500);

/// Where a joiner finds the room.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Host addresses dialed in order (a LAN room found by browsing, or a manual
    /// `IP:port`), and the room id when known.
    Addrs(Vec<Address>, Option<RoomId>),
    /// An invite code.
    Invite(Invite),
    /// A room code: looked up on this network first, then (turning internet play on for
    /// this node) on the internet.
    Code(RoomCode),
}

/// Something the UI asks the network side to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Create and host a room.
    Create {
        /// The creator's display name.
        name: DisplayName,
        /// The room settings.
        settings: RoomSettings,
        /// Host it for internet play too (else on this network only).
        internet: bool,
    },
    /// Join a room as `name`, or watch it without a seat (`None`).
    Join {
        /// The player's display name; `None` to watch.
        name: Option<DisplayName>,
        /// Where the room is.
        target: Target,
    },
    /// Sign and submit a room input (settings, start, ...).
    Submit(RoomInput),
    /// Leave the room: the node stops (in the lobby a drop is a leave).
    Leave,
    /// Start (`true`) or stop browsing LAN rooms.
    Browse(bool),
}

/// Something the network side reports to the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    /// The room as this node sees it now.
    Room(Box<Snapshot>),
    /// The room's invite code.
    Invite(String),
    /// A LAN room was found (or found again with new facts).
    Found(RoomFound),
    /// The node stopped or could not start: why, for the user.
    Failed(String),
    /// Something to tell the user that does not end the room (a refused input).
    Notice(String),
    /// A room code lookup's progress, for the status line while the room screen still
    /// connects (a lookup the user has left may have sent one already).
    Lookup(String),
    /// How this node is reachable, when it changes.
    Reach(Reach),
}

/// How this node is reachable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reach {
    /// Internet play is on for this node.
    pub internet: bool,
    /// It holds a relayed address, so peers behind NAT can reach it.
    pub relayed: bool,
}

/// How the network side listens and browses.
#[derive(Clone, Debug)]
pub struct BackendConfig {
    /// The room node's config: `NetConfig::lan(port)` in the app.
    pub node: NetConfig,
    /// The browser's config.
    pub browse: NetConfig,
    /// Added to `node` for an internet room, and for a joiner whose room code is not on
    /// this network.
    pub internet: InternetConfig,
    /// How long a room code is looked for on this network before the internet.
    pub lan_lookup: Duration,
}

impl BackendConfig {
    /// A room code is looked for on this network for 5 s (mDNS answers in about a second).
    pub const LAN_LOOKUP: Duration = Duration::from_secs(5);

    /// The node listens on `port` (0 for any free port) over QUIC and TCP with mDNS, and
    /// the browser finds rooms by mDNS; internet play uses public servers only
    /// ([`InternetConfig::public`]).
    pub fn lan(port: u16) -> Self {
        BackendConfig {
            node: NetConfig::lan(port),
            browse: NetConfig::lan(0),
            internet: InternetConfig::public(),
            lan_lookup: Self::LAN_LOOKUP,
        }
    }

    /// The same, with `internet` for internet play.
    pub fn with_internet(mut self, internet: InternetConfig) -> Self {
        self.internet = internet;
        self
    }

    /// The same, with the node's parallel shuffle proofs on or off
    /// ([`NetConfig::parallel_proofs`]).
    pub fn with_parallel_proofs(mut self, parallel: bool) -> Self {
        self.node.parallel_proofs = parallel;
        self
    }

    fn internet_node(&self) -> NetConfig {
        self.node.clone().with_internet(self.internet.clone())
    }
}

/// A room code lookup in flight: the node it joined and whether it plays over the
/// internet, or why not, for the user.
type Lookup = JoinHandle<Result<(Node, bool), String>>;

struct Backend {
    config: BackendConfig,
    updates: UnboundedSender<Update>,
    node: Option<Node>,
    lookup: Option<Lookup>,
    browser: Option<Browser>,
    invite: Option<String>,
    reach: Option<Reach>,
    internet: bool,
}

/// Runs the network side until `requests` closes. Must run on a tokio runtime.
pub async fn run(
    config: BackendConfig,
    mut requests: UnboundedReceiver<Request>,
    updates: UnboundedSender<Update>,
) {
    let mut backend = Backend {
        config,
        updates,
        node: None,
        lookup: None,
        browser: None,
        invite: None,
        reach: None,
        internet: false,
    };
    let mut refresh = tokio::time::interval(REFRESH);
    loop {
        tokio::select! {
            request = requests.recv() => match request {
                Some(request) => backend.handle(request).await,
                None => break,
            },
            event = next_event(&mut backend.node) => backend.on_event(event).await,
            done = next_lookup(&mut backend.lookup) => {
                backend.lookup = None;
                backend.on_lookup(done).await;
            }
            found = next_room(&mut backend.browser) => backend.on_found(found).await,
            _ = refresh.tick() => backend.refresh().await,
        }
    }
    backend.stop_node().await;
    backend.stop_browser().await;
}

async fn next_event(node: &mut Option<Node>) -> Option<NodeEvent> {
    match node {
        Some(node) => node.next_event().await,
        None => std::future::pending().await,
    }
}

async fn next_lookup(
    lookup: &mut Option<Lookup>,
) -> Result<Result<(Node, bool), String>, JoinError> {
    match lookup {
        Some(lookup) => lookup.await,
        None => std::future::pending().await,
    }
}

async fn next_room(browser: &mut Option<Browser>) -> Option<RoomFound> {
    match browser {
        Some(browser) => browser.next_room().await,
        None => std::future::pending().await,
    }
}

impl Backend {
    fn send(&self, update: Update) {
        let _ = self.updates.send(update);
    }

    async fn handle(&mut self, request: Request) {
        match request {
            Request::Create {
                name,
                settings,
                internet,
            } => {
                self.stop_node().await;
                self.stop_browser().await;
                let config = if internet {
                    self.config.internet_node()
                } else {
                    self.config.node.clone()
                };
                let started = setup(config).and_then(|setup| Node::create(setup, name, settings));
                self.started(started, internet).await;
            }
            Request::Join { name, target } => {
                self.stop_node().await;
                self.stop_browser().await;
                let lan = self.config.node.clone();
                let started = match target {
                    Target::Code(code) => {
                        let mut lan = self.config.node.clone();
                        lan.code_lookup_timeout = self.config.lan_lookup;
                        let internet = self.config.internet_node();
                        let updates = self.updates.clone();
                        self.lookup =
                            Some(tokio::spawn(look_up(lan, internet, updates, name, code)));
                        return;
                    }
                    Target::Addrs(addrs, room) => setup(lan).and_then(|setup| match name {
                        Some(name) => Node::join(setup, name, addrs, room),
                        None => Node::spectate(setup, addrs, room),
                    }),
                    Target::Invite(invite) => setup(lan).and_then(|setup| match name {
                        Some(name) => Node::join_invite(setup, name, &invite),
                        None => Node::spectate_invite(setup, &invite),
                    }),
                };
                self.started(started, false).await;
            }
            Request::Submit(input) => {
                let sent = match &self.node {
                    Some(node) => node.submit(input),
                    None => Err(NetError::Stopped),
                };
                if let Err(e) = sent {
                    self.send(Update::Notice(e.to_string()));
                }
            }
            Request::Leave => self.stop_node().await,
            Request::Browse(true) => {
                if self.browser.is_none() {
                    match Browser::start(self.config.browse.clone()) {
                        Ok(browser) => self.browser = Some(browser),
                        Err(e) => self.send(Update::Notice(format!("LAN browsing is off: {e}"))),
                    }
                }
            }
            Request::Browse(false) => self.stop_browser().await,
        }
    }

    async fn started(&mut self, node: Result<Node, NetError>, internet: bool) {
        match node {
            Ok(node) => {
                self.node = Some(node);
                self.internet = internet;
                self.refresh().await;
            }
            Err(e) => self.send(Update::Failed(e.to_string())),
        }
    }

    async fn on_lookup(&mut self, done: Result<Result<(Node, bool), String>, JoinError>) {
        match done {
            Ok(Ok((node, internet))) => self.started(Ok(node), internet).await,
            Ok(Err(reason)) => self.send(Update::Failed(reason)),
            Err(e) if e.is_cancelled() => {}
            Err(e) => self.send(Update::Failed(format!("the room code lookup failed: {e}"))),
        }
    }

    /// Aborts a room code lookup in flight; a node it joined just before is stopped.
    async fn cancel_lookup(&mut self) {
        if let Some(lookup) = self.lookup.take() {
            lookup.abort();
            if let Ok(Ok((node, _))) = lookup.await {
                let _ = node.shutdown().await;
            }
        }
    }

    async fn on_event(&mut self, event: Option<NodeEvent>) {
        match event {
            Some(NodeEvent::Rejected { input, reason }) => {
                self.send(Update::Notice(format!("{input} refused: {reason}")));
                self.refresh().await;
            }
            Some(NodeEvent::HostRejected { .. }) => {
                self.send(Update::Notice(
                    "The host sent an invalid move; moving to another host.".into(),
                ));
                self.refresh().await;
            }
            Some(NodeEvent::Removed(removal)) => {
                self.stop_node().await;
                self.send(Update::Failed(crate::view::removal_text(&removal, None)));
            }
            Some(NodeEvent::Stopped(reason)) => {
                self.stop_node().await;
                self.send(Update::Failed(reason));
            }
            Some(_) => self.refresh().await,
            None => {
                let reason = match self.node.take() {
                    Some(node) => match node.shutdown().await {
                        Ok(()) => "the room closed".to_owned(),
                        Err(e) => e.to_string(),
                    },
                    None => return,
                };
                self.send(Update::Failed(reason));
            }
        }
    }

    async fn on_found(&mut self, found: Option<RoomFound>) {
        match found {
            Some(found) => self.send(Update::Found(found)),
            None => self.browser = None,
        }
    }

    async fn refresh(&mut self) {
        let Some(node) = &self.node else {
            return;
        };
        let (snapshot, invite) = (node.snapshot().await, node.invite().await);
        let relayed = self.internet
            && node
                .listen_addrs()
                .await
                .is_ok_and(|addrs| addrs.iter().any(|a| a.to_string().contains("/p2p-circuit")));
        if let Ok(snapshot) = snapshot {
            self.send(Update::Room(Box::new(snapshot)));
        }
        let reach = Reach {
            internet: self.internet,
            relayed,
        };
        if self.reach != Some(reach) {
            self.reach = Some(reach);
            self.send(Update::Reach(reach));
        }
        if let Ok(invite) = invite {
            let code = invite.to_string();
            if self.invite.as_ref() != Some(&code) {
                self.invite = Some(code.clone());
                self.send(Update::Invite(code));
            }
        }
    }

    async fn stop_node(&mut self) {
        self.cancel_lookup().await;
        self.invite = None;
        self.reach = None;
        self.internet = false;
        if let Some(node) = self.node.take() {
            let _ = node.shutdown().await;
        }
    }

    async fn stop_browser(&mut self) {
        if let Some(browser) = self.browser.take() {
            browser.shutdown().await;
        }
    }
}

fn setup(config: NetConfig) -> Result<NodeSetup, NetError> {
    Ok(NodeSetup::new(
        config,
        fresh_key()?,
        cipher_cards_registry::plugins(),
    ))
}

async fn join_code(
    config: NetConfig,
    name: Option<DisplayName>,
    code: RoomCode,
) -> Result<Node, NetError> {
    let setup = setup(config)?;
    match name {
        Some(name) => Node::join_code(setup, name, code).await,
        None => Node::spectate_code(setup, code).await,
    }
}

/// Finds room `code` on this network (`lan`, mDNS within `lan_lookup`), else on the
/// internet (`internet`), and joins or watches it, telling the user each step.
async fn look_up(
    lan: NetConfig,
    internet: NetConfig,
    updates: UnboundedSender<Update>,
    name: Option<DisplayName>,
    code: RoomCode,
) -> Result<(Node, bool), String> {
    let _ = updates.send(Update::Lookup(format!(
        "Looking for room {code} on this network..."
    )));
    match join_code(lan, name.clone(), code).await {
        Ok(node) => return Ok((node, false)),
        Err(NetError::RoomNotFound { .. }) => {}
        Err(e) => return Err(e.to_string()),
    }
    let _ = updates.send(Update::Lookup(format!(
        "Room {code} is not on this network; looking on the internet..."
    )));
    match join_code(internet, name, code).await {
        Ok(node) => Ok((node, true)),
        Err(NetError::RoomNotFound { .. }) => Err(format!(
            "No room {code} on this network or on the internet: check the code, or ask the \
             host for the invite code"
        )),
        Err(e) => Err(format!("Internet play: {e}")),
    }
}
