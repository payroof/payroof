//! The guard for addresses that integrators choose: public HTTPS receivers only, and a
//! connection to exactly the IPs that were checked.
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};
use url::{Host, Url};

/// The URL if it may be a receiver: HTTPS on port 443 without credentials or a fragment, and
/// not an address of a private network. `allow_private` (development) also allows HTTP, other
/// ports and private addresses. Names are not resolved here; [`client`] does that.
pub fn check(raw: &str, allow_private: bool) -> anyhow::Result<Url> {
    let url = Url::parse(raw)?;
    anyhow::ensure!(
        url.scheme() == "https" || (allow_private && url.scheme() == "http"),
        "webhook URL must be HTTPS"
    );
    anyhow::ensure!(
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "webhook URL credentials/fragments not allowed"
    );
    anyhow::ensure!(
        allow_private || url.port_or_known_default() == Some(443),
        "unsafe webhook port"
    );
    let literal = match url.host() {
        None => anyhow::bail!("missing webhook host"),
        Some(Host::Domain(_)) => None,
        Some(Host::Ipv4(ip)) => Some(ip.into()),
        Some(Host::Ipv6(ip)) => Some(ip.into()),
    };
    anyhow::ensure!(
        allow_private || !literal.is_some_and(forbidden_ip),
        "webhook address is a forbidden IP"
    );
    Ok(url)
}

/// A client for one request to `raw`, connecting only to the addresses its host resolves to
/// now, every one of them checked. A new client for each attempt: DNS is never trusted longer.
/// TLS verification and SNI still use the original hostname.
pub async fn client(
    raw: &str,
    allow_private: bool,
    timeout: Duration,
) -> anyhow::Result<(reqwest::Client, Url)> {
    let url = check(raw, allow_private)?;
    let host = url
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("missing webhook host"))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| anyhow::anyhow!("missing webhook port"))?;
    // An IPv6 literal is written in brackets in a URL, and without them to the resolver.
    let name = host.trim_start_matches('[').trim_end_matches(']');
    let addresses: Vec<SocketAddr> = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::lookup_host((name, port)),
    )
    .await??
    .collect();
    anyhow::ensure!(!addresses.is_empty(), "webhook hostname did not resolve");
    anyhow::ensure!(
        allow_private || addresses.iter().all(|a| !forbidden_ip(a.ip())),
        "webhook resolves to forbidden IP"
    );
    // Webhook receivers' responses are not read: no need to advertise compression.
    let client = reqwest::Client::builder()
        .no_gzip()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(3))
        .resolve_to_addrs(host, &addresses)
        .build()?;
    Ok((client, url))
}
fn forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => forbidden_v4(v),
        IpAddr::V6(v) => forbidden_v6(v),
    }
}
fn forbidden_v4(v: Ipv4Addr) -> bool {
    let o = v.octets();
    v.is_private()
        || v.is_loopback()
        || v.is_link_local()
        || o[0] == 0
        || o[0] >= 224
        || (o[0] == 100 && (64..=127).contains(&o[1]))
        || (o[0] == 192 && o[1] == 0)
        || (o[0] == 198 && (18..=19).contains(&o[1]))
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
}
fn forbidden_v6(v: Ipv6Addr) -> bool {
    (v.segments()[0] & 0xe000) != 0x2000
        || (v.segments()[0] == 0x2001 && (v.segments()[1] <= 0x1ff || v.segments()[1] == 0xdb8))
        || (v.segments()[0] == 0x2002)
        || v.is_loopback()
        || v.is_multicast()
        || v.is_unspecified()
        || v.to_ipv4_mapped().is_some_and(forbidden_v4)
        || (v.segments()[0] & 0xfe00) == 0xfc00
        || (v.segments()[0] & 0xffc0) == 0xfe80
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_private_destinations() {
        assert!(forbidden_ip("127.0.0.1".parse().unwrap()));
        assert!(forbidden_ip("169.254.169.254".parse().unwrap()));
        assert!(forbidden_ip("::1".parse().unwrap()));
        assert!(forbidden_ip("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!forbidden_ip("8.8.8.8".parse().unwrap()));
    }
    #[test]
    fn a_receiver_is_https_on_443_without_a_login_or_a_private_address() {
        for ok in [
            "https://shop.example/hook",
            "https://shop.example:443/a?b=1",
        ] {
            assert!(check(ok, false).is_ok(), "{ok}");
        }
        for bad in [
            "http://shop.example/hook",
            "https://shop.example:8443/",
            "https://user:pw@shop.example/",
            "https://shop.example/#part",
            "https://127.0.0.1/",
            "https://[::1]/",
            "https://10.0.0.1/",
            "ftp://shop.example/",
            "shop.example",
        ] {
            assert!(check(bad, false).is_err(), "{bad}");
        }
        assert!(check("http://127.0.0.1:9000/hook", true).is_ok());
    }
}
