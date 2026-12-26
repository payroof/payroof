//! `[limits]`, `[addresses]` and `[retention]`: bounded numbers with safe defaults.
use serde::Deserialize;

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub project_per_minute: i64,
    pub pairing_per_minute: i64,
    pub recovery_per_minute: i64,
    pub challenge_per_minute: i64,
    pub public_per_day: i64,
    pub reads_per_minute: i64,
    pub mutations_per_minute: i64,
    /// `PUT` requests of one project.
    pub allocations_per_minute: i64,
    /// New addresses, over all projects.
    pub server_allocations_per_minute: i64,
    /// Address feed requests of one project.
    pub address_reads_per_minute: i64,
    pub general_body: usize,
    pub pairing_body: usize,
    pub project_body: usize,
    pub concurrency: usize,
    pub project_concurrency: usize,
    pub pairing_concurrency: usize,
    pub allocation_concurrency: usize,
    pub pairing_capacity: i64,
    /// Largest `limit` of the address feed.
    pub address_page: u32,
    /// Client addresses counted at once.
    pub rate_limit_entries: i64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            project_per_minute: 3,
            pairing_per_minute: 5,
            recovery_per_minute: 5,
            challenge_per_minute: 10,
            public_per_day: 30,
            reads_per_minute: 300,
            mutations_per_minute: 30,
            allocations_per_minute: 120,
            server_allocations_per_minute: 6000,
            address_reads_per_minute: 120,
            general_body: 16384,
            pairing_body: 2048,
            project_body: 32768,
            concurrency: 64,
            project_concurrency: 8,
            pairing_concurrency: 8,
            allocation_concurrency: 32,
            pairing_capacity: 10000,
            address_page: 1000,
            rate_limit_entries: 100000,
        }
    }
}
impl Limits {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            [
                self.project_per_minute,
                self.pairing_per_minute,
                self.recovery_per_minute,
                self.challenge_per_minute,
                self.public_per_day,
                self.reads_per_minute,
                self.mutations_per_minute,
                self.allocations_per_minute,
                self.server_allocations_per_minute,
                self.address_reads_per_minute,
                self.pairing_capacity,
                self.rate_limit_entries
            ]
            .iter()
            .all(|v| *v > 0 && *v <= 1_000_000),
            "invalid rate or capacity limit"
        );
        anyhow::ensure!(
            [self.general_body, self.pairing_body, self.project_body]
                .iter()
                .all(|v| *v > 0 && *v <= 1_048_576)
                && (1..=1024).contains(&self.concurrency)
                && [
                    self.project_concurrency,
                    self.pairing_concurrency,
                    self.allocation_concurrency
                ]
                .iter()
                .all(|v| (1..=1024).contains(v))
                && (1..=1000).contains(&self.address_page),
            "invalid body/concurrency/page limit"
        );
        Ok(())
    }
}

/// How long addresses are watched and how many there may be.
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Addresses {
    /// How long after the last `PUT` an unpaid address is watched.
    pub unpaid_watch_days: i64,
    /// Unpaid addresses a project may have, before its permanent ones add to it.
    pub project_unpaid: i64,
    /// Unpaid addresses added to the quota per permanent one.
    pub per_permanent: i64,
    /// Unpaid addresses (expired ones awaiting deletion included) the server holds.
    pub server_unpaid: i64,
    /// Share of `server_unpaid` kept from projects that have not proven themselves.
    pub reserved_percent: i64,
    /// Permanent addresses from which a project may use the reserve.
    pub reserved_after_permanent: i64,
    /// Free disk space below which nothing new is created.
    pub min_free_bytes: u64,
}
impl Default for Addresses {
    fn default() -> Self {
        Self {
            unpaid_watch_days: 7,
            project_unpaid: 10_000,
            per_permanent: 10,
            server_unpaid: 5_000_000,
            reserved_percent: 20,
            reserved_after_permanent: 100,
            min_free_bytes: 1 << 30,
        }
    }
}
impl Addresses {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            (1..=3650).contains(&self.unpaid_watch_days)
                && (1..=1_000_000_000).contains(&self.project_unpaid)
                && (0..=1_000_000).contains(&self.per_permanent)
                && (1..=1_000_000_000).contains(&self.server_unpaid)
                && (0..=99).contains(&self.reserved_percent)
                && self.reserved_after_permanent >= 0,
            "invalid address limit"
        );
        Ok(())
    }
    pub fn watch_seconds(&self) -> i64 {
        self.unpaid_watch_days * 86_400
    }
}

/// How long finished history is kept.
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Retention {
    /// Days after an event is created until its deliveries stop being retried.
    pub delivery_days: i64,
    /// Days a revoked access credential is kept before it is deleted.
    pub revoked_access_days: i64,
}
impl Default for Retention {
    fn default() -> Self {
        Self {
            delivery_days: 14,
            revoked_access_days: 30,
        }
    }
}
impl Retention {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            [self.delivery_days, self.revoked_access_days]
                .iter()
                .all(|days| (1..=3650).contains(days)),
            "invalid retention period"
        );
        Ok(())
    }
    pub fn delivery_seconds(&self) -> i64 {
        self.delivery_days * 86_400
    }
    pub fn revoked_access_seconds(&self) -> i64 {
        self.revoked_access_days * 86_400
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn limits_are_typed_and_bounded() {
        assert!(Limits::default().validate().is_ok());
        assert!(Addresses::default().validate().is_ok());
        for bad in [
            Limits {
                concurrency: 0,
                ..Limits::default()
            },
            Limits {
                address_page: 1001,
                ..Limits::default()
            },
            Limits {
                project_per_minute: -1,
                ..Limits::default()
            },
            Limits {
                server_allocations_per_minute: 0,
                ..Limits::default()
            },
        ] {
            assert!(bad.validate().is_err());
        }
        assert!(toml::from_str::<Limits>("unknown=1").is_err());
        assert!(toml::from_str::<Limits>("pairing_body='huge'").is_err());
    }
    #[test]
    fn retention_is_typed_and_bounded() {
        assert!(Retention::default().validate().is_ok());
        for bad in [
            "delivery_days=0",
            "revoked_access_days=3651",
            "delivery_days=-1",
        ] {
            let retention: Retention = toml::from_str(bad).unwrap();
            assert!(retention.validate().is_err(), "{bad}");
        }
        assert!(toml::from_str::<Retention>("unknown=1").is_err());
    }
}
