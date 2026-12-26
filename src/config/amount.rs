//! An amount in an asset's smallest unit, written as a decimal string or an integer.
use num_bigint::BigUint;
use serde::{Deserialize, Deserializer, de::Error};

/// At most a uint256.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Amount(BigUint);
impl Amount {
    pub fn parse(decimal: &str) -> Option<Self> {
        // The length bound keeps the parser's work small before the range check.
        if decimal.is_empty() || decimal.len() > 78 || !decimal.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let value = BigUint::parse_bytes(decimal.as_bytes(), 10)?;
        (value.bits() <= 256).then_some(Self(value))
    }
    pub fn value(&self) -> &BigUint {
        &self.0
    }
    pub fn is_positive(&self) -> bool {
        self.0 != BigUint::default()
    }
}
impl std::fmt::Display for Amount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl<'de> Deserialize<'de> for Amount {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Integer(u64),
            Text(String),
        }
        match Raw::deserialize(deserializer)? {
            Raw::Integer(n) => Ok(Self(n.into())),
            Raw::Text(text) => Self::parse(&text).ok_or_else(|| D::Error::custom("invalid amount")),
        }
    }
}
