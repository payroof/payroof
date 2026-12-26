//! `0x`-prefixed hex of addresses and 32-byte words, the form of the API, the RPC and the config.

/// Exactly `N` bytes written as `0x` and `2 * N` hex digits of either case.
pub fn fixed<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digits = text.strip_prefix("0x")?;
    let mut bytes = [0; N];
    ::hex::decode_to_slice(digits, &mut bytes).ok()?;
    Some(bytes)
}
pub fn address(text: &str) -> Option<[u8; 20]> {
    fixed(text)
}
/// Lowercase `0x` hex.
pub fn encode(bytes: &[u8]) -> String {
    format!("0x{}", ::hex::encode(bytes))
}
