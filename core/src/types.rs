use serde::{Deserialize, Serialize};
use std::fmt;

pub const DAY_SECS: i64 = 86_400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeError {
    InvalidAddress(String),
    InvalidUtcDay(String),
    BpsOutOfRange(u32),
}

impl fmt::Display for TypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAddress(raw) => write!(f, "invalid EVM address: '{raw}'"),
            Self::InvalidUtcDay(raw) => {
                write!(f, "invalid ISO UTC date (expected YYYY-MM-DD): '{raw}'")
            }
            Self::BpsOutOfRange(bps) => write!(f, "basis points out of range (0..=10000): {bps}"),
        }
    }
}

impl std::error::Error for TypeError {}

/// Canonical lowercase `0x`-prefixed 20-byte EVM address (validated at construction).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Address(String);

impl Address {
    pub fn parse(raw: &str) -> Result<Self, TypeError> {
        let trimmed = raw.trim();
        let hex = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
            .ok_or_else(|| TypeError::InvalidAddress(raw.to_string()))?;
        if hex.len() != 40 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(TypeError::InvalidAddress(raw.to_string()));
        }
        let lower = hex.to_ascii_lowercase();
        if lower.bytes().all(|b| b == b'0') {
            return Err(TypeError::InvalidAddress(raw.to_string()));
        }
        Ok(Self(format!("0x{lower}")))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Address {
    type Error = TypeError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<Address> for String {
    fn from(addr: Address) -> Self {
        addr.0
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

macro_rules! address_newtype {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Address);

        impl $name {
            pub fn parse(raw: &str) -> Result<Self, TypeError> {
                Address::parse(raw).map(Self)
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                self.0.as_str()
            }

            #[must_use]
            pub fn address(&self) -> &Address {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

address_newtype!(PoolId);
address_newtype!(GaugeId);
address_newtype!(TokenId);

/// Calendar UTC day represented as days since Unix epoch (`1970-01-01 = 0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct UtcDay(i32);

impl UtcDay {
    #[must_use]
    pub const fn from_unix_secs(ts: i64) -> Self {
        Self(ts.div_euclid(DAY_SECS) as i32)
    }

    #[must_use]
    pub const fn start_ts(self) -> i64 {
        (self.0 as i64) * DAY_SECS
    }

    #[must_use]
    pub const fn end_ts(self) -> i64 {
        (self.0 as i64 + 1) * DAY_SECS
    }

    #[must_use]
    pub const fn days_since_epoch(self) -> i32 {
        self.0
    }

    #[must_use]
    pub const fn next_day(self) -> Self {
        Self(self.0 + 1)
    }

    #[must_use]
    pub const fn add_days(self, delta: i32) -> Self {
        Self(self.0 + delta)
    }

    /// ISO weekday index (`0 = Monday .. 4 = Friday, 5 = Saturday, 6 = Sunday`).
    #[must_use]
    pub const fn weekday_mon0(self) -> u8 {
        // 1970-01-01 (day 0) was Thursday (3).
        (self.0 + 3).rem_euclid(7) as u8
    }

    #[must_use]
    pub const fn is_weekend(self) -> bool {
        self.weekday_mon0() >= 5
    }

    pub fn parse_iso(raw: &str) -> Result<Self, TypeError> {
        let mut parts = raw.trim().split('-');
        let (Some(y_str), Some(m_str), Some(d_str), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(TypeError::InvalidUtcDay(raw.to_string()));
        };
        if y_str.len() != 4 || m_str.len() != 2 || d_str.len() != 2 {
            return Err(TypeError::InvalidUtcDay(raw.to_string()));
        }
        let year: i32 = y_str
            .parse()
            .map_err(|_| TypeError::InvalidUtcDay(raw.to_string()))?;
        let month: u32 = m_str
            .parse()
            .map_err(|_| TypeError::InvalidUtcDay(raw.to_string()))?;
        let day: u32 = d_str
            .parse()
            .map_err(|_| TypeError::InvalidUtcDay(raw.to_string()))?;
        if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
            return Err(TypeError::InvalidUtcDay(raw.to_string()));
        }
        Ok(Self(days_from_civil(year, month, day)))
    }

    #[must_use]
    pub fn to_iso(self) -> String {
        let (y, m, d) = civil_from_days(self.0);
        format!("{y:04}-{m:02}-{d:02}")
    }
}

const fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

const fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
const fn days_from_civil(year: i32, month: u32, day: u32) -> i32 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u32;
    let m = month;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i32 - 719_468
}

/// Howard Hinnant's days-to-civil algorithm (inverse of `days_from_civil`).
const fn civil_from_days(days: i32) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i32 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}

/// Basis points (`0..=10_000`, where `10_000` = 100%).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Bps(u32);

impl Bps {
    pub const ZERO: Self = Self(0);

    pub fn new(raw: u32) -> Result<Self, TypeError> {
        if raw > 10_000 {
            return Err(TypeError::BpsOutOfRange(raw));
        }
        Ok(Self(raw))
    }

    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }

    #[must_use]
    pub fn as_fraction(self) -> f64 {
        f64::from(self.0) / 10_000.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_normalizes_checksum_and_rejects_zero_or_malformed() {
        let addr = Address::parse("0x16613524E02AD97EDFEF371BC883F2F5D6C480A5").unwrap();
        assert_eq!(addr.as_str(), "0x16613524e02ad97edfef371bc883f2f5d6c480a5");

        assert!(Address::parse("0x0000000000000000000000000000000000000000").is_err());
        assert!(Address::parse("16613524e02ad97edfef371bc883f2f5d6c480a5").is_err());
        assert!(Address::parse("0x1234").is_err());
        assert!(Address::parse("0xzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz").is_err());
    }

    #[test]
    fn utc_day_roundtrips_iso_dates_including_leap_years() {
        let d = UtcDay::parse_iso("2026-10-22").unwrap();
        assert_eq!(d.to_iso(), "2026-10-22");
        assert_eq!(d.start_ts(), 1_792_627_200);
        assert_eq!(d.end_ts(), 1_792_713_600);

        let leap = UtcDay::parse_iso("2024-02-29").unwrap();
        assert_eq!(leap.to_iso(), "2024-02-29");
        assert!(UtcDay::parse_iso("2026-02-29").is_err());
        assert!(UtcDay::parse_iso("2026-13-01").is_err());

        // Weekday checks: 2026-10-22 = Thu (3), 2026-12-12 = Sat (5), 2026-12-13 = Sun (6), 2026-12-14 = Mon (0)
        assert_eq!(UtcDay::parse_iso("2026-10-22").unwrap().weekday_mon0(), 3);
        assert!(!UtcDay::parse_iso("2026-10-22").unwrap().is_weekend());
        assert_eq!(UtcDay::parse_iso("2026-12-12").unwrap().weekday_mon0(), 5);
        assert!(UtcDay::parse_iso("2026-12-12").unwrap().is_weekend());
        assert_eq!(UtcDay::parse_iso("2026-12-13").unwrap().weekday_mon0(), 6);
        assert!(UtcDay::parse_iso("2026-12-13").unwrap().is_weekend());
        assert_eq!(UtcDay::parse_iso("2026-12-14").unwrap().weekday_mon0(), 0);
        assert!(!UtcDay::parse_iso("2026-12-14").unwrap().is_weekend());
    }

    #[test]
    fn bps_enforces_upper_bound() {
        assert_eq!(Bps::new(500).unwrap().as_fraction(), 0.05);
        assert_eq!(Bps::new(10_000).unwrap().as_fraction(), 1.0);
        assert!(Bps::new(10_001).is_err());
    }
}
