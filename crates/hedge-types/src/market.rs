use crate::fixed::{Bps, FixedI64};
use crate::venue::{HlSubDex, TradingStatus, VenueId};
use serde::{Deserialize, Serialize};

/// Fixed stack-allocated depth per book side (zero heap allocations on WebSocket L2 ticks).
pub const MAX_L2_DEPTH: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PriceLevel {
    pub price: FixedI64,
    pub qty: FixedI64,
}

/// Result of walking the L2 orderbook for a target order quantity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VwapQuote {
    pub vwap_price: FixedI64,
    pub filled_qty: FixedI64,
    pub worst_price: FixedI64,
    pub slippage_from_top_bps: Bps,
}

/// Cache-friendly stack-allocated L2 orderbook snapshot with sequence tracking.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct L2BookSnapshot {
    pub venue: VenueId,
    pub sub_dex: HlSubDex,
    pub symbol_id: u32,
    pub seq_id: u64,
    pub exchange_ts_ns: u64,
    pub local_recv_ts_ns: u64,
    pub status: TradingStatus,
    pub bids: [PriceLevel; MAX_L2_DEPTH],
    pub bid_len: usize,
    pub asks: [PriceLevel; MAX_L2_DEPTH],
    pub ask_len: usize,
}

impl Default for L2BookSnapshot {
    fn default() -> Self {
        Self {
            venue: VenueId::Binance,
            sub_dex: HlSubDex::Main,
            symbol_id: 0,
            seq_id: 0,
            exchange_ts_ns: 0,
            local_recv_ts_ns: 0,
            status: TradingStatus::Trading,
            bids: [PriceLevel::default(); MAX_L2_DEPTH],
            bid_len: 0,
            asks: [PriceLevel::default(); MAX_L2_DEPTH],
            ask_len: 0,
        }
    }
}

impl L2BookSnapshot {
    #[inline]
    pub fn best_bid(&self) -> Option<PriceLevel> {
        if self.bid_len > 0 && self.bids[0].price.is_positive() && self.bids[0].qty.is_positive() {
            Some(self.bids[0])
        } else {
            None
        }
    }

    #[inline]
    pub fn best_ask(&self) -> Option<PriceLevel> {
        if self.ask_len > 0 && self.asks[0].price.is_positive() && self.asks[0].qty.is_positive() {
            Some(self.asks[0])
        } else {
            None
        }
    }

    #[inline]
    pub fn mid_price(&self) -> Option<FixedI64> {
        let bid = self.best_bid()?.price;
        let ask = self.best_ask()?.price;
        Some(FixedI64::from_raw((bid.raw() / 2) + (ask.raw() / 2)))
    }

    /// Walks the ask side to compute executable VWAP buy price for `target_qty`.
    /// Returns `None` if visible L2 depth cannot fill `target_qty` (preventing shallow-book traps like COST [398129]).
    pub fn vwap_buy(&self, target_qty: FixedI64) -> Option<VwapQuote> {
        Self::walk_levels(&self.asks[..self.ask_len.min(MAX_L2_DEPTH)], target_qty, true)
    }

    /// Walks the bid side to compute executable VWAP sell price for `target_qty`.
    pub fn vwap_sell(&self, target_qty: FixedI64) -> Option<VwapQuote> {
        Self::walk_levels(&self.bids[..self.bid_len.min(MAX_L2_DEPTH)], target_qty, false)
    }

    fn walk_levels(levels: &[PriceLevel], target_qty: FixedI64, is_buy: bool) -> Option<VwapQuote> {
        if !target_qty.is_positive() || levels.is_empty() {
            return None;
        }
        let top_price = levels[0].price;
        if !top_price.is_positive() {
            return None;
        }

        let mut remaining_raw = target_qty.raw() as i128;
        let mut notional_sum: i128 = 0;
        let mut worst_price = top_price;

        for lvl in levels {
            if !lvl.price.is_positive() || !lvl.qty.is_positive() {
                continue;
            }
            let avail = lvl.qty.raw() as i128;
            let take = remaining_raw.min(avail);
            notional_sum += take * (lvl.price.raw() as i128);
            worst_price = lvl.price;
            remaining_raw -= take;
            if remaining_raw == 0 {
                break;
            }
        }

        if remaining_raw > 0 {
            return None;
        }

        let vwap_raw = (notional_sum / (target_qty.raw() as i128)) as i64;
        let vwap_price = FixedI64::from_raw(vwap_raw);
        let raw_diff = FixedI64::relative_diff_bps(vwap_price, top_price)?.raw();
        let slippage_bps = if is_buy {
            Bps(raw_diff.max(0))
        } else {
            Bps((-raw_diff).max(0))
        };

        Some(VwapQuote {
            vwap_price,
            filled_qty: target_qty,
            worst_price,
            slippage_from_top_bps: slippage_bps,
        })
    }
}

/// Real-time index, mark, open interest, and microstructure toxicity metrics for a symbol leg.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct IndexSnapshot {
    pub index_price: FixedI64,
    pub mark_price: FixedI64,
    pub open_interest_usd: FixedI64,
    /// Realized short-window volatility in basis points (drives MM spread widening / dual-IOC switch [1343]).
    pub short_volatility_bps: Bps,
    /// Signed order-flow / trade imbalance in [-10_000, +10_000] bps (toxic flow indicator [1413]).
    pub trade_imbalance_bps: Bps,
    pub updated_at_ns: u64,
}

/// Live funding rate and formula parameters for tamper detection ([394779], [395819]).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct FundingSnapshot {
    pub current_rate_bps: Bps,
    pub predicted_next_rate_bps: Bps,
    pub rate_cap_bps: Bps,
    pub interval_secs: u32,
    pub base_rate_bps: Bps,
    pub damper_bps: Bps,
    pub next_settlement_ts_ns: u64,
}

/// Expected baseline funding parameters for a venue contract.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct FundingBaseline {
    pub expected_cap_bps: Bps,
    pub expected_interval_secs: u32,
    pub expected_base_rate_bps: Bps,
    pub expected_damper_bps: Bps,
}

/// OKX API `dividensize` corporate action state ([398365], [398368], [398413]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OkxDividendSize {
    #[default]
    None,
    /// `PENDING / UPCOMING` before threshold lock.
    PendingUpcoming,
    /// `SMALL / SCHEDULED`: dividend < 3% of close price -> OKX skips price adjustment & payout.
    SmallExemptBelow3Pct,
    /// Dividend >= 3% -> OKX executes corporate action adjustment.
    LargeScheduled {
        dividend_bps: Bps,
    },
}

/// Corporate action & share-count metadata attached to a venue leg.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CorporateActionNotice {
    /// Price scaling multiplier (e.g., BITO 2-for-1 reverse split on BN -> `0.5` [395918]).
    pub split_price_multiplier: FixedI64,
    /// Quantity scaling multiplier (reciprocal of price multiplier, e.g., `2.0`).
    pub split_qty_multiplier: FixedI64,
    /// For `HlSubDex::Io` valuation-cap contracts: latest SEC 424B4 share count (e.g., `17.615235684` billion [395841]).
    pub io_latest_shares: Option<FixedI64>,
    /// Reference share count currently priced by the counterparty or prior prospectus (e.g., `17.498` billion [394618]).
    pub io_reference_shares: Option<FixedI64>,
    pub okx_dividend_size: OkxDividendSize,
    /// Scheduled special dividend yield in bps on this venue (e.g., COST 272 bps, SKHYNIX 180 bps).
    pub upcoming_dividend_bps: Bps,
    /// Exact UTC+8 aligned dividend cut timestamp in nanoseconds (BN/BG 09:00 vs Gate 16:00 [399073], [399141]).
    pub dividend_settlement_ts_ns: Option<u64>,
    /// Pre-market rebase/delisting announcement flag: triggers immediate exit-first mode ([394403]).
    pub pre_market_rebase_announced: bool,
}

impl Default for CorporateActionNotice {
    fn default() -> Self {
        Self {
            split_price_multiplier: FixedI64::ONE,
            split_qty_multiplier: FixedI64::ONE,
            io_latest_shares: None,
            io_reference_shares: None,
            okx_dividend_size: OkxDividendSize::None,
            upcoming_dividend_bps: Bps::ZERO,
            dividend_settlement_ts_ns: None,
            pre_market_rebase_announced: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NormalizedSpreadView {
    pub norm_buy_vwap: FixedI64,
    pub norm_sell_vwap: FixedI64,
    pub raw_nominal_spread_bps: Bps,
    pub normalized_gross_spread_bps: Bps,
    /// True if raw nominal spread jumped beyond threshold without an explicit split multiplier configured.
    pub unconfigured_split_suspected: bool,
}

/// Normalizes prices across stock splits, reverse splits, and Hyperliquid `xyz` vs `io` share dilution.
pub struct ScaleAndSubDexNormalizer;

impl ScaleAndSubDexNormalizer {
    /// Adjusts a raw executable price into comparable economic per-share units.
    pub fn normalize_price(
        raw_price: FixedI64,
        sub_dex: HlSubDex,
        corp: &CorporateActionNotice,
    ) -> Option<FixedI64> {
        let mut p = raw_price.checked_mul_fixed(corp.split_price_multiplier)?;

        // Only Hyperliquid `io` tracks market-cap / share-count dilution; `xyz` has no share-count concept ([394657]).
        if sub_dex == HlSubDex::Io {
            if let (Some(latest), Some(reference)) = (corp.io_latest_shares, corp.io_reference_shares) {
                if latest.is_positive() && reference.is_positive() {
                    let dilution_ratio = latest.checked_div_fixed(reference)?;
                    p = p.checked_mul_fixed(dilution_ratio)?;
                }
            }
        }
        Some(p)
    }

    /// Evaluates both raw and normalized spread, flagging unconfigured >80% (`max_nominal_spread_bps`) jumps
    /// so the bot never blindly shorts a 2-for-1 reverse split like the losing BITO bots ([395889], [396737]).
    pub fn evaluate_spread(
        raw_buy_vwap: FixedI64,
        buy_sub_dex: HlSubDex,
        buy_corp: &CorporateActionNotice,
        raw_sell_vwap: FixedI64,
        sell_sub_dex: HlSubDex,
        sell_corp: &CorporateActionNotice,
        max_nominal_spread_bps: Bps,
    ) -> Option<NormalizedSpreadView> {
        let raw_nominal_spread_bps = FixedI64::relative_diff_bps(raw_sell_vwap, raw_buy_vwap)?;
        let norm_buy_vwap = Self::normalize_price(raw_buy_vwap, buy_sub_dex, buy_corp)?;
        let norm_sell_vwap = Self::normalize_price(raw_sell_vwap, sell_sub_dex, sell_corp)?;
        let normalized_gross_spread_bps = FixedI64::relative_diff_bps(norm_sell_vwap, norm_buy_vwap)?;

        let no_split_configured = buy_corp.split_price_multiplier == FixedI64::ONE
            && sell_corp.split_price_multiplier == FixedI64::ONE;
        let unconfigured_split_suspected =
            no_split_configured && raw_nominal_spread_bps.abs() > max_nominal_spread_bps;

        Some(NormalizedSpreadView {
            norm_buy_vwap,
            norm_sell_vwap,
            raw_nominal_spread_bps,
            normalized_gross_spread_bps,
            unconfigured_split_suspected,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vwap_depth_walk_detects_slippage_and_insufficient_depth() {
        let mut book = L2BookSnapshot::default();
        book.asks[0] = PriceLevel {
            price: FixedI64::from_int(100),
            qty: FixedI64::from_int(2),
        };
        book.asks[1] = PriceLevel {
            price: FixedI64::from_int(102),
            qty: FixedI64::from_int(2),
        };
        book.ask_len = 2;

        let q = book.vwap_buy(FixedI64::from_int(4)).expect("enough depth");
        assert_eq!(q.vwap_price, FixedI64::from_int(101));
        assert_eq!(q.slippage_from_top_bps, Bps(100));

        // Requesting 5 units on a 4-unit book must return None
        assert!(book.vwap_buy(FixedI64::from_int(5)).is_none());
    }

    #[test]
    fn bito_reverse_split_blocks_unconfigured_bot_and_allows_configured_harvest() {
        // BITO 2-for-1: Binance already doubled to $16.00, Bitget still at $8.50 (BN underpriced vs 2*8.0=16, or BG overpriced at 8.50)
        let raw_bg_buy = FixedI64::from_f64_lossy(7.80);
        let raw_bn_sell = FixedI64::from_f64_lossy(16.00);

        let default_corp = CorporateActionNotice::default();
        let unconfigured = ScaleAndSubDexNormalizer::evaluate_spread(
            raw_bg_buy,
            HlSubDex::Main,
            &default_corp,
            raw_bn_sell,
            HlSubDex::Main,
            &default_corp,
            Bps(8_000),
        )
        .unwrap();
        assert!(unconfigured.unconfigured_split_suspected);

        // Configure 0.5 multiplier on BN sell leg -> normalized BN price = $8.00 vs BG $7.80 -> +256 bps true spread!
        let bn_corp = CorporateActionNotice {
            split_price_multiplier: FixedI64::from_f64_lossy(0.5),
            split_qty_multiplier: FixedI64::from_int(2),
            ..Default::default()
        };
        let configured = ScaleAndSubDexNormalizer::evaluate_spread(
            raw_bg_buy,
            HlSubDex::Main,
            &default_corp,
            raw_bn_sell,
            HlSubDex::Main,
            &bn_corp,
            Bps(8_000),
        )
        .unwrap();
        assert!(!configured.unconfigured_split_suspected);
        assert_eq!(configured.norm_sell_vwap, FixedI64::from_int(8));
        assert_eq!(configured.normalized_gross_spread_bps, Bps(256));
    }
}
