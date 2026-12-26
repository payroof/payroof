//! BIP-32 public (non-hardened) child derivation and EVM addresses; no private key is ever involved.
use hmac::{Hmac, KeyInit, Mac};
use k256::{
    FieldBytes, ProjectivePoint, PublicKey, Scalar,
    elliptic_curve::{ff::PrimeField, group::Group, sec1::ToSec1Point},
};
use sha2::{Sha256, Sha512};
use sha3::{Digest, Keccak256};

/// The version bytes that make a serialized key start with `xpub`.
const VERSION: [u8; 4] = [0x04, 0x88, 0xb2, 0x1e];
/// Payment addresses are children of `m/44'/60'/<account>'/1`: four levels deep, ...
const DEPTH: u8 = 4;
/// ... on the non-hardened branch 1, apart from the account's own addresses on branch 0.
const BRANCH: [u8; 4] = [0, 0, 0, 1];

/// Why an `xpub` was refused.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum XpubError {
    #[error("not Base58Check")]
    Encoding,
    #[error("not a mainnet extended public key (`xpub...`)")]
    Version,
    #[error("wrong depth or branch: expected the key at m/44'/60'/<account>'/1")]
    Path,
    #[error("not a point on secp256k1")]
    Point,
}

/// Why a derivation failed.
#[derive(Debug, thiserror::Error)]
pub enum DeriveError {
    #[error("hardened child index")]
    Hardened,
    #[error("invalid bip32 child")]
    InvalidChild,
}

/// A BIP-32 extended public key whose children are the payment addresses of a project.
#[derive(Clone, Debug)]
pub struct Xpub {
    text: String,
    public_key: PublicKey,
    /// The chain code followed by the compressed public key, as they are serialized.
    material: [u8; 65],
}

impl Xpub {
    /// Parses the standard serialization and checks that the key is a payment branch.
    pub fn parse(text: &str) -> Result<Self, XpubError> {
        // version (4) || depth (1) || parent fingerprint (4) || child number (4) || material (65)
        let bytes: [u8; 78] = bs58::decode(text)
            .with_check(None)
            .into_vec()
            .ok()
            .and_then(|decoded| decoded.try_into().ok())
            .ok_or(XpubError::Encoding)?;
        if bytes[..4] != VERSION {
            return Err(XpubError::Version);
        }
        if bytes[4] != DEPTH || bytes[9..13] != BRANCH {
            return Err(XpubError::Path);
        }
        let mut material = [0; 65];
        material.copy_from_slice(&bytes[13..]);
        Ok(Self {
            text: text.to_owned(),
            public_key: PublicKey::from_sec1_bytes(&material[32..])
                .map_err(|_| XpubError::Point)?,
            material,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// What the addresses follow from. Two texts that differ only in metadata share it.
    pub fn material(&self) -> &[u8; 65] {
        &self.material
    }

    /// `sha256:` and the hex SHA-256 of the material: it identifies the key without revealing it.
    pub fn fingerprint(&self) -> String {
        format!("sha256:{}", hex::encode(Sha256::digest(self.material)))
    }

    /// The EVM address of the non-hardened child `index`.
    pub fn address(&self, index: u32) -> Result<[u8; 20], DeriveError> {
        Ok(evm_address(&self.child(index)?))
    }

    fn child(&self, index: u32) -> Result<PublicKey, DeriveError> {
        if index >= (1 << 31) {
            return Err(DeriveError::Hardened);
        }
        let (chain_code, public_key) = self.material.split_at(32);
        let mut mac = Hmac::<Sha512>::new_from_slice(chain_code).expect("HMAC key size");
        mac.update(public_key);
        mac.update(&index.to_be_bytes());
        let i = mac.finalize().into_bytes();
        let il: [u8; 32] = i[..32].try_into().unwrap();
        let scalar = Option::<Scalar>::from(Scalar::from_repr(FieldBytes::from(il)))
            .ok_or(DeriveError::InvalidChild)?;
        if bool::from(scalar.is_zero()) {
            return Err(DeriveError::InvalidChild);
        }
        let point = ProjectivePoint::GENERATOR * scalar
            + ProjectivePoint::from(*self.public_key.as_affine());
        if bool::from(point.is_identity()) {
            return Err(DeriveError::InvalidChild);
        }
        PublicKey::from_affine(point.to_affine()).map_err(|_| DeriveError::InvalidChild)
    }
}

fn evm_address(pubkey: &PublicKey) -> [u8; 20] {
    let p = pubkey.to_sec1_point(false);
    let hash = Keccak256::digest(&p.as_bytes()[1..]);
    let mut address = [0; 20];
    address.copy_from_slice(&hash[12..]);
    address
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A serialized extended key with the secp256k1 generator as its public key.
    fn encode(version: [u8; 4], depth: u8, child: u32, key: &[u8]) -> String {
        let mut bytes = version.to_vec();
        bytes.push(depth);
        bytes.extend([0; 4]);
        bytes.extend(child.to_be_bytes());
        bytes.extend([7; 32]);
        bytes.extend(key);
        bs58::encode(bytes).with_check().into_string()
    }

    fn generator() -> Vec<u8> {
        hex::decode("0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798").unwrap()
    }

    #[test]
    fn only_the_payment_branch_of_an_account_is_accepted() {
        let good = encode(VERSION, 4, 1, &generator());
        assert!(good.starts_with("xpub"));
        assert_eq!(Xpub::parse(&good).unwrap().as_str(), good);
        let refused = |text: &str| Xpub::parse(text).unwrap_err();
        assert_eq!(refused(""), XpubError::Encoding);
        assert_eq!(refused(&good[..good.len() - 1]), XpubError::Encoding);
        let private = encode([0x04, 0x88, 0xad, 0xe4], 4, 1, &generator());
        assert_eq!(refused(&private), XpubError::Version);
        for (depth, child) in [(3, 1), (5, 1), (4, 0), (4, (1 << 31) | 1)] {
            let other = encode(VERSION, depth, child, &generator());
            assert_eq!(refused(&other), XpubError::Path, "{depth}/{child}");
        }
        assert_eq!(refused(&encode(VERSION, 4, 1, &[5; 33])), XpubError::Point);
    }

    /// Some tools leave out the parent's fingerprint. It changes no address.
    #[test]
    fn metadata_does_not_change_the_identity_of_a_key() {
        let key = Xpub::parse(&encode(VERSION, 4, 1, &generator())).unwrap();
        let mut bytes = bs58::decode(key.as_str())
            .with_check(None)
            .into_vec()
            .unwrap();
        bytes[5..9].copy_from_slice(&[1; 4]);
        let other = Xpub::parse(&bs58::encode(bytes).with_check().into_string()).unwrap();
        assert_ne!(key.as_str(), other.as_str());
        assert_eq!(key.material(), other.material());
        assert_eq!(key.fingerprint(), other.fingerprint());
    }

    #[test]
    fn hardened_children_are_refused() {
        let key = Xpub::parse(&encode(VERSION, 4, 1, &generator())).unwrap();
        assert!(matches!(key.address(1 << 31), Err(DeriveError::Hardened)));
        assert!(key.address(0).unwrap() != key.address(1).unwrap());
    }

    /// The key and addresses the Wallet derives for its test mnemonic; the same vector is in
    /// the Wallet's tests.
    #[test]
    fn addresses_match_the_wallet() {
        let key = Xpub::parse(
            "xpub6EF8jXqFeFEW7126UztebWcuL9Kdadq9KUN5a8R7ZB8SufVcQZmoqUNa6gTGVkLYnVLssAZ4XtywXUHV3CER3CBp2F4eqg3zsqEBRgeWWrM",
        )
        .unwrap();
        assert_eq!(
            key.fingerprint(),
            "sha256:0b5a952d398daae48b30aa19bb43565999a558c9e76249a986b7136182058af4"
        );
        for (index, address) in [
            (0, "399db6ed32539fbdf44c3e7678b5b428e378f666"),
            (1, "26db4d065800bd118928848e69a1cbf956cff1d0"),
        ] {
            assert_eq!(hex::encode(key.address(index).unwrap()), address);
        }
    }
}
