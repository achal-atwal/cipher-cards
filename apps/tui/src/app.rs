//! The app's state and key handling, without a terminal or a network: keys and network
//! updates go in, [`Effect`]s come out, and [`view`](crate::view) draws the state.

use std::net::SocketAddr;
use std::time::Instant;

use cipher_cards_core::{DisplayName, GameMeta, Phase, Seat};
use cipher_cards_net::{manual_addrs, InviteError, JoinCode, JoinCodeError, RoomFound, Snapshot};
use cipher_cards_protocol::RoomInput;
use cipher_cards_registry::GameEntry;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::backend::{Reach, Request, Target, Update};
use crate::look::Look;
use crate::settings::SettingsForm;
use crate::sound::Cue;
use crate::table::{Table, TableInput};

/// Longest text a field takes (an invite code with eight long addresses fits).
pub const MAX_INPUT: usize = 2048;

/// What the app wants done outside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Ask the network side.
    Net(Request),
    /// Put this text on the clipboard.
    Copy(String),
    /// Play this sound.
    Sound(Cue),
    /// Leave the app.
    Quit,
}

/// A one-line text field.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextInput {
    text: String,
}

impl TextInput {
    /// A field holding `text`.
    pub fn new(text: impl Into<String>) -> Self {
        TextInput { text: text.into() }
    }

    /// The text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Takes a typed key; `true` if the field used it.
    fn key(&mut self, key: &KeyEvent) -> bool {
        match key.code {
            KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.paste(&c.to_string());
                true
            }
            KeyCode::Backspace => {
                self.text.pop();
                true
            }
            _ => false,
        }
    }

    /// Appends pasted text, without line breaks or control characters.
    fn paste(&mut self, text: &str) {
        for c in text.chars().filter(|c| !c.is_control()) {
            if self.text.len() + c.len_utf8() > MAX_INPUT {
                break;
            }
            self.text.push(c);
        }
    }
}

/// The Home menu's entries.
pub const HOME_MENU: [&str; 3] = ["Create a room", "Join a room", "Quit"];

/// The Create screen: the name, the settings form, then where the room plays.
#[derive(Clone, Debug)]
pub struct CreateScreen {
    /// The room settings.
    pub form: SettingsForm,
    /// The name field has the focus (else the form's focused row, or the network row).
    pub on_name: bool,
    /// The network row (LAN only, or the internet too) has the focus.
    pub on_network: bool,
    /// Host the room for internet play too.
    pub internet: bool,
}

/// What has the focus on the Join screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinFocus {
    /// The display name.
    Name,
    /// The watch-only toggle.
    Watch,
    /// A manual `IP:port`.
    Address,
    /// A room code or an invite code.
    Code,
    /// The LAN room at this index of [`App::rooms`].
    Room(usize),
}

/// The Join screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinScreen {
    /// The focused field.
    pub focus: JoinFocus,
    /// Watch without a seat.
    pub watch: bool,
    /// The manual address field.
    pub address: TextInput,
    /// The room or invite code field.
    pub code: TextInput,
}

/// Where leaving the room returns to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Back {
    /// The Home menu (after creating).
    Home,
    /// The Join screen (after joining).
    Join,
}

/// The room screen: the lobby, then the table once the game starts, then the results.
#[derive(Clone, Debug)]
pub struct RoomScreen {
    /// The room as the node last reported it; `None` while connecting.
    pub snapshot: Option<Box<Snapshot>>,
    /// The room's invite code, once known.
    pub invite: Option<String>,
    /// How this node is reachable.
    pub reach: Reach,
    /// The host's settings form, while open.
    pub editing: Option<SettingsForm>,
    /// The host's seat rearranging, while open.
    pub rearrange: Option<Rearrange>,
    /// The game's table, once the game has started.
    pub table: Option<Table>,
    /// Where leaving returns to.
    pub back: Back,
    /// Where this watcher found the room, so `j` can join it with a seat; `None` for a
    /// player.
    pub watching: Option<Target>,
}

/// The host moving players between seats in the lobby: pick one seat, then the seat to swap
/// it with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rearrange {
    /// The highlighted seat, as an index into the seated seats in seat order.
    pub cursor: usize,
    /// The seat picked to move, if any.
    pub picked: Option<Seat>,
}

impl RoomScreen {
    /// A room being connected to; leaving returns to `back`.
    pub fn new(back: Back) -> Self {
        RoomScreen {
            snapshot: None,
            invite: None,
            reach: Reach::default(),
            editing: None,
            rearrange: None,
            table: None,
            back,
            watching: None,
        }
    }

    /// This node watches the room without a seat and can ask for one.
    pub fn can_take_seat(&self) -> bool {
        self.watching.is_some()
            && self
                .snapshot
                .as_ref()
                .is_some_and(|s| s.spectator && s.live)
    }

    /// The seated seats, in seat order.
    pub fn seated(&self) -> Vec<Seat> {
        self.snapshot
            .as_ref()
            .map(|s| s.seats.iter().collect())
            .unwrap_or_default()
    }

    /// The host can rearrange the seats: in its lobby, with two players or more.
    pub fn can_rearrange(&self) -> bool {
        self.is_host() && self.in_lobby() && self.seated().len() >= 2
    }

    /// The game is being played (dealt, played, paused or between hands).
    pub fn at_table(&self) -> bool {
        self.snapshot.as_ref().is_some_and(|s| {
            !matches!(
                s.phase,
                None | Some(Phase::Lobby) | Some(Phase::Ended { .. })
            )
        })
    }

    /// The game is over.
    pub fn ended(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|s| matches!(s.phase, Some(Phase::Ended { .. })))
    }

    /// The room is in its lobby.
    pub fn in_lobby(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|s| s.phase == Some(Phase::Lobby))
    }

    /// This node hosts the room.
    pub fn is_host(&self) -> bool {
        self.snapshot.as_ref().is_some_and(|s| s.host && s.live)
    }
}

/// Which screen is shown.
#[derive(Clone, Debug)]
pub enum Screen {
    /// The Home menu, with the selected entry.
    Home(usize),
    /// Create a room.
    Create(CreateScreen),
    /// Join a room.
    Join(JoinScreen),
    /// In a room.
    Room(RoomScreen),
}

/// The whole app state.
#[derive(Debug)]
pub struct App {
    /// The display name field, shared by Create and Join.
    pub name: TextInput,
    /// The screen shown.
    pub screen: Screen,
    /// The last message for the user.
    pub status: Option<String>,
    /// LAN rooms found while browsing.
    pub rooms: Vec<RoomFound>,
    /// The `--profile` this instance runs under.
    pub profile: Option<String>,
    /// This build plays sound and found an output device.
    pub sound_available: bool,
    /// The user turned sound off (`m`, or `--mute`).
    pub muted: bool,
    /// The rules panel is open, scrolled down this many rows.
    pub rules: Option<u16>,
    /// Colours and Unicode, or the fallbacks (`--no-color`, `--ascii`, `NO_COLOR`).
    pub look: Look,
    /// New rooms play over the internet too unless changed on Create (`--internet`).
    pub internet: bool,
    games: &'static [GameEntry],
    now: Instant,
}

impl App {
    /// The Home screen; a profile that is a valid display name is the default name.
    pub fn new(games: &'static [GameEntry], profile: Option<String>) -> Self {
        let name = profile
            .as_deref()
            .and_then(|p| DisplayName::new(p).ok())
            .map(|n| n.to_string())
            .unwrap_or_default();
        App {
            name: TextInput::new(name),
            screen: Screen::Home(0),
            status: None,
            rooms: Vec::new(),
            profile,
            sound_available: false,
            muted: false,
            rules: None,
            look: Look::default(),
            internet: false,
            games,
            now: Instant::now(),
        }
    }

    /// Lets time pass: the UI calls this a few times a second (a challenge reveal hides
    /// after a moment).
    pub fn tick(&mut self, now: Instant) {
        self.now = now;
        if let Screen::Room(RoomScreen {
            table: Some(table), ..
        }) = &mut self.screen
        {
            table.tick(now);
        }
    }

    /// The games offered.
    pub fn games(&self) -> &'static [GameEntry] {
        self.games
    }

    /// Why the name field does not hold a display name (`None` if it does).
    pub fn name_problem(&self) -> Option<String> {
        DisplayName::new(self.name.text())
            .err()
            .map(|e| e.to_string())
    }

    /// The game whose rules the rules panel shows: the one chosen on the Create screen, or
    /// the room's.
    pub fn rules_game(&self) -> Option<GameMeta> {
        match &self.screen {
            Screen::Create(create) => Some(create.form.meta()),
            Screen::Room(room) => room
                .snapshot
                .as_ref()
                .and_then(|s| s.settings.as_ref())
                .and_then(|s| cipher_cards_registry::get(&s.game))
                .map(GameEntry::meta),
            Screen::Home(_) | Screen::Join(_) => None,
        }
    }

    /// The rules panel can scroll down at most `max` rows at its drawn size.
    pub fn limit_rules(&mut self, max: u16) {
        if let Some(scroll) = &mut self.rules {
            *scroll = (*scroll).min(max);
        }
    }

    /// `?` opens the rules panel where it is not typed into a field (the name may hold it).
    fn opens_rules(&self, key: &KeyEvent) -> bool {
        let typed = match &self.screen {
            Screen::Create(create) => create.on_name,
            Screen::Room(room) => room.editing.is_some(),
            Screen::Home(_) | Screen::Join(_) => true,
        };
        (key.code == KeyCode::F(1) || (key.code == KeyCode::Char('?') && !typed))
            && self.rules_game().is_some()
    }

    fn rules_key(&mut self, key: &KeyEvent) {
        let Some(scroll) = &mut self.rules else {
            return;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') | KeyCode::F(1) => self.rules = None,
            KeyCode::Up => *scroll = scroll.saturating_sub(1),
            KeyCode::Down => *scroll = scroll.saturating_add(1),
            KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
            KeyCode::PageDown => *scroll = scroll.saturating_add(10),
            _ => {}
        }
    }

    /// Takes a key press.
    pub fn on_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if key.kind == KeyEventKind::Release {
            return Vec::new();
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return vec![Effect::Net(Request::Leave), Effect::Quit];
        }
        if self.rules.is_some() {
            if self.rules_game().is_some() {
                self.rules_key(&key);
                return Vec::new();
            }
            self.rules = None;
        }
        if self.opens_rules(&key) {
            self.rules = Some(0);
            return Vec::new();
        }
        match self.screen {
            Screen::Home(_) => self.home_key(key),
            Screen::Create(_) => self.create_key(key),
            Screen::Join(_) => self.join_key(key),
            Screen::Room(_) => self.room_key(key),
        }
    }

    /// Takes pasted text (into the focused text field, if any).
    pub fn on_paste(&mut self, text: &str) {
        match &mut self.screen {
            Screen::Create(c) if c.on_name => self.name.paste(text),
            Screen::Join(j) => match j.focus {
                JoinFocus::Name => self.name.paste(text),
                JoinFocus::Address => j.address.paste(text),
                JoinFocus::Code => j.code.paste(text),
                _ => {}
            },
            _ => {}
        }
    }

    /// Takes an update from the network side.
    pub fn on_update(&mut self, update: Update) -> Vec<Effect> {
        match update {
            Update::Found(found) => {
                match self.rooms.iter_mut().find(|r| r.peer == found.peer) {
                    Some(room) => *room = found,
                    None => self.rooms.push(found),
                }
                Vec::new()
            }
            Update::Notice(notice) => {
                self.status = Some(notice);
                Vec::new()
            }
            Update::Lookup(step) => {
                if matches!(&self.screen, Screen::Room(room) if room.snapshot.is_none()) {
                    self.status = Some(step);
                }
                Vec::new()
            }
            Update::Room(snapshot) => {
                let mut cue = None;
                if let Screen::Room(room) = &mut self.screen {
                    if room.snapshot.is_none() && snapshot.live {
                        self.status = None;
                    }
                    if room.snapshot.is_some() || snapshot.live {
                        let started = !matches!(snapshot.phase, None | Some(Phase::Lobby));
                        if let (true, None, Some(settings)) =
                            (started, &room.table, &snapshot.settings)
                        {
                            room.table = Some(Table::for_game(&settings.game));
                        }
                        if let Some(table) = &mut room.table {
                            cue = table.update(&snapshot, self.now);
                        }
                        room.snapshot = Some(snapshot);
                        if !room.can_rearrange() {
                            room.rearrange = None;
                        }
                        let seated = room.seated();
                        if let Some(rearrange) = &mut room.rearrange {
                            rearrange.cursor = rearrange.cursor.min(seated.len().saturating_sub(1));
                            rearrange.picked = rearrange.picked.filter(|s| seated.contains(s));
                        }
                    }
                }
                match cue {
                    Some(cue) if self.sound_available && !self.muted => vec![Effect::Sound(cue)],
                    _ => Vec::new(),
                }
            }
            Update::Invite(code) => {
                if let Screen::Room(room) = &mut self.screen {
                    room.invite = Some(code);
                }
                Vec::new()
            }
            Update::Reach(reach) => {
                if let Screen::Room(room) = &mut self.screen {
                    room.reach = reach;
                }
                Vec::new()
            }
            Update::Failed(reason) => {
                let back = match &self.screen {
                    Screen::Room(room) => room.back,
                    _ => {
                        self.status = Some(reason);
                        return Vec::new();
                    }
                };
                self.status = Some(reason);
                self.go_back(back)
            }
        }
    }

    fn go_back(&mut self, back: Back) -> Vec<Effect> {
        self.rules = None;
        match back {
            Back::Home => {
                self.screen = Screen::Home(0);
                Vec::new()
            }
            Back::Join => self.open_join(),
        }
    }

    fn open_join(&mut self) -> Vec<Effect> {
        self.rooms.clear();
        self.screen = Screen::Join(JoinScreen {
            focus: JoinFocus::Name,
            watch: false,
            address: TextInput::default(),
            code: TextInput::default(),
        });
        vec![Effect::Net(Request::Browse(true))]
    }

    fn home_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Screen::Home(selected) = &mut self.screen else {
            return Vec::new();
        };
        let choice = match key.code {
            KeyCode::Up => {
                *selected = selected.saturating_sub(1);
                return Vec::new();
            }
            KeyCode::Down => {
                *selected = (*selected + 1).min(HOME_MENU.len() - 1);
                return Vec::new();
            }
            KeyCode::Enter => *selected,
            KeyCode::Char('c') => 0,
            KeyCode::Char('j') => 1,
            KeyCode::Char('q') | KeyCode::Esc => 2,
            KeyCode::Char('m') => return self.toggle_mute(),
            _ => return Vec::new(),
        };
        self.status = None;
        match choice {
            0 => {
                self.screen = Screen::Create(CreateScreen {
                    form: SettingsForm::new(self.games),
                    on_name: true,
                    on_network: false,
                    internet: self.internet,
                });
                Vec::new()
            }
            1 => self.open_join(),
            _ => vec![Effect::Quit],
        }
    }

    fn create_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Screen::Create(create) = &mut self.screen else {
            return Vec::new();
        };
        match key.code {
            KeyCode::Esc => {
                self.screen = Screen::Home(0);
                return Vec::new();
            }
            KeyCode::Enter => {}
            KeyCode::Up | KeyCode::BackTab => {
                if create.on_network {
                    create.on_network = false;
                } else if !create.on_name && !create.form.move_focus(-1) {
                    create.on_name = true;
                }
                return Vec::new();
            }
            KeyCode::Down | KeyCode::Tab => {
                if create.on_name {
                    create.on_name = false;
                    create.form.focus_end(false);
                } else if !create.on_network && !create.form.move_focus(1) {
                    create.on_network = true;
                }
                return Vec::new();
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if create.on_network => {
                create.internet = !create.internet;
                return Vec::new();
            }
            KeyCode::Left if !create.on_name => {
                create.form.change(-1);
                return Vec::new();
            }
            KeyCode::Right if !create.on_name => {
                create.form.change(1);
                return Vec::new();
            }
            _ => {
                if create.on_name {
                    self.name.key(&key);
                }
                return Vec::new();
            }
        }
        let name = match DisplayName::new(self.name.text()) {
            Ok(name) => name,
            Err(e) => {
                create.on_name = true;
                create.on_network = false;
                self.status = Some(e.to_string());
                return Vec::new();
            }
        };
        let settings = match create.form.settings() {
            Ok(settings) => settings,
            Err(e) => {
                self.status = Some(e);
                return Vec::new();
            }
        };
        let internet = create.internet;
        self.status = Some(if internet {
            "Creating the room (online: finding a relay)...".into()
        } else {
            "Creating the room...".into()
        });
        self.screen = Screen::Room(RoomScreen::new(Back::Home));
        vec![Effect::Net(Request::Create {
            name,
            settings,
            internet,
        })]
    }

    fn join_order(&self) -> Vec<JoinFocus> {
        let mut order = vec![
            JoinFocus::Name,
            JoinFocus::Watch,
            JoinFocus::Address,
            JoinFocus::Code,
        ];
        order.extend((0..self.rooms.len()).map(JoinFocus::Room));
        order
    }

    fn join_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let order = self.join_order();
        let Screen::Join(join) = &mut self.screen else {
            return Vec::new();
        };
        let at = order.iter().position(|f| *f == join.focus).unwrap_or(0);
        match key.code {
            KeyCode::Esc => {
                self.screen = Screen::Home(0);
                return vec![Effect::Net(Request::Browse(false))];
            }
            KeyCode::Up | KeyCode::BackTab => {
                join.focus = order[at.saturating_sub(1)];
                return Vec::new();
            }
            KeyCode::Down | KeyCode::Tab => {
                join.focus = order[(at + 1).min(order.len() - 1)];
                return Vec::new();
            }
            KeyCode::Enter => {}
            KeyCode::Char(' ') if join.focus == JoinFocus::Watch => {
                join.watch = !join.watch;
                return Vec::new();
            }
            _ => {
                match join.focus {
                    JoinFocus::Name => self.name.key(&key),
                    JoinFocus::Address => join.address.key(&key),
                    JoinFocus::Code => join.code.key(&key),
                    _ => false,
                };
                return Vec::new();
            }
        }
        let target = match join.focus {
            JoinFocus::Name | JoinFocus::Watch => {
                join.focus = order[at + 1];
                return Vec::new();
            }
            JoinFocus::Address => match parse_address(join.address.text()) {
                Ok(addr) => Target::Addrs(manual_addrs(addr).to_vec(), None),
                Err(e) => {
                    self.status = Some(e);
                    return Vec::new();
                }
            },
            JoinFocus::Code => match JoinCode::parse(join.code.text()) {
                Ok(JoinCode::Room(code)) => Target::Code(code),
                Ok(JoinCode::Invite(invite)) => Target::Invite(invite),
                Err(e) => {
                    self.status = Some(code_problem(&e));
                    return Vec::new();
                }
            },
            JoinFocus::Room(i) => match self.rooms.get(i) {
                Some(room) => Target::Addrs(room.addrs.clone(), Some(room.info.room_id)),
                None => return Vec::new(),
            },
        };
        let name = if join.watch {
            None
        } else {
            match DisplayName::new(self.name.text()) {
                Ok(name) => Some(name),
                Err(e) => {
                    join.focus = JoinFocus::Name;
                    self.status = Some(e.to_string());
                    return Vec::new();
                }
            }
        };
        self.status = Some("Connecting...".into());
        let mut room = RoomScreen::new(Back::Join);
        if name.is_none() {
            room.watching = Some(target.clone());
        }
        self.screen = Screen::Room(room);
        vec![
            Effect::Net(Request::Browse(false)),
            Effect::Net(Request::Join { name, target }),
        ]
    }

    fn room_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Screen::Room(room) = &mut self.screen else {
            return Vec::new();
        };
        if let Some(form) = &mut room.editing {
            match key.code {
                KeyCode::Esc => room.editing = None,
                KeyCode::Up | KeyCode::BackTab => {
                    form.move_focus(-1);
                }
                KeyCode::Down | KeyCode::Tab => {
                    form.move_focus(1);
                }
                KeyCode::Left => form.change(-1),
                KeyCode::Right => form.change(1),
                KeyCode::Enter => match form.settings() {
                    Ok(settings) => {
                        room.editing = None;
                        self.status = Some("Settings sent".into());
                        return vec![Effect::Net(Request::Submit(RoomInput::SetSettings(
                            settings,
                        )))];
                    }
                    Err(e) => self.status = Some(e),
                },
                _ => {}
            }
            return Vec::new();
        }
        if room.rearrange.is_some() {
            return self.rearrange_key(&key);
        }
        let take_seat = key.code == KeyCode::Char('j') && room.can_take_seat();
        if room.at_table()
            && !take_seat
            && !matches!(key.code, KeyCode::Char('l' | 'c' | 'i' | 'm'))
        {
            // Esc does not leave mid-game (the table uses it to clear the picked cards).
            let Some(table) = &mut room.table else {
                return Vec::new();
            };
            return match table.key(&key) {
                TableInput::Ignored | TableInput::Handled => Vec::new(),
                TableInput::Act(action) => {
                    self.status = None;
                    vec![Effect::Net(Request::Submit(RoomInput::Act(action)))]
                }
                TableInput::Notice(notice) => {
                    self.status = Some(notice);
                    Vec::new()
                }
            };
        }
        let leave = matches!(key.code, KeyCode::Enter) && room.ended();
        match key.code {
            _ if take_seat => self.take_seat(),
            _ if leave => self.leave(),
            KeyCode::Esc | KeyCode::Char('l') => self.leave(),
            KeyCode::Char('m') => self.toggle_mute(),
            KeyCode::Char('c') => match room.snapshot.as_ref().and_then(|s| s.room_code()) {
                Some(code) => {
                    self.status = Some(
                        "Room code copied (if your terminal allows it; it is shown here too)"
                            .into(),
                    );
                    vec![Effect::Copy(code.to_string())]
                }
                None => {
                    self.status = Some("No room code yet".into());
                    Vec::new()
                }
            },
            KeyCode::Char('i') => match &room.invite {
                Some(code) => {
                    self.status = Some(
                        "Invite code copied (if your terminal allows it; it is shown here too)"
                            .into(),
                    );
                    vec![Effect::Copy(code.clone())]
                }
                None => {
                    self.status = Some("No invite code yet".into());
                    Vec::new()
                }
            },
            KeyCode::Char('s') if room.is_host() && room.in_lobby() => {
                let settings = room.snapshot.as_ref().and_then(|s| s.settings.as_ref());
                room.editing = settings.and_then(|s| SettingsForm::from_settings(self.games, s));
                Vec::new()
            }
            KeyCode::Char('r') if room.can_rearrange() => {
                room.rearrange = Some(Rearrange::default());
                self.status = Some("Pick a player to move, then the seat to swap with".into());
                Vec::new()
            }
            KeyCode::Enter if room.is_host() && room.in_lobby() => {
                self.status = Some("Starting...".into());
                vec![Effect::Net(Request::Submit(RoomInput::Start))]
            }
            _ => Vec::new(),
        }
    }

    fn rearrange_key(&mut self, key: &KeyEvent) -> Vec<Effect> {
        let Screen::Room(room) = &mut self.screen else {
            return Vec::new();
        };
        let seated = room.seated();
        let Some(rearrange) = &mut room.rearrange else {
            return Vec::new();
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('r') => {
                room.rearrange = None;
                self.status = None;
            }
            KeyCode::Up => rearrange.cursor = rearrange.cursor.saturating_sub(1),
            KeyCode::Down => {
                rearrange.cursor = (rearrange.cursor + 1).min(seated.len().saturating_sub(1));
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                let Some(&seat) = seated.get(rearrange.cursor) else {
                    return Vec::new();
                };
                match rearrange.picked {
                    None => {
                        rearrange.picked = Some(seat);
                        self.status = Some("Now pick the seat to swap with".into());
                    }
                    Some(picked) if picked == seat => {
                        rearrange.picked = None;
                        self.status =
                            Some("Pick a player to move, then the seat to swap with".into());
                    }
                    Some(picked) => {
                        room.rearrange = None;
                        self.status = Some("Seat swap sent".into());
                        return vec![Effect::Net(Request::Submit(RoomInput::SwapSeats(
                            picked, seat,
                        )))];
                    }
                }
            }
            _ => {}
        }
        Vec::new()
    }

    /// A watcher joins the room it watches as a player: in the lobby it takes a free seat,
    /// mid-game a pending one that is seated at the next hand. The watching node stops and a
    /// joining node with a new key takes its place.
    fn take_seat(&mut self) -> Vec<Effect> {
        let Screen::Room(room) = &self.screen else {
            return Vec::new();
        };
        let Some(target) = room.watching.clone() else {
            return Vec::new();
        };
        let name = match DisplayName::new(self.name.text()) {
            Ok(name) => name,
            Err(e) => {
                self.status = Some(format!(
                    "Pick a display name first (l, then the Name field on Join): {e}"
                ));
                return Vec::new();
            }
        };
        self.status = Some(format!("Taking a seat as {name}..."));
        self.screen = Screen::Room(RoomScreen::new(room.back));
        vec![Effect::Net(Request::Join {
            name: Some(name),
            target,
        })]
    }

    fn toggle_mute(&mut self) -> Vec<Effect> {
        if !self.sound_available {
            self.status = Some(if cfg!(feature = "sound") {
                "No sound: no audio output device was found".into()
            } else {
                "No sound: this build has no sound (build with --features sound)".into()
            });
            return Vec::new();
        }
        self.muted = !self.muted;
        self.status = Some(if self.muted { "Sound off" } else { "Sound on" }.into());
        Vec::new()
    }

    fn leave(&mut self) -> Vec<Effect> {
        let Screen::Room(room) = &self.screen else {
            return Vec::new();
        };
        let back = room.back;
        self.status = Some("You left the room".into());
        let mut effects = vec![Effect::Net(Request::Leave)];
        effects.extend(self.go_back(back));
        effects
    }
}

/// A manual address: `IP:port` (IPv6 in brackets), or why not.
pub fn parse_address(text: &str) -> Result<SocketAddr, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("type the host's address, e.g. 192.168.1.20:4001".into());
    }
    text.parse::<SocketAddr>()
        .map_err(|_| format!("{text:?} is not an IP:port address (e.g. 192.168.1.20:4001)"))
}

/// A user-facing message for an invite code that does not decode.
pub fn invite_problem(e: &InviteError) -> String {
    match e {
        InviteError::Prefix => format!("Not an invite code: {e}"),
        InviteError::Char { .. } | InviteError::Length | InviteError::Checksum => {
            format!("Typo: {e}")
        }
        _ => format!("Not a valid invite: {e}"),
    }
}

/// A user-facing message for a Join box text that is neither a room code nor an invite.
pub fn code_problem(e: &JoinCodeError) -> String {
    match e {
        JoinCodeError::Invite(e) => invite_problem(e),
        JoinCodeError::Room(e) => format!(
            "Not a room code: {e} (room codes look like ABCDE-12345, invite codes start with CC1-)"
        ),
        _ => e.to_string(),
    }
}

/// Why the Join box's text is neither a room code nor an invite (`None` if it is one, or
/// the box is empty).
pub fn code_hint(text: &str) -> Option<String> {
    if text.trim().is_empty() {
        return None;
    }
    JoinCode::validate(text).err().map(|e| code_problem(&e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cipher_cards_net::Invite;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn typed(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_key(key(KeyCode::Char(c)));
        }
    }

    fn app() -> App {
        App::new(cipher_cards_registry::all(), None)
    }

    #[test]
    fn create_needs_a_valid_name() {
        let mut app = app();
        assert!(app.on_key(key(KeyCode::Char('c'))).is_empty());
        assert!(matches!(app.screen, Screen::Create(_)));
        assert!(app.name_problem().is_some());
        assert!(app.on_key(key(KeyCode::Enter)).is_empty());
        assert!(matches!(app.screen, Screen::Create(_)));
        typed(&mut app, "Achal 🙂");
        assert!(app.name_problem().unwrap().contains("not allowed"));
        app.on_key(key(KeyCode::Backspace));
        app.on_key(key(KeyCode::Backspace));
        assert_eq!(app.name_problem(), None);
        // Move to the shuffle row and raise it to Medium.
        for _ in 0..3 {
            app.on_key(key(KeyCode::Down));
        }
        app.on_key(key(KeyCode::Right));
        let effects = app.on_key(key(KeyCode::Enter));
        let [Effect::Net(Request::Create {
            name,
            settings,
            internet: false,
        })] = effects.as_slice()
        else {
            panic!("{effects:?}");
        };
        assert_eq!(name.as_str(), "Achal");
        assert_eq!(settings.shuffle_rounds.map(|r| r.get()), Some(80));
        assert!(matches!(app.screen, Screen::Room(_)));
    }

    #[test]
    fn the_profile_is_the_default_name() {
        let app = App::new(cipher_cards_registry::all(), Some("alice".into()));
        assert_eq!(app.name.text(), "alice");
        let app = App::new(cipher_cards_registry::all(), Some("(bad)".into()));
        assert_eq!(app.name.text(), "");
    }

    #[test]
    fn join_by_address_checks_it() {
        let mut app = App::new(cipher_cards_registry::all(), Some("Bea".into()));
        let effects = app.on_key(key(KeyCode::Char('j')));
        assert_eq!(effects, [Effect::Net(Request::Browse(true))]);
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Down));
        typed(&mut app, "192.168.1.20");
        assert!(app.on_key(key(KeyCode::Enter)).is_empty());
        assert!(app.status.as_deref().unwrap().contains("not an IP:port"));
        typed(&mut app, ":4001");
        let effects = app.on_key(key(KeyCode::Enter));
        let addr: SocketAddr = "192.168.1.20:4001".parse().unwrap();
        assert_eq!(
            effects,
            [
                Effect::Net(Request::Browse(false)),
                Effect::Net(Request::Join {
                    name: Some(DisplayName::new("Bea").unwrap()),
                    target: Target::Addrs(manual_addrs(addr).to_vec(), None),
                })
            ]
        );
    }

    #[test]
    fn join_by_invite_reports_typos_and_watches_without_a_name() {
        let room = cipher_cards_protocol::RoomId([7; 32]);
        let addr = "192.168.1.20:4001".parse().unwrap();
        let code = Invite::new(room, addr).unwrap().to_string();
        let mut app = app();
        app.on_key(key(KeyCode::Char('j')));
        // Watch only, then the invite field.
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Char(' ')));
        app.on_key(key(KeyCode::Down));
        app.on_key(key(KeyCode::Down));
        app.on_paste("hello");
        let Screen::Join(join) = &app.screen else {
            panic!()
        };
        assert!(code_hint(join.code.text())
            .unwrap()
            .starts_with("Not a room code"));
        for _ in 0..5 {
            app.on_key(key(KeyCode::Backspace));
        }
        let mut typo = code.clone().into_bytes();
        typo[10] = if typo[10] == b'X' { b'Y' } else { b'X' };
        app.on_paste(std::str::from_utf8(&typo).unwrap());
        let Screen::Join(join) = &app.screen else {
            panic!()
        };
        assert!(code_hint(join.code.text()).unwrap().starts_with("Typo"));
        assert_eq!(
            code_hint(&code.replacen("CC1-", "CC2-", 1)).as_deref(),
            Some(
                "Not a valid invite: unknown invite code version 2 (invite codes start with CC1-)"
            )
        );
        for _ in 0..typo.len() {
            app.on_key(key(KeyCode::Backspace));
        }
        app.on_paste(&code);
        let effects = app.on_key(key(KeyCode::Enter));
        assert_eq!(
            effects[1],
            Effect::Net(Request::Join {
                name: None,
                target: Target::Invite(code.parse().unwrap()),
            })
        );
    }

    #[test]
    fn a_failed_join_returns_to_the_join_screen() {
        let mut app = App::new(cipher_cards_registry::all(), Some("Bea".into()));
        app.on_key(key(KeyCode::Char('j')));
        app.screen = Screen::Room(RoomScreen::new(Back::Join));
        let effects = app.on_update(Update::Failed("the room is full".into()));
        assert_eq!(effects, [Effect::Net(Request::Browse(true))]);
        assert!(matches!(app.screen, Screen::Join(_)));
        assert_eq!(app.status.as_deref(), Some("the room is full"));
    }

    #[test]
    fn m_mutes_where_it_is_not_typed() {
        let mut app = app();
        app.on_key(key(KeyCode::Char('m')));
        assert!(app.status.as_deref().unwrap().starts_with("No sound"));
        assert!(!app.muted);
        app.sound_available = true;
        app.on_key(key(KeyCode::Char('m')));
        assert!(app.muted);
        assert_eq!(app.status.as_deref(), Some("Sound off"));
        app.screen = Screen::Room(RoomScreen::new(Back::Home));
        app.on_key(key(KeyCode::Char('m')));
        assert!(!app.muted);
        // In a name field, m is a letter.
        app.on_key(key(KeyCode::Char('l')));
        app.on_key(key(KeyCode::Char('c')));
        app.on_key(key(KeyCode::Char('m')));
        assert_eq!(app.name.text(), "m");
        assert!(!app.muted);
    }

    #[test]
    fn c_copies_the_room_code_and_i_the_invite() {
        let mut app = app();
        app.screen = Screen::Room(RoomScreen::new(Back::Home));
        assert!(app.on_key(key(KeyCode::Char('c'))).is_empty());
        assert_eq!(app.status.as_deref(), Some("No room code yet"));
        assert!(app.on_key(key(KeyCode::Char('i'))).is_empty());
        app.on_update(Update::Invite("CC1-ABC".into()));
        assert_eq!(
            app.on_key(key(KeyCode::Char('i'))),
            [Effect::Copy("CC1-ABC".into())]
        );
        assert_eq!(
            app.on_key(key(KeyCode::Char('l'))),
            [Effect::Net(Request::Leave)]
        );
        assert!(matches!(app.screen, Screen::Home(_)));
    }

    #[test]
    fn create_offers_internet_play_after_the_settings() {
        let mut app = App::new(cipher_cards_registry::all(), Some("Achal".into()));
        app.internet = true;
        app.on_key(key(KeyCode::Char('c')));
        // Down past the last settings row reaches the network row.
        for _ in 0..30 {
            app.on_key(key(KeyCode::Down));
        }
        let Screen::Create(create) = &app.screen else {
            panic!()
        };
        assert!(create.on_network && create.internet);
        app.on_key(key(KeyCode::Left));
        app.on_key(key(KeyCode::Right));
        app.on_key(key(KeyCode::Char(' ')));
        let effects = app.on_key(key(KeyCode::Enter));
        assert!(
            matches!(
                effects.as_slice(),
                [Effect::Net(Request::Create {
                    internet: false,
                    ..
                })]
            ),
            "{effects:?}"
        );
        // Up from the network row returns to the settings.
        let mut app = App::new(cipher_cards_registry::all(), Some("Achal".into()));
        app.on_key(key(KeyCode::Char('c')));
        for _ in 0..30 {
            app.on_key(key(KeyCode::Down));
        }
        app.on_key(key(KeyCode::Up));
        let Screen::Create(create) = &app.screen else {
            panic!()
        };
        assert!(!create.on_network && !create.on_name);
    }

    #[test]
    fn the_join_box_takes_a_room_code() {
        let mut app = App::new(cipher_cards_registry::all(), Some("Bea".into()));
        app.on_key(key(KeyCode::Char('j')));
        for _ in 0..3 {
            app.on_key(key(KeyCode::Down));
        }
        typed(&mut app, "abcde 1234");
        let Screen::Join(join) = &app.screen else {
            panic!()
        };
        assert!(code_hint(join.code.text())
            .unwrap()
            .contains("Not a room code"));
        typed(&mut app, "o");
        let Screen::Join(join) = &app.screen else {
            panic!()
        };
        assert_eq!(code_hint(join.code.text()), None);
        let effects = app.on_key(key(KeyCode::Enter));
        assert_eq!(
            effects[1],
            Effect::Net(Request::Join {
                name: Some(DisplayName::new("Bea").unwrap()),
                target: Target::Code("ABCDE-12340".parse().unwrap()),
            })
        );
    }

    #[test]
    fn a_lookup_step_shows_only_while_connecting() {
        let mut app = App::new(cipher_cards_registry::all(), Some("Bea".into()));
        app.on_key(key(KeyCode::Char('j')));
        for _ in 0..3 {
            app.on_key(key(KeyCode::Down));
        }
        typed(&mut app, "ABCDE-12340");
        app.on_key(key(KeyCode::Enter));
        app.on_update(Update::Lookup(
            "Looking for room ABCDE-12340 on this network...".into(),
        ));
        assert_eq!(
            app.status.as_deref(),
            Some("Looking for room ABCDE-12340 on this network...")
        );
        app.on_key(key(KeyCode::Esc));
        assert!(matches!(app.screen, Screen::Join(_)));
        // A step the backend sent before it saw the leave arrives late.
        app.on_update(Update::Lookup(
            "Room ABCDE-12340 is not on this network; looking on the internet...".into(),
        ));
        assert_eq!(app.status.as_deref(), Some("You left the room"));
    }

    #[test]
    fn the_lobby_shows_the_reach() {
        let mut app = app();
        app.screen = Screen::Room(RoomScreen::new(Back::Home));
        let reach = Reach {
            internet: true,
            relayed: true,
        };
        app.on_update(Update::Reach(reach));
        let Screen::Room(room) = &app.screen else {
            panic!()
        };
        assert_eq!(room.reach, reach);
    }
}
