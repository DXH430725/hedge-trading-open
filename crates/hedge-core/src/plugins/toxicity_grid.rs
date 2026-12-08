use crate::action::{ActionBuffer, AlertTopic, EngineAction};
use crate::trait_def::{StrategyCore, StrategyError, TickContext};
use hedge_types::{
    Bps, DualLegOrderIntent, ExecutionRegime, FixedI64, FundingSnapshot, LegIndex, OrderEvent,
    PairMetadata, PortfolioView, Side, TimeInForce,
};
use serde::{Deserialize, Serialize};

/// Configuration for `ToxicityGuardedGridCore`:
/// Combines Astro's low-leverage gradient wave scalping (`ASTER` [395152]) with 2 SIGMA's MM laws:
/// 1. Queue-position preservation tolerance (`queue_hold_tolerance_bps` [1272]);
/// 2. Adaptive spread widening & full quote pull under toxic flow / high short-term volatility ([1307], [1343]);
/// 3. `quickbrake` drawdown circuit breaker ([2510]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToxicityGridConfig {
    pub slice_qty: FixedI64,
    pub base_grid_step_bps: Bps,
    /// Minimum fair-value move in bps required before canceling & replacing a resting Maker quote
    /// so queue priority is preserved against minor noise ([1272]).
    pub queue_hold_tolerance_bps: Bps,
    /// Trade imbalance threshold in bps triggering protective quote pull ([1413]).
    pub toxic_imbalance_pull_bps: Bps,
    /// Short-window volatility threshold in bps triggering spread widening (`2x` step) ([1343]).
    pub high_vol_widen_bps: Bps,
    /// Hard volatility ceiling in bps triggering immediate full quote withdrawal ([1307]).
    pub extreme_vol_pull_bps: Bps,
    /// Portfolio drawdown limit in bps triggering `quickbrake` halt ([2510]).
    pub quickbrake_drawdown_bps: Bps,
}

impl Default for ToxicityGridConfig {
    fn default() -> Self {
        Self {
            slice_qty: FixedI64::from_int(50),
            base_grid_step_bps: Bps(40),
            queue_hold_tolerance_bps: Bps(4),
            toxic_imbalance_pull_bps: Bps(6_500),
            high_vol_widen_bps: Bps(90),
            extreme_vol_pull_bps: Bps(220),
            quickbrake_drawdown_bps: Bps(125),
        }
    }
}

pub struct ToxicityGuardedGridCore {
    cfg: ToxicityGridConfig,
    last_quoted_buy_price: Option<FixedI64>,
    next_intent_id: u64,
    halted_by_quickbrake: bool,
}

impl StrategyCore for ToxicityGuardedGridCore {
    type Config = ToxicityGridConfig;

    fn name(&self) -> &'static str {
        "ToxicityGuardedGridCore"
    }

    fn init(cfg: Self::Config, _meta: &PairMetadata) -> Result<Self, StrategyError> {
        if !cfg.slice_qty.is_positive() {
            return Err(StrategyError::InvalidConfig("slice_qty must be positive"));
        }
        Ok(Self {
            cfg,
            last_quoted_buy_price: None,
            next_intent_id: 1,
            halted_by_quickbrake: false,
        })
    }

    fn on_book_tick(&mut self, ctx: &TickContext<'_>, out: &mut ActionBuffer) {
        if self.halted_by_quickbrake {
            return;
        }

        // 2 SIGMA [2510]: Check equity drawdown quickbrake before quoting
        if ctx.portfolio.peak_equity_usd.is_positive() {
            if let Some(dd_bps) = FixedI64::relative_diff_bps(
                ctx.portfolio.peak_equity_usd - ctx.portfolio.current_equity_usd,
                ctx.portfolio.peak_equity_usd,
            ) {
                if dd_bps >= self.cfg.quickbrake_drawdown_bps {
                    out.push(EngineAction::CancelAllBothLegs);
                    out.push(EngineAction::FreezePair {
                        topic: AlertTopic::QuickBrakeTriggered,
                    });
                    self.halted_by_quickbrake = true;
                    return;
                }
            }
        }

        // 2 SIGMA [1307], [1343], [1413]: Pull Maker quotes immediately on extreme volatility or toxic order-flow
        let max_vol = ctx
            .index_a
            .short_volatility_bps
            .max(ctx.index_b.short_volatility_bps);
        let max_imbalance = ctx
            .index_a
            .trade_imbalance_bps
            .abs()
            .max(ctx.index_b.trade_imbalance_bps.abs());

        if max_vol >= self.cfg.extreme_vol_pull_bps || max_imbalance >= self.cfg.toxic_imbalance_pull_bps {
            if self.last_quoted_buy_price.take().is_some() {
                out.push(EngineAction::CancelAllOnLeg {
                    leg: LegIndex::LegA,
                });
                out.push(EngineAction::EmitTelemetryAlert {
                    topic: AlertTopic::ToxicityQuotePulled,
                    metric_bps: max_vol,
                });
            }
            return;
        }

        let (Some(best_bid_a), Some(sell_vwap_b)) = (
            ctx.book_a.best_bid(),
            ctx.book_b.vwap_sell(self.cfg.slice_qty),
        ) else {
            return;
        };

        // Widen required spread by 2x during elevated volatility ([1343])
        let required_step = if max_vol >= self.cfg.high_vol_widen_bps {
            Bps(self.cfg.base_grid_step_bps.raw().saturating_mul(2))
        } else {
            self.cfg.base_grid_step_bps
        };

        let target_maker_buy =
            sell_vwap_b.vwap_price - sell_vwap_b.vwap_price.apply_bps(required_step);
        let bounded_maker_buy = target_maker_buy.min(best_bid_a.price);
        if !bounded_maker_buy.is_positive() {
            return;
        }

        // 2 SIGMA [1272]: Keep resting Maker order untouched if fair price moved less than `queue_hold_tolerance_bps`
        if let Some(prev_quote) = self.last_quoted_buy_price {
            if let Some(move_bps) = FixedI64::relative_diff_bps(bounded_maker_buy, prev_quote) {
                if move_bps.abs() < self.cfg.queue_hold_tolerance_bps {
                    return;
                }
            }
        }

        self.last_quoted_buy_price = Some(bounded_maker_buy);
        let intent_id = self.next_intent_id;
        self.next_intent_id += 1;

        out.push(EngineAction::SubmitDualLeg(DualLegOrderIntent {
            intent_id,
            regime: ExecutionRegime::GridWaveOnly,
            leg_a_side: Side::Buy,
            leg_a_tif: TimeInForce::PostOnly,
            leg_a_price: bounded_maker_buy,
            leg_b_side: Side::Sell,
            leg_b_tif: TimeInForce::Ioc,
            leg_b_price: sell_vwap_b.worst_price,
            target_qty: self.cfg.slice_qty,
            expected_hold_secs: 300,
            reduce_only: false,
        }));
    }

    fn on_order_event(&mut self, _ev: &OrderEvent, _portfolio: &PortfolioView, _out: &mut ActionBuffer) {}

    fn on_funding_update(
        &mut self,
        _leg: LegIndex,
        funding: &FundingSnapshot,
        _portfolio: &PortfolioView,
        out: &mut ActionBuffer,
    ) {
        // Astro [394779], [395152]: When ASTER cuts funding cap to <= 10 bps (0.1%), switch strictly to wave mode
        if funding.rate_cap_bps.raw() > 0 && funding.rate_cap_bps <= Bps(10) {
            out.push(EngineAction::SwitchRegime {
                new_regime: ExecutionRegime::GridWaveOnly,
            });
            out.push(EngineAction::EmitTelemetryAlert {
                topic: AlertTopic::FundingCapTampered,
                metric_bps: funding.rate_cap_bps,
            });
        }
    }
}
