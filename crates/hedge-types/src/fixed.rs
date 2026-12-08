use serde::{Deserialize, Serialize};
use std::fmt;
use std::ops::{Add, Neg, Sub};

/// Fixed-point scaling factor: 1.00000000 == 100_000_000 (1e8).
/// Using i64 with 1e8 scale safely represents values up to ~92.2 billion with 8 decimal places.
pub const SCALE_1E8: i64 = 100_000_000;

/// Basis points representation: 1 bp == 0.01%, 10_000 bps == 100.00%.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
pub struct Bps(pub i32);

impl Bps {
    pub const ZERO: Self = Self(0);
    pub const ONE_HUNDRED_PCT: Self = Self(10_000);

    #[inline]
    pub const fn new(v: i32) -> Self {
        Self(v)
    }

    #[inline]
    pub const fn raw(self) -> i32 {
        self.0
    }

    #[inline]
    pub const fn abs(self) -> Self {
        Self(self.0.saturating_abs())
    }

    #[inline]
    pub const fn saturating_add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }

    #[inline]
    pub const fn saturating_sub(self, rhs: Self) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }
}

impl Add for Bps {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self::Output {
        self.saturating_add(rhs)
    }
}

impl Sub for Bps {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self::Output {
        self.saturating_sub(rhs)
    }
}

impl Neg for Bps {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self::Output {
        Self(self.0.saturating_neg())
    }
}

impl fmt::Display for Bps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}bps", self.0)
    }
}

/// Deterministic 64-bit fixed-point number (scale = 1e8) for zero-allocation hot-path pricing.
/// Intermediate multiplications and divisions widen to i128 to prevent intermediate overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
pub struct FixedI64(pub i64);

impl FixedI64 {
    pub const ZERO: Self = Self(0);
    pub const ONE: Self = Self(SCALE_1E8);

    #[inline]
    pub const fn from_raw(raw: i64) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn from_int(val: i64) -> Self {
        Self(val.saturating_mul(SCALE_1E8))
    }

    /// Cold-path helper for deserializing human-readable config floats into fixed-point.
    #[inline]
    pub fn from_f64_lossy(val: f64) -> Self {
        if !val.is_finite() {
            return Self::ZERO;
        }
        let scaled = (val * (SCALE_1E8 as f64)).round();
        if scaled >= (i64::MAX as f64) {
            Self(i64::MAX)
        } else if scaled <= (i64::MIN as f64) {
            Self(i64::MIN)
        } else {
            Self(scaled as i64)
        }
    }

    #[inline]
    pub fn to_f64(self) -> f64 {
        (self.0 as f64) / (SCALE_1E8 as f64)
    }

    #[inline]
    pub const fn raw(self) -> i64 {
        self.0
    }

    #[inline]
    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn is_positive(self) -> bool {
        self.0 > 0
    }

    #[inline]
    pub const fn is_negative(self) -> bool {
        self.0 < 0
    }

    #[inline]
    pub const fn abs(self) -> Self {
        Self(self.0.saturating_abs())
    }

    #[inline]
    pub fn checked_mul_fixed(self, rhs: Self) -> Option<Self> {
        let prod = (self.0 as i128) * (rhs.0 as i128);
        let scaled = prod / (SCALE_1E8 as i128);
        i64::try_from(scaled).ok().map(Self)
    }

    #[inline]
    pub fn saturating_mul_fixed(self, rhs: Self) -> Self {
        let prod = (self.0 as i128) * (rhs.0 as i128);
        let scaled = prod / (SCALE_1E8 as i128);
        if scaled > (i64::MAX as i128) {
            Self(i64::MAX)
        } else if scaled < (i64::MIN as i128) {
            Self(i64::MIN)
        } else {
            Self(scaled as i64)
        }
    }

    #[inline]
    pub fn checked_div_fixed(self, rhs: Self) -> Option<Self> {
        if rhs.0 == 0 {
            return None;
        }
        let num = (self.0 as i128) * (SCALE_1E8 as i128);
        let quot = num / (rhs.0 as i128);
        i64::try_from(quot).ok().map(Self)
    }

    #[inline]
    pub fn apply_bps(self, bps: Bps) -> Self {
        let prod = (self.0 as i128) * (bps.0 as i128);
        let delta = prod / 10_000;
        let clamped = delta.clamp(i64::MIN as i128, i64::MAX as i128) as i64;
        Self(clamped)
    }

    /// Computes `(target - reference) / reference` expressed in basis points (10_000 == 100%).
    #[inline]
    pub fn relative_diff_bps(target: Self, reference: Self) -> Option<Bps> {
        if reference.0 <= 0 {
            return None;
        }
        let diff = (target.0 as i128) - (reference.0 as i128);
        let bps = (diff * 10_000) / (reference.0 as i128);
        let clamped = bps.clamp(i32::MIN as i128, i32::MAX as i128) as i32;
        Some(Bps(clamped))
    }

    #[inline]
    pub const fn min(self, other: Self) -> Self {
        if self.0 < other.0 {
            self
        } else {
            other
        }
    }

    #[inline]
    pub const fn max(self, other: Self) -> Self {
        if self.0 > other.0 {
            self
        } else {
            other
        }
    }
}

impl Add for FixedI64 {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self::Output {
        Self(self.0.saturating_add(rhs.0))
    }
}

impl Sub for FixedI64 {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self::Output {
        Self(self.0.saturating_sub(rhs.0))
    }
}

impl Neg for FixedI64 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self::Output {
        Self(self.0.saturating_neg())
    }
}

impl fmt::Display for FixedI64 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.8}", self.to_f64())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_point_mul_div_and_bps() {
        let price = FixedI64::from_f64_lossy(1050.50);
        let ratio = FixedI64::from_f64_lossy(0.5);
        let adjusted = price.saturating_mul_fixed(ratio);
        assert_eq!(adjusted, FixedI64::from_f64_lossy(525.25));

        let buy = FixedI64::from_int(100);
        let sell = FixedI64::from_f64_lossy(101.85);
        assert_eq!(FixedI64::relative_diff_bps(sell, buy), Some(Bps(185)));
    }
}
