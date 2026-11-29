use std::sync::Mutex;
use std::time::{Duration, Instant};

use subtle::{ConditionallySelectable, ConstantTimeEq};

use crate::generate_device_token;

pub(crate) const TTL: Duration = Duration::from_secs(30);
const CAPACITY: usize = 256;

#[derive(Default)]
pub(crate) struct Tickets(Mutex<Vec<(String, Instant)>>);

impl Tickets {
    pub(crate) fn mint(&self, now: Instant) -> Option<String> {
        let mut tickets = self.0.lock().unwrap();
        tickets.retain(|(_, expires)| *expires > now);
        if tickets.len() >= CAPACITY {
            return None;
        }
        let ticket = generate_device_token();
        tickets.push((ticket.clone(), now + TTL));
        Some(ticket)
    }

    pub(crate) fn consume(&self, ticket: &str, now: Instant) -> bool {
        if ticket.len() != 64 {
            return false;
        }
        let mut tickets = self.0.lock().unwrap();
        tickets.retain(|(_, expires)| *expires > now);
        // Scan all active tickets and use constant-time comparison for each value.
        let index = tickets
            .iter()
            .enumerate()
            .fold(u32::MAX, |matched, (i, (value, _))| {
                u32::conditional_select(
                    &matched,
                    &(i as u32),
                    value.as_bytes().ct_eq(ticket.as_bytes()),
                )
            });
        if index == u32::MAX {
            return false;
        }
        tickets.swap_remove(index as usize);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tickets_expire_and_can_only_be_consumed_once() {
        let tickets = Tickets::default();
        let now = Instant::now();
        let first = tickets.mint(now).unwrap();
        let second = tickets.mint(now).unwrap();
        assert!(tickets.consume(&first, now));
        assert!(!tickets.consume(&first, now));
        assert!(!tickets.consume(&second, now + TTL));
    }
}
