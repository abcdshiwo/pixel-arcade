pub mod hub;

pub use hub::{
    CHANNEL_CAPACITY, ChatEntry, OutboundWs, PeerSummary, PeerUser, RoomHub, RoomLiveSnapshot,
};

pub fn rejection_error_json(reason: &str) -> String {
    RoomHub::rejection_error_json(reason)
}

pub fn netplay_ready() -> bool {
    true
}
