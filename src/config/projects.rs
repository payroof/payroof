//! Who may register, the fee of `create2` deposits and per-project settings.
use super::Config;
use crate::crypto::hex;
use serde::Deserialize;

/// Highest fee a deposit contract accepts (`MAX_FEE_BPS`), in basis points.
pub const MAX_FEE_BPS: u16 = 500;

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Registration {
    #[default]
    Open,
    /// Creation needs a one-time code whose hash is configured.
    Invite,
    Closed,
}

/// `[create2]`: what new deposit terms charge.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Create2 {
    pub fee_recipient: Option<String>,
    pub default_fee_bps: u16,
}
impl Create2 {
    pub fn recipient(&self) -> Option<[u8; 20]> {
        self.fee_recipient.as_deref().and_then(hex::address)
    }
}

/// `[projects."prj_..."]`.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Project {
    /// May use the server's reserved share from the start.
    pub trusted: bool,
    /// Replaces the computed quota of unpaid addresses.
    pub unpaid_quota: Option<i64>,
    /// Replaces the default fee (`create2` projects only).
    pub fee_bps: Option<u16>,
}

pub(super) fn validate(c: &Config) -> anyhow::Result<()> {
    anyhow::ensure!(
        c.invite_hashes
            .iter()
            .all(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))),
        "invite_hashes must be lowercase SHA-256 hex"
    );
    anyhow::ensure!(
        c.create2.fee_recipient.is_none() || c.create2.recipient().is_some_and(|r| r != [0; 20]),
        "invalid create2 fee_recipient"
    );
    let fee = |bps: u16, what: &str| {
        anyhow::ensure!(bps <= MAX_FEE_BPS, "{what}: fee above {MAX_FEE_BPS} bps");
        anyhow::ensure!(
            bps == 0 || c.create2.fee_recipient.is_some(),
            "{what}: a fee needs create2.fee_recipient"
        );
        Ok(())
    };
    fee(c.create2.default_fee_bps, "create2")?;
    for (id, project) in &c.projects {
        anyhow::ensure!(id.starts_with("prj_"), "[projects.{id}]: not a project id");
        anyhow::ensure!(
            project
                .unpaid_quota
                .is_none_or(|q| (1..=1_000_000_000).contains(&q)),
            "[projects.{id}]: invalid unpaid_quota"
        );
        if let Some(bps) = project.fee_bps {
            fee(bps, &format!("[projects.{id}]"))?;
        }
    }
    Ok(())
}
