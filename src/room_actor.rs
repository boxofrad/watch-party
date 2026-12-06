//! A single tokio task owns the Room and the socket registry.
//! Sockets and HTTP handlers talk to it over an mpsc channel; state goes out over broadcast.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{broadcast, mpsc};

use crate::auth::{LobbyError, Session, SessionStore, Status};
use crate::clock::Clock;
use crate::protocol::{ClientMsg, LobbyEntry, ParticipantEntry, ServerMsg};
use crate::room::{Command, Denied, Participant, Room};

/// WebSocket close codes the client understands.
pub mod close {
    pub const KICKED: u16 = 4001;
    pub const REPLACED: u16 = 4002;
    pub const DENIED: u16 = 4003;
    pub const SESSION_INVALID: u16 = 4401;
    pub const TOO_SLOW: u16 = 4008;
}

/// A message for one socket.
#[derive(Debug, Clone)]
pub enum Outbound {
    Text(String),
    Close { code: u16, reason: &'static str },
}

#[derive(Debug)]
pub enum ActorMsg {
    Connect {
        conn_id: u64,
        token: String,
        tx: mpsc::Sender<Outbound>,
    },
    Disconnect {
        conn_id: u64,
    },
    Client {
        conn_id: u64,
        msg: ClientMsg,
    },
    /// The socket fell behind on broadcasts; send it a full state.
    Resync {
        conn_id: u64,
    },
    /// The set of pending guests changed (for example a new join request).
    LobbyChanged,
    /// Close every socket belonging to these session tokens (host replaced).
    CloseSessions {
        tokens: Vec<String>,
    },
}

struct Conn {
    token: String,
    tx: mpsc::Sender<Outbound>,
}

pub struct RoomActor {
    room: Room,
    conns: HashMap<u64, Conn>,
    sessions: Arc<SessionStore>,
    clock: Arc<dyn Clock>,
    broadcast: broadcast::Sender<String>,
    max_guests: usize,
}

/// Starts the actor task and returns its inbox.
pub fn spawn(
    sessions: Arc<SessionStore>,
    clock: Arc<dyn Clock>,
    broadcast: broadcast::Sender<String>,
    duration: Option<f64>,
    max_guests: usize,
) -> mpsc::Sender<ActorMsg> {
    let (tx, rx) = mpsc::channel(256);
    let actor = RoomActor {
        room: Room::new(clock.now_ms(), duration),
        conns: HashMap::new(),
        sessions,
        clock,
        broadcast,
        max_guests,
    };
    tokio::spawn(actor.run(rx));
    tx
}

fn participant(s: &Session) -> Participant {
    Participant {
        name: s.name.clone(),
        is_host: s.is_host(),
    }
}

impl RoomActor {
    async fn run(mut self, mut rx: mpsc::Receiver<ActorMsg>) {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut ticks: u64 = 0;
        loop {
            tokio::select! {
                msg = rx.recv() => match msg {
                    Some(m) => self.handle(m),
                    None => break,
                },
                _ = tick.tick() => {
                    ticks += 1;
                    if let Some(u) = self.room.check_end(self.clock.now_ms()) {
                        self.broadcast_msg(&ServerMsg::from(u));
                    }
                    if ticks.is_multiple_of(10) {
                        self.expire_sessions();
                    }
                }
            }
        }
    }

    fn handle(&mut self, msg: ActorMsg) {
        match msg {
            ActorMsg::Connect { conn_id, token, tx } => self.on_connect(conn_id, token, tx),
            ActorMsg::Disconnect { conn_id } => {
                if self.conns.remove(&conn_id).is_some() {
                    self.participants_changed();
                }
            }
            ActorMsg::Client { conn_id, msg } => self.on_client(conn_id, msg),
            ActorMsg::Resync { conn_id } => self.send_state_to(conn_id),
            ActorMsg::LobbyChanged => self.lobby_changed(),
            ActorMsg::CloseSessions { tokens } => {
                for t in &tokens {
                    self.close_token(t, close::REPLACED, "replaced");
                }
                self.participants_changed();
            }
        }
    }

    // ----- sending helpers -------------------------------------------------

    fn send(&mut self, conn_id: u64, out: Outbound) {
        let full = match self.conns.get(&conn_id) {
            Some(c) => c.tx.try_send(out).is_err(),
            None => return,
        };
        if full {
            // A socket that cannot keep up is dropped; it will reconnect and get a full state.
            if let Some(c) = self.conns.remove(&conn_id) {
                let _ = c.tx.try_send(Outbound::Close {
                    code: close::TOO_SLOW,
                    reason: "too slow",
                });
            }
        }
    }

    fn send_msg(&mut self, conn_id: u64, msg: &ServerMsg) {
        self.send(conn_id, Outbound::Text(msg.to_json()));
    }

    fn conns_for(&self, pred: impl Fn(&str) -> bool) -> Vec<u64> {
        self.conns
            .iter()
            .filter(|(_, c)| pred(&c.token))
            .map(|(id, _)| *id)
            .collect()
    }

    fn send_to_token(&mut self, token: &str, msg: &ServerMsg) {
        for id in self.conns_for(|t| t == token) {
            self.send_msg(id, msg);
        }
    }

    fn close_token(&mut self, token: &str, code: u16, reason: &'static str) {
        for id in self.conns_for(|t| t == token) {
            self.send(id, Outbound::Close { code, reason });
            self.conns.remove(&id);
        }
    }

    fn host_conns(&self) -> Vec<u64> {
        let host_token = self.sessions.host().map(|h| h.token);
        self.conns_for(|t| Some(t) == host_token.as_deref())
    }

    /// Sends to every socket whose session may view (filtered by each socket loop).
    fn broadcast_msg(&self, msg: &ServerMsg) {
        let _ = self.broadcast.send(msg.to_json());
    }

    fn send_state_to(&mut self, conn_id: u64) {
        let msg = ServerMsg::from(self.room.snapshot());
        self.send_msg(conn_id, &msg);
    }

    // ----- lobby and participants ------------------------------------------

    fn participants(&self) -> Vec<ParticipantEntry> {
        let online = |token: &str| self.conns.values().any(|c| c.token == token);
        let mut list = Vec::new();
        if let Some(h) = self.sessions.host() {
            list.push(ParticipantEntry {
                id: h.public_id.clone(),
                name: h.name.clone(),
                is_host: true,
                online: online(&h.token),
            });
        }
        for g in self.sessions.guests_with(Status::Approved) {
            list.push(ParticipantEntry {
                id: g.public_id.clone(),
                name: g.name.clone(),
                is_host: false,
                online: online(&g.token),
            });
        }
        list
    }

    fn lobby_update(&self) -> ServerMsg {
        let pending = self
            .sessions
            .guests_with(Status::Pending)
            .into_iter()
            .map(|s| LobbyEntry {
                id: s.public_id,
                name: s.name,
                requested_at: s.created_at,
            })
            .collect();
        ServerMsg::LobbyUpdate {
            pending,
            participants: self.participants(),
            max_guests: self.max_guests,
        }
    }

    fn lobby_changed(&mut self) {
        let msg = self.lobby_update();
        for id in self.host_conns() {
            self.send_msg(id, &msg);
        }
    }

    fn participants_changed(&mut self) {
        self.broadcast_msg(&ServerMsg::Participants {
            participants: self.participants(),
        });
        self.lobby_changed();
    }

    fn expire_sessions(&mut self) {
        let expired = self.sessions.cleanup();
        if expired.is_empty() {
            return;
        }
        for s in &expired {
            tracing::info!(guest = %s.public_id, role = s.role.as_str(), status = s.status.as_str(), "session expired");
            self.close_token(&s.token, close::SESSION_INVALID, "expired");
        }
        self.participants_changed();
    }

    // ----- connection lifecycle --------------------------------------------

    fn on_connect(&mut self, conn_id: u64, token: String, tx: mpsc::Sender<Outbound>) {
        let Some(session) = self.sessions.get(&token) else {
            let _ = tx.try_send(Outbound::Close {
                code: close::SESSION_INVALID,
                reason: "no session",
            });
            return;
        };
        self.conns.insert(conn_id, Conn { token, tx });
        self.send_msg(
            conn_id,
            &ServerMsg::Hello {
                role: session.role.as_str(),
                name: session.name.clone(),
                id: session.public_id.clone(),
                status: session.status.as_str(),
            },
        );
        match session.status {
            _ if session.can_view() => {
                self.send_state_to(conn_id);
                let p = ServerMsg::Participants {
                    participants: self.participants(),
                };
                self.send_msg(conn_id, &p);
            }
            Status::Pending => {
                self.send_msg(conn_id, &ServerMsg::LobbyStatus { status: "pending" })
            }
            Status::Denied => {
                self.send_msg(conn_id, &ServerMsg::AuthDenied);
                self.close_token(&session.token, close::DENIED, "denied");
                return;
            }
            Status::Kicked | Status::Approved => {
                self.send_msg(conn_id, &ServerMsg::AuthKicked);
                self.close_token(&session.token, close::KICKED, "kicked");
                return;
            }
        }
        self.participants_changed();
    }

    fn on_client(&mut self, conn_id: u64, msg: ClientMsg) {
        let Some(token) = self.conns.get(&conn_id).map(|c| c.token.clone()) else {
            return;
        };
        let Some(session) = self.sessions.get(&token) else {
            self.close_token(&token, close::SESSION_INVALID, "no session");
            return;
        };
        let now = self.clock.now_ms();

        let cmd = match msg {
            ClientMsg::Ping { .. } => return, // answered by the socket loop
            ClientMsg::GetState {} => {
                if session.can_view() {
                    self.send_state_to(conn_id);
                } else {
                    self.send_msg(
                        conn_id,
                        &ServerMsg::LobbyStatus {
                            status: session.status.as_str(),
                        },
                    );
                }
                return;
            }
            ClientMsg::Play {} => Command::Play,
            ClientMsg::Pause {} => Command::Pause,
            ClientMsg::Seek { position } => Command::Seek { position },
            ClientMsg::Skip { delta } => Command::Skip { delta },
            ClientMsg::Ended {} => Command::Ended,
            ClientMsg::Duration { duration } => {
                if session.can_view() && self.room.report_duration(duration) {
                    tracing::info!(duration, "film duration set from client report");
                    self.broadcast_msg(&ServerMsg::from(self.room.snapshot()));
                }
                return;
            }
            ClientMsg::Approve { id } | ClientMsg::Deny { id } | ClientMsg::Kick { id }
                if !session.is_host() =>
            {
                let _ = id;
                self.send_msg(conn_id, &ServerMsg::error("Only the host can do that."));
                return;
            }
            ClientMsg::Approve { id } => {
                self.approve(conn_id, &id);
                return;
            }
            ClientMsg::Deny { id } => {
                match self.sessions.deny(&id) {
                    Ok(s) => {
                        tracing::info!(guest = %s.public_id, name = %s.name, "guest denied");
                        self.send_to_token(&s.token, &ServerMsg::AuthDenied);
                        self.close_token(&s.token, close::DENIED, "denied");
                    }
                    Err(e) => self.lobby_error(conn_id, e),
                }
                self.lobby_changed();
                return;
            }
            ClientMsg::Kick { id } => {
                match self.sessions.kick(&id) {
                    Ok(s) => {
                        tracing::info!(guest = %s.public_id, name = %s.name, "guest kicked");
                        self.send_to_token(&s.token, &ServerMsg::AuthKicked);
                        self.close_token(&s.token, close::KICKED, "kicked");
                    }
                    Err(e) => self.lobby_error(conn_id, e),
                }
                self.participants_changed();
                return;
            }
            ClientMsg::HostOnlyControls { enabled } => {
                match self
                    .room
                    .set_host_only(&participant(&session), enabled, now)
                {
                    Ok(u) => {
                        tracing::info!(enabled, "host-only controls toggled");
                        self.broadcast_msg(&ServerMsg::from(u));
                    }
                    Err(_) => {
                        self.send_msg(conn_id, &ServerMsg::error("Only the host can do that."))
                    }
                }
                return;
            }
        };

        if !session.can_view() {
            self.send_msg(conn_id, &ServerMsg::error("You have not been let in yet."));
            return;
        }
        match self.room.apply(&participant(&session), cmd, now) {
            Ok(u) => self.broadcast_msg(&ServerMsg::from(u)),
            Err(Denied::HostOnly) => {
                self.send_msg(
                    conn_id,
                    &ServerMsg::error("Only the host can control playback right now."),
                );
                self.send_state_to(conn_id);
            }
            Err(Denied::InvalidValue) => {
                self.send_msg(conn_id, &ServerMsg::error("Invalid value."))
            }
            Err(Denied::Ignored) => {}
        }
    }

    fn approve(&mut self, conn_id: u64, id: &str) {
        match self.sessions.approve(id) {
            Ok(s) => {
                tracing::info!(guest = %s.public_id, name = %s.name, "guest approved");
                self.send_to_token(&s.token, &ServerMsg::AuthApproved);
                let state = ServerMsg::from(self.room.snapshot());
                self.send_to_token(&s.token, &state);
                self.participants_changed();
            }
            Err(e) => {
                self.lobby_error(conn_id, e);
                self.lobby_changed();
            }
        }
    }

    fn lobby_error(&mut self, conn_id: u64, e: LobbyError) {
        let msg = match e {
            LobbyError::NotFound => "That guest is no longer waiting.".to_string(),
            LobbyError::WrongState => "That guest has already been handled.".to_string(),
            LobbyError::RoomFull => format!("The room is full ({} guests max).", self.max_guests),
        };
        self.send_msg(conn_id, &ServerMsg::error(msg));
    }
}
