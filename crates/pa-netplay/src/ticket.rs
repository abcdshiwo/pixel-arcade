use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Default room ticket lifetime: 12 hours.
pub const ROOM_TICKET_TTL_SECS: i64 = 12 * 3600;
const TICKET_DOMAIN_PREFIX: &[u8] = b"pa-room-ticket-v1.";
const MAX_TICKET_LEN: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomTicketClaims {
    pub room_code: String,
    pub password_version: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest_id: Option<String>,
    pub iat: i64,
    pub exp: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_token: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketError {
    Malformed,
    InvalidSignature,
    WrongRoom,
    Expired,
}

/// Process-local HMAC-SHA256 signer for room WebSocket entry tickets.
///
/// **Single-instance boundary:** the signing key is generated randomly in memory per
/// `RoomHub` instance. Every HTTP `POST /api/rooms/{code}/join`, `POST /api/rooms/quick-match`,
/// and WebSocket `/api/rooms/{code}/ws` request for a room MUST land on the same server instance.
#[derive(Clone)]
pub struct RoomTicketService {
    secret: [u8; 32],
}

impl std::fmt::Debug for RoomTicketService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomTicketService")
            .field("secret", &"<redacted>")
            .finish()
    }
}

impl Default for RoomTicketService {
    fn default() -> Self {
        Self::new()
    }
}

impl RoomTicketService {
    pub fn new() -> Self {
        let mut secret = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut secret);
        Self { secret }
    }

    pub fn from_secret(secret: [u8; 32]) -> Self {
        Self { secret }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn issue(
        &self,
        room_code: &str,
        password_version: i32,
        user_id: Option<i64>,
        guest_id: Option<String>,
        reserve_token: Option<String>,
        now_unix: i64,
    ) -> String {
        let claims = RoomTicketClaims {
            room_code: room_code.to_ascii_uppercase(),
            password_version,
            user_id,
            guest_id,
            iat: now_unix,
            exp: now_unix.saturating_add(ROOM_TICKET_TTL_SECS),
            reserve_token,
        };
        let payload_json = serde_json::to_vec(&claims).expect("RoomTicketClaims always serializes");
        let payload_b64 = URL_SAFE_NO_PAD.encode(payload_json);
        let sig = self.sign_payload(&payload_b64);
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig);
        format!("{payload_b64}.{sig_b64}")
    }

    pub fn verify(
        &self,
        token: &str,
        expected_room_code: &str,
        now_unix: i64,
    ) -> Result<RoomTicketClaims, TicketError> {
        let token = token.trim();
        if token.is_empty() || token.len() > MAX_TICKET_LEN {
            return Err(TicketError::Malformed);
        }
        let Some((payload_b64, sig_b64)) = token.split_once('.') else {
            return Err(TicketError::Malformed);
        };
        if payload_b64.is_empty() || sig_b64.is_empty() || sig_b64.contains('.') {
            return Err(TicketError::Malformed);
        }
        let sig_bytes = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .map_err(|_| TicketError::Malformed)?;

        let mut mac =
            HmacSha256::new_from_slice(&self.secret).expect("HMAC-SHA256 accepts any key");
        mac.update(TICKET_DOMAIN_PREFIX);
        mac.update(payload_b64.as_bytes());
        mac.verify_slice(&sig_bytes)
            .map_err(|_| TicketError::InvalidSignature)?;

        let payload_bytes = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| TicketError::Malformed)?;
        let claims: RoomTicketClaims =
            serde_json::from_slice(&payload_bytes).map_err(|_| TicketError::Malformed)?;

        if claims.room_code != expected_room_code.to_ascii_uppercase() {
            return Err(TicketError::WrongRoom);
        }
        if now_unix >= claims.exp {
            return Err(TicketError::Expired);
        }
        if claims.user_id.is_none()
            && claims
                .guest_id
                .as_deref()
                .is_none_or(|g| g.trim().is_empty())
        {
            return Err(TicketError::Malformed);
        }

        Ok(claims)
    }

    fn sign_payload(&self, payload_b64: &str) -> [u8; 32] {
        let mut mac =
            HmacSha256::new_from_slice(&self.secret).expect("HMAC-SHA256 accepts any key");
        mac.update(TICKET_DOMAIN_PREFIX);
        mac.update(payload_b64.as_bytes());
        mac.finalize().into_bytes().into()
    }
}

pub fn generate_guest_id() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn generate_reserve_token() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_verify_roundtrip_and_rejections() {
        let svc = RoomTicketService::new();
        let now = 1_700_000_000;

        let user_ticket = svc.issue("ab12cd", 3, Some(42), None, Some("res-1".into()), now);
        let claims = svc.verify(&user_ticket, "AB12CD", now + 60).unwrap();
        assert_eq!(claims.room_code, "AB12CD");
        assert_eq!(claims.password_version, 3);
        assert_eq!(claims.user_id, Some(42));
        assert_eq!(claims.guest_id, None);
        assert_eq!(claims.reserve_token.as_deref(), Some("res-1"));
        assert_eq!(claims.exp - claims.iat, ROOM_TICKET_TTL_SECS);

        // Wrong room rejected
        assert_eq!(
            svc.verify(&user_ticket, "OTHER1", now + 60),
            Err(TicketError::WrongRoom)
        );

        // Expired at exact exp timestamp
        assert_eq!(
            svc.verify(&user_ticket, "AB12CD", now + ROOM_TICKET_TTL_SECS),
            Err(TicketError::Expired)
        );

        // Wrong secret rejected
        let other = RoomTicketService::new();
        assert_eq!(
            other.verify(&user_ticket, "AB12CD", now + 1),
            Err(TicketError::InvalidSignature)
        );

        // Tampered payload rejected
        let (p, s) = user_ticket.split_once('.').unwrap();
        let forged_payload = URL_SAFE_NO_PAD.encode(
            serde_json::json!({
                "roomCode": "AB12CD",
                "passwordVersion": 3,
                "userId": 1,
                "iat": now,
                "exp": now + 99999,
            })
            .to_string(),
        );
        assert_eq!(
            svc.verify(&format!("{forged_payload}.{s}"), "AB12CD", now + 1),
            Err(TicketError::InvalidSignature)
        );
        assert_eq!(
            svc.verify(&format!("{p}.invalid!"), "AB12CD", now + 1),
            Err(TicketError::Malformed)
        );

        // Guest ticket requires non-empty guest_id
        let bad_guest = svc.issue("AB12CD", 0, None, None, None, now);
        assert_eq!(
            svc.verify(&bad_guest, "AB12CD", now + 1),
            Err(TicketError::Malformed)
        );
        let good_guest = svc.issue("AB12CD", 0, None, Some(generate_guest_id()), None, now);
        assert!(svc.verify(&good_guest, "AB12CD", now + 1).is_ok());
    }
}
