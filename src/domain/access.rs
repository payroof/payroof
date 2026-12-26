//! The access permissions.
use serde::{Deserialize, Serialize};
/// What a credential may do; the set is fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Permission {
    References,
    Addresses,
    Webhooks,
    Access,
}
pub const ALL: [Permission; 4] = [
    Permission::References,
    Permission::Addresses,
    Permission::Webhooks,
    Permission::Access,
];
/// A permission set must be non-empty and free of duplicates.
pub fn validate(p: &[Permission]) -> anyhow::Result<()> {
    anyhow::ensure!(!p.is_empty() && p.len() <= ALL.len(), "invalid permissions");
    for (i, a) in p.iter().enumerate() {
        anyhow::ensure!(!p[..i].contains(a), "duplicate permission");
    }
    Ok(())
}
