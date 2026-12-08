use serde::{Deserialize, Serialize};

/// Supported CEX and Perp DEX venues across `hedge-trading-open` and community playbooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VenueId {
    #[serde(alias = "bn")]
    Binance,
    Okx,
    #[serde(alias = "by")]
    Bybit,
    #[serde(alias = "bg")]
    Bitget,
    #[serde(alias = "gt")]
    Gate,
    #[serde(alias = "hl")]
    Hyperliquid,
    Lighter,
    Paradex,
    Backpack,
    #[serde(alias = "edgex")]
    EdgeX,
    Grvt,
    Variational,
    Aster,
}

impl VenueId {
    /// Tier-1 deep-liquidity venues safe to hold the long/profit leg on high-ADL-risk altcoins.
    /// Grounded in Astro post-mortem [408493]: place long leg on Binance/OKX native to avoid ADL wipeouts.
    #[inline]
    pub const fn is_tier1_deep_liquidity(self) -> bool {
        matches!(self, Self::Binance | Self::Okx)
    }

    #[inline]
    pub const fn is_perp_dex(self) -> bool {
        matches!(
            self,
            Self::Hyperliquid
                | Self::Lighter
                | Self::Paradex
                | Self::EdgeX
                | Self::Grvt
                | Self::Variational
                | Self::Aster
        )
    }
}

/// Execution routing channel distinguishing direct native exchange APIs from aggregated margin proxies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionRoute {
    /// Direct native venue REST/WebSocket connection (lowest latency, transparent ADL rules).
    #[default]
    Native,
    /// Gate CrossEx (`gc-*`) unified proxy pool: slower rebase updates (+10m lag), black-box ADL queue,
    /// and isolated-only margin on certain HL/Lighter markets ([394952], [397010], [398075]).
    #[serde(alias = "gc", alias = "gate_crossex")]
    GateCrossEx,
    /// Distinct Lighter broker/proxy API endpoint (`rh-lighter` != native `lighter` API [395603]).
    RhLighter,
}

/// Hyperliquid HIP-3 deployer sub-exchange selector (`aHlDex` / `aEffectiveHlDex`).
/// Grounded in Astro [394657], [399320]:
/// - `Xyz` (`trade.xyz`): share-price perp without share-count concept; immune to secondary share dilution.
/// - `Io`: market-cap / share-count valuation perp; tracks SEC 424B4 total issued share updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HlSubDex {
    #[default]
    #[serde(alias = "perp", alias = "")]
    Main,
    Xyz,
    Io,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarginMode {
    #[default]
    Cross,
    Isolated,
}

/// Real-time symbol trading state machine tracked per leg.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TradingStatus {
    #[default]
    Trading,
    /// Exchange maintenance or corporate action halt (e.g., Bitget/Gate/Bybit split halt [396006], [396980]).
    Halted,
    /// Pre-open or post-halt auction break.
    AuctionBreak,
    /// Binance `-4517`: "Symbol is under position risk control, only reduce-only order is allowed" ([395939]).
    ReduceOnlyRiskControl,
    /// Venue oracle circuit breaker blocking new position openings (e.g., HL/OKX spike block [398803], [398868]).
    OracleProtected,
}

impl TradingStatus {
    #[inline]
    pub const fn allows_new_open(self) -> bool {
        matches!(self, Self::Trading)
    }

    #[inline]
    pub const fn allows_reduce_only_close(self) -> bool {
        matches!(self, Self::Trading | Self::ReduceOnlyRiskControl)
    }
}

/// Tracks whether the desired leverage was explicitly acknowledged by the venue before card activation.
/// Prevents the fatal Gate halt bug where `set_leverage` failed and silently fell back to 100x ([396963]-[396995]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LeverageReadbackState {
    #[default]
    Unconfirmed,
    FailedFallbackDefault {
        exchange_default_x100: u32,
    },
    Confirmed {
        /// Leverage multiplied by 100 (e.g., 3.00x -> 300, 4.50x -> 450).
        actual_x100: u32,
        confirmed_at_ns: u64,
    },
}
