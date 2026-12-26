//! `create2` terms and the chains that can be offered.
use super::{Keys, Project};
use crate::{
    config::{Chain, Config},
    crypto::create2,
};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

/// One immutable range of deposit terms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Term {
    pub chain_id: i64,
    pub from_index: i64,
    pub factory: [u8; 20],
    pub init_code_hash: [u8; 32],
    pub merchant: [u8; 20],
    pub fee_recipient: Option<[u8; 20]>,
    pub fee_bps: u16,
}

impl Term {
    /// Whether both ranges give the same addresses and fees.
    pub fn same(&self, other: &Self) -> bool {
        Self {
            from_index: other.from_index,
            ..self.clone()
        } == *other
    }

    pub(super) async fn load(db: &mut SqliteConnection, project: i64) -> anyhow::Result<Vec<Self>> {
        sqlx::query(
            "SELECT chain_id,from_index,factory,init_code_hash,merchant,fee_recipient,fee_bps
             FROM create2_terms WHERE project_id=? ORDER BY chain_id,from_index",
        )
        .bind(project)
        .fetch_all(db)
        .await?
        .iter()
        .map(|r| {
            Ok(Self {
                chain_id: r.get("chain_id"),
                from_index: r.get("from_index"),
                factory: bytes(r, "factory")?,
                init_code_hash: bytes(r, "init_code_hash")?,
                merchant: bytes(r, "merchant")?,
                fee_recipient: r
                    .get::<Option<Vec<u8>>, _>("fee_recipient")
                    .map(|v| v.as_slice().try_into())
                    .transpose()?,
                fee_bps: u16::try_from(r.get::<i64, _>("fee_bps"))?,
            })
        })
        .collect()
    }

    pub(super) async fn insert(
        &self,
        db: &mut SqliteConnection,
        project: i64,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO create2_terms
             (project_id,chain_id,from_index,factory,init_code_hash,merchant,fee_recipient,fee_bps)
             VALUES(?,?,?,?,?,?,?,?)",
        )
        .bind(project)
        .bind(self.chain_id)
        .bind(self.from_index)
        .bind(&self.factory[..])
        .bind(&self.init_code_hash[..])
        .bind(&self.merchant[..])
        .bind(self.fee_recipient.as_ref().map(|r| &r[..]))
        .bind(i64::from(self.fee_bps))
        .execute(db)
        .await?;
        Ok(())
    }
}

fn bytes<const N: usize>(row: &SqliteRow, column: &str) -> anyhow::Result<[u8; N]> {
    Ok(row.get::<Vec<u8>, _>(column).as_slice().try_into()?)
}

pub(super) fn stored_factory(row: &SqliteRow) -> anyhow::Result<Option<[u8; 20]>> {
    Ok(row
        .get::<Option<Vec<u8>>, _>("create2_factory")
        .map(|v| v.as_slice().try_into())
        .transpose()?)
}

/// The terms a new range of this project would have now; `None` for a `bip32` project or a chain
/// without a verified factory.
pub fn current_term(
    config: &Config,
    project: &Project,
    chain_id: i64,
    factory: Option<[u8; 20]>,
) -> Option<Term> {
    let Keys::Create2 { merchant, .. } = project.keys else {
        return None;
    };
    let factory = factory?;
    let fee_bps = config
        .projects
        .get(&project.public_id)
        .and_then(|p| p.fee_bps)
        .unwrap_or(config.create2.default_fee_bps);
    // No fee has one canonical form: without a recipient.
    let fee_recipient = config.create2.recipient().filter(|_| fee_bps > 0);
    Some(Term {
        chain_id,
        from_index: 0,
        factory,
        init_code_hash: create2::init_code_hash(&merchant, fee_recipient.as_ref(), fee_bps),
        merchant,
        fee_recipient,
        fee_bps,
    })
}

/// A chain that addresses can be handed out for.
pub struct Offered<'a> {
    pub id: i64,
    pub chain: &'a Chain,
    /// The factory verified on chain.
    pub factory: Option<[u8; 20]>,
}

/// The configured chains whose start height is saved, so no payment to a returned address is
/// missed; `create2` also needs a verified factory. In configured order.
pub async fn offered<'a>(
    db: &mut SqliteConnection,
    config: &'a Config,
    create2: bool,
) -> anyhow::Result<Vec<Offered<'a>>> {
    let rows = sqlx::query(
        "SELECT id,chain,create2_factory FROM chain_state WHERE next_height IS NOT NULL",
    )
    .fetch_all(db)
    .await?;
    let mut offered = Vec::new();
    for chain in &config.chains {
        let Some(row) = rows.iter().find(|r| r.get::<&str, _>("chain") == chain.id) else {
            continue;
        };
        // A factory that left the configuration is cleared at startup.
        let factory = stored_factory(row)?;
        if !create2 || factory.is_some() {
            offered.push(Offered {
                id: row.get("id"),
                chain,
                factory,
            });
        }
    }
    Ok(offered)
}
