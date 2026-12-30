//! In-memory single-process netplay room hub and HMAC room ticket service.
//!
//! **Multi-instance deployment boundary:** all room state (connected peers, P2 seats,
//! quick-match seat reservations, chat history, ticket signing keys, per-IP connection
//! counts, and TURN/room-creation limiters) lives strictly inside a single server process.
//! Running multiple `pixel-arcade` instances behind a load balancer requires routing every
//! HTTP and WebSocket request for a room to the exact same instance (or replacing this crate
//! with a shared coordinator). It does not synchronize room state across processes.

pub mod hub;
pub mod rate_limit;
pub mod ticket;

pub use hub::{
    AddPeerError, AddPeerOptions, CHANNEL_CAPACITY, ChatEntry, CloseNotice,
    HOST_OFFLINE_CLOSE_TIMEOUT, HandleMessageOutcome, IpConnGuard, MAX_CONNECTIONS_PER_IP,
    MAX_PEERS_PER_ROOM, MAX_WS_HARD_MESSAGE_BYTES, MAX_WS_MESSAGE_BYTES, OutboundWs,
    P2_RESERVATION_TTL, PeerChannel, PeerSummary, PeerUser, RemovePeerOutcome, RoomHub,
    RoomLiveSnapshot, WS_PING_INTERVAL, WS_PONG_TIMEOUT, WS_SEND_TIMEOUT, close_code,
};
pub use rate_limit::{KeyedLimiter, TokenBucket};
pub use ticket::{
    ROOM_TICKET_TTL_SECS, RoomTicketClaims, RoomTicketService, TicketError, generate_guest_id,
    generate_reserve_token,
};

pub fn rejection_error_json(reason: &str) -> String {
    RoomHub::rejection_error_json(reason)
}

pub fn netplay_ready() -> bool {
    true
}
