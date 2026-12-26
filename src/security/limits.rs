//! Fixed-window rate limits, in memory: one process serves the API, so no request writes to the
//! database to be counted. The counters start again with the process.
//!
//! Projects (authenticated requests) are bounded by their own number. Client addresses are not, so
//! their table is capped; when it is full, clients that are new share one counter per bucket.
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr},
    sync::{Mutex, MutexGuard},
};

const MINUTE: i64 = 60;
const DAY: i64 = 86_400;

/// A class of requests with a counter of its own. A fixed set: request text never makes one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Bucket {
    CreateProject,
    CreatePairing,
    Recovery,
    Challenge,
    CreateProjectDaily,
    CreatePairingDaily,
    Reads,
    Mutations,
    Allocations,
    AddressReads,
    /// New addresses over all projects.
    NewAddresses,
}
impl Bucket {
    fn seconds(self) -> i64 {
        match self {
            Self::CreateProjectDaily | Self::CreatePairingDaily => DAY,
            _ => MINUTE,
        }
    }
}

/// One client: an IPv4 address, or an IPv6 /64 (one subscriber usually holds all of it).
pub fn client_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & !u128::from(u64::MAX))),
        v4 => v4,
    }
}

#[derive(Clone, Copy)]
struct Window {
    expires_at: i64,
    count: i64,
}
impl Window {
    /// Counts one request; whether it is within `max`.
    fn count(&mut self, now: i64, seconds: i64, max: i64) -> bool {
        if now >= self.expires_at {
            *self = Self::new(now, seconds);
        }
        self.count = self.count.saturating_add(1);
        self.count <= max
    }
    fn new(now: i64, seconds: i64) -> Self {
        Self {
            expires_at: (now / seconds + 1) * seconds,
            count: 0,
        }
    }
}

#[derive(Default)]
struct Projects {
    windows: HashMap<(i64, Bucket), Window>,
    /// Size at which expired windows are next removed (amortised).
    sweep_at: usize,
}
#[derive(Default)]
struct Clients {
    windows: HashMap<(IpAddr, Bucket), Window>,
    overflow: HashMap<Bucket, Window>,
    /// A full table is swept at most once a second.
    swept_at: i64,
}

#[derive(Default)]
pub struct Limiter {
    projects: Mutex<Projects>,
    clients: Mutex<Clients>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Limiter {
    /// Counts one request of a project; whether it is within `max` per window.
    pub fn project(&self, now: i64, project: i64, bucket: Bucket, max: i64) -> bool {
        let mut projects = lock(&self.projects);
        if projects.windows.len() >= projects.sweep_at.max(1024) {
            projects.windows.retain(|_, w| w.expires_at > now);
            projects.sweep_at = projects.windows.len() * 2;
        }
        projects
            .windows
            .entry((project, bucket))
            .or_insert_with(|| Window::new(now, bucket.seconds()))
            .count(now, bucket.seconds(), max)
    }

    /// Counts one request of a client address, keeping at most `capacity` counters.
    pub fn client(&self, now: i64, ip: IpAddr, bucket: Bucket, max: i64, capacity: usize) -> bool {
        let key = (client_key(ip), bucket);
        let mut clients = lock(&self.clients);
        let full = |c: &Clients| c.windows.len() >= capacity && !c.windows.contains_key(&key);
        if full(&clients) && clients.swept_at != now {
            clients.windows.retain(|_, w| w.expires_at > now);
            clients.swept_at = now;
        }
        let seconds = bucket.seconds();
        let window = if full(&clients) {
            clients
                .overflow
                .entry(bucket)
                .or_insert_with(|| Window::new(now, seconds))
        } else {
            clients
                .windows
                .entry(key)
                .or_insert_with(|| Window::new(now, seconds))
        };
        window.count(now, seconds, max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }
    #[test]
    fn windows_reset_and_ipv6_counts_per_64() {
        let l = Limiter::default();
        let hit = |now, a| l.client(now, ip(a), Bucket::Reads, 2, 10);
        assert!(hit(0, "2001:db8:1:2::1"));
        assert!(hit(1, "2001:db8:1:2:ffff:ffff:ffff:ffff"));
        assert!(!hit(2, "2001:db8:1:2::3"));
        assert!(hit(2, "2001:db8:1:3::1"), "another /64");
        assert!(hit(60, "2001:db8:1:2::1"), "a new window");
        assert_eq!(client_key(ip("::ffff:192.0.2.7")), ip("192.0.2.7"));
        assert_ne!(client_key(ip("192.0.2.7")), client_key(ip("192.0.2.8")));
    }
    #[test]
    fn a_full_table_shares_one_counter_and_never_touches_projects() {
        let l = Limiter::default();
        let hit = |now, a, bucket| l.client(now, ip(a), bucket, 2, 2);
        assert!(hit(0, "10.0.0.1", Bucket::Reads));
        assert!(hit(0, "10.0.0.2", Bucket::Reads));
        // The table is full: newcomers share a counter per bucket.
        assert!(hit(0, "10.0.0.3", Bucket::Reads));
        assert!(hit(0, "10.0.0.4", Bucket::Reads));
        assert!(!hit(0, "10.0.0.5", Bucket::Reads));
        assert!(hit(0, "10.0.0.5", Bucket::Mutations));
        // Known clients keep their own counters, and projects are not affected.
        assert!(hit(0, "10.0.0.1", Bucket::Reads));
        assert!(!hit(0, "10.0.0.1", Bucket::Reads));
        assert!(l.project(0, 7, Bucket::Reads, 1));
        // Expired windows make room again.
        assert!(hit(61, "10.0.0.6", Bucket::Reads));
        assert_eq!(lock(&l.clients).windows.len(), 1);
    }
}
