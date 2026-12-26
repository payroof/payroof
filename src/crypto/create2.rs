//! Addresses of deposit contracts (`docs/contracts.md`). The address commits to the merchant, the
//! fee recipient and the fee rate, because they are constructor arguments of the deposit.
use sha3::{Digest, Keccak256};
use std::sync::LazyLock;

/// The deposit's creation code, shared with the Wallet and the Solidity tests.
static CREATION_CODE: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let text = include_str!("../../contracts/deposit.creation.hex").trim();
    ::hex::decode(text.strip_prefix("0x").unwrap_or(text)).expect("creation code is hex")
});
/// Separates these salts from any other use of the same namespace.
const SALT_DOMAIN: &[u8] = b"payroof.deposit.v1";

/// The factory has no immutables, proxies or linked libraries: its runtime must match byte for byte.
pub fn factory_runtime() -> &'static str {
    include_str!("../../contracts/factory.runtime.hex").trim()
}

pub fn keccak(data: &[u8]) -> [u8; 32] {
    Keccak256::digest(data).into()
}
/// What a factory's `DEPOSIT_CODE_HASH()` must return.
pub fn deposit_code_hash() -> [u8; 32] {
    keccak(&CREATION_CODE)
}
/// The `eth_call` data of `DEPOSIT_CODE_HASH()`.
pub fn deposit_code_hash_call() -> String {
    crate::crypto::hex::encode(&keccak(b"DEPOSIT_CODE_HASH()")[..4])
}

/// A value left-padded to a 32-byte ABI word.
fn word(value: &[u8]) -> [u8; 32] {
    let mut word = [0; 32];
    word[32 - value.len()..].copy_from_slice(value);
    word
}

/// `keccak256(creation code ++ abi.encode(merchant, feeRecipient, feeBps))`.
pub fn init_code_hash(
    merchant: &[u8; 20],
    fee_recipient: Option<&[u8; 20]>,
    fee_bps: u16,
) -> [u8; 32] {
    let mut hash = Keccak256::new();
    hash.update(&*CREATION_CODE);
    hash.update(word(merchant));
    hash.update(word(fee_recipient.map_or(&[], |r| r.as_slice())));
    hash.update(word(&fee_bps.to_be_bytes()));
    hash.finalize().into()
}

pub fn salt(namespace: &[u8; 32], index: u32) -> [u8; 32] {
    let mut data = [0; 96];
    data[..32].copy_from_slice(&keccak(SALT_DOMAIN));
    data[32..64].copy_from_slice(namespace);
    data[64..].copy_from_slice(&word(&index.to_be_bytes()));
    keccak(&data)
}

/// The deposit address of `index` under one factory and one set of terms.
pub fn address(
    factory: &[u8; 20],
    init_code_hash: &[u8; 32],
    namespace: &[u8; 32],
    index: u32,
) -> [u8; 20] {
    let mut data = [0; 85];
    data[0] = 0xff;
    data[1..21].copy_from_slice(factory);
    data[21..53].copy_from_slice(&salt(namespace, index));
    data[53..].copy_from_slice(init_code_hash);
    let mut address = [0; 20];
    address.copy_from_slice(&keccak(&data)[12..]);
    address
}
