use crate::fixed::{Bps, FixedI64};
use crate::venue::{ExecutionRoute, HlSubDex, LeverageReadbackState, MarginMode, VenueId};
use serde::{Deserialize, Serialize};

/// Arbitrage pair structure matching `ASTRO-QUICK-COPY` `"type": "FF" | "SF"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ArbitragePairType {
    /// Perp-vs-Perp cross-exchange hedge (`"FF"`).
    #[default]
    #[serde(rename = "FF")]
    FutFut,
    /// Spot-vs-Perp carry/basis hedge (`"SF"` — auto-disabled during bridge/hack index divergence [398729]).
    #[serde(rename = "SF")]
    SpotFut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LegIndex {
    LegA,
    LegB,
}

impl LegIndex {
    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::LegA => Self::LegB,
            Self::LegB => Self::LegA,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Buy => Self::Sell,
            Self::Sell => Self::Buy,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderType {
    Limit,
    Market,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeInForce {
    /// Strict Maker-only (rejects rather than crossing book).
    PostOnly,
    Gtc,
    /// Immediate-Or-Cancel with price cap (mandatory during news spikes to prevent single-leg limit hangs [398828]).
    Ioc,
    Fok,
}

/// Dynamic execution regime selected by strategy and market volatility guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionRegime {
    /// Normal regime: Post-Only Maker on low/negative-fee venue + pre-signed Taker hedge on deep venue.
    #[default]
    PassiveMakerTaker,
    /// High-volatility / breaking-news regime: dual price-capped IOC legs to prevent single-leg exposure ([398843]).
    AggressiveDualIoc,
    /// Funding-tampered regime (`ASTER` cap cut to 0.1%): disables hold-to-convergence, runs <=3x gradient waves ([395152]).
    GridWaveOnly,
    /// Emergency unwind / corporate action pre-market announcement escape ([394403]).
    ReduceOnlyExit,
}

/// Pre-probed order permission capabilities for a venue symbol.
/// Catches OKX's asymmetric "market-buy allowed, market-sell disabled" trap ([398452]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VenueCapabilities {
    pub allow_market_buy: bool,
    pub allow_market_sell: bool,
    pub allow_ioc: bool,
    pub allow_post_only: bool,
    pub margin_mode: MarginMode,
}

impl Default for VenueCapabilities {
    fn default() -> Self {
        Self {
            allow_market_buy: true,
            allow_market_sell: true,
            allow_ioc: true,
            allow_post_only: true,
            margin_mode: MarginMode::Cross,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegEndpoint {
    pub venue: VenueId,
    pub route: ExecutionRoute,
    pub sub_dex: HlSubDex,
    /// Signed fee in bps: negative means Maker rebate (e.g., Gate MM `-1` or `-1.5` bps [1251]).
    pub fee_maker_bps: Bps,
    pub fee_taker_bps: Bps,
}

/// Arbitrage card configuration backward-compatible with `ASTRO-QUICK-COPY` JSON
/// and enriched with strict Rust pre-trade risk parameters.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DualLegCardConfig {
    #[serde(default = "default_card_id")]
    pub card_id: String,
    #[serde(rename = "type")]
    pub pair_type: ArbitragePairType,
    pub name: String,
    pub buy_ex: VenueId,
    pub sell_ex: VenueId,
    #[serde(default)]
    pub a_hl_dex: HlSubDex,
    #[serde(default)]
    pub a_effective_hl_dex: HlSubDex,
    #[serde(default)]
    pub buy_route: ExecutionRoute,
    #[serde(default)]
    pub sell_route: ExecutionRoute,
    #[serde(default = "default_multiplier")]
    pub buy_price_multiplier: f64,
    #[serde(default = "default_multiplier")]
    pub sell_price_multiplier: f64,
    /// Maximum allowed leverage * 100 (e.g., 400 == 4.00x).
    #[serde(default = "default_max_leverage_x100")]
    pub max_leverage_x100: u32,
    /// Minimum net expected value in bps after VWAP slippage, bilateral fees, and funding carry.
    #[serde(default = "default_min_net_ev_bps")]
    pub min_net_ev_bps: i32,
    /// Auto-freeze nominal spread ceiling in bps (default 8000 == 80%, matching >80-100% bot shield [396737]).
    #[serde(default = "default_max_nominal_spread_bps")]
    pub max_nominal_spread_bps: i32,
    /// Maximum tolerated cross-venue index price divergence in bps (blocks EVAA/ACE broken-bridge traps [408466]).
    #[serde(default = "default_max_index_divergence_bps")]
    pub max_index_divergence_bps: i32,
    #[serde(default = "default_min_oi_usd")]
    pub min_open_interest_usd: f64,
    #[serde(default = "default_max_book_staleness_ms")]
    pub max_book_staleness_ms: u64,
    #[serde(default)]
    pub is_rwa_corporate_action: bool,
    #[serde(default)]
    pub is_high_adl_risk_altcoin: bool,
}

fn default_card_id() -> String {
    "astro_imported_card".to_string()
}
fn default_multiplier() -> f64 {
    1.0
}
fn default_max_leverage_x100() -> u32 {
    300
}
fn default_min_net_ev_bps() -> i32 {
    25
}
fn default_max_nominal_spread_bps() -> i32 {
    8_000
}
fn default_max_index_divergence_bps() -> i32 {
    150
}
fn default_min_oi_usd() -> f64 {
    250_000.0
}
fn default_max_book_staleness_ms() -> u64 {
    1_500
}

impl DualLegCardConfig {
    #[inline]
    pub fn effective_hl_sub_dex(&self) -> HlSubDex {
        if self.a_effective_hl_dex != HlSubDex::Main {
            self.a_effective_hl_dex
        } else {
            self.a_hl_dex
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairMetadata {
    pub symbol_id: u32,
    pub symbol_name: String,
    pub pair_type: ArbitragePairType,
    pub tick_size: FixedI64,
    pub lot_size: FixedI64,
    pub leg_a: LegEndpoint,
    pub leg_b: LegEndpoint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SingleLegOrderIntent {
    pub client_order_id: u64,
    pub leg: LegIndex,
    pub side: Side,
    pub order_type: OrderType,
    pub tif: TimeInForce,
    pub limit_price: FixedI64,
    pub qty: FixedI64,
    pub reduce_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DualLegOrderIntent {
    pub intent_id: u64,
    pub regime: ExecutionRegime,
    /// Primary leg (LegA = buy side in standard convergence, or Maker quoting leg).
    pub leg_a_side: Side,
    pub leg_a_tif: TimeInForce,
    pub leg_a_price: FixedI64,
    /// Secondary hedge leg (LegB = sell side in standard convergence, or Taker hedge leg).
    pub leg_b_side: Side,
    pub leg_b_tif: TimeInForce,
    pub leg_b_price: FixedI64,
    /// Economic normalized target quantity per leg.
    pub target_qty: FixedI64,
    /// Expected holding duration in seconds for funding carry deduction (e.g., 3600s for T-1h dividend entry).
    pub expected_hold_secs: u32,
    pub reduce_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderExecStatus {
    Accepted,
    PartiallyFilled,
    Filled,
    Canceled,
    Rejected { venue_error_code: i32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderEvent {
    pub client_order_id: u64,
    pub leg: LegIndex,
    pub side: Side,
    pub status: OrderExecStatus,
    pub last_fill_price: FixedI64,
    pub last_fill_qty: FixedI64,
    pub cum_filled_qty: FixedI64,
    pub remaining_qty: FixedI64,
    pub reduce_only: bool,
    pub recv_ts_ns: u64,
}

/// Real-time margin, position, and readback state per leg in memory.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct LegAccountState {
    pub signed_position_qty: FixedI64,
    pub avg_entry_price: FixedI64,
    pub available_margin_usd: FixedI64,
    /// Isolated margin buffer ratio in bps (critical for `gc-hl` / `gc-lighter` isolated positions [398075]).
    pub isolated_margin_buffer_bps: Bps,
    pub leverage_readback: LeverageReadbackState,
    pub capabilities: VenueCapabilities,
}

/// Read-only portfolio & net-delta snapshot passed to `StrategyCore` and `SevenGatePreTradeGuard`.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct PortfolioView {
    pub leg_a: LegAccountState,
    pub leg_b: LegAccountState,
    /// Unhedged directional exposure notional in USD.
    pub net_delta_usd: FixedI64,
    /// Timestamp when `net_delta_usd` first became non-zero (drives 1500ms hard hedge timeout fuse [1431]).
    pub unhedged_since_ns: Option<u64>,
    pub realized_pnl_usd: FixedI64,
    pub peak_equity_usd: FixedI64,
    pub current_equity_usd: FixedI64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_astro_quick_copy_json_directly() {
        let raw_json = r#"{
            "type": "FF",
            "name": "SKHYNIX",
            "buyEx": "hl",
            "sellEx": "binance",
            "aHlDex": "xyz",
            "aEffectiveHlDex": "xyz"
        }"#;
        let card: DualLegCardConfig = serde_json::from_str(raw_json).expect("valid ASTRO-QUICK-COPY");
        assert_eq!(card.pair_type, ArbitragePairType::FutFut);
        assert_eq!(card.buy_ex, VenueId::Hyperliquid);
        assert_eq!(card.sell_ex, VenueId::Binance);
        assert_eq!(card.effective_hl_sub_dex(), HlSubDex::Xyz);
        assert_eq!(card.max_leverage_x100, 300);
    }
}
