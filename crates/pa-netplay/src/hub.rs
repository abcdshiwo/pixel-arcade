//! Single-process in-memory room hub for WebRTC signaling, P2 seat control, and chat.
//!
//! **Single-instance boundary:** this hub does NOT synchronize across multiple server processes.
//! All HTTP calls (`join`, `quick-match`, `patch`, `delete`) and WebSocket upgrades for a room
//! MUST land on the same instance.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use dashmap::DashMap;
use dashmap::mapref::entry::Entry;
use pa_core::policy::generate_peer_id;
use pa_core::turn::PublicIceServer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot};
use tracing::debug;

use crate::rate_limit::KeyedLimiter;
use crate::ticket::{RoomTicketService, generate_reserve_token};

pub const CHANNEL_CAPACITY: usize = 256;
pub const MAX_PEERS_PER_ROOM: usize = 8;
pub const MAX_CONNECTIONS_PER_IP: usize = 20;
pub const MAX_WS_MESSAGE_BYTES: usize = 64 * 1024;
/// Hard transport-level frame/message cap slightly above `MAX_WS_MESSAGE_BYTES` (128 KiB) so
/// moderately oversized payloads reach the application handler and receive an explicit Close(4008),
/// while multi-megabyte payloads are still dropped at the WebSocket layer to prevent OOM attacks.
pub const MAX_WS_HARD_MESSAGE_BYTES: usize = 128 * 1024;
pub const P2_RESERVATION_TTL: Duration = Duration::from_secs(15);
pub const HOST_OFFLINE_CLOSE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub const WS_PING_INTERVAL: Duration = Duration::from_secs(20);
pub const WS_PONG_TIMEOUT: Duration = Duration::from_secs(45);
pub const WS_SEND_TIMEOUT: Duration = Duration::from_secs(10);

const CHAT_HISTORY_CAP: usize = 200;
const WELCOME_CHAT_LIMIT: usize = 50;
const CHAT_TEXT_MAX_CHARS: usize = 500;
const CLIENT_ID_MAX_CHARS: usize = 64;
const MAX_NEGOTIATION_ID_CHARS: usize = 128;
const LIMITER_IDLE_TTL: Duration = Duration::from_secs(600);

/// WebSocket close codes defined in the room protocol contract.
pub mod close_code {
    pub const SUPERSEDED: u16 = 4000;
    pub const INVALID_TICKET: u16 = 4001;
    pub const FORBIDDEN: u16 = 4003;
    pub const ROOM_CLOSED: u16 = 4004;
    pub const RATE_LIMITED: u16 = 4008;
    pub const ROOM_FULL: u16 = 4009;
    pub const ACCOUNT_DISABLED: u16 = 4010;
    /// RFC 6455 policy violation close code used when disconnecting stalled slow consumers.
    pub const SLOW_CLIENT: u16 = 1008;
    /// RFC 6455 internal error close code for transient server/DB failures (retryable).
    pub const INTERNAL_ERROR: u16 = 1011;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundWs {
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseNotice {
    pub code: u16,
    pub reason: String,
    /// Optional final text frame to flush immediately before sending the Close frame.
    pub final_text: Option<String>,
}

/// Separate text and terminal-close channels for a connected peer.
///
/// The oneshot `close_rx` guarantees that terminal close notices (4000/4003/4004/4010/slow-client)
/// can NEVER be dropped or blocked behind a full outbound text queue and never suffer a
/// non-atomic `capacity() <= 1` check race.
pub struct PeerChannel {
    pub text_rx: mpsc::Receiver<OutboundWs>,
    pub close_rx: oneshot::Receiver<CloseNotice>,
}

type CloseSlot = Arc<Mutex<Option<oneshot::Sender<CloseNotice>>>>;

fn trigger_close(slot: &CloseSlot, notice: CloseNotice) {
    let sender = slot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    if let Some(tx) = sender {
        let _ = tx.send(notice);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddPeerError {
    RoomFull,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleMessageOutcome {
    Continue,
    Leave,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RemovePeerOutcome {
    pub removed: bool,
    pub was_host: bool,
    pub host_still_online: bool,
    pub room_emptied: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerUser {
    pub id: i64,
    pub username: String,
}

#[derive(Debug, Clone)]
pub struct AddPeerOptions {
    pub host_user_id: i64,
    pub allow_play: bool,
    /// DB `updated_at` snapshot used to ignore stale `allow_play` values during concurrent PATCH.
    pub config_updated_at: Option<DateTime<Utc>>,
    pub user: Option<PeerUser>,
    pub is_admin: bool,
    /// Stable guest identifier from the verified HMAC room ticket (None for logged-in users).
    pub guest_id: Option<String>,
    pub client_id: Option<String>,
    /// Optional quick-match P2 reservation token carried in the verified room ticket.
    pub reserve_token: Option<String>,
    pub ice_servers: Vec<PublicIceServer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerSummary {
    pub id: String,
    pub user_id: Option<i64>,
    pub username: String,
    pub is_host: bool,
    pub is_guest: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatEntry {
    pub from: String,
    pub from_name: String,
    pub text: String,
    pub at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomLiveSnapshot {
    pub host_online: bool,
    pub online_count: usize,
    pub p2_occupied: bool,
    pub has_vacant_p2: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PeerIdentity {
    User(i64),
    Guest(String),
    Anonymous,
}

impl PeerIdentity {
    fn from_parts(user: Option<&PeerUser>, guest_id: Option<&str>) -> Self {
        if let Some(u) = user {
            Self::User(u.id)
        } else if let Some(gid) = guest_id.map(str::trim).filter(|g| !g.is_empty()) {
            Self::Guest(gid.to_string())
        } else {
            Self::Anonymous
        }
    }

    fn can_supersede(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::User(a), Self::User(b)) => a == b,
            (Self::Guest(a), Self::Guest(b)) => a == b,
            _ => false,
        }
    }
}

enum OutboundDelivery {
    Text {
        tx: mpsc::Sender<OutboundWs>,
        close: CloseSlot,
        payload: String,
    },
    Close {
        close: CloseSlot,
        notice: CloseNotice,
    },
}

#[derive(Debug, Clone)]
struct P2Reservation {
    token: String,
    user_id: Option<i64>,
    holder_key: Option<String>,
    expires_at: Instant,
}

impl P2Reservation {
    fn is_expired(&self, now: Instant) -> bool {
        now >= self.expires_at
    }

    fn matches(&self, user_id: Option<i64>, reserve_token: Option<&str>) -> bool {
        if let Some(tok) = reserve_token
            && tok == self.token
        {
            return true;
        }
        self.user_id.is_some() && self.user_id == user_id
    }
}

#[derive(Debug)]
struct PeerEntry {
    id: String,
    user_id: Option<i64>,
    identity: PeerIdentity,
    username: String,
    is_host: bool,
    is_guest: bool,
    is_admin: bool,
    explicit_leave: bool,
    client_id: Option<String>,
    reserve_token: Option<String>,
    tx: mpsc::Sender<OutboundWs>,
    close: CloseSlot,
}

impl PeerEntry {
    fn summary(&self) -> PeerSummary {
        PeerSummary {
            id: self.id.clone(),
            user_id: self.user_id,
            username: self.username.clone(),
            is_host: self.is_host,
            is_guest: self.is_guest,
        }
    }
}

#[derive(Debug)]
struct RoomState {
    host_user_id: i64,
    allow_play: bool,
    config_updated_at: Option<DateTime<Utc>>,
    p2_peer_id: Option<String>,
    p2_reservation: Option<P2Reservation>,
    host_offline_since: Option<Instant>,
    peers: Vec<PeerEntry>,
    chat_history: VecDeque<ChatEntry>,
}

impl RoomState {
    fn new(
        host_user_id: i64,
        allow_play: bool,
        config_updated_at: Option<DateTime<Utc>>,
        now: Instant,
    ) -> Self {
        Self {
            host_user_id,
            allow_play,
            config_updated_at,
            p2_peer_id: None,
            p2_reservation: None,
            host_offline_since: Some(now),
            peers: Vec::new(),
            chat_history: VecDeque::new(),
        }
    }

    /// Only applies `allow_play` if `updated_at` is strictly newer than the last applied snapshot.
    /// This prevents a slow concurrent WS upgrade with a stale DB read from flipping `allow_play`
    /// back after a `PATCH /api/rooms/{code}` committed.
    fn maybe_update_config(
        &mut self,
        host_user_id: i64,
        allow_play: bool,
        updated_at: Option<DateTime<Utc>>,
        deliveries: &mut Vec<OutboundDelivery>,
    ) {
        self.host_user_id = host_user_id;
        let should_apply = match (updated_at, self.config_updated_at) {
            (Some(new_ts), Some(cur_ts)) => new_ts > cur_ts,
            (Some(_), None) => true,
            _ => false,
        };
        if should_apply {
            self.config_updated_at = updated_at;
            self.set_allow_play(allow_play, deliveries);
        }
    }

    fn has_peer(&self, peer_id: &str) -> bool {
        self.peers.iter().any(|p| p.id == peer_id)
    }

    fn has_online_host(&self) -> bool {
        self.peers.iter().any(|p| p.is_host)
    }

    fn take_expired_reservation(&mut self, now: Instant) -> Option<P2Reservation> {
        if self
            .p2_reservation
            .as_ref()
            .is_some_and(|r| r.is_expired(now))
        {
            self.p2_reservation.take()
        } else {
            None
        }
    }

    fn prune_expired_reservation(&mut self, now: Instant) {
        let _ = self.take_expired_reservation(now);
    }

    fn has_active_p2_reservation(&self, now: Instant) -> bool {
        self.p2_reservation
            .as_ref()
            .is_some_and(|r| !r.is_expired(now))
    }

    fn is_p2_occupied(&self) -> bool {
        self.allow_play && self.p2_peer_id.as_ref().is_some_and(|id| self.has_peer(id))
    }

    fn broadcast_text(&self, payload: &str, deliveries: &mut Vec<OutboundDelivery>) {
        for peer in &self.peers {
            deliveries.push(OutboundDelivery::Text {
                tx: peer.tx.clone(),
                close: peer.close.clone(),
                payload: payload.to_string(),
            });
        }
    }

    fn broadcast_seat_state(&self, deliveries: &mut Vec<OutboundDelivery>) {
        let payload = serde_json::json!({
            "type": "seat-updated",
            "p2PeerId": self.p2_peer_id,
            "allowPlay": self.allow_play,
        })
        .to_string();
        self.broadcast_text(&payload, deliveries);
    }

    fn set_allow_play(&mut self, allow_play: bool, deliveries: &mut Vec<OutboundDelivery>) {
        let changed = self.allow_play != allow_play || (!allow_play && self.p2_peer_id.is_some());
        self.allow_play = allow_play;
        if !allow_play {
            self.p2_peer_id = None;
            self.p2_reservation = None;
        }
        if changed {
            self.broadcast_seat_state(deliveries);
        }
    }

    fn add_peer(
        &mut self,
        opts: AddPeerOptions,
        max_peers: usize,
        now: Instant,
        tx: mpsc::Sender<OutboundWs>,
        close: CloseSlot,
        deliveries: &mut Vec<OutboundDelivery>,
    ) -> Result<String, AddPeerError> {
        self.prune_expired_reservation(now);
        let client_id = normalize_client_id(opts.client_id);
        let identity = PeerIdentity::from_parts(opts.user.as_ref(), opts.guest_id.as_deref());

        // Step 1 — Identify superseded connections strictly scoped to the same identity!
        let superseded_ids: Vec<String> = self
            .peers
            .iter()
            .filter(|existing| {
                let same_tab_client = client_id.is_some()
                    && existing.client_id == client_id
                    && existing.identity.can_supersede(&identity);
                let legacy_same_user = client_id.is_none()
                    && existing.client_id.is_none()
                    && matches!(
                        (&existing.identity, &identity),
                        (PeerIdentity::User(a), PeerIdentity::User(b)) if a == b
                    );
                same_tab_client || legacy_same_user
            })
            .map(|p| p.id.clone())
            .collect();

        // Enforce room cap accounting for connections that will be superseded by this reconnect.
        let projected_count = self.peers.len().saturating_sub(superseded_ids.len()) + 1;
        if projected_count > max_peers {
            return Err(AddPeerError::RoomFull);
        }

        for sup_id in superseded_ids {
            if let Some(pos) = self.peers.iter().position(|p| p.id == sup_id) {
                let existing = self.peers.remove(pos);
                deliveries.push(OutboundDelivery::Close {
                    close: existing.close,
                    notice: CloseNotice {
                        code: close_code::SUPERSEDED,
                        reason: "superseded".to_string(),
                        final_text: None,
                    },
                });
                if self.p2_peer_id.as_deref() == Some(&existing.id) {
                    self.p2_peer_id = None;
                }
                let left_payload = serde_json::json!({
                    "type": "peer-left",
                    "peerId": existing.id,
                    "wasHost": existing.is_host,
                    "reconnecting": existing.is_host,
                    "p2PeerId": self.p2_peer_id,
                    "allowPlay": self.allow_play,
                })
                .to_string();
                self.broadcast_text(&left_payload, deliveries);
            }
        }

        // Step 2 — Peer ID & host role
        let peer_id = loop {
            let candidate = generate_peer_id();
            if !self.has_peer(&candidate) {
                break candidate;
            }
        };
        let active_host = self.has_online_host();
        let is_host = opts
            .user
            .as_ref()
            .is_some_and(|u| u.id == self.host_user_id)
            && !active_host;
        if is_host {
            self.host_offline_since = None;
        }

        // Step 3 — Multi-tab `username (2P)` naming
        let base_name = opts
            .user
            .as_ref()
            .map(|u| u.username.clone())
            .unwrap_or_else(|| format!("访客-{}", &peer_id[..4]));
        let username = if !is_host {
            if let Some(u) = &opts.user {
                let same_account_count = self
                    .peers
                    .iter()
                    .filter(|p| p.user_id == Some(u.id))
                    .count();
                if same_account_count == 0 {
                    base_name
                } else {
                    format!("{base_name} ({}P)", same_account_count + 1)
                }
            } else {
                base_name
            }
        } else {
            base_name
        };

        // Step 4 — Insert peer & P2 seat claiming (respecting active quick-match reservations)
        let user_id = opts.user.as_ref().map(|u| u.id);
        let new_peer = PeerEntry {
            id: peer_id.clone(),
            user_id,
            identity,
            username,
            is_host,
            is_guest: opts.user.is_none(),
            is_admin: opts.is_admin,
            explicit_leave: false,
            client_id,
            reserve_token: opts.reserve_token.clone(),
            tx: tx.clone(),
            close: close.clone(),
        };
        let new_peer_summary = new_peer.summary();
        self.peers.push(new_peer);

        if !is_host && self.allow_play && !self.is_p2_occupied() {
            match &self.p2_reservation {
                None => {
                    self.p2_peer_id = Some(peer_id.clone());
                }
                Some(res) if res.matches(user_id, opts.reserve_token.as_deref()) => {
                    self.p2_reservation = None;
                    self.p2_peer_id = Some(peer_id.clone());
                }
                Some(_) => {
                    // Seat is reserved for a concurrent quick-match winner; join as spectator.
                }
            }
        }

        // Step 5 — `welcome` & `peer-joined`
        let all_summaries: Vec<PeerSummary> = self.peers.iter().map(PeerEntry::summary).collect();
        let skip = self.chat_history.len().saturating_sub(WELCOME_CHAT_LIMIT);
        let recent_chat: Vec<&ChatEntry> = self.chat_history.iter().skip(skip).collect();

        let welcome_payload = serde_json::json!({
            "type": "welcome",
            "peerId": peer_id,
            "isHost": is_host,
            "allowPlay": self.allow_play,
            "p2PeerId": self.p2_peer_id,
            "peers": all_summaries,
            "chat": recent_chat,
            "iceServers": opts.ice_servers,
        })
        .to_string();
        deliveries.push(OutboundDelivery::Text {
            tx,
            close,
            payload: welcome_payload,
        });

        let joined_payload = serde_json::json!({
            "type": "peer-joined",
            "peer": new_peer_summary,
            "p2PeerId": self.p2_peer_id,
            "allowPlay": self.allow_play,
        })
        .to_string();
        for peer in &self.peers {
            if peer.id != peer_id {
                deliveries.push(OutboundDelivery::Text {
                    tx: peer.tx.clone(),
                    close: peer.close.clone(),
                    payload: joined_payload.clone(),
                });
            }
        }

        Ok(peer_id)
    }

    fn handle_client_message(
        &mut self,
        from_peer_id: &str,
        map: Map<String, Value>,
        now: Instant,
        deliveries: &mut Vec<OutboundDelivery>,
    ) -> HandleMessageOutcome {
        let Some(from_idx) = self.peers.iter().position(|p| p.id == from_peer_id) else {
            return HandleMessageOutcome::Continue;
        };
        let Some(msg_type) = map.get("type").and_then(Value::as_str) else {
            return HandleMessageOutcome::Continue;
        };

        match msg_type {
            "leave" => {
                self.peers[from_idx].explicit_leave = true;
                return HandleMessageOutcome::Leave;
            }
            "chat" => {
                let raw_text = map.get("text").and_then(Value::as_str).unwrap_or("");
                let trimmed = raw_text.trim();
                if trimmed.is_empty() {
                    return HandleMessageOutcome::Continue;
                }
                let text: String = trimmed.chars().take(CHAT_TEXT_MAX_CHARS).collect();
                let from = &self.peers[from_idx];
                let entry = ChatEntry {
                    from: from.id.clone(),
                    from_name: from.username.clone(),
                    text,
                    at: now_epoch_millis(),
                };
                let payload = serde_json::json!({
                    "type": "chat",
                    "from": entry.from,
                    "fromName": entry.from_name,
                    "text": entry.text,
                    "at": entry.at,
                })
                .to_string();
                self.chat_history.push_back(entry);
                while self.chat_history.len() > CHAT_HISTORY_CAP {
                    self.chat_history.pop_front();
                }
                self.broadcast_text(&payload, deliveries);
            }
            "assign-p2" => {
                if !self.peers[from_idx].is_host {
                    return HandleMessageOutcome::Continue;
                }
                match map.get("peerId") {
                    None | Some(Value::Null) => {
                        if self.p2_peer_id.is_some() {
                            self.p2_peer_id = None;
                            self.broadcast_seat_state(deliveries);
                        }
                    }
                    Some(Value::String(s)) if s.is_empty() => {
                        if self.p2_peer_id.is_some() {
                            self.p2_peer_id = None;
                            self.broadcast_seat_state(deliveries);
                        }
                    }
                    Some(val) => {
                        if !self.allow_play {
                            return HandleMessageOutcome::Continue;
                        }
                        let target_id = match val {
                            Value::String(s) => s.clone(),
                            Value::Number(n) => n.to_string(),
                            _ => return HandleMessageOutcome::Continue,
                        };
                        let valid_target =
                            self.peers.iter().any(|p| p.id == target_id && !p.is_host);
                        if !valid_target {
                            return HandleMessageOutcome::Continue;
                        }
                        self.p2_reservation = None;
                        if self.p2_peer_id.as_deref() != Some(target_id.as_str()) {
                            self.p2_peer_id = Some(target_id);
                            self.broadcast_seat_state(deliveries);
                        }
                    }
                }
            }
            "claim-p2" => {
                self.prune_expired_reservation(now);
                if self.peers[from_idx].is_host || !self.allow_play {
                    return HandleMessageOutcome::Continue;
                }
                if self
                    .p2_peer_id
                    .as_deref()
                    .is_some_and(|id| self.has_peer(id))
                {
                    return HandleMessageOutcome::Continue;
                }
                if let Some(res) = &self.p2_reservation {
                    let from = &self.peers[from_idx];
                    if !res.matches(from.user_id, from.reserve_token.as_deref()) {
                        return HandleMessageOutcome::Continue;
                    }
                    self.p2_reservation = None;
                }
                self.p2_peer_id = Some(from_peer_id.to_string());
                self.broadcast_seat_state(deliveries);
            }
            "release-p2" => {
                if self.p2_peer_id.as_deref() != Some(from_peer_id) {
                    return HandleMessageOutcome::Continue;
                }
                self.p2_peer_id = None;
                self.broadcast_seat_state(deliveries);
            }
            "offer" | "answer" | "ice" => {
                let Some(to_id) = map.get("to").and_then(Value::as_str) else {
                    return HandleMessageOutcome::Continue;
                };
                if to_id == from_peer_id {
                    return HandleMessageOutcome::Continue;
                }
                let Some(target) = self.peers.iter().find(|p| p.id == to_id) else {
                    return HandleMessageOutcome::Continue;
                };

                let from_is_host = self.peers[from_idx].is_host;
                let target_is_host = target.is_host;
                let allowed = match msg_type {
                    "offer" => from_is_host && !target_is_host,
                    "answer" => !from_is_host && target_is_host,
                    "ice" => from_is_host != target_is_host,
                    _ => false,
                };
                if !allowed {
                    return HandleMessageOutcome::Continue;
                }

                // Whitelist forwarded signaling fields only — never relay arbitrary extra fields.
                let mut forwarded = Map::new();
                forwarded.insert("type".to_string(), Value::String(msg_type.to_string()));
                forwarded.insert("from".to_string(), Value::String(from_peer_id.to_string()));
                match msg_type {
                    "offer" | "answer" => {
                        if let Some(sdp) = map.get("sdp") {
                            forwarded.insert("sdp".to_string(), sdp.clone());
                        }
                    }
                    "ice" => {
                        if let Some(cand) = map.get("candidate") {
                            forwarded.insert("candidate".to_string(), cand.clone());
                        }
                    }
                    _ => {}
                }
                if let Some(neg_id) = map.get("negotiationId") {
                    let valid_neg = match neg_id {
                        Value::String(s) => s.len() <= MAX_NEGOTIATION_ID_CHARS,
                        Value::Number(_) => true,
                        _ => false,
                    };
                    if valid_neg {
                        forwarded.insert("negotiationId".to_string(), neg_id.clone());
                    }
                }

                let serialized = Value::Object(forwarded).to_string();
                deliveries.push(OutboundDelivery::Text {
                    tx: target.tx.clone(),
                    close: target.close.clone(),
                    payload: serialized,
                });
            }
            _ => {}
        }

        HandleMessageOutcome::Continue
    }

    fn remove_peer_at(
        &mut self,
        pos: usize,
        now: Instant,
        deliveries: &mut Vec<OutboundDelivery>,
    ) -> (PeerEntry, RemovePeerOutcome) {
        let gone = self.peers.remove(pos);
        if self.p2_peer_id.as_deref() == Some(&gone.id) {
            self.p2_peer_id = None;
        }
        let host_still_online = self.has_online_host();
        if gone.is_host && !host_still_online {
            self.host_offline_since = Some(now);
        }
        self.prune_expired_reservation(now);
        let room_emptied = self.peers.is_empty() && self.p2_reservation.is_none();
        if !self.peers.is_empty() {
            let left_payload = serde_json::json!({
                "type": "peer-left",
                "peerId": gone.id,
                "wasHost": gone.is_host,
                "reconnecting": gone.is_host && !gone.explicit_leave,
                "p2PeerId": self.p2_peer_id,
                "allowPlay": self.allow_play,
            })
            .to_string();
            self.broadcast_text(&left_payload, deliveries);
        }
        let outcome = RemovePeerOutcome {
            removed: true,
            was_host: gone.is_host,
            host_still_online,
            room_emptied,
        };
        (gone, outcome)
    }

    fn remove_peer(
        &mut self,
        peer_id: &str,
        now: Instant,
        deliveries: &mut Vec<OutboundDelivery>,
    ) -> RemovePeerOutcome {
        let Some(pos) = self.peers.iter().position(|p| p.id == peer_id) else {
            return RemovePeerOutcome::default();
        };
        self.remove_peer_at(pos, now, deliveries).1
    }
}

/// RAII slot guard enforcing `MAX_CONNECTIONS_PER_IP`.
pub struct IpConnGuard {
    map: Arc<DashMap<String, usize>>,
    ip: String,
}

impl Drop for IpConnGuard {
    fn drop(&mut self) {
        if let Entry::Occupied(mut occ) = self.map.entry(self.ip.clone()) {
            let next = occ.get().saturating_sub(1);
            if next == 0 {
                occ.remove();
            } else {
                *occ.get_mut() = next;
            }
        }
    }
}

#[derive(Debug)]
struct RoomHubInner {
    rooms: DashMap<String, RoomState>,
    ip_connections: Arc<DashMap<String, usize>>,
    active_reservations: DashMap<String, (String, String)>,
    reservation_lock: Mutex<()>,
    tickets: RoomTicketService,
    turn_ip_limiter: KeyedLimiter,
    turn_subject_limiter: KeyedLimiter,
    create_room_limiter: KeyedLimiter,
    quick_match_ip_limiter: KeyedLimiter,
    quick_match_user_limiter: KeyedLimiter,
    max_peers_per_room: usize,
    max_connections_per_ip: usize,
}

#[derive(Debug, Clone)]
pub struct RoomHub {
    inner: Arc<RoomHubInner>,
}

impl Default for RoomHub {
    fn default() -> Self {
        Self::new()
    }
}

impl RoomHub {
    pub fn new() -> Self {
        Self::with_limits(MAX_PEERS_PER_ROOM, MAX_CONNECTIONS_PER_IP)
    }

    pub fn with_limits(max_peers_per_room: usize, max_connections_per_ip: usize) -> Self {
        Self {
            inner: Arc::new(RoomHubInner {
                rooms: DashMap::new(),
                ip_connections: Arc::new(DashMap::new()),
                active_reservations: DashMap::new(),
                reservation_lock: Mutex::new(()),
                tickets: RoomTicketService::new(),
                turn_ip_limiter: KeyedLimiter::per_minute(10, 10),
                turn_subject_limiter: KeyedLimiter::per_minute(10, 10),
                create_room_limiter: KeyedLimiter::per_minute(15, 15),
                quick_match_ip_limiter: KeyedLimiter::per_minute(10, 10),
                quick_match_user_limiter: KeyedLimiter::per_minute(10, 10),
                max_peers_per_room: max_peers_per_room.max(2),
                max_connections_per_ip: max_connections_per_ip.max(1),
            }),
        }
    }

    pub fn tickets(&self) -> &RoomTicketService {
        &self.inner.tickets
    }

    pub fn try_acquire_ip_slot(&self, ip: &str) -> Option<IpConnGuard> {
        let key = ip.trim().to_string();
        let mut entry = self.inner.ip_connections.entry(key.clone()).or_insert(0);
        if *entry >= self.inner.max_connections_per_ip {
            return None;
        }
        *entry += 1;
        drop(entry);
        Some(IpConnGuard {
            map: Arc::clone(&self.inner.ip_connections),
            ip: key,
        })
    }

    pub fn check_turn_quota(&self, ip: &str, subject_key: &str) -> bool {
        let now = Instant::now();
        self.inner.turn_ip_limiter.check_at(ip, now).is_ok()
            && self
                .inner
                .turn_subject_limiter
                .check_at(subject_key, now)
                .is_ok()
    }

    pub fn check_create_room_quota(&self, user_id: i64) -> Result<(), u64> {
        self.inner
            .create_room_limiter
            .check(&format!("u:{user_id}"))
    }

    /// Rate-limits quick-match requests by both user (when authenticated) and client IP.
    pub fn check_quick_match_quota(&self, ip: &str, user_id: Option<i64>) -> Result<(), u64> {
        let now = Instant::now();
        self.inner
            .quick_match_ip_limiter
            .check_at(&format!("ip:{}", ip.trim()), now)?;
        if let Some(uid) = user_id {
            self.inner
                .quick_match_user_limiter
                .check_at(&format!("u:{uid}"), now)?;
        }
        Ok(())
    }

    fn clear_active_reservation_if_token(&self, holder_key: &Option<String>, token: &str) {
        if let Some(hk) = holder_key {
            self.inner
                .active_reservations
                .remove_if(hk, |_, (_, t)| t == token);
        }
    }

    pub fn is_host_online(&self, code: &str) -> bool {
        let code = normalize_room_code(code);
        self.inner
            .rooms
            .get(&code)
            .is_some_and(|room| room.has_online_host())
    }

    pub fn get_online_peer_count(&self, code: &str) -> usize {
        let code = normalize_room_code(code);
        self.inner
            .rooms
            .get(&code)
            .map_or(0, |room| room.peers.len())
    }

    pub fn active_room_count(&self) -> usize {
        self.inner
            .rooms
            .iter()
            .filter(|entry| !entry.value().peers.is_empty())
            .count()
    }

    pub fn room_snapshot(&self, code: &str, default_allow_play: bool) -> RoomLiveSnapshot {
        self.room_snapshot_at(code, default_allow_play, Instant::now())
    }

    pub fn room_snapshot_at(
        &self,
        code: &str,
        default_allow_play: bool,
        now: Instant,
    ) -> RoomLiveSnapshot {
        let code = normalize_room_code(code);
        let Some(room) = self.inner.rooms.get(&code) else {
            return RoomLiveSnapshot {
                host_online: false,
                online_count: 0,
                p2_occupied: false,
                has_vacant_p2: default_allow_play,
            };
        };
        let host_online = room.has_online_host();
        let online_count = room.peers.len();
        let p2_occupied = room.is_p2_occupied();
        let p2_reserved = room.has_active_p2_reservation(now);
        let has_vacant_p2 = room.allow_play && !p2_occupied && !p2_reserved;
        RoomLiveSnapshot {
            host_online,
            online_count,
            p2_occupied,
            has_vacant_p2,
        }
    }

    /// Returns room codes that currently have an online host, allow 2P play, have an unreserved
    /// vacant 2P seat, and are below the room capacity limit.
    pub fn candidate_rooms_for_quick_match(&self, now: Instant) -> Vec<String> {
        self.inner
            .rooms
            .iter()
            .filter(|entry| {
                let r = entry.value();
                r.has_online_host()
                    && r.allow_play
                    && !r.is_p2_occupied()
                    && !r.has_active_p2_reservation(now)
                    && r.peers.len() < self.inner.max_peers_per_room
            })
            .map(|entry| entry.key().clone())
            .collect()
    }

    /// Atomically reserves the vacant P2 seat in `code` for 15 seconds.
    /// Returns `Some(reserve_token)` iff the caller won the reservation.
    pub fn try_reserve_p2_seat(
        &self,
        code: &str,
        user_id: Option<i64>,
        now: Instant,
    ) -> Option<String> {
        let holder_key = user_id.map(|id| format!("u:{id}"));
        self.try_reserve_p2_seat_with_holder(code, user_id, holder_key.as_deref(), now)
    }

    /// Atomically reserves the vacant P2 seat in `code` for 15 seconds for `holder_key`
    /// (e.g. `u:{user_id}` or `ip:{client_ip}`). Each holder may hold at most one active
    /// reservation across the whole hub; reserving a new room releases the previous one.
    pub fn try_reserve_p2_seat_for_holder(
        &self,
        code: &str,
        user_id: Option<i64>,
        holder_key: &str,
        now: Instant,
    ) -> Option<String> {
        self.try_reserve_p2_seat_with_holder(code, user_id, Some(holder_key), now)
    }

    fn try_reserve_p2_seat_with_holder(
        &self,
        code: &str,
        user_id: Option<i64>,
        holder_key: Option<&str>,
        now: Instant,
    ) -> Option<String> {
        let _guard = self
            .inner
            .reservation_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let code = normalize_room_code(code);
        let token = generate_reserve_token();
        let prev = {
            let mut room = self.inner.rooms.get_mut(&code)?;
            if let Some(expired) = room.take_expired_reservation(now) {
                self.clear_active_reservation_if_token(&expired.holder_key, &expired.token);
            }
            if !room.has_online_host()
                || !room.allow_play
                || room.is_p2_occupied()
                || room.peers.len() >= self.inner.max_peers_per_room
            {
                return None;
            }
            if let Some(ref existing) = room.p2_reservation
                && (holder_key.is_none() || existing.holder_key.as_deref() != holder_key)
            {
                return None;
            }
            room.p2_reservation.replace(P2Reservation {
                token: token.clone(),
                user_id,
                holder_key: holder_key.map(str::to_string),
                expires_at: now + P2_RESERVATION_TTL,
            })
        };
        if let Some(old) = prev {
            self.clear_active_reservation_if_token(&old.holder_key, &old.token);
        }
        if let Some(hk) = holder_key
            && let Some((old_code, old_tok)) = self
                .inner
                .active_reservations
                .insert(hk.to_string(), (code.clone(), token.clone()))
            && old_code != code
        {
            self.release_p2_reservation_unlocked(&old_code, &old_tok);
        }
        Some(token)
    }

    pub fn release_p2_reservation_for_holder(&self, holder_key: &str) {
        let _guard = self
            .inner
            .reservation_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((_, (old_code, old_tok))) = self.inner.active_reservations.remove(holder_key) {
            self.release_p2_reservation_unlocked(&old_code, &old_tok);
        }
    }

    pub fn release_p2_reservation(&self, code: &str, token: &str) {
        let _guard = self
            .inner
            .reservation_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.release_p2_reservation_unlocked(code, token);
    }

    fn release_p2_reservation_unlocked(&self, code: &str, token: &str) {
        let code = normalize_room_code(code);
        let mut cleared_holder = None;
        if let Entry::Occupied(mut occ) = self.inner.rooms.entry(code) {
            let room = occ.get_mut();
            if room
                .p2_reservation
                .as_ref()
                .is_some_and(|r| r.token == token)
            {
                cleared_holder = room.p2_reservation.take().and_then(|r| r.holder_key);
            }
            if room.peers.is_empty() && room.p2_reservation.is_none() {
                occ.remove();
            }
        }
        self.clear_active_reservation_if_token(&cleared_holder, token);
    }

    pub fn ensure_room(&self, code: &str, host_user_id: i64, allow_play: bool) {
        let code = normalize_room_code(code);
        let now = Instant::now();
        let mut deliveries = Vec::new();
        match self.inner.rooms.entry(code) {
            Entry::Occupied(mut occ) => {
                occ.get_mut()
                    .maybe_update_config(host_user_id, allow_play, None, &mut deliveries);
            }
            Entry::Vacant(vac) => {
                vac.insert(RoomState::new(host_user_id, allow_play, None, now));
            }
        }
        deliver_all(deliveries);
    }

    pub fn set_room_allow_play(
        &self,
        code: &str,
        allow_play: bool,
        updated_at: Option<DateTime<Utc>>,
    ) {
        let code = normalize_room_code(code);
        let mut deliveries = Vec::new();
        let mut cleared = None;
        if let Some(mut room) = self.inner.rooms.get_mut(&code) {
            let should_apply = match (updated_at, room.config_updated_at) {
                (Some(new_ts), Some(cur_ts)) => new_ts >= cur_ts,
                (Some(_), None) | (None, _) => true,
            };
            if should_apply {
                if updated_at.is_some() {
                    room.config_updated_at = updated_at;
                }
                if !allow_play {
                    cleared = room.p2_reservation.clone();
                }
                room.set_allow_play(allow_play, &mut deliveries);
            }
        }
        if let Some(res) = cleared {
            self.clear_active_reservation_if_token(&res.holder_key, &res.token);
        }
        deliver_all(deliveries);
    }

    pub fn remove_room_if_empty(&self, code: &str) -> bool {
        let code = normalize_room_code(code);
        let now = Instant::now();
        if let Entry::Occupied(mut occ) = self.inner.rooms.entry(code) {
            occ.get_mut().prune_expired_reservation(now);
            if occ.get().peers.is_empty() && occ.get().p2_reservation.is_none() {
                occ.remove();
                return true;
            }
        }
        false
    }

    /// Forcefully closes a room in memory, sends `room-closed` + Close(`4004`) to every peer,
    /// and removes the room entry from the hub. Safe to call for empty or absent rooms.
    pub fn close_room(&self, code: &str, reason: &str) -> usize {
        let code = normalize_room_code(code);
        let Some((_, room)) = self.inner.rooms.remove(&code) else {
            return 0;
        };
        let count = room.peers.len();
        if let Some(res) = room.p2_reservation {
            self.clear_active_reservation_if_token(&res.holder_key, &res.token);
        }
        let closed_json = serde_json::json!({ "type": "room-closed" }).to_string();
        let deliveries: Vec<OutboundDelivery> = room
            .peers
            .into_iter()
            .map(|p| OutboundDelivery::Close {
                close: p.close,
                notice: CloseNotice {
                    code: close_code::ROOM_CLOSED,
                    reason: reason.to_string(),
                    final_text: Some(closed_json.clone()),
                },
            })
            .collect();
        deliver_all(deliveries);
        count
    }

    /// Disconnects every active WebSocket connection belonging to `user_id` across all rooms
    /// (for example when a user is disabled, deleted, or has all sessions revoked).
    pub fn disconnect_user(&self, user_id: i64, code: u16, reason: &str) -> usize {
        let now = Instant::now();
        let room_codes: Vec<String> = self.inner.rooms.iter().map(|e| e.key().clone()).collect();
        let mut deliveries = Vec::new();
        let mut disconnected = 0usize;

        for room_code in room_codes {
            if let Entry::Occupied(mut occ) = self.inner.rooms.entry(room_code) {
                let room = occ.get_mut();
                let mut indices: Vec<usize> = room
                    .peers
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| p.user_id == Some(user_id))
                    .map(|(i, _)| i)
                    .collect();
                indices.reverse();
                for idx in indices {
                    let (gone, _) = room.remove_peer_at(idx, now, &mut deliveries);
                    disconnected += 1;
                    deliveries.push(OutboundDelivery::Close {
                        close: gone.close,
                        notice: CloseNotice {
                            code,
                            reason: reason.to_string(),
                            final_text: None,
                        },
                    });
                }
                room.prune_expired_reservation(now);
                if room.peers.is_empty() && room.p2_reservation.is_none() {
                    occ.remove();
                }
            }
        }

        deliver_all(deliveries);
        disconnected
    }

    /// Kicks all peers except the room host and admins (used after setting or changing a room password).
    pub fn kick_non_privileged_peers(
        &self,
        code: &str,
        close_code_val: u16,
        reason: &str,
    ) -> usize {
        let code = normalize_room_code(code);
        let now = Instant::now();
        let mut deliveries = Vec::new();
        let mut kicked = 0usize;

        let mut cleared_reservation = None;
        if let Entry::Occupied(mut occ) = self.inner.rooms.entry(code) {
            let room = occ.get_mut();
            let host_user_id = room.host_user_id;
            cleared_reservation = room.p2_reservation.take();
            let mut indices: Vec<usize> = room
                .peers
                .iter()
                .enumerate()
                .filter(|(_, p)| p.user_id != Some(host_user_id) && !p.is_admin)
                .map(|(i, _)| i)
                .collect();
            indices.reverse();
            for idx in indices {
                let (gone, _) = room.remove_peer_at(idx, now, &mut deliveries);
                kicked += 1;
                deliveries.push(OutboundDelivery::Close {
                    close: gone.close,
                    notice: CloseNotice {
                        code: close_code_val,
                        reason: reason.to_string(),
                        final_text: Some(rejection_error_with_code(
                            "password-changed",
                            "password_changed",
                        )),
                    },
                });
            }
            if room.peers.is_empty() && room.p2_reservation.is_none() {
                occ.remove();
            }
        }

        if let Some(res) = cleared_reservation {
            self.clear_active_reservation_if_token(&res.holder_key, &res.token);
        }

        deliver_all(deliveries);
        kicked
    }

    /// Returns rooms whose host has been offline for at least `timeout`.
    pub fn host_offline_expired_rooms(&self, timeout: Duration, now: Instant) -> Vec<String> {
        self.inner
            .rooms
            .iter()
            .filter(|entry| {
                let r = entry.value();
                !r.has_online_host()
                    && r.host_offline_since
                        .is_some_and(|since| now.saturating_duration_since(since) >= timeout)
            })
            .map(|entry| entry.key().clone())
            .collect()
    }

    /// Prunes expired seat reservations, idle empty rooms, and idle rate-limiter keys.
    pub fn prune_expired_state(&self, now: Instant) {
        let codes: Vec<String> = self.inner.rooms.iter().map(|e| e.key().clone()).collect();
        for code in codes {
            if let Entry::Occupied(mut occ) = self.inner.rooms.entry(code) {
                let room = occ.get_mut();
                if let Some(expired) = room.take_expired_reservation(now) {
                    self.clear_active_reservation_if_token(&expired.holder_key, &expired.token);
                }
                if room.peers.is_empty() && room.p2_reservation.is_none() {
                    occ.remove();
                }
            }
        }
        self.inner.turn_ip_limiter.prune_idle(LIMITER_IDLE_TTL, now);
        self.inner
            .turn_subject_limiter
            .prune_idle(LIMITER_IDLE_TTL, now);
        self.inner
            .create_room_limiter
            .prune_idle(LIMITER_IDLE_TTL, now);
        self.inner
            .quick_match_ip_limiter
            .prune_idle(LIMITER_IDLE_TTL, now);
        self.inner
            .quick_match_user_limiter
            .prune_idle(LIMITER_IDLE_TTL, now);
    }

    pub fn add_peer(
        &self,
        code: &str,
        opts: AddPeerOptions,
    ) -> Result<(String, PeerChannel), AddPeerError> {
        let code = normalize_room_code(code);
        let now = Instant::now();
        let (tx, text_rx) = mpsc::channel(CHANNEL_CAPACITY);
        let (close_tx, close_rx) = oneshot::channel();
        let close_slot: CloseSlot = Arc::new(Mutex::new(Some(close_tx)));
        let mut deliveries = Vec::new();

        let (peer_id, prev_res, new_res) = {
            let mut room = match self.inner.rooms.entry(code) {
                Entry::Occupied(mut occ) => {
                    occ.get_mut().maybe_update_config(
                        opts.host_user_id,
                        opts.allow_play,
                        opts.config_updated_at,
                        &mut deliveries,
                    );
                    occ.into_ref()
                }
                Entry::Vacant(vac) => vac.insert(RoomState::new(
                    opts.host_user_id,
                    opts.allow_play,
                    opts.config_updated_at,
                    now,
                )),
            };
            let prev_res = room.p2_reservation.clone();
            let peer_id = room.add_peer(
                opts,
                self.inner.max_peers_per_room,
                now,
                tx,
                close_slot,
                &mut deliveries,
            )?;
            let new_res = room.p2_reservation.clone();
            (peer_id, prev_res, new_res)
        };

        if let Some(old) = prev_res
            && new_res.as_ref().map(|r| r.token.as_str()) != Some(old.token.as_str())
        {
            self.clear_active_reservation_if_token(&old.holder_key, &old.token);
        }

        deliver_all(deliveries);
        Ok((peer_id, PeerChannel { text_rx, close_rx }))
    }

    pub fn handle_client_text(
        &self,
        code: &str,
        from_peer_id: &str,
        raw_json: &str,
    ) -> HandleMessageOutcome {
        if raw_json.len() > MAX_WS_MESSAGE_BYTES {
            return HandleMessageOutcome::Continue;
        }
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw_json) else {
            return HandleMessageOutcome::Continue;
        };
        if !map.get("type").is_some_and(Value::is_string) {
            return HandleMessageOutcome::Continue;
        }

        let code = normalize_room_code(code);
        let now = Instant::now();
        let mut deliveries = Vec::new();
        let outcome = if let Some(mut room) = self.inner.rooms.get_mut(&code) {
            room.handle_client_message(from_peer_id, map, now, &mut deliveries)
        } else {
            HandleMessageOutcome::Continue
        };
        deliver_all(deliveries);
        outcome
    }

    pub fn remove_peer(&self, code: &str, peer_id: &str) -> RemovePeerOutcome {
        let code = normalize_room_code(code);
        let now = Instant::now();
        let mut deliveries = Vec::new();
        let outcome = if let Entry::Occupied(mut occ) = self.inner.rooms.entry(code) {
            let outcome = occ.get_mut().remove_peer(peer_id, now, &mut deliveries);
            if outcome.room_emptied {
                occ.remove();
            }
            outcome
        } else {
            RemovePeerOutcome::default()
        };
        deliver_all(deliveries);
        outcome
    }

    pub fn rejection_error_json(reason: &str) -> String {
        serde_json::json!({
            "type": "error",
            "reason": reason,
        })
        .to_string()
    }
}

pub fn rejection_error_with_code(reason: &str, code: &str) -> String {
    serde_json::json!({
        "type": "error",
        "reason": reason,
        "code": code,
    })
    .to_string()
}

fn normalize_room_code(code: &str) -> String {
    code.to_ascii_uppercase()
}

fn normalize_client_id(client_id: Option<String>) -> Option<String> {
    let trimmed: String = client_id?
        .trim()
        .chars()
        .take(CLIENT_ID_MAX_CHARS)
        .collect();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn now_epoch_millis() -> u64 {
    Utc::now().timestamp_millis().max(0) as u64
}

fn deliver_all(deliveries: Vec<OutboundDelivery>) {
    for item in deliveries {
        match item {
            OutboundDelivery::Text { tx, close, payload } => {
                if matches!(
                    tx.try_send(OutboundWs::Text(payload)),
                    Err(TrySendError::Full(_))
                ) {
                    debug!("stalled peer channel full; closing slow consumer");
                    trigger_close(
                        &close,
                        CloseNotice {
                            code: close_code::SLOW_CLIENT,
                            reason: "slow-client".to_string(),
                            final_text: None,
                        },
                    );
                }
            }
            OutboundDelivery::Close { close, notice } => {
                trigger_close(&close, notice);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn opts(
        host_user_id: i64,
        allow_play: bool,
        user: Option<PeerUser>,
        client_id: Option<&str>,
    ) -> AddPeerOptions {
        AddPeerOptions {
            host_user_id,
            allow_play,
            config_updated_at: None,
            user,
            is_admin: false,
            guest_id: None,
            client_id: client_id.map(str::to_string),
            reserve_token: None,
            ice_servers: vec![],
        }
    }

    fn drain_text_json(ch: &mut PeerChannel) -> Vec<Value> {
        let mut out = Vec::new();
        while let Ok(OutboundWs::Text(t)) = ch.text_rx.try_recv() {
            out.push(serde_json::from_str(&t).expect("valid JSON"));
        }
        out
    }

    fn recv_close(ch: &mut PeerChannel) -> Option<CloseNotice> {
        ch.close_rx.try_recv().ok()
    }

    #[test]
    fn multi_tab_same_account_and_identity_checked_supersede() {
        let hub = RoomHub::new();
        let host = PeerUser {
            id: 1,
            username: "admin".into(),
        };
        let bob = PeerUser {
            id: 2,
            username: "bob".into(),
        };

        let (tab1_id, mut tab1_ch) = hub
            .add_peer("same01", opts(1, true, Some(host.clone()), Some("tab-1")))
            .unwrap();
        let tab1_welcome = &drain_text_json(&mut tab1_ch)[0];
        assert_eq!(tab1_welcome["isHost"], true);
        assert_eq!(tab1_welcome["peerId"], tab1_id);

        // Spoofing host's clientId as a DIFFERENT user MUST NOT kick the host!
        let (bob_id, mut bob_ch) = hub
            .add_peer("SAME01", opts(1, true, Some(bob), Some("tab-1")))
            .unwrap();
        assert_eq!(recv_close(&mut tab1_ch), None);
        assert!(hub.is_host_online("SAME01"));
        assert_eq!(drain_text_json(&mut bob_ch)[0]["p2PeerId"], bob_id);

        // Spoofing host's clientId as a GUEST MUST NOT kick the host!
        let (_g_id, mut g_ch) = hub
            .add_peer(
                "SAME01",
                AddPeerOptions {
                    guest_id: Some("guest-a".into()),
                    ..opts(1, true, None, Some("tab-1"))
                },
            )
            .unwrap();
        assert_eq!(recv_close(&mut tab1_ch), None);
        assert_eq!(drain_text_json(&mut g_ch)[0]["isHost"], false);

        // Guest with DIFFERENT guest_id and same clientId MUST NOT kick guest-a!
        let (_g2_id, _g2_ch) = hub
            .add_peer(
                "SAME01",
                AddPeerOptions {
                    guest_id: Some("guest-b".into()),
                    ..opts(1, true, None, Some("tab-1"))
                },
            )
            .unwrap();
        assert_eq!(recv_close(&mut g_ch), None);

        // Same guest_id and same clientId DOES supersede guest-a!
        let (_g1b_id, _g1b_ch) = hub
            .add_peer(
                "SAME01",
                AddPeerOptions {
                    guest_id: Some("guest-a".into()),
                    ..opts(1, true, None, Some("tab-1"))
                },
            )
            .unwrap();
        let g_close = recv_close(&mut g_ch).expect("same guest_id+clientId supersedes");
        assert_eq!(g_close.code, close_code::SUPERSEDED);

        // Same host user + same clientId DOES supersede host tab-1!
        let (tab1b_id, mut tab1b_ch) = hub
            .add_peer("SAME01", opts(1, true, Some(host), Some("tab-1")))
            .unwrap();
        assert_ne!(tab1b_id, tab1_id);
        let h_close = recv_close(&mut tab1_ch).expect("host refresh supersedes old tab");
        assert_eq!(h_close.code, close_code::SUPERSEDED);
        assert_eq!(drain_text_json(&mut tab1b_ch)[0]["isHost"], true);
    }

    #[test]
    fn signaling_enforces_host_guest_direction_and_whitelists_fields() {
        let hub = RoomHub::new();
        let (host_id, mut host_ch) = hub
            .add_peer(
                "RTC001",
                opts(
                    1,
                    true,
                    Some(PeerUser {
                        id: 1,
                        username: "host".into(),
                    }),
                    Some("h"),
                ),
            )
            .unwrap();
        let (p2_id, mut p2_ch) = hub
            .add_peer("RTC001", opts(1, true, None, Some("p2")))
            .unwrap();
        let (p3_id, mut p3_ch) = hub
            .add_peer("RTC001", opts(1, true, None, Some("p3")))
            .unwrap();
        let _ = drain_text_json(&mut host_ch);
        let _ = drain_text_json(&mut p2_ch);
        let _ = drain_text_json(&mut p3_ch);

        // Guest -> Guest offer/answer/ice MUST be dropped
        hub.handle_client_text(
            "RTC001",
            &p2_id,
            &json!({"type": "offer", "to": p3_id, "sdp": {"sdp": "evil"}}).to_string(),
        );
        hub.handle_client_text(
            "RTC001",
            &p2_id,
            &json!({"type": "ice", "to": p3_id, "candidate": {"c": "evil"}}).to_string(),
        );
        // Guest -> Host offer MUST be dropped
        hub.handle_client_text(
            "RTC001",
            &p2_id,
            &json!({"type": "offer", "to": host_id, "sdp": {"sdp": "evil"}}).to_string(),
        );
        // Host -> Host self offer MUST be dropped
        hub.handle_client_text(
            "RTC001",
            &host_id,
            &json!({"type": "offer", "to": host_id, "sdp": {"sdp": "self"}}).to_string(),
        );
        // Host -> Guest answer MUST be dropped
        hub.handle_client_text(
            "RTC001",
            &host_id,
            &json!({"type": "answer", "to": p2_id, "sdp": {"sdp": "wrong-dir"}}).to_string(),
        );
        assert!(drain_text_json(&mut host_ch).is_empty());
        assert!(drain_text_json(&mut p2_ch).is_empty());
        assert!(drain_text_json(&mut p3_ch).is_empty());

        // Host -> Guest offer succeeds with forged `from` overwritten and unknown `extraMeta` stripped
        hub.handle_client_text(
            "RTC001",
            &host_id,
            &json!({
                "type": "offer",
                "to": p2_id,
                "from": "forged",
                "sdp": {"type": "offer", "sdp": "v=0"},
                "negotiationId": "neg-1",
                "extraMeta": {"huge": "stripped"},
            })
            .to_string(),
        );
        let p2_msgs = drain_text_json(&mut p2_ch);
        assert_eq!(p2_msgs.len(), 1);
        assert_eq!(
            p2_msgs[0],
            json!({
                "type": "offer",
                "from": host_id,
                "sdp": {"type": "offer", "sdp": "v=0"},
                "negotiationId": "neg-1",
            })
        );

        // Guest -> Host answer & ICE succeed
        hub.handle_client_text(
            "RTC001",
            &p2_id,
            &json!({
                "type": "answer",
                "to": host_id,
                "sdp": {"type": "answer", "sdp": "v=0"},
                "extra": 123,
            })
            .to_string(),
        );
        assert_eq!(
            drain_text_json(&mut host_ch),
            vec![json!({
                "type": "answer",
                "from": p2_id,
                "sdp": {"type": "answer", "sdp": "v=0"},
            })]
        );
        hub.handle_client_text(
            "RTC001",
            &p2_id,
            &json!({
                "type": "ice",
                "to": host_id,
                "candidate": {"candidate": "cand:1"},
            })
            .to_string(),
        );
        assert_eq!(
            drain_text_json(&mut host_ch)[0]["candidate"],
            json!({"candidate": "cand:1"})
        );
    }

    #[test]
    fn chat_trims_whitespace_and_slow_consumer_triggers_close() {
        let hub = RoomHub::new();
        let (host_id, mut host_ch) = hub
            .add_peer(
                "CHAT01",
                opts(
                    7,
                    true,
                    Some(PeerUser {
                        id: 7,
                        username: "host".into(),
                    }),
                    Some("h"),
                ),
            )
            .unwrap();
        let _ = drain_text_json(&mut host_ch);

        // Whitespace-only chat is ignored
        hub.handle_client_text("CHAT01", &host_id, r#"{"type":"chat","text":"   \t\n  "}"#);
        assert!(drain_text_json(&mut host_ch).is_empty());

        // Leading/trailing whitespace is trimmed and capped at 500 Unicode chars
        let padded = format!("  {}  ", "魂".repeat(620));
        hub.handle_client_text(
            "CHAT01",
            &host_id,
            &json!({"type": "chat", "text": padded}).to_string(),
        );
        let msg = &drain_text_json(&mut host_ch)[0];
        assert_eq!(msg["text"].as_str().unwrap().chars().count(), 500);

        // Flood beyond CHANNEL_CAPACITY without draining -> slow consumer close triggered!
        for i in 0..=CHANNEL_CAPACITY + 5 {
            hub.handle_client_text(
                "CHAT01",
                &host_id,
                &json!({"type": "chat", "text": format!("msg-{i}")}).to_string(),
            );
        }
        let close = recv_close(&mut host_ch).expect("stalled peer receives close");
        assert_eq!(close.code, close_code::SLOW_CLIENT);
    }

    #[test]
    fn room_capacity_8_and_ip_limit_20_and_disconnect_and_close() {
        let hub = RoomHub::new();
        let host = PeerUser {
            id: 1,
            username: "host".into(),
        };
        let (host_id, mut host_ch) = hub
            .add_peer("CAP001", opts(1, true, Some(host.clone()), Some("h")))
            .unwrap();
        let mut peers = Vec::new();
        for i in 2..=8_i64 {
            let (_id, ch) = hub
                .add_peer(
                    "CAP001",
                    opts(
                        1,
                        true,
                        Some(PeerUser {
                            id: i,
                            username: format!("u{i}"),
                        }),
                        Some(&format!("t-{i}")),
                    ),
                )
                .unwrap();
            peers.push(ch);
        }
        assert_eq!(hub.get_online_peer_count("CAP001"), 8);

        // 9th distinct user rejected with RoomFull
        assert_eq!(
            hub.add_peer(
                "CAP001",
                opts(
                    1,
                    true,
                    Some(PeerUser {
                        id: 9,
                        username: "u9".into(),
                    }),
                    Some("t-9"),
                ),
            )
            .err(),
            Some(AddPeerError::RoomFull)
        );

        // Existing host tab refreshing at 8/8 STILL succeeds!
        let (new_host_id, mut new_host_ch) = hub
            .add_peer("CAP001", opts(1, true, Some(host), Some("h")))
            .unwrap();
        assert_ne!(new_host_id, host_id);
        assert_eq!(
            recv_close(&mut host_ch).unwrap().code,
            close_code::SUPERSEDED
        );
        assert_eq!(hub.get_online_peer_count("CAP001"), 8);

        // disconnect_user removes user 2 with 4010
        assert_eq!(
            hub.disconnect_user(2, close_code::ACCOUNT_DISABLED, "disabled"),
            1
        );
        assert_eq!(
            recv_close(&mut peers[0]).unwrap().code,
            close_code::ACCOUNT_DISABLED
        );
        assert_eq!(hub.get_online_peer_count("CAP001"), 7);

        // close_room removes room and closes remaining peers with 4004
        assert_eq!(hub.close_room("CAP001", "admin-closed"), 7);
        assert_eq!(
            recv_close(&mut new_host_ch).unwrap().code,
            close_code::ROOM_CLOSED
        );
        assert_eq!(hub.active_room_count(), 0);

        // Per-IP limit of 20
        let mut guards = Vec::new();
        for _ in 0..MAX_CONNECTIONS_PER_IP {
            guards.push(hub.try_acquire_ip_slot("203.0.113.10").unwrap());
        }
        assert!(hub.try_acquire_ip_slot("203.0.113.10").is_none());
        assert!(hub.try_acquire_ip_slot("198.51.100.20").is_some());
        drop(guards.pop());
        assert!(hub.try_acquire_ip_slot("203.0.113.10").is_some());
    }

    #[test]
    fn quick_match_reservation_is_atomic_and_blocks_stealing() {
        let hub = RoomHub::new();
        let now = Instant::now();
        let (_h, _h_ch) = hub
            .add_peer(
                "RES001",
                opts(
                    1,
                    true,
                    Some(PeerUser {
                        id: 1,
                        username: "host".into(),
                    }),
                    Some("h"),
                ),
            )
            .unwrap();

        assert_eq!(hub.candidate_rooms_for_quick_match(now), vec!["RES001"]);
        let tok = hub
            .try_reserve_p2_seat("RES001", Some(10), now)
            .expect("first reservation wins");
        assert!(hub.try_reserve_p2_seat("RES001", Some(11), now).is_none());
        assert!(!hub.room_snapshot_at("RES001", true, now).has_vacant_p2);
        assert!(hub.candidate_rooms_for_quick_match(now).is_empty());

        // Non-holder joining during reservation lands as spectator, does NOT steal P2
        let (intruder_id, mut intruder_ch) = hub
            .add_peer(
                "RES001",
                opts(
                    1,
                    true,
                    Some(PeerUser {
                        id: 11,
                        username: "intruder".into(),
                    }),
                    Some("i"),
                ),
            )
            .unwrap();
        assert_eq!(
            drain_text_json(&mut intruder_ch)[0]["p2PeerId"],
            Value::Null
        );
        hub.handle_client_text("RES001", &intruder_id, r#"{"type":"claim-p2"}"#);
        assert!(drain_text_json(&mut intruder_ch).is_empty());

        // Reservation holder joins with reserve_token and gets P2!
        let (winner_id, mut winner_ch) = hub
            .add_peer(
                "RES001",
                AddPeerOptions {
                    reserve_token: Some(tok),
                    ..opts(
                        1,
                        true,
                        Some(PeerUser {
                            id: 10,
                            username: "winner".into(),
                        }),
                        Some("w"),
                    )
                },
            )
            .unwrap();
        assert_eq!(drain_text_json(&mut winner_ch)[0]["p2PeerId"], winner_id);

        // Explicit leave emits reconnecting: false
        let outcome = hub.handle_client_text(
            "RES001",
            &host_or_none(&hub, "RES001"),
            r#"{"type":"leave"}"#,
        );
        assert_eq!(outcome, HandleMessageOutcome::Leave);
        let rm = hub.remove_peer("RES001", &host_or_none(&hub, "RES001"));
        assert!(rm.was_host);
        assert!(!rm.host_still_online);
        let left_evt = drain_text_json(&mut winner_ch).pop().unwrap();
        assert_eq!(left_evt["type"], "peer-left");
        assert_eq!(left_evt["wasHost"], true);
        assert_eq!(left_evt["reconnecting"], false);
    }

    fn host_or_none(hub: &RoomHub, code: &str) -> String {
        hub.inner
            .rooms
            .get(code)
            .unwrap()
            .peers
            .iter()
            .find(|p| p.is_host)
            .unwrap()
            .id
            .clone()
    }

    #[test]
    fn empty_room_ensure_and_close_never_leaks() {
        let hub = RoomHub::new();
        hub.ensure_room("LEAK01", 1, true);
        assert_eq!(hub.active_room_count(), 0);
        assert!(hub.remove_room_if_empty("LEAK01"));
        hub.ensure_room("LEAK02", 1, true);
        assert_eq!(hub.close_room("LEAK02", "done"), 0);
        assert!(!hub.inner.rooms.contains_key("LEAK02"));
    }

    #[test]
    fn monotonic_config_updated_at_prevents_stale_allow_play_overwrite() {
        let hub = RoomHub::new();
        let t1 = Utc::now();
        let t2 = t1 + chrono::Duration::seconds(1);
        let (_h, mut h_ch) = hub
            .add_peer(
                "RACE01",
                AddPeerOptions {
                    config_updated_at: Some(t1),
                    ..opts(
                        1,
                        true,
                        Some(PeerUser {
                            id: 1,
                            username: "host".into(),
                        }),
                        Some("h"),
                    )
                },
            )
            .unwrap();
        let _ = drain_text_json(&mut h_ch);

        // PATCH commits allow_play = false at t2
        hub.set_room_allow_play("RACE01", false, Some(t2));
        assert_eq!(
            drain_text_json(&mut h_ch)[0],
            json!({"type": "seat-updated", "p2PeerId": null, "allowPlay": false})
        );

        // Stale concurrent WS upgrade arrives carrying allow_play = true from t1
        let (_g, mut g_ch) = hub
            .add_peer(
                "RACE01",
                AddPeerOptions {
                    config_updated_at: Some(t1),
                    ..opts(1, true, None, Some("g"))
                },
            )
            .unwrap();
        let g_welcome = &drain_text_json(&mut g_ch)[0];
        assert_eq!(g_welcome["allowPlay"], false);
        assert_eq!(g_welcome["p2PeerId"], Value::Null);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_20_quick_match_reservations_pick_exactly_one_winner() {
        let hub = RoomHub::new();
        let (_h, _h_ch) = hub
            .add_peer(
                "JM20",
                opts(
                    1,
                    true,
                    Some(PeerUser {
                        id: 1,
                        username: "host".into(),
                    }),
                    Some("h"),
                ),
            )
            .unwrap();

        let barrier = Arc::new(tokio::sync::Barrier::new(20));
        let mut handles = Vec::new();
        for i in 0..20_i64 {
            let h = hub.clone();
            let b = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                b.wait().await;
                h.try_reserve_p2_seat("JM20", Some(100 + i), Instant::now())
            }));
        }

        let mut winners = 0;
        for handle in handles {
            if handle.await.unwrap().is_some() {
                winners += 1;
            }
        }
        assert_eq!(winners, 1);
    }

    #[test]
    fn quick_match_holder_keeps_at_most_one_reservation_and_rate_limits() {
        let hub = RoomHub::new();
        let now = Instant::now();
        let host = PeerUser {
            id: 1,
            username: "host".into(),
        };
        for code in ["ONE01", "ONE02", "ONE03"] {
            let _ = hub
                .add_peer(code, opts(1, true, Some(host.clone()), Some(code)))
                .unwrap();
        }

        // Logged-in user reserving across 3 rooms only keeps the newest reservation.
        let t1 = hub
            .try_reserve_p2_seat_for_holder("ONE01", Some(42), "u:42", now)
            .expect("reserve ONE01");
        assert!(!hub.room_snapshot_at("ONE01", true, now).has_vacant_p2);
        let t2 = hub
            .try_reserve_p2_seat_for_holder("ONE02", Some(42), "u:42", now)
            .expect("reserve ONE02");
        assert_ne!(t1, t2);
        assert!(
            hub.room_snapshot_at("ONE01", true, now).has_vacant_p2,
            "previous reservation must be released when holder reserves a new room"
        );
        assert!(!hub.room_snapshot_at("ONE02", true, now).has_vacant_p2);

        // Guest holder keyed by IP cannot reserve more than one room at a time.
        let _g1 = hub
            .try_reserve_p2_seat_for_holder("ONE01", None, "ip:203.0.113.10", now)
            .expect("guest reserve ONE01");
        let _g2 = hub
            .try_reserve_p2_seat_for_holder("ONE03", None, "ip:203.0.113.10", now)
            .expect("guest reserve ONE03");
        assert!(hub.room_snapshot_at("ONE01", true, now).has_vacant_p2);
        assert!(!hub.room_snapshot_at("ONE03", true, now).has_vacant_p2);

        // Explicit release by holder frees the room immediately.
        hub.release_p2_reservation_for_holder("ip:203.0.113.10");
        assert!(hub.room_snapshot_at("ONE03", true, now).has_vacant_p2);

        // Rate limit: 10 requests/min allowed per IP/user, 11th rejected.
        for i in 0..10 {
            assert!(
                hub.check_quick_match_quota("203.0.113.99", None).is_ok(),
                "attempt {i} should pass"
            );
        }
        assert!(hub.check_quick_match_quota("203.0.113.99", None).is_err());

        for i in 0..10 {
            assert!(
                hub.check_quick_match_quota(&format!("198.51.100.{i}"), Some(77))
                    .is_ok(),
                "user attempt {i} from rotating IP should pass"
            );
        }
        assert!(
            hub.check_quick_match_quota("198.51.100.99", Some(77))
                .is_err(),
            "user quota must block rotating IPs"
        );
    }
}
