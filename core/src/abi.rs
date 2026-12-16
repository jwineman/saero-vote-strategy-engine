//! Pure, I/O-free EVM ABI hex codecs, Aerodrome V3 Base contract constants,
//! and shared on-chain metadata types used by both the native `indexer` and the
//! Cloudflare Workers WASM runtime.

use crate::market::PoolKind;
use crate::types::{Address, Bps, GaugeId, PoolId, TokenId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tiny_keccak::{Hasher, Keccak};

pub const LEAF_VOTER: &str = "0x382409fad8503fbcdbb27a4211551fa03e884078";
pub const PORTFOLIO_MANAGER: &str = "0x40ac2e40acb7bdd6ec83e468143262fe216529ec";
pub const SAERO_VE: &str = "0xbf7977e1521e9a3032bf7243ee4712f311f13915";
pub const MULTICALL3: &str = "0xcA11bde05977b3631167028862bE2a173976CA11";

/// Immutable on-chain metadata for an active Aerodrome V3 pool & VotingRewardsManager.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct V3GaugeEntry {
    pub pool_id: PoolId,
    pub gauge_id: GaugeId,
    pub rewards_manager: Address,
    pub kind: PoolKind,
    pub fee_tier: Bps,
    pub token0: TokenId,
    pub token1: TokenId,
    pub sym0: String,
    pub sym1: String,
    pub dec0: i32,
    pub dec1: i32,
}

impl V3GaugeEntry {
    #[must_use]
    pub fn display_symbol(&self) -> String {
        let suffix = match self.kind {
            PoolKind::SlipstreamV3 => "(CL)",
            PoolKind::VolatileV2 => "(V2)",
            PoolKind::StableV2 => "(Stable)",
        };
        format!("{} / {} {suffix}", self.sym0, self.sym1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NftCustody {
    Wallet,
    FortyAcres,
}

/// Live on-chain state of a single `sAERO` NFT queried at `"latest"`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveNftState {
    pub token_id: u64,
    pub custody: NftCustody,
    pub holder_address: Option<Address>,
    pub voting_power_aero: f64,
    pub total_allocated_aero: f64,
    pub last_allocated_ts: Option<u64>,
    pub cooldown_secs: Option<u64>,
    pub cooldown_unlock_ts: Option<u64>,
    pub is_unlocked_now: bool,
    pub current_allocations: BTreeMap<PoolId, f64>,
}

#[must_use]
pub fn selector(signature: &str) -> String {
    let mut hasher = Keccak::v256();
    let mut out = [0u8; 32];
    hasher.update(signature.as_bytes());
    hasher.finalize(&mut out);
    format!("0x{:02x}{:02x}{:02x}{:02x}", out[0], out[1], out[2], out[3])
}

#[must_use]
pub fn pad_u256(value: u64) -> String {
    format!("{value:064x}")
}

#[must_use]
pub fn pad_addr(addr: &Address) -> String {
    let hex = addr.as_str().strip_prefix("0x").unwrap_or(addr.as_str());
    format!("{hex:0>64}")
}

#[must_use]
pub fn parse_u256_u64(hex_opt: Option<&str>) -> u64 {
    let Some(raw) = hex_opt else {
        return 0;
    };
    let clean = raw.trim().strip_prefix("0x").unwrap_or(raw.trim());
    let tail = if clean.len() > 16 {
        &clean[clean.len() - 16..]
    } else {
        clean
    };
    u64::from_str_radix(tail, 16).unwrap_or(0)
}

#[must_use]
pub fn parse_u256_f64(hex_opt: Option<&str>) -> f64 {
    let Some(raw) = hex_opt else {
        return 0.0;
    };
    let clean = raw.trim().strip_prefix("0x").unwrap_or(raw.trim());
    let trimmed = clean.trim_start_matches('0');
    if trimmed.is_empty() {
        return 0.0;
    }
    let mut acc = 0.0_f64;
    for byte in trimmed.bytes() {
        let digit = match byte {
            b'0'..=b'9' => (byte - b'0') as f64,
            b'a'..=b'f' => (byte - b'a' + 10) as f64,
            b'A'..=b'F' => (byte - b'A' + 10) as f64,
            _ => return 0.0,
        };
        acc = acc * 16.0 + digit;
    }
    acc
}

#[must_use]
pub fn decode_abi_address(hex_opt: Option<&str>) -> Option<Address> {
    let raw = hex_opt?.trim();
    let clean = raw.strip_prefix("0x").unwrap_or(raw);
    if clean.len() < 40 {
        return None;
    }
    let last40 = &clean[clean.len() - 40..];
    Address::parse(&format!("0x{last40}")).ok()
}

#[must_use]
pub fn decode_abi_address_array(hex_opt: Option<&str>) -> Vec<Address> {
    let Some(raw) = hex_opt else {
        return Vec::new();
    };
    let clean = raw.trim().strip_prefix("0x").unwrap_or(raw.trim());
    if clean.len() < 128 {
        return Vec::new();
    }
    let offset_bytes = usize::from_str_radix(&clean[0..64], 16).unwrap_or(32);
    let len_pos = offset_bytes * 2;
    if clean.len() < len_pos + 64 {
        return Vec::new();
    }
    let count = usize::from_str_radix(&clean[len_pos..len_pos + 64], 16).unwrap_or(0);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let pos = len_pos + 64 + i * 64;
        if clean.len() < pos + 64 {
            break;
        }
        if let Some(addr) = decode_abi_address(Some(&format!("0x{}", &clean[pos..pos + 64]))) {
            out.push(addr);
        }
    }
    out
}

#[must_use]
pub fn decode_abi_string(hex_opt: Option<&str>) -> Option<String> {
    let clean = hex_opt?.trim().strip_prefix("0x")?;
    if clean.len() < 128 {
        return None;
    }
    let offset_bytes = usize::from_str_radix(&clean[0..64], 16).ok()?;
    let len_pos = offset_bytes * 2;
    if clean.len() < len_pos + 64 {
        return None;
    }
    let byte_len = usize::from_str_radix(&clean[len_pos..len_pos + 64], 16).ok()?;
    let data_pos = len_pos + 64;
    if byte_len == 0 || clean.len() < data_pos + byte_len * 2 {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..byte_len)
        .map(|i| u8::from_str_radix(&clean[data_pos + i * 2..data_pos + i * 2 + 2], 16).ok())
        .collect();
    String::from_utf8(bytes?).ok().map(|s| s.trim().to_string())
}

/// Encodes a batch of `(target_address_hex, calldata_hex)` into a single
/// `Multicall3.aggregate3((address,bool,bytes)[])` calldata hex string with `allowFailure = true`.
#[must_use]
pub fn encode_multicall3_aggregate3<S: AsRef<str>>(calls: &[(S, String)]) -> String {
    let mut encoded_elems: Vec<String> = Vec::with_capacity(calls.len());
    for (target, data) in calls {
        let target_clean = target
            .as_ref()
            .trim()
            .strip_prefix("0x")
            .unwrap_or(target.as_ref().trim())
            .to_ascii_lowercase();
        let data_clean = data
            .trim()
            .strip_prefix("0x")
            .unwrap_or(data.trim())
            .to_ascii_lowercase();
        let byte_len = data_clean.len() / 2;
        let padded_hex_len = byte_len.div_ceil(32) * 64;

        let mut elem = String::with_capacity(64 * 4 + padded_hex_len);
        elem.push_str(&format!("{target_clean:0>64}")); // address target
        elem.push_str(&pad_u256(1)); // bool allowFailure = true
        elem.push_str(&pad_u256(96)); // offset to bytes callData (3 * 32)
        elem.push_str(&pad_u256(byte_len as u64)); // bytes.length
        elem.push_str(&data_clean);
        for _ in data_clean.len()..padded_hex_len {
            elem.push('0');
        }
        encoded_elems.push(elem);
    }

    let sel = selector("aggregate3((address,bool,bytes)[])");
    let head_bytes = calls.len() * 32;
    let mut out = String::new();
    out.push_str(&sel);
    out.push_str(&pad_u256(32)); // offset to Call3[] array
    out.push_str(&pad_u256(calls.len() as u64)); // array length

    let mut cur_offset = head_bytes;
    for elem in &encoded_elems {
        out.push_str(&pad_u256(cur_offset as u64));
        cur_offset += elem.len() / 2;
    }
    for elem in encoded_elems {
        out.push_str(&elem);
    }
    out
}

/// Decodes the return hex of `Multicall3.aggregate3` (`(bool,bytes)[]`) into
/// `Vec<Option<String>>` (`Some("0x...")` on `success == true`, `None` on failure).
#[must_use]
pub fn decode_multicall3_aggregate3(
    hex_opt: Option<&str>,
    expected_len: usize,
) -> Option<Vec<Option<String>>> {
    let raw = hex_opt?.trim();
    let clean = raw.strip_prefix("0x").unwrap_or(raw);
    if clean.len() < 128 {
        return None;
    }
    let arr_offset_bytes = usize::from_str_radix(&clean[0..64], 16).ok()?;
    let arr_pos = arr_offset_bytes.checked_mul(2)?;
    if clean.len() < arr_pos + 64 {
        return None;
    }
    let count = usize::from_str_radix(&clean[arr_pos..arr_pos + 64], 16).ok()?;
    if count != expected_len {
        return None;
    }
    let elems_base = arr_pos + 64;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off_pos = elems_base + i * 64;
        if clean.len() < off_pos + 64 {
            return None;
        }
        let rel_bytes = usize::from_str_radix(&clean[off_pos..off_pos + 64], 16).ok()?;
        let elem_pos = elems_base + rel_bytes.checked_mul(2)?;
        if clean.len() < elem_pos + 128 {
            return None;
        }
        let success =
            u64::from_str_radix(&clean[elem_pos + 48..elem_pos + 64], 16).unwrap_or(0) != 0;
        let data_off_bytes =
            usize::from_str_radix(&clean[elem_pos + 64..elem_pos + 128], 16).ok()?;
        let data_len_pos = elem_pos + data_off_bytes.checked_mul(2)?;
        if clean.len() < data_len_pos + 64 {
            return None;
        }
        let data_byte_len =
            usize::from_str_radix(&clean[data_len_pos..data_len_pos + 64], 16).ok()?;
        let data_start = data_len_pos + 64;
        let data_end = data_start + data_byte_len.checked_mul(2)?;
        if clean.len() < data_end {
            return None;
        }
        if success {
            out.push(Some(format!("0x{}", &clean[data_start..data_end])));
        } else {
            out.push(None);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multicall3_encode_and_decode_roundtrip() {
        assert_eq!(selector("aggregate3((address,bool,bytes)[])"), "0x82ad56cb");
        let calls = vec![
            (SAERO_VE, selector("totalSupply()")),
            (LEAF_VOTER, selector("allocationCooldown()")),
        ];
        let encoded = encode_multicall3_aggregate3(&calls);
        assert!(encoded.starts_with("0x82ad56cb"));

        // Synthetic Result[]: [ (true, 0x00..2a), (false, 0x) ]
        let elem0 = format!(
            "{}{}{}{}",
            pad_u256(1),
            pad_u256(64),
            pad_u256(32),
            pad_u256(42)
        );
        let elem1 = format!("{}{}{}", pad_u256(0), pad_u256(64), pad_u256(0));
        let off0 = 64u64;
        let off1 = off0 + (elem0.len() / 2) as u64;
        let resp = format!(
            "0x{}{}{}{}{}{}",
            pad_u256(32),
            pad_u256(2),
            pad_u256(off0),
            pad_u256(off1),
            elem0,
            elem1
        );
        let decoded = decode_multicall3_aggregate3(Some(&resp), 2).unwrap();
        assert_eq!(decoded.len(), 2);
        assert_eq!(parse_u256_u64(decoded[0].as_deref()), 42);
        assert!(decoded[1].is_none());
    }

    #[test]
    fn selector_and_u256_codecs_match_evm_spec() {
        assert_eq!(selector("totalSupply()"), "0x18160ddd");
        assert_eq!(selector("balanceOf(address)"), "0x70a08231");
        assert_eq!(pad_u256(42), format!("{:064x}", 42));
        assert_eq!(
            parse_u256_u64(Some("0x0000000000000000000000000000002a")),
            42
        );
        assert!((parse_u256_f64(Some("0x0de0b6b3a7640000")) - 1e18).abs() < 1e6);
    }

    #[test]
    fn decode_address_and_array_handles_standard_abi_encoding() {
        let addr_hex = "0x000000000000000000000000833589fcd6edb6e08f4c7c32d4f71b54bda02913";
        let addr = decode_abi_address(Some(addr_hex)).unwrap();
        assert_eq!(addr.as_str(), "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913");
        assert_eq!(pad_addr(&addr), &addr_hex[2..]);

        let arr_hex = format!("0x{:064x}{:064x}{}", 32u64, 1u64, &addr_hex[2..]);
        let decoded = decode_abi_address_array(Some(&arr_hex));
        assert_eq!(decoded, vec![addr]);
    }
}
