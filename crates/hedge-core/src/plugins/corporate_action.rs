use crate::action::{ActionBuffer, AlertTopic, EngineAction};
use crate::trait_def::{StrategyCore, StrategyError, TickContext};
use hedge_types::{
    Bps, CorporateActionNotice, DualLegOrderIntent, ExecutionRegime, FixedI64, LegIndex,
    OkxDividendSize, OrderEvent, PairMetadata, PortfolioView, ScaleAndSubDexNormalizer, Side,
    TimeInForce,
};
use serde::{Deserialize, Serialize};

/// Configuration for `CorporateActionCore`:
/// Distills RWA/stock-perp split harvesting (BITO/SNDK), pre-IPO 424B4 `io` dilution (ANT/ANTH),
/// and T-1h special dividend / cross-venue payout lag windows (COST/SKHYNIX).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorporateActionConfig {
    pub order_qty: FixedI64,
    pub min_entry_spread_bps: Bps,
    pub max_unconfigured_spread_bps: Bps,
    /// Only enter dividend capture within `dividend_entry_lead_secs` before cut (default 3600s == T-1h [398410]).
    pub dividend_entry_lead_secs: u64,
    /// Volatility threshold in bps switching execution from Maker-Taker to Dual-IOC ([398828]).
    pub dual_ioc_volatility_threshold_bps: Bps,
}

impl Default for CorporateActionConfig {
    fn default() -> Self {
        Self {
            order_qty: FixedI64::from_int(10),
            min_entry_spread_bps: Bps(45),
            max_unconfigured_spread_bps: Bps(8_000),
            dividend_entry_lead_secs: 3_600,
            dual_ioc_volatility_threshold_bps: Bps(120),
        }
    }
}

pub struct CorporateActionCore {
    cfg: CorporateActionConfig,
    next_intent_id: u64,
    frozen: bool,
}

impl CorporateActionCore {
    fn is_within_dividend_window(&self, now_ns: u64, corp_a: &CorporateActionNotice, corp_b: &CorporateActionNotice) -> bool {
        let lead_ns = self.cfg.dividend_entry_lead_secs.saturating_mul(1_000_000_000);
        // Case 1: LegA pays dividend soon while LegB is OKX `SmallExemptBelow3Pct` or non-paying ([398368], [398410])
        if let Some(cut_a) = corp_a.dividend_settlement_ts_ns {
            if corp_a.upcoming_dividend_bps.raw() > 0
                && (corp_b.okx_dividend_size == OkxDividendSize::SmallExemptBelow3Pct
                    || corp_b.upcoming_dividend_bps.raw() == 0)
                && now_ns <= cut_a
                && cut_a.saturating_sub(now_ns) <= lead_ns
            {
                return true;
            }
        }
        false
    }
}

impl StrategyCore for CorporateActionCore {
    type Config = CorporateActionConfig;

    fn name(&self) -> &'static str {
        "CorporateActionCore"
    }

    fn init(cfg: Self::Config, _meta: &PairMetadata) -> Result<Self, StrategyError> {
        if !cfg.order_qty.is_positive() {
            return Err(StrategyError::InvalidConfig("order_qty must be positive"));
        }
        Ok(Self {
            cfg,
            next_intent_id: 1,
            frozen: false,
        })
    }

    fn on_book_tick(&mut self, ctx: &TickContext<'_>, out: &mut ActionBuffer) {
        if self.frozen {
            return;
        }

        // Rule [394403]: Pre-market rebase/delisting announcement -> escape immediately, never hold!
        if ctx.corp_a.pre_market_rebase_announced || ctx.corp_b.pre_market_rebase_announced {
            out.push(EngineAction::CancelAllBothLegs);
            out.push(EngineAction::SwitchRegime {
                new_regime: ExecutionRegime::ReduceOnlyExit,
            });
            out.push(EngineAction::FreezePair {
                topic: AlertTopic::PreMarketRebaseEscape,
            });
            self.frozen = true;
            return;
        }

        let (Some(buy_vwap), Some(sell_vwap)) = (
            ctx.book_a.vwap_buy(self.cfg.order_qty),
            ctx.book_b.vwap_sell(self.cfg.order_qty),
        ) else {
            return;
        };

        let Some(spread_view) = ScaleAndSubDexNormalizer::evaluate_spread(
            buy_vwap.vwap_price,
            ctx.meta.leg_a.sub_dex,
            ctx.corp_a,
            sell_vwap.vwap_price,
            ctx.meta.leg_b.sub_dex,
            ctx.corp_b,
            self.cfg.max_unconfigured_spread_bps,
        ) else {
            return;
        };

        // Rule [395889], [396737]: Auto-freeze >80% nominal jump when no split coefficient is configured.
        if spread_view.unconfigured_split_suspected {
            out.push(EngineAction::CancelAllBothLegs);
            out.push(EngineAction::FreezePair {
                topic: AlertTopic::UnconfiguredSplitFreeze,
            });
            self.frozen = true;
            return;
        }

        // Block early dividend front-running > T-1h to prevent multi-day funding bleed ([398372], [399348]).
        let has_pending_dividend =
            ctx.corp_a.upcoming_dividend_bps.raw() > 0 || ctx.corp_b.upcoming_dividend_bps.raw() > 0;
        let dividend_bonus_bps = if has_pending_dividend {
            if !self.is_within_dividend_window(ctx.now_ns, ctx.corp_a, ctx.corp_b) {
                return;
            }
            ctx.corp_a.upcoming_dividend_bps - ctx.corp_b.upcoming_dividend_bps
        } else {
            Bps::ZERO
        };

        let effective_edge_bps = spread_view.normalized_gross_spread_bps + dividend_bonus_bps;
        if effective_edge_bps < self.cfg.min_entry_spread_bps {
            return;
        }

        let high_vol = ctx.index_a.short_volatility_bps >= self.cfg.dual_ioc_volatility_threshold_bps
            || ctx.index_b.short_volatility_bps >= self.cfg.dual_ioc_volatility_threshold_bps;

        let (regime, leg_a_tif) = if high_vol {
            (ExecutionRegime::AggressiveDualIoc, TimeInForce::Ioc)
        } else {
            (ExecutionRegime::PassiveMakerTaker, TimeInForce::PostOnly)
        };

        let intent_id = self.next_intent_id;
        self.next_intent_id += 1;

        out.push(EngineAction::SubmitDualLeg(DualLegOrderIntent {
            intent_id,
            regime,
            leg_a_side: Side::Buy,
            leg_a_tif,
            leg_a_price: buy_vwap.worst_price,
            leg_b_side: Side::Sell,
            leg_b_tif: TimeInForce::Ioc,
            leg_b_price: sell_vwap.worst_price,
            target_qty: self.cfg.order_qty,
            expected_hold_secs: if has_pending_dividend { 3_600 } else { 900 },
            reduce_only: false,
        }));
    }

    fn on_order_event(&mut self, _ev: &OrderEvent, _portfolio: &PortfolioView, _out: &mut ActionBuffer) {}

    fn on_corporate_action(
        &mut self,
        _leg: LegIndex,
        notice: &CorporateActionNotice,
        _portfolio: &PortfolioView,
        out: &mut ActionBuffer,
    ) {
        if notice.pre_market_rebase_announced && !self.frozen {
            out.push(EngineAction::CancelAllBothLegs);
            out.push(EngineAction::FreezePair {
                topic: AlertTopic::PreMarketRebaseEscape,
            });
            self.frozen = true;
        }
    }
}
