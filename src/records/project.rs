//! The public keys and terms of a project: everything its addresses follow from.
use super::Term;
use crate::crypto::{bip32::Xpub, create2};
use sqlx::{Row, SqliteConnection};
use std::collections::BTreeSet;

pub enum Keys {
    Bip32(Xpub),
    Create2 {
        namespace: [u8; 32],
        merchant: [u8; 20],
    },
}

impl Keys {
    /// The `type` of the address source, in the API and in the database.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Bip32(_) => "bip32",
            Self::Create2 { .. } => "create2",
        }
    }
}

pub struct Project {
    pub id: i64,
    pub public_id: String,
    pub name: String,
    pub keys: Keys,
    /// `create2` only: every range, by chain and then `from_index`.
    pub terms: Vec<Term>,
}

impl Project {
    /// Loads and validates a project; corrupt stored data is an error.
    pub async fn load(db: &mut SqliteConnection, id: i64) -> anyhow::Result<Self> {
        let row = sqlx::query(
            "SELECT p.public_id,p.name,b.xpub,c.namespace,c.merchant FROM projects p
             LEFT JOIN bip32_projects b ON b.project_id=p.id
             LEFT JOIN create2_projects c ON c.project_id=p.id WHERE p.id=?",
        )
        .bind(id)
        .fetch_one(&mut *db)
        .await?;
        let keys = if let Some(xpub) = row.get::<Option<&str>, _>("xpub") {
            Keys::Bip32(Xpub::parse(xpub)?)
        } else {
            Keys::Create2 {
                namespace: row
                    .try_get::<Vec<u8>, _>("namespace")?
                    .as_slice()
                    .try_into()?,
                merchant: row
                    .try_get::<Vec<u8>, _>("merchant")?
                    .as_slice()
                    .try_into()?,
            }
        };
        let terms = match keys {
            Keys::Bip32(_) => Vec::new(),
            Keys::Create2 { .. } => Term::load(db, id).await?,
        };
        Ok(Self {
            id,
            public_id: row.get("public_id"),
            name: row.get("name"),
            keys,
            terms,
        })
    }

    /// The terms of `index` on a chain: the range with the highest `from_index` not above it.
    pub fn term(&self, chain: i64, index: u32) -> Option<&Term> {
        self.terms
            .iter()
            .filter(|t| t.chain_id == chain && t.from_index <= i64::from(index))
            .max_by_key(|t| t.from_index)
    }

    /// The address of `index` on a chain; `None` for a `create2` chain without terms.
    pub fn address(&self, chain: i64, index: u32) -> anyhow::Result<Option<[u8; 20]>> {
        Ok(match &self.keys {
            Keys::Bip32(key) => Some(key.address(index)?),
            Keys::Create2 { namespace, .. } => self
                .term(chain, index)
                .map(|t| create2::address(&t.factory, &t.init_code_hash, namespace, index)),
        })
    }

    /// Every distinct address `index` can be watched at, removed chains included.
    pub fn addresses(&self, index: u32) -> anyhow::Result<BTreeSet<[u8; 20]>> {
        let chains: BTreeSet<i64> = match self.keys {
            Keys::Bip32(_) => BTreeSet::from([0]),
            Keys::Create2 { .. } => self.terms.iter().map(|t| t.chain_id).collect(),
        };
        let mut addresses = BTreeSet::new();
        for chain in chains {
            addresses.extend(self.address(chain, index)?);
        }
        Ok(addresses)
    }

    /// Makes sure the chain of `current` has terms: a first range from 0, and for a new address at
    /// `new_index` another range when the operator's terms changed since the last one. A repeated
    /// `PUT` and the backfill never open a later range.
    pub async fn ensure_term(
        &mut self,
        db: &mut SqliteConnection,
        current: Term,
        new_index: Option<i64>,
    ) -> anyhow::Result<()> {
        let last = self
            .terms
            .iter()
            .filter(|t| t.chain_id == current.chain_id)
            .max_by_key(|t| t.from_index);
        let from_index = match (last, new_index) {
            (None, _) => 0,
            (Some(last), Some(index)) if !last.same(&current) => index,
            _ => return Ok(()),
        };
        let term = Term {
            from_index,
            ..current
        };
        term.insert(db, self.id).await?;
        self.terms.push(term);
        Ok(())
    }
}
