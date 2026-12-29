use std::collections::VecDeque;
use std::sync::Arc;

use chrono::Utc;
use dashmap::DashMap;
use dashmap::mapref::entry::Entry;
use pa_core::policy::generate_peer_id;
use pa_core::turn::PublicIceServer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tracing::debug;

pub const CHANNEL_CAPACITY: usize = 256;
const CHAT_HISTORY_CAP: usize = 200;
const WELCOME_CHAT_LIMIT: usize = 50;
const CHAT_TEXT_MAX_CHARS: usize = 500;
const CLIENT_ID_MAX_CHARS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundWs {
    Text(String),
    Close { code: u16, reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerUser {
    pub id: i64,
    pub username: String,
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

type OutboundDelivery = (mpsc::Sender<OutboundWs>, OutboundWs);

#[derive(Debug)]
struct PeerEntry {
    id: String,
    user_id: Option<i64>,
    username: String,
    is_host: bool,
    is_guest: bool,
    client_id: Option<String>,
    tx: mpsc::Sender<OutboundWs>,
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
    p2_peer_id: Option<String>,
    peers: Vec<PeerEntry>,
    chat_history: VecDeque<ChatEntry>,
}

impl RoomState {
    fn new(host_user_id: i64, allow_play: bool) -> Self {
        Self {
            host_user_id,
            allow_play,
            p2_peer_id: None,
            peers: Vec::new(),
            chat_history: VecDeque::new(),
        }
    }

    fn update_config(&mut self, host_user_id: i64, allow_play: bool) {
        self.host_user_id = host_user_id;
        self.allow_play = allow_play;
        if !allow_play {
            self.p2_peer_id = None;
        }
    }

    fn has_peer(&self, peer_id: &str) -> bool {
        self.peers.iter().any(|p| p.id == peer_id)
    }

    fn broadcast_text(&self, payload: &str, deliveries: &mut Vec<OutboundDelivery>) {
        for peer in &self.peers {
            deliveries.push((peer.tx.clone(), OutboundWs::Text(payload.to_string())));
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
        let changed =
            self.allow_play != allow_play || (!allow_play && self.p2_peer_id.is_some());
        self.allow_play = allow_play;
        if !allow_play {
            self.p2_peer_id = None;
        }
        if changed {
            self.broadcast_seat_state(deliveries);
        }
    }

    fn add_peer(
        &mut self,
        user: Option<PeerUser>,
        client_id: Option<String>,
        ice_servers: Vec<PublicIceServer>,
        tx: mpsc::Sender<OutboundWs>,
        deliveries: &mut Vec<OutboundDelivery>,
    ) -> String {
        // Step 1 — Supersede check (runs FIRST before computing active_host or same_account_count)
        let superseded_ids: Vec<String> = self
            .peers
            .iter()
            .filter(|existing| {
                let same_tab_client =
                    client_id.is_some() && existing.client_id == client_id;
                let legacy_same_user = client_id.is_none()
                    && existing.client_id.is_none()
                    && user.is_some()
                    && existing.user_id == user.as_ref().map(|u| u.id);
                same_tab_client || legacy_same_user
            })
            .map(|p| p.id.clone())
            .collect();

        for sup_id in superseded_ids {
            if let Some(pos) = self.peers.iter().position(|p| p.id == sup_id) {
                let existing = self.peers.remove(pos);
                deliveries.push((
                    existing.tx,
                    OutboundWs::Close {
                        code: 4000,
                        reason: "superseded".to_string(),
                    },
                ));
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

        // Step 2 — Identity & is_host
        let peer_id = loop {
            let candidate = generate_peer_id();
            if !self.has_peer(&candidate) {
                break candidate;
            }
        };
        let active_host = self.peers.iter().any(|p| p.is_host);
        let is_host = user
            .as_ref()
            .is_some_and(|u| u.id == self.host_user_id)
            && !active_host;

        // Step 3 — Multi-tab `username (2P)` naming
        let base_name = user
            .as_ref()
            .map(|u| u.username.clone())
            .unwrap_or_else(|| format!("访客-{}", &peer_id[..4]));
        let username = if !is_host {
            if let Some(u) = &user {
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

        // Step 4 — Insert peer & Auto-claim P2
        let new_peer = PeerEntry {
            id: peer_id.clone(),
            user_id: user.as_ref().map(|u| u.id),
            username,
            is_host,
            is_guest: user.is_none(),
            client_id,
            tx: tx.clone(),
        };
        let new_peer_summary = new_peer.summary();
        self.peers.push(new_peer);

        if !is_host
            && self.allow_play
            && self
                .p2_peer_id
                .as_ref()
                .is_none_or(|id| !self.has_peer(id))
        {
            self.p2_peer_id = Some(peer_id.clone());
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
            "iceServers": ice_servers,
        })
        .to_string();
        deliveries.push((tx, OutboundWs::Text(welcome_payload)));

        let joined_payload = serde_json::json!({
            "type": "peer-joined",
            "peer": new_peer_summary,
            "p2PeerId": self.p2_peer_id,
            "allowPlay": self.allow_play,
        })
        .to_string();
        for peer in &self.peers {
            if peer.id != peer_id {
                deliveries.push((peer.tx.clone(), OutboundWs::Text(joined_payload.clone())));
            }
        }

        peer_id
    }

    fn handle_client_message(
        &mut self,
        from_peer_id: &str,
        mut map: Map<String, Value>,
        deliveries: &mut Vec<OutboundDelivery>,
    ) {
        let Some(from_idx) = self.peers.iter().position(|p| p.id == from_peer_id) else {
            return;
        };
        let Some(msg_type) = map.get("type").and_then(Value::as_str) else {
            return;
        };

        match msg_type {
            "chat" => {
                let raw_text = map.get("text").and_then(Value::as_str).unwrap_or("");
                let text: String = raw_text.chars().take(CHAT_TEXT_MAX_CHARS).collect();
                if text.is_empty() {
                    return;
                }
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
                    return;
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
                            return;
                        }
                        let target_id = match val {
                            Value::String(s) => s.clone(),
                            Value::Number(n) => n.to_string(),
                            _ => return,
                        };
                        let valid_target = self
                            .peers
                            .iter()
                            .any(|p| p.id == target_id && !p.is_host);
                        if !valid_target {
                            return;
                        }
                        if self.p2_peer_id.as_deref() != Some(target_id.as_str()) {
                            self.p2_peer_id = Some(target_id);
                            self.broadcast_seat_state(deliveries);
                        }
                    }
                }
            }
            "claim-p2" => {
                if self.peers[from_idx].is_host || !self.allow_play {
                    return;
                }
                if self
                    .p2_peer_id
                    .as_deref()
                    .is_some_and(|id| self.has_peer(id))
                {
                    return;
                }
                self.p2_peer_id = Some(from_peer_id.to_string());
                self.broadcast_seat_state(deliveries);
            }
            "release-p2" => {
                if self.p2_peer_id.as_deref() != Some(from_peer_id) {
                    return;
                }
                self.p2_peer_id = None;
                self.broadcast_seat_state(deliveries);
            }
            "offer" | "answer" | "ice" => {
                let Some(to_id) = map.get("to").and_then(Value::as_str).map(str::to_owned) else {
                    return;
                };
                let Some(target) = self.peers.iter().find(|p| p.id == to_id) else {
                    return;
                };
                let target_tx = target.tx.clone();
                map.remove("to");
                map.insert("from".to_string(), Value::String(from_peer_id.to_string()));
                let serialized = Value::Object(map).to_string();
                deliveries.push((target_tx, OutboundWs::Text(serialized)));
            }
            _ => {}
        }
    }

    /// Removes `peer_id` from `self.peers`.
    /// Returns `true` iff `peer_id` was found & removed AND `self.peers` is now empty
    /// (signaling the caller to remove the room entry from `DashMap`).
    fn remove_peer(
        &mut self,
        peer_id: &str,
        deliveries: &mut Vec<OutboundDelivery>,
    ) -> bool {
        let Some(pos) = self.peers.iter().position(|p| p.id == peer_id) else {
            return false;
        };
        let gone = self.peers.remove(pos);
        if self.p2_peer_id.as_deref() == Some(peer_id) {
            self.p2_peer_id = None;
        }
        if self.peers.is_empty() {
            return true;
        }
        let left_payload = serde_json::json!({
            "type": "peer-left",
            "peerId": peer_id,
            "wasHost": gone.is_host,
            "reconnecting": gone.is_host,
            "p2PeerId": self.p2_peer_id,
            "allowPlay": self.allow_play,
        })
        .to_string();
        self.broadcast_text(&left_payload, deliveries);
        false
    }
}

#[derive(Debug, Clone, Default)]
pub struct RoomHub {
    rooms: Arc<DashMap<String, RoomState>>,
}

impl RoomHub {
    pub fn new() -> Self {
        Self {
            rooms: Arc::new(DashMap::new()),
        }
    }

    pub fn is_host_online(&self, code: &str) -> bool {
        let code = normalize_room_code(code);
        self.rooms
            .get(&code)
            .is_some_and(|room| room.peers.iter().any(|p| p.is_host))
    }

    pub fn get_online_peer_count(&self, code: &str) -> usize {
        let code = normalize_room_code(code);
        self.rooms.get(&code).map_or(0, |room| room.peers.len())
    }

    pub fn room_snapshot(&self, code: &str, default_allow_play: bool) -> RoomLiveSnapshot {
        let code = normalize_room_code(code);
        let Some(room) = self.rooms.get(&code) else {
            return RoomLiveSnapshot {
                host_online: false,
                online_count: 0,
                p2_occupied: false,
                has_vacant_p2: default_allow_play,
            };
        };
        let host_online = room.peers.iter().any(|p| p.is_host);
        let online_count = room.peers.len();
        let p2_occupied = room.allow_play
            && room
                .p2_peer_id
                .as_ref()
                .is_some_and(|id| room.has_peer(id));
        let has_vacant_p2 = room.allow_play && !p2_occupied;
        RoomLiveSnapshot {
            host_online,
            online_count,
            p2_occupied,
            has_vacant_p2,
        }
    }

    pub fn active_room_count(&self) -> usize {
        self.rooms.len()
    }

    pub fn ensure_room(&self, code: &str, host_user_id: i64, allow_play: bool) {
        let code = normalize_room_code(code);
        match self.rooms.entry(code) {
            Entry::Occupied(mut occ) => {
                occ.get_mut().update_config(host_user_id, allow_play);
            }
            Entry::Vacant(vac) => {
                vac.insert(RoomState::new(host_user_id, allow_play));
            }
        }
    }

    pub fn set_room_allow_play(&self, code: &str, allow_play: bool) {
        let code = normalize_room_code(code);
        let mut deliveries = Vec::new();
        if let Some(mut room) = self.rooms.get_mut(&code) {
            room.set_allow_play(allow_play, &mut deliveries);
        }
        deliver_all(deliveries);
    }

    pub fn add_peer(
        &self,
        code: &str,
        host_user_id: i64,
        allow_play: bool,
        user: Option<PeerUser>,
        client_id: Option<String>,
        ice_servers: Vec<PublicIceServer>,
    ) -> (String, mpsc::Receiver<OutboundWs>) {
        let code = normalize_room_code(code);
        let normalized_client_id = normalize_client_id(client_id);
        // Allocate 1 extra permit reserved exclusively for OutboundWs::Close(4000, "superseded")
        // so stalled peers whose CHANNEL_CAPACITY text buffer is full still receive terminal close.
        let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY + 1);
        let mut deliveries = Vec::new();

        let peer_id = {
            let mut room = match self.rooms.entry(code) {
                Entry::Occupied(mut occ) => {
                    occ.get_mut().update_config(host_user_id, allow_play);
                    occ.into_ref()
                }
                Entry::Vacant(vac) => vac.insert(RoomState::new(host_user_id, allow_play)),
            };
            room.add_peer(user, normalized_client_id, ice_servers, tx, &mut deliveries)
        };

        deliver_all(deliveries);
        (peer_id, rx)
    }

    pub fn handle_client_text(&self, code: &str, from_peer_id: &str, raw_json: &str) {
        let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw_json) else {
            return;
        };
        if !map.get("type").is_some_and(Value::is_string) {
            return;
        }

        let code = normalize_room_code(code);
        let mut deliveries = Vec::new();
        if let Some(mut room) = self.rooms.get_mut(&code) {
            room.handle_client_message(from_peer_id, map, &mut deliveries);
        }
        deliver_all(deliveries);
    }

    pub fn remove_peer(&self, code: &str, peer_id: &str) {
        let code = normalize_room_code(code);
        let mut deliveries = Vec::new();
        if let Entry::Occupied(mut occ) = self.rooms.entry(code) {
            let delete_room = occ.get_mut().remove_peer(peer_id, &mut deliveries);
            if delete_room {
                occ.remove();
            }
        }
        deliver_all(deliveries);
    }

    pub fn rejection_error_json(reason: &str) -> String {
        serde_json::json!({
            "type": "error",
            "reason": reason,
        })
        .to_string()
    }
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
    for (tx, msg) in deliveries {
        match msg {
            OutboundWs::Text(_) => {
                // Keep 1 reserved slot exclusively for OutboundWs::Close so Text frames cap at CHANNEL_CAPACITY.
                if tx.capacity() <= 1 || matches!(tx.try_send(msg), Err(TrySendError::Full(_))) {
                    debug!("dropping outbound netplay frame for stalled peer channel");
                }
            }
            OutboundWs::Close { .. } => {
                if let Err(TrySendError::Full(_)) = tx.try_send(msg) {
                    debug!("dropping outbound close frame for saturated peer channel");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn drain_all(rx: &mut mpsc::Receiver<OutboundWs>) -> Vec<OutboundWs> {
        let mut out = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            out.push(msg);
        }
        out
    }

    fn drain_json(rx: &mut mpsc::Receiver<OutboundWs>) -> Vec<Value> {
        drain_all(rx)
            .into_iter()
            .map(|m| match m {
                OutboundWs::Text(t) => serde_json::from_str(&t).expect("valid JSON outbound text"),
                other => panic!("expected OutboundWs::Text, got {other:?}"),
            })
            .collect()
    }

    #[test]
    fn multi_tab_same_account_coexists_and_same_tab_refresh_supersedes_cleanly() {
        let hub = RoomHub::new();
        let admin = PeerUser {
            id: 1,
            username: "admin".to_string(),
        };
        let ice = vec![PublicIceServer {
            urls: vec!["turn:203.0.113.10:3478?transport=udp".to_string()],
            username: "1700000300:room-SAME01-1".to_string(),
            credential: "secret-cred".to_string(),
        }];

        // Tab 1 joins -> becomes 1P Host ("admin")
        let (tab1_id, mut tab1_rx) = hub.add_peer(
            "same01",
            1,
            true,
            Some(admin.clone()),
            Some("  tab-1  ".to_string()),
            ice.clone(),
        );
        assert!(hub.is_host_online("SAME01"));
        assert_eq!(hub.get_online_peer_count("same01"), 1);

        let tab1_msgs = drain_json(&mut tab1_rx);
        assert_eq!(tab1_msgs.len(), 1);
        assert_eq!(tab1_msgs[0]["type"], "welcome");
        assert_eq!(tab1_msgs[0]["peerId"], tab1_id);
        assert_eq!(tab1_msgs[0]["isHost"], true);
        assert_eq!(tab1_msgs[0]["p2PeerId"], Value::Null);
        assert_eq!(tab1_msgs[0]["peers"][0]["username"], "admin");
        assert_eq!(tab1_msgs[0]["peers"][0]["userId"], 1);
        assert_eq!(tab1_msgs[0]["peers"][0]["isHost"], true);
        assert_eq!(tab1_msgs[0]["peers"][0]["isGuest"], false);
        assert_eq!(tab1_msgs[0]["iceServers"][0]["username"], "1700000300:room-SAME01-1");

        // Tab 2 of same account joins -> isHost = false ("admin (2P)"), auto-claims P2, does NOT kick Tab 1
        let (tab2_id, mut tab2_rx) = hub.add_peer(
            "SAME01",
            1,
            true,
            Some(admin.clone()),
            Some("tab-2".to_string()),
            vec![],
        );
        assert_eq!(hub.get_online_peer_count("SAME01"), 2);

        let tab2_msgs = drain_json(&mut tab2_rx);
        assert_eq!(tab2_msgs.len(), 1);
        assert_eq!(tab2_msgs[0]["type"], "welcome");
        assert_eq!(tab2_msgs[0]["peerId"], tab2_id);
        assert_eq!(tab2_msgs[0]["isHost"], false);
        assert_eq!(tab2_msgs[0]["p2PeerId"], tab2_id);
        assert_eq!(tab2_msgs[0]["peers"].as_array().unwrap().len(), 2);
        assert_eq!(tab2_msgs[0]["peers"][0]["username"], "admin");
        assert_eq!(tab2_msgs[0]["peers"][1]["username"], "admin (2P)");

        // Tab 1 received peer-joined (and NO Close frame)
        let tab1_after_tab2 = drain_json(&mut tab1_rx);
        assert_eq!(tab1_after_tab2.len(), 1);
        assert_eq!(tab1_after_tab2[0]["type"], "peer-joined");
        assert_eq!(tab1_after_tab2[0]["peer"]["id"], tab2_id);
        assert_eq!(tab1_after_tab2[0]["peer"]["username"], "admin (2P)");
        assert_eq!(tab1_after_tab2[0]["p2PeerId"], tab2_id);

        // Tab 3 of same account joins -> "admin (3P)" spectator, Tab 2 keeps P2
        let (tab3_id, mut tab3_rx) = hub.add_peer(
            "SAME01",
            1,
            true,
            Some(admin.clone()),
            Some("tab-3".to_string()),
            vec![],
        );
        let tab3_welcome = &drain_json(&mut tab3_rx)[0];
        assert_eq!(tab3_welcome["isHost"], false);
        assert_eq!(tab3_welcome["p2PeerId"], tab2_id);
        assert_eq!(tab3_welcome["peers"][2]["username"], "admin (3P)");
        let _ = drain_all(&mut tab1_rx);
        let _ = drain_all(&mut tab2_rx);

        // Tab 1 refreshes with same clientId = "tab-1" ->
        // old Tab 1 socket receives Close(4000, "superseded"),
        // Tab 2 & Tab 3 receive peer-left (wasHost: true, reconnecting: true) + peer-joined,
        // new Tab 1 reclaims isHost = true ("admin") without displacing Tab 2's P2 seat!
        let (new_tab1_id, mut new_tab1_rx) = hub.add_peer(
            "SAME01",
            1,
            true,
            Some(admin),
            Some("tab-1".to_string()),
            vec![],
        );
        assert_ne!(new_tab1_id, tab1_id);
        assert_eq!(hub.get_online_peer_count("SAME01"), 3);
        assert!(hub.is_host_online("SAME01"));

        let old_tab1_events = drain_all(&mut tab1_rx);
        assert_eq!(
            old_tab1_events,
            vec![OutboundWs::Close {
                code: 4000,
                reason: "superseded".to_string(),
            }]
        );

        let tab2_events = drain_json(&mut tab2_rx);
        assert_eq!(tab2_events.len(), 2);
        assert_eq!(tab2_events[0]["type"], "peer-left");
        assert_eq!(tab2_events[0]["peerId"], tab1_id);
        assert_eq!(tab2_events[0]["wasHost"], true);
        assert_eq!(tab2_events[0]["reconnecting"], true);
        assert_eq!(tab2_events[0]["p2PeerId"], tab2_id);
        assert_eq!(tab2_events[0]["allowPlay"], true);

        assert_eq!(tab2_events[1]["type"], "peer-joined");
        assert_eq!(tab2_events[1]["peer"]["id"], new_tab1_id);
        assert_eq!(tab2_events[1]["peer"]["isHost"], true);
        assert_eq!(tab2_events[1]["peer"]["username"], "admin");
        assert_eq!(tab2_events[1]["p2PeerId"], tab2_id);

        let new_tab1_welcome = &drain_json(&mut new_tab1_rx)[0];
        assert_eq!(new_tab1_welcome["isHost"], true);
        assert_eq!(new_tab1_welcome["p2PeerId"], tab2_id);
        let peers = new_tab1_welcome["peers"].as_array().unwrap();
        assert_eq!(peers.len(), 3);
        assert_eq!(peers[0]["id"], tab2_id);
        assert_eq!(peers[1]["id"], tab3_id);
        assert_eq!(peers[2]["id"], new_tab1_id);
        assert_eq!(peers[2]["username"], "admin");
    }

    #[test]
    fn solo_peer_refresh_preserves_room_and_legacy_supersede_respects_guests() {
        let hub = RoomHub::new();
        let host = PeerUser {
            id: 10,
            username: "solo".to_string(),
        };

        let (p1, mut rx1) = hub.add_peer(
            "SOLO01",
            10,
            true,
            Some(host.clone()),
            Some("tab-solo".to_string()),
            vec![],
        );
        let _ = drain_all(&mut rx1);
        hub.handle_client_text("SOLO01", &p1, &json!({"type": "chat", "text": "persist me"}).to_string());
        let _ = drain_all(&mut rx1);

        // Solo peer refreshes: room must NOT be deleted when peers temporarily hits 0 during supersede
        let (_p2, mut rx2) = hub.add_peer(
            "SOLO01",
            10,
            true,
            Some(host.clone()),
            Some("tab-solo".to_string()),
            vec![],
        );
        assert_eq!(
            drain_all(&mut rx1),
            vec![OutboundWs::Close {
                code: 4000,
                reason: "superseded".to_string(),
            }]
        );
        let welcome = &drain_json(&mut rx2)[0];
        assert_eq!(welcome["isHost"], true);
        assert_eq!(welcome["chat"].as_array().unwrap().len(), 1);
        assert_eq!(welcome["chat"][0]["text"], "persist me");

        // Legacy (client_id = None) same authenticated user supersedes old connection,
        // while two anonymous guests with client_id = None do NOT supersede each other.
        let (_leg1, mut leg_rx1) = hub.add_peer("LEG001", 10, true, Some(host.clone()), None, vec![]);
        let _ = drain_all(&mut leg_rx1);
        let (_leg2, _leg_rx2) = hub.add_peer("LEG001", 10, true, Some(host), None, vec![]);
        assert_eq!(
            drain_all(&mut leg_rx1),
            vec![OutboundWs::Close {
                code: 4000,
                reason: "superseded".to_string(),
            }]
        );
        assert_eq!(hub.get_online_peer_count("LEG001"), 1);

        let (_anon1, mut anon_rx1) = hub.add_peer("LEG001", 10, true, None, None, vec![]);
        let _ = drain_all(&mut anon_rx1);
        let (_anon2, _anon_rx2) = hub.add_peer("LEG001", 10, true, None, None, vec![]);
        assert_eq!(hub.get_online_peer_count("LEG001"), 3);
        // anon1 only got peer-joined, NOT Close(4000)
        let anon1_msgs = drain_json(&mut anon_rx1);
        assert_eq!(anon1_msgs.len(), 1);
        assert_eq!(anon1_msgs[0]["type"], "peer-joined");
    }

    #[test]
    fn guest_joins_before_host_auto_claims_p2_and_keeps_p2_when_host_arrives() {
        let hub = RoomHub::new();
        hub.ensure_room("early1", 42, true);
        assert!(!hub.is_host_online("EARLY1"));
        assert_eq!(hub.get_online_peer_count("EARLY1"), 0);

        // Anonymous guest arrives before host
        let (guest_id, mut guest_rx) = hub.add_peer("EARLY1", 42, true, None, Some("g-tab".into()), vec![]);
        assert!(!hub.is_host_online("EARLY1"));
        assert_eq!(hub.get_online_peer_count("EARLY1"), 1);

        let guest_welcome = &drain_json(&mut guest_rx)[0];
        let expected_guest_name = format!("访客-{}", &guest_id[..4]);
        assert_eq!(guest_welcome["isHost"], false);
        assert_eq!(guest_welcome["p2PeerId"], guest_id);
        assert_eq!(guest_welcome["peers"][0]["id"], guest_id);
        assert_eq!(guest_welcome["peers"][0]["userId"], Value::Null);
        assert_eq!(guest_welcome["peers"][0]["username"], expected_guest_name);
        assert_eq!(guest_welcome["peers"][0]["isHost"], false);
        assert_eq!(guest_welcome["peers"][0]["isGuest"], true);

        // Host arrives later -> claims isHost = true without displacing guest's P2 seat
        let (host_id, mut host_rx) = hub.add_peer(
            "EARLY1",
            42,
            true,
            Some(PeerUser {
                id: 42,
                username: "host_player".into(),
            }),
            Some("h-tab".into()),
            vec![],
        );
        assert!(hub.is_host_online("EARLY1"));
        assert_eq!(hub.get_online_peer_count("EARLY1"), 2);

        let host_welcome = &drain_json(&mut host_rx)[0];
        assert_eq!(host_welcome["isHost"], true);
        assert_eq!(host_welcome["p2PeerId"], guest_id);

        let guest_notice = &drain_json(&mut guest_rx)[0];
        assert_eq!(guest_notice["type"], "peer-joined");
        assert_eq!(guest_notice["peer"]["id"], host_id);
        assert_eq!(guest_notice["peer"]["isHost"], true);
        assert_eq!(guest_notice["p2PeerId"], guest_id);
    }

    #[test]
    fn three_guests_and_host_seat_handoff_lifecycle() {
        let hub = RoomHub::new();
        let (host_id, mut host_rx) = hub.add_peer(
            "SEAT99",
            100,
            true,
            Some(PeerUser {
                id: 100,
                username: "host".into(),
            }),
            Some("h1".into()),
            vec![],
        );
        let (g1_id, mut g1_rx) = hub.add_peer(
            "SEAT99",
            100,
            true,
            Some(PeerUser {
                id: 201,
                username: "alice".into(),
            }),
            Some("g1".into()),
            vec![],
        );
        let (g2_id, mut g2_rx) = hub.add_peer(
            "SEAT99",
            100,
            true,
            Some(PeerUser {
                id: 202,
                username: "bob".into(),
            }),
            Some("g2".into()),
            vec![],
        );
        let (g3_id, mut g3_rx) = hub.add_peer("SEAT99", 100, true, None, Some("g3".into()), vec![]);

        // g1 auto-claimed P2; g2 and g3 entered as spectators
        assert_eq!(drain_json(&mut g1_rx)[0]["p2PeerId"], g1_id);
        assert_eq!(drain_json(&mut g2_rx)[0]["p2PeerId"], g1_id);
        assert_eq!(drain_json(&mut g3_rx)[0]["p2PeerId"], g1_id);
        let _ = drain_all(&mut host_rx);
        let _ = drain_all(&mut g1_rx);
        let _ = drain_all(&mut g2_rx);

        // Non-host g2 cannot assign-p2, nor claim-p2 while g1 holds P2
        hub.handle_client_text(
            "SEAT99",
            &g2_id,
            &json!({"type": "assign-p2", "peerId": g2_id}).to_string(),
        );
        hub.handle_client_text("SEAT99", &g2_id, &json!({"type": "claim-p2"}).to_string());
        // Host cannot assign-p2 to self or unknown peer
        hub.handle_client_text(
            "SEAT99",
            &host_id,
            &json!({"type": "assign-p2", "peerId": host_id}).to_string(),
        );
        hub.handle_client_text(
            "SEAT99",
            &host_id,
            &json!({"type": "assign-p2", "peerId": "unknown1"}).to_string(),
        );
        assert!(drain_all(&mut host_rx).is_empty());

        // Host hands P2 seat to g2
        hub.handle_client_text(
            "SEAT99",
            &host_id,
            &json!({"type": "assign-p2", "peerId": g2_id}).to_string(),
        );
        let expected_g2_seat = json!({
            "type": "seat-updated",
            "p2PeerId": g2_id,
            "allowPlay": true,
        });
        assert_eq!(drain_json(&mut host_rx), vec![expected_g2_seat.clone()]);
        assert_eq!(drain_json(&mut g1_rx), vec![expected_g2_seat.clone()]);
        assert_eq!(drain_json(&mut g2_rx), vec![expected_g2_seat.clone()]);
        assert_eq!(drain_json(&mut g3_rx), vec![expected_g2_seat]);

        // g1 (not holding P2) cannot release-p2
        hub.handle_client_text("SEAT99", &g1_id, &json!({"type": "release-p2"}).to_string());
        assert!(drain_all(&mut host_rx).is_empty());

        // g2 voluntarily releases P2 -> p2PeerId becomes null
        hub.handle_client_text("SEAT99", &g2_id, &json!({"type": "release-p2"}).to_string());
        let expected_vacant = json!({
            "type": "seat-updated",
            "p2PeerId": null,
            "allowPlay": true,
        });
        assert_eq!(drain_json(&mut host_rx), vec![expected_vacant]);
        let _ = drain_all(&mut g1_rx);
        let _ = drain_all(&mut g2_rx);
        let _ = drain_all(&mut g3_rx);

        // Host cannot claim-p2
        hub.handle_client_text("SEAT99", &host_id, &json!({"type": "claim-p2"}).to_string());
        assert!(drain_all(&mut host_rx).is_empty());

        // g3 claims the vacant P2 seat
        hub.handle_client_text("SEAT99", &g3_id, &json!({"type": "claim-p2"}).to_string());
        assert_eq!(
            drain_json(&mut host_rx),
            vec![json!({
                "type": "seat-updated",
                "p2PeerId": g3_id,
                "allowPlay": true,
            })]
        );
        let _ = drain_all(&mut g1_rx);
        let _ = drain_all(&mut g2_rx);
        let _ = drain_all(&mut g3_rx);

        // Host unassigns P2 via empty string ""
        hub.handle_client_text(
            "SEAT99",
            &host_id,
            &json!({"type": "assign-p2", "peerId": ""}).to_string(),
        );
        assert_eq!(drain_json(&mut host_rx)[0]["p2PeerId"], Value::Null);
        let _ = drain_all(&mut g1_rx);
        let _ = drain_all(&mut g2_rx);
        let _ = drain_all(&mut g3_rx);

        // g1 claims P2, then set_room_allow_play(false) revokes P2 and disables play
        hub.handle_client_text("SEAT99", &g1_id, &json!({"type": "claim-p2"}).to_string());
        let _ = drain_all(&mut host_rx);
        let _ = drain_all(&mut g1_rx);
        let _ = drain_all(&mut g2_rx);
        let _ = drain_all(&mut g3_rx);

        hub.set_room_allow_play("seat99", false);
        let expected_disabled = json!({
            "type": "seat-updated",
            "p2PeerId": null,
            "allowPlay": false,
        });
        assert_eq!(drain_json(&mut host_rx), vec![expected_disabled.clone()]);
        assert_eq!(drain_json(&mut g1_rx), vec![expected_disabled.clone()]);
        assert_eq!(drain_json(&mut g2_rx), vec![expected_disabled.clone()]);
        assert_eq!(drain_json(&mut g3_rx), vec![expected_disabled]);

        // Redundant set_room_allow_play(false) emits nothing; claim-p2 & assign-p2 are blocked
        hub.set_room_allow_play("SEAT99", false);
        hub.handle_client_text("SEAT99", &g1_id, &json!({"type": "claim-p2"}).to_string());
        hub.handle_client_text(
            "SEAT99",
            &host_id,
            &json!({"type": "assign-p2", "peerId": g1_id}).to_string(),
        );
        assert!(drain_all(&mut host_rx).is_empty());

        // Re-enabling allowPlay broadcasts seat-updated with p2PeerId still null until claimed;
        // once g2 claims and then disconnects, P2 resets to null with NO auto-promotion!
        hub.set_room_allow_play("SEAT99", true);
        assert_eq!(
            drain_json(&mut host_rx),
            vec![json!({"type": "seat-updated", "p2PeerId": null, "allowPlay": true})]
        );
        hub.handle_client_text("SEAT99", &g2_id, &json!({"type": "claim-p2"}).to_string());
        let _ = drain_all(&mut host_rx);
        hub.remove_peer("SEAT99", &g2_id);
        let left_notice = &drain_json(&mut host_rx)[0];
        assert_eq!(left_notice["type"], "peer-left");
        assert_eq!(left_notice["peerId"], g2_id);
        assert_eq!(left_notice["wasHost"], false);
        assert_eq!(left_notice["reconnecting"], false);
        assert_eq!(left_notice["p2PeerId"], Value::Null);
    }

    #[test]
    fn signaling_relay_rewrites_to_into_from_and_preserves_extra_fields_only_for_target() {
        let hub = RoomHub::new();
        let (host_id, mut host_rx) = hub.add_peer(
            "RTC001",
            1,
            true,
            Some(PeerUser {
                id: 1,
                username: "host".into(),
            }),
            Some("h".into()),
            vec![],
        );
        let (p2_id, mut p2_rx) = hub.add_peer("RTC001", 1, true, None, Some("p2".into()), vec![]);
        let (_p3_id, mut p3_rx) = hub.add_peer("RTC001", 1, true, None, Some("p3".into()), vec![]);
        let _ = drain_all(&mut host_rx);
        let _ = drain_all(&mut p2_rx);
        let _ = drain_all(&mut p3_rx);

        // Offer from host -> p2 (including forged "from" to verify server overwrites it)
        hub.handle_client_text(
            "RTC001",
            &host_id,
            &json!({
                "type": "offer",
                "to": p2_id,
                "from": "forged-peer",
                "sdp": { "type": "offer", "sdp": "v=0\r\n..." },
                "negotiationId": "1710000000000-1",
                "extraMeta": { "videoCodec": "VP8", "fps": 60 }
            })
            .to_string(),
        );

        assert!(drain_all(&mut host_rx).is_empty());
        assert!(drain_all(&mut p3_rx).is_empty());
        let p2_msgs = drain_json(&mut p2_rx);
        assert_eq!(p2_msgs.len(), 1);
        assert_eq!(
            p2_msgs[0],
            json!({
                "type": "offer",
                "from": host_id,
                "sdp": { "type": "offer", "sdp": "v=0\r\n..." },
                "negotiationId": "1710000000000-1",
                "extraMeta": { "videoCodec": "VP8", "fps": 60 }
            })
        );
        assert!(p2_msgs[0].get("to").is_none());

        // Answer from p2 -> host
        hub.handle_client_text(
            "RTC001",
            &p2_id,
            &json!({
                "type": "answer",
                "to": host_id,
                "sdp": { "type": "answer", "sdp": "v=0\r\nanswer" },
                "negotiationId": "1710000000000-1"
            })
            .to_string(),
        );
        let host_msgs = drain_json(&mut host_rx);
        assert_eq!(
            host_msgs,
            vec![json!({
                "type": "answer",
                "from": p2_id,
                "sdp": { "type": "answer", "sdp": "v=0\r\nanswer" },
                "negotiationId": "1710000000000-1"
            })]
        );

        // ICE from host -> p2
        hub.handle_client_text(
            "RTC001",
            &host_id,
            &json!({
                "type": "ice",
                "to": p2_id,
                "candidate": { "candidate": "candidate:1 1 UDP 2122252543 ...", "sdpMid": "0", "sdpMLineIndex": 0 },
                "negotiationId": "1710000000000-1"
            })
            .to_string(),
        );
        let p2_ice = drain_json(&mut p2_rx);
        assert_eq!(
            p2_ice,
            vec![json!({
                "type": "ice",
                "from": host_id,
                "candidate": { "candidate": "candidate:1 1 UDP 2122252543 ...", "sdpMid": "0", "sdpMLineIndex": 0 },
                "negotiationId": "1710000000000-1"
            })]
        );
        assert!(drain_all(&mut p3_rx).is_empty());

        // Malformed JSON, non-object, missing type, or unknown target -> ignored silently
        hub.handle_client_text("RTC001", &host_id, "{not valid json");
        hub.handle_client_text("RTC001", &host_id, "[1, 2, 3]");
        hub.handle_client_text("RTC001", &host_id, r#"{"noType": true}"#);
        hub.handle_client_text("RTC001", &host_id, r#"{"type": "ice", "to": "nobody"}"#);
        assert!(drain_all(&mut host_rx).is_empty());
        assert!(drain_all(&mut p2_rx).is_empty());
        assert!(drain_all(&mut p3_rx).is_empty());
    }

    #[test]
    fn chat_ring_buffer_cap_welcome_slice_truncation_backpressure_and_room_cleanup() {
        let hub = RoomHub::new();
        let (host_id, mut host_rx) = hub.add_peer(
            "CHAT01",
            7,
            true,
            Some(PeerUser {
                id: 7,
                username: "arcade_host".into(),
            }),
            Some("h".into()),
            vec![],
        );
        let _ = drain_all(&mut host_rx);

        // Empty or non-string chat messages are ignored
        hub.handle_client_text("CHAT01", &host_id, r#"{"type":"chat","text":""}"#);
        hub.handle_client_text("CHAT01", &host_id, r#"{"type":"chat","text":12345}"#);
        hub.handle_client_text("CHAT01", &host_id, r#"{"type":"chat"}"#);
        assert!(drain_all(&mut host_rx).is_empty());

        // 500-Unicode-char truncation check with multi-byte Chinese characters
        let long_unicode: String = "魂".repeat(620);
        hub.handle_client_text(
            "CHAT01",
            &host_id,
            &json!({"type": "chat", "text": long_unicode}).to_string(),
        );
        let first_chat = &drain_json(&mut host_rx)[0];
        assert_eq!(first_chat["type"], "chat");
        assert_eq!(first_chat["from"], host_id);
        assert_eq!(first_chat["fromName"], "arcade_host");
        assert_eq!(first_chat["text"].as_str().unwrap().chars().count(), 500);
        assert!(first_chat["at"].as_u64().unwrap() > 0);

        // Send 300 more messages WITHOUT draining host_rx (exceeds CHANNEL_CAPACITY = 256!)
        // to verify non-blocking try_send backpressure AND 200-entry ring buffer cap!
        for i in 1..=300 {
            hub.handle_client_text(
                "CHAT01",
                &host_id,
                &json!({"type": "chat", "text": format!("msg-{i}")}).to_string(),
            );
        }
        // Verify host_rx buffered exactly CHANNEL_CAPACITY (256) items without blocking
        assert_eq!(drain_all(&mut host_rx).len(), CHANNEL_CAPACITY);

        // Verify internal ring buffer stores max 200 entries (msg-101 ..= msg-300)
        {
            let room = hub.rooms.get("CHAT01").expect("room exists");
            assert_eq!(room.chat_history.len(), CHAT_HISTORY_CAP);
            assert_eq!(room.chat_history.front().unwrap().text, "msg-101");
            assert_eq!(room.chat_history.back().unwrap().text, "msg-300");
        }

        // New guest joins -> welcome contains ONLY the last 50 chat entries (msg-251 ..= msg-300)
        let (guest_id, mut guest_rx) =
            hub.add_peer("CHAT01", 7, true, None, Some("g".into()), vec![]);
        let _ = drain_all(&mut host_rx);
        let guest_welcome = &drain_json(&mut guest_rx)[0];
        let welcome_chat = guest_welcome["chat"].as_array().unwrap();
        assert_eq!(welcome_chat.len(), WELCOME_CHAT_LIMIT);
        assert_eq!(welcome_chat[0]["text"], "msg-251");
        assert_eq!(welcome_chat[49]["text"], "msg-300");

        // Removing non-existent peer is a no-op
        hub.remove_peer("CHAT01", "does-not-exist");
        assert_eq!(hub.get_online_peer_count("CHAT01"), 2);

        // Remove host, then remove guest -> room entry is deleted from DashMap when last peer leaves!
        hub.remove_peer("CHAT01", &host_id);
        assert_eq!(hub.get_online_peer_count("CHAT01"), 1);
        assert_eq!(hub.active_room_count(), 1);

        hub.remove_peer("CHAT01", &guest_id);
        assert_eq!(hub.get_online_peer_count("CHAT01"), 0);
        assert!(!hub.is_host_online("CHAT01"));
        assert_eq!(hub.active_room_count(), 0);
        assert!(!hub.rooms.contains_key("CHAT01"));

        // Re-joining same room code starts fresh with empty chat history
        let (_fresh_id, mut fresh_rx) =
            hub.add_peer("CHAT01", 7, true, None, Some("fresh".into()), vec![]);
        let fresh_welcome = &drain_json(&mut fresh_rx)[0];
        assert!(fresh_welcome["chat"].as_array().unwrap().is_empty());

        // Verify rejection_error_json helper
        for reason in ["netplay-disabled", "room-not-found", "bad-password"] {
            let err: Value =
                serde_json::from_str(&RoomHub::rejection_error_json(reason)).unwrap();
            assert_eq!(err, json!({ "type": "error", "reason": reason }));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_multithread_room_operations_never_deadlock_and_clean_up() {
        let hub = RoomHub::new();
        let mut handles = Vec::new();

        for t in 0..16_i64 {
            let hub_clone = hub.clone();
            handles.push(tokio::spawn(async move {
                let code = if t % 2 == 0 { "CONC01" } else { "CONC02" };
                let user = if t % 3 == 0 {
                    Some(PeerUser {
                        id: 1,
                        username: "host".into(),
                    })
                } else {
                    Some(PeerUser {
                        id: 100 + t,
                        username: format!("player-{t}"),
                    })
                };
                let (peer_id, mut rx) = hub_clone.add_peer(
                    code,
                    1,
                    true,
                    user,
                    Some(format!("tab-{}", t % 6)),
                    vec![],
                );
                for step in 0..25 {
                    hub_clone.handle_client_text(
                        code,
                        &peer_id,
                        &json!({"type": "chat", "text": format!("hi-{t}-{step}")}).to_string(),
                    );
                    hub_clone.handle_client_text(
                        code,
                        &peer_id,
                        &json!({"type": "claim-p2"}).to_string(),
                    );
                    if step % 7 == 0 {
                        hub_clone.set_room_allow_play(code, step % 14 == 0);
                    }
                    let _ = hub_clone.is_host_online(code);
                    let _ = hub_clone.get_online_peer_count(code);
                    let _ = rx.try_recv();
                }
                hub_clone.remove_peer(code, &peer_id);
            }));
        }

        for h in handles {
            h.await.expect("worker task completed without panic");
        }

        assert_eq!(hub.get_online_peer_count("CONC01"), 0);
        assert_eq!(hub.get_online_peer_count("CONC02"), 0);
        assert_eq!(hub.active_room_count(), 0);
    }

    #[test]
    fn stalled_peer_with_full_channel_still_receives_superseded_close_code_4000() {
        let hub = RoomHub::new();
        let host = PeerUser {
            id: 1,
            username: "admin".into(),
        };
        let (old_id, mut old_rx) = hub.add_peer(
            "STALL1",
            1,
            true,
            Some(host.clone()),
            Some("tab-stalled".into()),
            vec![],
        );

        // Saturate old_rx beyond CHANNEL_CAPACITY (welcome + 300 chat messages) without draining
        for i in 0..300 {
            hub.handle_client_text(
                "STALL1",
                &old_id,
                &json!({"type": "chat", "text": format!("flood-{i}")}).to_string(),
            );
        }

        // Same tab refreshes (clientId = "tab-stalled"): Close(4000, "superseded") must still fit!
        let (new_id, mut new_rx) = hub.add_peer(
            "STALL1",
            1,
            true,
            Some(host),
            Some("tab-stalled".into()),
            vec![],
        );
        assert_ne!(old_id, new_id);
        let drained = drain_all(&mut old_rx);
        assert_eq!(drained.len(), CHANNEL_CAPACITY + 1);
        assert_eq!(
            drained.last(),
            Some(&OutboundWs::Close {
                code: 4000,
                reason: "superseded".to_string(),
            })
        );
        assert_eq!(drain_json(&mut new_rx)[0]["isHost"], true);
    }

    #[test]
    fn spectator_only_room_multi_guest_waiting_room_and_client_id_normalization() {
        let hub = RoomHub::new();

        // 1. allow_play = false room: joining guest does NOT auto-claim P2
        let (_spec_id, mut spec_rx) =
            hub.add_peer("SPEC01", 99, false, None, Some("spec-tab".into()), vec![]);
        let spec_welcome = &drain_json(&mut spec_rx)[0];
        assert_eq!(spec_welcome["allowPlay"], false);
        assert_eq!(spec_welcome["p2PeerId"], Value::Null);

        // 2. Host-away waiting room with 2 guests waiting before host arrives:
        //    g1 auto-claims P2, g2 is spectator, then host arrives and sees [g1, g2, host] in welcome
        hub.ensure_room("WAIT02", 50, true);
        let (g1_id, mut g1_rx) = hub.add_peer(
            "WAIT02",
            50,
            true,
            Some(PeerUser {
                id: 60,
                username: "friend".into(),
            }),
            Some("f-tab-1".into()),
            vec![],
        );
        let (g2_id, mut g2_rx) = hub.add_peer(
            "WAIT02",
            50,
            true,
            Some(PeerUser {
                id: 60,
                username: "friend".into(),
            }),
            Some("f-tab-2".into()),
            vec![],
        );
        let g2_welcome = &drain_json(&mut g2_rx)[0];
        assert_eq!(g2_welcome["p2PeerId"], g1_id);
        assert_eq!(g2_welcome["peers"][0]["username"], "friend");
        assert_eq!(g2_welcome["peers"][1]["username"], "friend (2P)");
        let _ = drain_all(&mut g1_rx);

        let (host_id, mut host_rx) = hub.add_peer(
            "WAIT02",
            50,
            true,
            Some(PeerUser {
                id: 50,
                username: "room_owner".into(),
            }),
            Some("host-tab".into()),
            vec![],
        );
        let host_welcome = &drain_json(&mut host_rx)[0];
        assert_eq!(host_welcome["isHost"], true);
        assert_eq!(host_welcome["p2PeerId"], g1_id);
        let peers = host_welcome["peers"].as_array().unwrap();
        assert_eq!(peers.len(), 3);
        assert_eq!(peers[0]["id"], g1_id);
        assert_eq!(peers[1]["id"], g2_id);
        assert_eq!(peers[2]["id"], host_id);

        // Host unassigns P2 via explicit null
        hub.handle_client_text(
            "WAIT02",
            &host_id,
            &json!({"type": "assign-p2", "peerId": null}).to_string(),
        );
        assert_eq!(drain_json(&mut host_rx)[0]["p2PeerId"], Value::Null);

        // 3. clientId 64-char truncation and whitespace-only normalization
        let prefix64 = "c".repeat(64);
        let (_c1, mut c1_rx) = hub.add_peer(
            "CLID01",
            1,
            true,
            None,
            Some(format!("  {prefix64}-suffix-a  ")),
            vec![],
        );
        let _ = drain_all(&mut c1_rx);
        let (_c2, _c2_rx) = hub.add_peer(
            "CLID01",
            1,
            true,
            None,
            Some(format!("{prefix64}-suffix-b")),
            vec![],
        );
        assert_eq!(
            drain_all(&mut c1_rx),
            vec![OutboundWs::Close {
                code: 4000,
                reason: "superseded".to_string(),
            }]
        );
    }

    #[test]
    fn room_snapshot_tracks_absent_vacant_occupied_and_spectator_states() {
        let hub = RoomHub::new();

        // 1. Absent room falls back to default_allow_play and normalizes room code
        assert_eq!(
            hub.room_snapshot("ab12cd", true),
            RoomLiveSnapshot {
                host_online: false,
                online_count: 0,
                p2_occupied: false,
                has_vacant_p2: true,
            }
        );
        assert_eq!(
            hub.room_snapshot("ab12cd", false),
            RoomLiveSnapshot {
                host_online: false,
                online_count: 0,
                p2_occupied: false,
                has_vacant_p2: false,
            }
        );

        // Verify camelCase serialization of RoomLiveSnapshot
        let serialized = serde_json::to_value(hub.room_snapshot("ab12cd", true)).unwrap();
        assert_eq!(
            serialized,
            json!({
                "hostOnline": false,
                "onlineCount": 0,
                "p2Occupied": false,
                "hasVacantP2": true,
            })
        );

        // 2. Host-only online co-op room -> vacant 2P seat
        let (host_id, mut host_rx) = hub.add_peer(
            "coop01",
            10,
            true,
            Some(PeerUser {
                id: 10,
                username: "host_1p".into(),
            }),
            Some("host-tab".into()),
            vec![],
        );
        let _ = drain_all(&mut host_rx);
        assert_eq!(
            hub.room_snapshot("coop01", false),
            RoomLiveSnapshot {
                host_online: true,
                online_count: 1,
                p2_occupied: false,
                has_vacant_p2: true,
            }
        );

        // 3. Second player joins -> auto-claims 2P seat (p2_occupied = true, has_vacant_p2 = false)
        let (p2_id, mut p2_rx) = hub.add_peer(
            "COOP01",
            10,
            true,
            Some(PeerUser {
                id: 20,
                username: "friend_2p".into(),
            }),
            Some("p2-tab".into()),
            vec![],
        );
        let _ = drain_all(&mut host_rx);
        let _ = drain_all(&mut p2_rx);
        assert_eq!(
            hub.room_snapshot("coop01", true),
            RoomLiveSnapshot {
                host_online: true,
                online_count: 2,
                p2_occupied: true,
                has_vacant_p2: false,
            }
        );

        // Releasing 2P seat restores has_vacant_p2 = true while keeping online_count = 2
        hub.handle_client_text("COOP01", &p2_id, &json!({"type": "release-p2"}).to_string());
        assert_eq!(
            hub.room_snapshot("COOP01", true),
            RoomLiveSnapshot {
                host_online: true,
                online_count: 2,
                p2_occupied: false,
                has_vacant_p2: true,
            }
        );

        // Re-claiming 2P and switching room to allow_play = false clears p2_occupied and has_vacant_p2
        hub.handle_client_text("COOP01", &p2_id, &json!({"type": "claim-p2"}).to_string());
        assert!(hub.room_snapshot("COOP01", true).p2_occupied);

        hub.set_room_allow_play("COOP01", false);
        assert_eq!(
            hub.room_snapshot("COOP01", true),
            RoomLiveSnapshot {
                host_online: true,
                online_count: 2,
                p2_occupied: false,
                has_vacant_p2: false,
            }
        );

        // Clean up COOP01 completely -> falls back to absent room snapshot again
        hub.remove_peer("COOP01", &host_id);
        hub.remove_peer("COOP01", &p2_id);
        assert_eq!(
            hub.room_snapshot("COOP01", true),
            RoomLiveSnapshot {
                host_online: false,
                online_count: 0,
                p2_occupied: false,
                has_vacant_p2: true,
            }
        );

        // 4. Dedicated spectator-only room (allow_play = false from creation)
        let (_watch_host, _watch_rx) = hub.add_peer(
            "WATCH1",
            30,
            false,
            Some(PeerUser {
                id: 30,
                username: "watch_host".into(),
            }),
            Some("watch-h".into()),
            vec![],
        );
        let (_watcher, _watcher_rx) =
            hub.add_peer("WATCH1", 30, false, None, Some("watch-g".into()), vec![]);
        assert_eq!(
            hub.room_snapshot("watch1", true),
            RoomLiveSnapshot {
                host_online: true,
                online_count: 2,
                p2_occupied: false,
                has_vacant_p2: false,
            }
        );
    }
}

