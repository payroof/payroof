//! The TOML configuration: chains, assets, limits and retention, validated when loaded.
mod amount;
mod limits;
mod projects;

pub use amount::Amount;
pub use limits::{Addresses, Limits, Retention};
pub use projects::{Create2, MAX_FEE_BPS, Project, Registration};

use serde::Deserialize;
use std::{collections::BTreeMap, net::SocketAddr};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub bind: SocketAddr,
    pub origin: String,
    /// Other origins this server is reached at (for example its loopback address next
    /// to a LAN one in local development). Recovery signatures may name any of them.
    #[serde(default)]
    pub origin_aliases: Vec<String>,
    pub database: String,
    #[serde(default)]
    pub development: bool,
    /// Who may create a project.
    #[serde(default)]
    pub registration: Registration,
    /// SHA-256 (hex) of the one-time codes that `registration = "invite"` accepts.
    #[serde(default)]
    pub invite_hashes: Vec<String>,
    pub chains: Vec<Chain>,
    #[serde(default)]
    pub create2: Create2,
    /// Per-project settings, keyed by the public project id.
    #[serde(default)]
    pub projects: BTreeMap<String, Project>,
    #[serde(default)]
    pub addresses: Addresses,
    #[serde(default)]
    pub limits: Limits,
    #[serde(default)]
    pub retention: Retention,
    #[serde(default)]
    pub trusted_proxies: Vec<crate::security::trusted_proxy::Cidr>,
    /// Sends webhooks through this relay (see [`crate::delivery::relay`]). Omitted: directly.
    pub relay: Option<String>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chain {
    pub id: String,
    /// Display name shown to integrations, e.g. "Ethereum".
    pub name: String,
    /// One RPC URL (`rpc = "https://..."`) or several in priority order
    /// (`rpc = ["https://...", "https://..."]`); the later ones are fallbacks.
    pub rpc: RpcUrls,
    pub confirmations: u32,
    /// Milliseconds between polls for new blocks. Omitted: about half the chain's
    /// block time (see [`default_poll_interval_ms`]).
    pub poll_interval_ms: Option<u64>,
    /// Most RPC requests in flight at once while catching up (the scanner lowers it by
    /// itself when the endpoints push back). Omitted: [`DEFAULT_MAX_CONCURRENCY`].
    pub max_concurrency: Option<usize>,
    /// First block to scan. Omitted: the chain's head when Payroof first runs.
    pub start_height: Option<u64>,
    /// The deposit factory of this chain; `create2` projects are offered the chain only with one.
    pub create2_factory: Option<String>,
    pub assets: Vec<Asset>,
}
/// The RPC endpoints of a chain, in priority order. Accepts a string or a list.
/// URLs usually embed API keys, so `Debug` shows only each endpoint's host.
#[derive(Clone, Deserialize)]
#[serde(untagged)]
pub enum RpcUrls {
    One(String),
    Many(Vec<String>),
}
impl RpcUrls {
    pub fn urls(&self) -> &[String] {
        match self {
            Self::One(url) => std::slice::from_ref(url),
            Self::Many(urls) => urls,
        }
    }
}
impl std::fmt::Debug for RpcUrls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(
                self.urls()
                    .iter()
                    .map(|url| crate::scanner::rpc::redact(url)),
            )
            .finish()
    }
}
/// At most this many endpoints per chain.
pub const MAX_RPC_URLS: usize = 8;
pub const MIN_POLL_INTERVAL_MS: u64 = 100;
pub const MAX_POLL_INTERVAL_MS: u64 = 300_000;
pub const DEFAULT_MAX_CONCURRENCY: usize = 8;
pub const MAX_CONCURRENCY: usize = 32;
/// Poll interval for a chain id: roughly half its block time, 2s when unknown.
pub fn default_poll_interval_ms(chain_id: &str) -> u64 {
    match chain_id {
        "eip155:1" => 6000,
        "eip155:56" => 1500,
        "eip155:42161" => 1000,
        _ => 2000, // includes Base and Polygon (2s blocks)
    }
}
impl Chain {
    /// The configured factory as bytes; [`Config::validate`] has checked its form.
    pub fn factory(&self) -> Option<[u8; 20]> {
        self.create2_factory
            .as_deref()
            .and_then(crate::crypto::hex::address)
    }
    pub fn asset(&self, id: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.id == id)
    }
    pub fn max_concurrency(&self) -> usize {
        self.max_concurrency.unwrap_or(DEFAULT_MAX_CONCURRENCY)
    }
    pub fn poll_interval(&self) -> std::time::Duration {
        std::time::Duration::from_millis(
            self.poll_interval_ms
                .unwrap_or_else(|| default_poll_interval_ms(&self.id)),
        )
    }
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asset {
    pub id: String,
    pub kind: String,
    pub symbol: String,
    pub decimals: u8,
    /// A confirmed transfer of at least this much keeps its address for good.
    pub retain_minimum: Amount,
}
/// An origin (scheme, host, port and nothing else), HTTPS unless in development.
fn check_origin(raw: &str, development: bool) -> anyhow::Result<()> {
    let url = url::Url::parse(raw)?;
    anyhow::ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/",
        "origin must be an origin"
    );
    anyhow::ensure!(
        url.scheme() == "https"
            || (development && url.scheme() == "http" && url.host_str().is_some()),
        "HTTPS required"
    );
    Ok(())
}
/// A relay's URL. It is never shown in an error: its path may be meant to stay private.
fn check_relay(raw: &str, development: bool) -> anyhow::Result<()> {
    let url = url::Url::parse(raw).map_err(|_| anyhow::anyhow!("relay is not a URL"))?;
    anyhow::ensure!(
        url.scheme() == "https" || (development && url.scheme() == "http"),
        "relay must be an HTTPS URL"
    );
    anyhow::ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "relay must not hold a login, a query or a fragment"
    );
    Ok(())
}
impl Config {
    /// The server's origin, then its aliases, without trailing slashes.
    pub fn origins(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.origin)
            .chain(&self.origin_aliases)
            .map(|origin| origin.trim_end_matches('/'))
    }
    pub fn load(path: &str) -> anyhow::Result<Self> {
        let c: Self = toml::from_str(&std::fs::read_to_string(path)?)?;
        c.validate()?;
        Ok(c)
    }
    /// The rules a configuration must satisfy on its own; what depends on the database is
    /// checked at startup.
    pub fn validate(&self) -> anyhow::Result<()> {
        let c = self;
        for origin in std::iter::once(&c.origin).chain(&c.origin_aliases) {
            check_origin(origin, c.development)?;
        }
        if let Some(relay) = &c.relay {
            check_relay(relay, c.development)?;
        }
        c.limits.validate()?;
        c.retention.validate()?;
        c.addresses.validate()?;
        projects::validate(c)?;
        anyhow::ensure!(!c.chains.is_empty(), "configure at least one chain");
        let mut chains = std::collections::BTreeSet::new();
        for chain in &c.chains {
            anyhow::ensure!(
                chains.insert(&chain.id)
                    && (1..=40).contains(&chain.name.chars().count())
                    && chain.name.trim() == chain.name
                    && !chain.name.chars().any(char::is_control)
                    && chain.confirmations > 0
                    && chain.start_height.is_none_or(|h| h <= i64::MAX as u64)
                    && chain
                        .max_concurrency
                        .is_none_or(|n| (1..=MAX_CONCURRENCY).contains(&n))
                    && chain.poll_interval_ms.is_none_or(|ms| (MIN_POLL_INTERVAL_MS
                        ..=MAX_POLL_INTERVAL_MS)
                        .contains(&ms))
                    && (chain.create2_factory.is_none()
                        || chain.factory().is_some_and(|f| f != [0; 20])),
                "invalid chain config"
            );
            let id: u64 = chain
                .id
                .strip_prefix("eip155:")
                .ok_or_else(|| anyhow::anyhow!("unsupported family"))?
                .parse()?;
            anyhow::ensure!(
                id > 0 && chain.id == format!("eip155:{id}"),
                "invalid chain id"
            );
            let urls = chain.rpc.urls();
            anyhow::ensure!(
                (1..=MAX_RPC_URLS).contains(&urls.len()),
                "chain {} needs 1-{MAX_RPC_URLS} RPC URLs",
                chain.id
            );
            let mut seen = std::collections::BTreeSet::new();
            for raw in urls {
                // Never put the URL (it may hold an API key) into an error.
                let rpc = url::Url::parse(raw)
                    .map_err(|_| anyhow::anyhow!("invalid RPC URL for chain {}", chain.id))?;
                anyhow::ensure!(
                    rpc.username().is_empty()
                        && rpc.password().is_none()
                        && rpc.fragment().is_none()
                        && seen.insert(rpc.to_string()),
                    "invalid or duplicate RPC for chain {}",
                    chain.id
                );
                anyhow::ensure!(
                    rpc.scheme() == "https"
                        || (c.development && rpc.scheme() == "http" && rpc.host_str().is_some()),
                    "HTTPS RPC required for chain {}",
                    chain.id
                );
            }
            // A transaction has just one `value`, with no asset id to distinguish two
            // native currencies. Matching it to both would report the same payment twice.
            anyhow::ensure!(
                chain.assets.iter().filter(|a| a.kind == "native").count() <= 1,
                "chain {} can have at most one native asset",
                chain.id
            );
            let mut assets = std::collections::BTreeSet::new();
            for a in &chain.assets {
                anyhow::ensure!(
                    assets.insert(&a.id)
                        && crate::domain::asset::classify(&a.id)
                            == Some((chain.id.as_str(), a.kind.as_str()))
                        && a.decimals <= 36
                        && a.symbol.len() <= 16
                        && a.retain_minimum.is_positive(),
                    "invalid asset {}",
                    a.id
                );
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn container_http_is_explicitly_development_only() {
        let source = include_str!("../../config/payroof.local.toml")
            .replace("127.0.0.1:8080\"", "0.0.0.0:8080\"")
            .replace("http://0.0.0.0:8080", "http://payroof:8080")
            .replace("http://127.0.0.1:8545", "http://anvil:8545");
        let path = std::env::temp_dir().join(format!(
            "payroof-config-{}.toml",
            crate::security::secret::id("test_").unwrap()
        ));
        std::fs::write(&path, &source).unwrap();
        assert!(Config::load(path.to_str().unwrap()).is_ok());
        std::fs::write(
            &path,
            source.replace("development = true", "development = false"),
        )
        .unwrap();
        assert!(Config::load(path.to_str().unwrap()).is_err());
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn the_deployment_example_is_valid_and_https_only() {
        let source = include_str!("../../config/payroof.example.toml");
        let path = std::env::temp_dir().join(format!(
            "payroof-example-{}.toml",
            crate::security::secret::id("test_").unwrap()
        ));
        std::fs::write(&path, source).unwrap();
        let config = Config::load(path.to_str().unwrap()).unwrap();
        assert!(!config.development && config.chains.len() > 1);
        assert!(config.chains.iter().all(|c| c.start_height.is_none()));
        std::fs::write(&path, source.replacen("https://", "http://", 2)).unwrap();
        assert!(Config::load(path.to_str().unwrap()).is_err());
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn a_relay_is_optional_and_https() {
        let mut config: Config =
            toml::from_str(include_str!("../../config/payroof.example.toml")).unwrap();
        assert!(config.relay.is_none());
        for (relay, ok) in [
            ("https://relay.example.com", true),
            ("https://relay.example.com/webhooks", true),
            ("http://relay.example.com", false),
            ("https://user:pw@relay.example.com", false),
            ("https://relay.example.com/?token=x", false),
            ("relay.example.com", false),
        ] {
            config.relay = Some(relay.into());
            assert_eq!(config.validate().is_ok(), ok, "{relay}");
        }
    }
    fn chain_from(rpc: &str, extra: &str) -> Result<Chain, toml::de::Error> {
        toml::from_str(&format!(
            "id='eip155:1'\nname='Ethereum'\nconfirmations=1\nassets=[]\n{rpc}\n{extra}"
        ))
    }
    #[test]
    fn rpc_accepts_a_string_or_a_list_and_never_debug_prints_secrets() {
        let one = chain_from("rpc='https://a.example/v2/SECRETKEY'", "").unwrap();
        assert_eq!(one.rpc.urls(), ["https://a.example/v2/SECRETKEY"]);
        let many = chain_from(
            "rpc=['https://a.example/k1','https://b.example:8545/k2?x=SECRET']",
            "",
        )
        .unwrap();
        assert_eq!(many.rpc.urls().len(), 2);
        let shown = format!("{:?}", many.rpc);
        assert!(shown.contains("a.example") && shown.contains("b.example:8545"));
        assert!(!shown.contains("k1") && !shown.contains("SECRET"));
        assert!(chain_from("rpc=5", "").is_err());
        assert_eq!(one.poll_interval(), std::time::Duration::from_secs(6));
        let tuned = chain_from("rpc='https://a.example'", "poll_interval_ms=750").unwrap();
        assert_eq!(tuned.poll_interval(), std::time::Duration::from_millis(750));
    }
    #[test]
    fn rpc_lists_and_poll_intervals_are_validated() {
        let source = include_str!("../../config/payroof.local.toml");
        let path = std::env::temp_dir().join(format!(
            "payroof-rpc-{}.toml",
            crate::security::secret::id("test_").unwrap()
        ));
        let local = "rpc = \"http://127.0.0.1:8545\"";
        assert!(source.contains(local));
        for (replacement, ok) in [
            (
                "rpc = [\"http://127.0.0.1:8545\", \"http://127.0.0.1:8546\"]",
                true,
            ),
            (
                "rpc = \"http://127.0.0.1:8545\"\npoll_interval_ms = 250",
                true,
            ),
            (
                "rpc = \"http://127.0.0.1:8545\"\nmax_concurrency = 16",
                true,
            ),
            (
                "rpc = \"http://127.0.0.1:8545\"\nmax_concurrency = 0",
                false,
            ),
            (
                "rpc = \"http://127.0.0.1:8545\"\nmax_concurrency = 33",
                false,
            ),
            ("rpc = []", false),
            (
                "rpc = [\"http://127.0.0.1:8545\", \"http://127.0.0.1:8545\"]",
                false,
            ),
            ("rpc = [\"http://127.0.0.1:8545\", \"not a url\"]", false),
            (
                "rpc = \"http://127.0.0.1:8545\"\npoll_interval_ms = 5",
                false,
            ),
            (
                "rpc = \"http://127.0.0.1:8545\"\npoll_interval_ms = 0",
                false,
            ),
        ] {
            std::fs::write(&path, source.replace(local, replacement)).unwrap();
            assert_eq!(
                Config::load(path.to_str().unwrap()).is_ok(),
                ok,
                "{replacement}"
            );
        }
        // Production still requires HTTPS for every listed endpoint.
        let example = include_str!("../../config/payroof.example.toml");
        std::fs::write(
            &path,
            example.replacen(
                "https://base.publicnode.com",
                "http://base.publicnode.com",
                1,
            ),
        )
        .unwrap();
        assert!(Config::load(path.to_str().unwrap()).is_err());
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn one_native_value_cannot_be_reported_under_two_asset_ids() {
        let mut config: Config =
            toml::from_str(include_str!("../../config/payroof.local.toml")).unwrap();
        let assets = &mut config.chains[0].assets;
        let mut other = assets[0].clone();
        other.id = "eip155:31337/slip44:1".into();
        assets.push(other);
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("one native asset")
        );
    }
    #[test]
    fn asset_kind_and_contract_must_match_canonical_identity() {
        let source = include_str!("../../config/payroof.local.toml");
        let path = std::env::temp_dir().join(format!(
            "payroof-assets-{}.toml",
            crate::security::secret::id("test_").unwrap()
        ));
        for invalid in [
            source.replace("kind = \"native\"", "kind = \"erc20\""),
            source.replace("slip44:60", "slip44:060"),
            source.replace("slip44:60", "erc20:0xabc"),
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert!(Config::load(path.to_str().unwrap()).is_err());
        }
        let valid = source
            .replace(
                "slip44:60",
                "erc20:0x1111111111111111111111111111111111111111",
            )
            .replace("kind = \"native\"", "kind = \"erc20\"");
        std::fs::write(&path, valid).unwrap();
        assert!(Config::load(path.to_str().unwrap()).is_ok());
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn retain_minimum_is_required_positive_and_a_uint256() {
        let source = include_str!("../../config/payroof.local.toml");
        let line = "retain_minimum = \"500000000000000\"";
        assert!(source.contains(line));
        let max = "115792089237316195423570985008687907853269984665640564039457584007913129639935";
        let over = "115792089237316195423570985008687907853269984665640564039457584007913129639936";
        for (value, ok) in [
            ("retain_minimum = 1".to_string(), true),
            (format!("retain_minimum = \"{max}\""), true),
            (format!("retain_minimum = \"{over}\""), false),
            ("retain_minimum = 0".into(), false),
            ("retain_minimum = \"0\"".into(), false),
            ("retain_minimum = -1".into(), false),
            ("retain_minimum = 1.5".into(), false),
            ("retain_minimum = \"1e6\"".into(), false),
            ("retain_minimum = \"\"".into(), false),
            (String::new(), false),
        ] {
            assert_eq!(parse(&source.replace(line, &value)), ok, "{value}");
        }
    }
    fn parse(source: &str) -> bool {
        toml::from_str::<Config>(source).is_ok_and(|c| c.validate().is_ok())
    }
    #[test]
    fn fees_factories_and_registration_are_validated() {
        let source = include_str!("../../config/payroof.local.toml");
        let recipient = "fee_recipient = \"0x1111111111111111111111111111111111111111\"";
        for (extra, ok) in [
            ("[create2]\ndefault_fee_bps = 0".to_string(), true),
            ("[create2]\ndefault_fee_bps = 100".into(), false),
            (
                format!("[create2]\n{recipient}\ndefault_fee_bps = 500"),
                true,
            ),
            (
                format!("[create2]\n{recipient}\ndefault_fee_bps = 501"),
                false,
            ),
            (
                "[create2]\nfee_recipient = \"0x0000000000000000000000000000000000000000\"".into(),
                false,
            ),
            ("[create2]\nfee_recipient = \"0x11\"".into(), false),
            (
                "[projects.\"prj_a\"]\ntrusted = true\nunpaid_quota = 5".into(),
                true,
            ),
            ("[projects.\"prj_a\"]\nfee_bps = 10".into(), false),
            (
                format!("[create2]\n{recipient}\n[projects.\"prj_a\"]\nfee_bps = 10"),
                true,
            ),
            ("[projects.\"shop\"]\ntrusted = true".into(), false),
            ("[projects.\"prj_a\"]\nunpaid_quota = 0".into(), false),
            ("[addresses]\nreserved_percent = 100".into(), false),
            ("[addresses]\nunpaid_watch_days = 0".into(), false),
            ("[addresses]\nunknown = 1".into(), false),
        ] {
            assert_eq!(parse(&format!("{source}\n{extra}\n")), ok, "{extra}");
        }
        let with = |line: &str| parse(&format!("{line}\n{source}"));
        assert!(with("registration = \"invite\""));
        assert!(with("registration = \"closed\""));
        assert!(!with("registration = \"other\""));
        assert!(!with("invite_hashes = [\"abc\"]"));
        assert!(with(&format!("invite_hashes = [\"{}\"]", "ab".repeat(32))));
        let factory = |f: &str| {
            parse(&source.replace(
                "confirmations = 2",
                &format!("confirmations = 2\ncreate2_factory = \"{f}\""),
            ))
        };
        assert!(factory("0x8761e36e97d902EdAd5c0766558109B66aAA63E8"));
        assert!(!factory("0x0000000000000000000000000000000000000000"));
        assert!(!factory("8761e36e97d902EdAd5c0766558109B66aAA63E8"));
    }
}
