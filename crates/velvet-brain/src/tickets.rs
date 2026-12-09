use std::sync::Mutex;
use std::time::{Duration, Instant};

use subtle::{ConditionallySelectable, ConstantTimeEq};

use crate::{EnrolledRole, generate_device_token};

pub(crate) const TTL: Duration = Duration::from_secs(30);
const CAPACITY: usize = 256;
const PER_ISSUER_CAPACITY: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConsumedTicket {
    pub(crate) role: EnrolledRole,
    pub(crate) token_hash: String,
}

struct TicketEntry {
    value: String,
    role: EnrolledRole,
    token_hash: String,
    /// Exact normalized `Origin` seen at mint (`None` means mint had no `Origin` header,
    /// and redemption must also have no `Origin` header).
    origin: Option<String>,
    expires: Instant,
}

#[derive(Default)]
pub(crate) struct Tickets(Mutex<Vec<TicketEntry>>);

fn normalize_origin(origin: Option<&str>) -> Option<String> {
    origin.map(|o| o.trim().to_ascii_lowercase())
}

impl Tickets {
    pub(crate) fn mint(
        &self,
        role: EnrolledRole,
        token_hash: String,
        origin: Option<String>,
        now: Instant,
    ) -> Option<String> {
        let mut tickets = self.0.lock().unwrap_or_else(|e| e.into_inner());
        tickets.retain(|entry| entry.expires > now);
        if tickets.len() >= CAPACITY {
            return None;
        }
        let issuer_count = tickets
            .iter()
            .filter(|entry| entry.token_hash == token_hash)
            .count();
        if issuer_count >= PER_ISSUER_CAPACITY {
            return None;
        }
        let ticket = generate_device_token();
        tickets.push(TicketEntry {
            value: ticket.clone(),
            role,
            token_hash,
            origin: normalize_origin(origin.as_deref()),
            expires: now + TTL,
        });
        Some(ticket)
    }

    pub(crate) fn consume(
        &self,
        ticket: &str,
        request_origin: Option<&str>,
        now: Instant,
    ) -> Option<ConsumedTicket> {
        if ticket.len() != 64 {
            return None;
        }
        let mut tickets = self.0.lock().unwrap_or_else(|e| e.into_inner());
        tickets.retain(|entry| entry.expires > now);
        // Scan all active tickets and use constant-time comparison for each value.
        let index = tickets
            .iter()
            .enumerate()
            .fold(u32::MAX, |matched, (i, entry)| {
                u32::conditional_select(
                    &matched,
                    &(i as u32),
                    entry.value.as_bytes().ct_eq(ticket.as_bytes()),
                )
            });
        if index == u32::MAX {
            return None;
        }
        let entry = &tickets[index as usize];
        // Bind BOTH origin presence and value so a ticket minted without an Origin
        // cannot be redeemed from a browser origin (or vice versa).
        if entry.origin != normalize_origin(request_origin) {
            return None;
        }
        let consumed = tickets.swap_remove(index as usize);
        Some(ConsumedTicket {
            role: consumed.role,
            token_hash: consumed.token_hash,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tickets_expire_preserve_role_and_bind_exact_origin_and_issuer() {
        let tickets = Tickets::default();
        let now = Instant::now();
        let first = tickets
            .mint(EnrolledRole::Remote, "hash-remote".into(), None, now)
            .unwrap();
        let second = tickets
            .mint(
                EnrolledRole::Tv("lg-ur8000".into()),
                "hash-tv".into(),
                Some("file://tv.getvelvet-webos".into()),
                now,
            )
            .unwrap();

        // Ticket minted with None rejects browser origin, succeeds with None.
        assert_eq!(
            tickets.consume(&first, Some("http://localhost:7420"), now),
            None
        );
        assert_eq!(
            tickets.consume(&first, None, now),
            Some(ConsumedTicket {
                role: EnrolledRole::Remote,
                token_hash: "hash-remote".into(),
            })
        );
        // Single-use.
        assert_eq!(tickets.consume(&first, None, now), None);

        // Wrong or missing origin fails without consuming.
        assert_eq!(
            tickets.consume(&second, Some("https://evil.example"), now),
            None
        );
        assert_eq!(tickets.consume(&second, None, now), None);
        assert_eq!(
            tickets.consume(&second, Some("file://tv.getvelvet-webos"), now),
            Some(ConsumedTicket {
                role: EnrolledRole::Tv("lg-ur8000".into()),
                token_hash: "hash-tv".into(),
            })
        );
        assert_eq!(
            tickets.consume(&second, Some("file://tv.getvelvet-webos"), now),
            None
        );

        // Exact expiry boundary.
        let expiring = tickets
            .mint(EnrolledRole::Remote, "hash-remote".into(), None, now)
            .unwrap();
        assert_eq!(tickets.consume(&expiring, None, now + TTL), None);

        // Per-issuer cap prevents one noisy client from starving others.
        for _ in 0..PER_ISSUER_CAPACITY {
            assert!(
                tickets
                    .mint(EnrolledRole::Remote, "hash-noisy".into(), None, now)
                    .is_some()
            );
        }
        assert!(
            tickets
                .mint(EnrolledRole::Remote, "hash-noisy".into(), None, now)
                .is_none()
        );
        assert!(
            tickets
                .mint(EnrolledRole::Remote, "hash-other".into(), None, now)
                .is_some()
        );
    }
}
