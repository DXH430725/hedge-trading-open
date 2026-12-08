use hedge_types::{
    ArbitragePairType, Bps, CorporateActionNotice, DualLegCardConfig, DualLegOrderIntent,
    ExecutionRegime, ExecutionRoute, FixedI64, FundingBaseline, FundingSnapshot, IndexSnapshot,
    L2BookSnapshot, LegIndex, LeverageReadbackState, MarginMode, PairMetadata, PortfolioView,
    ScaleAndSubDexNormalizer, Side, TimeInForce, TradingStatus, VenueId,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Static & card-derived risk thresholds enforced synchronously in nanoseconds before any dual-leg dispatch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SevenGateConfig {
    pub pair_type: ArbitragePairType,
    pub max_book_staleness_ns: u64,
    pub max_configured_leverage_x100: u32,
    /// Hard ceiling for RWA corporate-action / split / dividend trades (default `500` == `5.00x` [396866]).
    pub rwa_corporate_action_leverage_cap_x100: u32,
    /// Hard ceiling for manipulated / high-ADL small-cap altcoins (default `300` == `3.00x` [395142]).
    pub high_adl_altcoin_leverage_cap_x100: u32,
    /// Minimum isolated margin buffer in bps required on `GateCrossEx` isolated sub-legs (default `1500` == `15%` [398075]).
    pub min_crossex_isolated_margin_buffer_bps: Bps,
    /// Maximum tolerated cross-venue index price divergence in bps (blocks `EVAA` / `ACE` broken-bridge traps [408466], [398529]).
    pub max_index_divergence_bps: Bps,
    /// Unconfigured nominal spread auto-freeze ceiling in bps (default `8000` == `80%`, blocks `BITO` reverse-split trap [396737]).
    pub max_unconfigured_nominal_spread_bps: Bps,
    /// Minimum Open Interest in USD required on both legs (`COST` shallow book guard [398129]).
    pub min_open_interest_usd: FixedI64,
    /// Minimum net expected value in bps after L2 VWAP slippage, bilateral fees/rebates, and funding carry.
    pub min_net_ev_bps: Bps,
    pub is_rwa_corporate_action: bool,
    pub is_high_adl_risk_altcoin: bool,
    pub baseline_funding_a: Option<FundingBaseline>,
    pub baseline_funding_b: Option<FundingBaseline>,
}

impl SevenGateConfig {
    pub fn from_card(
        card: &DualLegCardConfig,
        baseline_funding_a: Option<FundingBaseline>,
        baseline_funding_b: Option<FundingBaseline>,
    ) -> Self {
        Self {
            pair_type: card.pair_type,
            max_book_staleness_ns: card.max_book_staleness_ms.saturating_mul(1_000_000),
            max_configured_leverage_x100: card.max_leverage_x100,
            rwa_corporate_action_leverage_cap_x100: 500,
            high_adl_altcoin_leverage_cap_x100: 300,
            min_crossex_isolated_margin_buffer_bps: Bps(1_500),
            max_index_divergence_bps: Bps(card.max_index_divergence_bps),
            max_unconfigured_nominal_spread_bps: Bps(card.max_nominal_spread_bps),
            min_open_interest_usd: FixedI64::from_f64_lossy(card.min_open_interest_usd),
            min_net_ev_bps: Bps(card.min_net_ev_bps),
            is_rwa_corporate_action: card.is_rwa_corporate_action,
            is_high_adl_risk_altcoin: card.is_high_adl_risk_altcoin,
            baseline_funding_a,
            baseline_funding_b,
        }
    }

    #[inline]
    pub fn effective_leverage_ceiling_x100(&self) -> u32 {
        let mut cap = self.max_configured_leverage_x100;
        if self.is_rwa_corporate_action {
            cap = cap.min(self.rwa_corporate_action_leverage_cap_x100);
        }
        if self.is_high_adl_risk_altcoin {
            cap = cap.min(self.high_adl_altcoin_leverage_cap_x100);
        }
        cap
    }
}

/// Zero-copy borrowed market, account, and order bundle inspected by `SevenGatePreTradeGuard`.
pub struct GuardCheckInput<'a> {
    pub now_ns: u64,
    pub meta: &'a PairMetadata,
    pub intent: &'a DualLegOrderIntent,
    pub book_a: &'a L2BookSnapshot,
    pub book_b: &'a L2BookSnapshot,
    pub index_a: &'a IndexSnapshot,
    pub index_b: &'a IndexSnapshot,
    pub funding_a: &'a FundingSnapshot,
    pub funding_b: &'a FundingSnapshot,
    pub corp_a: &'a CorporateActionNotice,
    pub corp_b: &'a CorporateActionNotice,
    pub portfolio: &'a PortfolioView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuardDecision {
    /// Order passed all 7 pre-trade gates cleanly.
    Approved {
        effective_regime: ExecutionRegime,
        computed_net_ev_bps: Bps,
    },
    /// Gate 5 detected a silent exchange funding parameter tamper (`ASTER` cap `33 -> 10 bps` or formula shift);
    /// hold-to-convergence is forbidden, downgrading execution to `GridWaveOnly` (`<= 3x`).
    ApprovedDowngradedToGridWave {
        computed_net_ev_bps: Bps,
    },
    /// Hard rejection before a single packet leaves the NIC.
    Rejected(GuardRejectReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error, Serialize, Deserialize)]
pub enum GuardRejectReason {
    #[error("Gate1: leg {leg:?} trading status {status:?} forbids new open orders")]
    Gate1LegNotTradable { leg: LegIndex, status: TradingStatus },

    #[error("Gate1: leg {leg:?} L2 orderbook stale ({age_ns} ns > max {max_ns} ns)")]
    Gate1StaleOrderbook {
        leg: LegIndex,
        age_ns: u64,
        max_ns: u64,
    },

    #[error("Gate2: leg {leg:?} leverage readback unconfirmed or fell back to exchange default (blocks 100x blowup)")]
    Gate2LeverageUnconfirmed { leg: LegIndex },

    #[error("Gate2: leg {leg:?} confirmed leverage {actual_x100} exceeds cap {cap_x100}")]
    Gate2LeverageExceedsCap {
        leg: LegIndex,
        actual_x100: u32,
        cap_x100: u32,
    },

    #[error("Gate2: leg {leg:?} CrossEx isolated margin buffer {buffer_bps:?} below floor {min_bps:?}")]
    Gate2InsufficientCrossExIsolatedBuffer {
        leg: LegIndex,
        buffer_bps: Bps,
        min_bps: Bps,
    },

    #[error("Gate3: leg {leg:?} lacks symmetric exit capability (market_buy={allow_buy}, market_sell={allow_sell}, ioc={allow_ioc})")]
    Gate3AsymmetricExitCapability {
        leg: LegIndex,
        allow_buy: bool,
        allow_sell: bool,
        allow_ioc: bool,
    },

    #[error("Gate4: cross-venue index divergence {divergence_bps:?} exceeds max {max_bps:?} (SpotFut={is_spot_fut})")]
    Gate4IndexDivergence {
        divergence_bps: Bps,
        max_bps: Bps,
        is_spot_fut: bool,
    },

    #[error("Gate4: unconfigured >80% nominal spread jump ({raw_spread_bps:?}) suspected as stock split/rebase")]
    Gate4UnconfiguredSplitJump { raw_spread_bps: Bps },

    #[error("Gate4: funding settlement interval mismatch ({interval_a_secs}s vs {interval_b_secs}s) forbids convergence hold")]
    Gate4FundingIntervalMismatch {
        interval_a_secs: u32,
        interval_b_secs: u32,
    },

    #[error("Gate5: exchange funding formula/cap tampered on leg {leg:?} while net EV relies on hold-to-convergence")]
    Gate5FundingParameterTampered { leg: LegIndex },

    #[error("Gate6: leg {leg:?} open interest falls below configured minimum liquidity floor")]
    Gate6InsufficientOpenInterest { leg: LegIndex },

    #[error("Gate6: leg {leg:?} L2 visible depth insufficient to fill target_qty without book wipeout")]
    Gate6InsufficientL2Depth { leg: LegIndex },

    #[error("Gate6: net EV {net_ev_bps:?} below required threshold {min_net_ev_bps:?} after VWAP slippage, fees, and funding")]
    Gate6InsufficientNetEv {
        net_ev_bps: Bps,
        min_net_ev_bps: Bps,
    },

    #[error("Gate7: high-ADL altcoin Buy/Long leg routed to {venue:?} ({route:?}); must reside on Tier-1 Native (Binance/OKX)")]
    Gate7UnsafeLongLegAdlVenue {
        leg: LegIndex,
        venue: VenueId,
        route: ExecutionRoute,
    },
}

/// Seven-gate nanosecond pre-trade firewall distilled from `Astro知名套利群` and `2 SIGMA` live incidents.
pub struct SevenGatePreTradeGuard {
    cfg: SevenGateConfig,
}

impl SevenGatePreTradeGuard {
    pub const fn new(cfg: SevenGateConfig) -> Self {
        Self { cfg }
    }

    #[inline]
    pub const fn config(&self) -> &SevenGateConfig {
        &self.cfg
    }

    /// Evaluates all 7 pre-trade risk gates in zero-heap-allocation deterministic sequence.
    ///
    /// Note: `reduce_only == true` emergency close orders bypass open-risk gates (Gates 2, 4, 5, 6, 7)
    /// and only check Gate 1 `allows_reduce_only_close()` so risk-control unwinds (like Binance `-4517`) never deadlock.
    pub fn evaluate(&self, inp: &GuardCheckInput<'_>) -> GuardDecision {
        if inp.intent.reduce_only || inp.intent.regime == ExecutionRegime::ReduceOnlyExit {
            if !inp.book_a.status.allows_reduce_only_close() {
                return GuardDecision::Rejected(GuardRejectReason::Gate1LegNotTradable {
                    leg: LegIndex::LegA,
                    status: inp.book_a.status,
                });
            }
            if !inp.book_b.status.allows_reduce_only_close() {
                return GuardDecision::Rejected(GuardRejectReason::Gate1LegNotTradable {
                    leg: LegIndex::LegB,
                    status: inp.book_b.status,
                });
            }
            return GuardDecision::Approved {
                effective_regime: ExecutionRegime::ReduceOnlyExit,
                computed_net_ev_bps: Bps::ZERO,
            };
        }

        // =========================================================================
        // GATE 1: Dual-Leg Active Status & L2 Book Freshness ([396980], [395939])
        // Prevents single-leg naked opening when Bybit/HL halts or feed stalls.
        // =========================================================================
        if !inp.book_a.status.allows_new_open() {
            return GuardDecision::Rejected(GuardRejectReason::Gate1LegNotTradable {
                leg: LegIndex::LegA,
                status: inp.book_a.status,
            });
        }
        if !inp.book_b.status.allows_new_open() {
            return GuardDecision::Rejected(GuardRejectReason::Gate1LegNotTradable {
                leg: LegIndex::LegB,
                status: inp.book_b.status,
            });
        }

        let age_a = inp.now_ns.saturating_sub(inp.book_a.local_recv_ts_ns);
        if age_a > self.cfg.max_book_staleness_ns {
            return GuardDecision::Rejected(GuardRejectReason::Gate1StaleOrderbook {
                leg: LegIndex::LegA,
                age_ns: age_a,
                max_ns: self.cfg.max_book_staleness_ns,
            });
        }
        let age_b = inp.now_ns.saturating_sub(inp.book_b.local_recv_ts_ns);
        if age_b > self.cfg.max_book_staleness_ns {
            return GuardDecision::Rejected(GuardRejectReason::Gate1StaleOrderbook {
                leg: LegIndex::LegB,
                age_ns: age_b,
                max_ns: self.cfg.max_book_staleness_ns,
            });
        }

        // =========================================================================
        // GATE 2: Hard Leverage Readback & CrossEx Isolated Buffer ([396963], [398075])
        // Blocks Gate's silent 100x default fallback and caps RWA<=5x / altcoin<=3x.
        // =========================================================================
        let lev_cap = self.cfg.effective_leverage_ceiling_x100();
        for (leg_idx, acct, route) in [
            (LegIndex::LegA, &inp.portfolio.leg_a, inp.meta.leg_a.route),
            (LegIndex::LegB, &inp.portfolio.leg_b, inp.meta.leg_b.route),
        ] {
            match acct.leverage_readback {
                LeverageReadbackState::Unconfirmed
                | LeverageReadbackState::FailedFallbackDefault { .. } => {
                    return GuardDecision::Rejected(GuardRejectReason::Gate2LeverageUnconfirmed {
                        leg: leg_idx,
                    });
                }
                LeverageReadbackState::Confirmed { actual_x100, .. } => {
                    if actual_x100 == 0 || actual_x100 > lev_cap {
                        return GuardDecision::Rejected(GuardRejectReason::Gate2LeverageExceedsCap {
                            leg: leg_idx,
                            actual_x100,
                            cap_x100: lev_cap,
                        });
                    }
                }
            }

            if route == ExecutionRoute::GateCrossEx
                && acct.capabilities.margin_mode == MarginMode::Isolated
                && acct.isolated_margin_buffer_bps < self.cfg.min_crossex_isolated_margin_buffer_bps
            {
                return GuardDecision::Rejected(
                    GuardRejectReason::Gate2InsufficientCrossExIsolatedBuffer {
                        leg: leg_idx,
                        buffer_bps: acct.isolated_margin_buffer_bps,
                        min_bps: self.cfg.min_crossex_isolated_margin_buffer_bps,
                    },
                );
            }
        }

        // =========================================================================
        // GATE 3: Symmetric Market/IOC Exit Capability Probe ([398452])
        // Blocks OKX "market-buy allowed, market-sell disabled" asymmetric trap.
        // =========================================================================
        for (leg_idx, acct, tif) in [
            (LegIndex::LegA, &inp.portfolio.leg_a, inp.intent.leg_a_tif),
            (LegIndex::LegB, &inp.portfolio.leg_b, inp.intent.leg_b_tif),
        ] {
            let caps = &acct.capabilities;
            let symmetric_market = caps.allow_market_buy && caps.allow_market_sell;
            let needs_ioc = tif == TimeInForce::Ioc || inp.intent.regime == ExecutionRegime::AggressiveDualIoc;
            if !symmetric_market || (needs_ioc && !caps.allow_ioc) {
                return GuardDecision::Rejected(GuardRejectReason::Gate3AsymmetricExitCapability {
                    leg: leg_idx,
                    allow_buy: caps.allow_market_buy,
                    allow_sell: caps.allow_market_sell,
                    allow_ioc: caps.allow_ioc,
                });
            }
        }

        // =========================================================================
        // GATE 4: Cross-Venue Index Divergence, Unconfigured Split & Cycle Alignment
        // Blocks EVAA/ACE broken-bridge index divergence ([408466], [398529]),
        // SpotFut spot-carry trap ([398729]), and BITO >80% reverse split ([396737]).
        // =========================================================================
        if inp.index_a.index_price.is_positive() && inp.index_b.index_price.is_positive() {
            let norm_idx_a = ScaleAndSubDexNormalizer::normalize_price(
                inp.index_a.index_price,
                inp.meta.leg_a.sub_dex,
                inp.corp_a,
            )
            .unwrap_or(inp.index_a.index_price);
            let norm_idx_b = ScaleAndSubDexNormalizer::normalize_price(
                inp.index_b.index_price,
                inp.meta.leg_b.sub_dex,
                inp.corp_b,
            )
            .unwrap_or(inp.index_b.index_price);

            if let Some(div_bps) = FixedI64::relative_diff_bps(norm_idx_a, norm_idx_b) {
                let abs_div = div_bps.abs();
                let is_sf = self.cfg.pair_type == ArbitragePairType::SpotFut;
                // Spot-vs-Perp (`SF`) uses a tighter half-tolerance during any oracle/bridge divergence.
                let eff_max_div = if is_sf {
                    Bps(self.cfg.max_index_divergence_bps.raw() / 2)
                } else {
                    self.cfg.max_index_divergence_bps
                };
                if abs_div > eff_max_div {
                    return GuardDecision::Rejected(GuardRejectReason::Gate4IndexDivergence {
                        divergence_bps: abs_div,
                        max_bps: eff_max_div,
                        is_spot_fut: is_sf,
                    });
                }
            }
        }

        // Funding settlement cycle alignment check ([408481]): mismatched intervals (e.g. 1h vs 4h/8h)
        // cannot be entered for long convergence holds (> 1800s).
        if inp.funding_a.interval_secs > 0
            && inp.funding_b.interval_secs > 0
            && inp.funding_a.interval_secs != inp.funding_b.interval_secs
            && inp.intent.expected_hold_secs > 1_800
            && inp.intent.regime != ExecutionRegime::GridWaveOnly
        {
            return GuardDecision::Rejected(GuardRejectReason::Gate4FundingIntervalMismatch {
                interval_a_secs: inp.funding_a.interval_secs,
                interval_b_secs: inp.funding_b.interval_secs,
            });
        }

        // =========================================================================
        // GATE 5: Funding Formula & Cap Tamper Sentinel ([394779], [395819], [394851])
        // Detects ASTER cap cut (33 -> 10 bps) or base_rate/damper silent edits.
        // =========================================================================
        let tampered_leg = Self::detect_funding_tamper(
            self.cfg.baseline_funding_a.as_ref(),
            inp.funding_a,
            LegIndex::LegA,
        )
        .or_else(|| {
            Self::detect_funding_tamper(
                self.cfg.baseline_funding_b.as_ref(),
                inp.funding_b,
                LegIndex::LegB,
            )
        });

        if let Some(leg) = tampered_leg {
            // Long-hold convergence (> 1800s) is strictly blocked on tampered contracts;
            // short-horizon entries are force-downgraded to GridWaveOnly (<=3x).
            if inp.intent.expected_hold_secs > 1_800 && inp.intent.regime != ExecutionRegime::GridWaveOnly {
                return GuardDecision::Rejected(GuardRejectReason::Gate5FundingParameterTampered {
                    leg,
                });
            }
        }

        // =========================================================================
        // GATE 6: L2 VWAP Depth-Walk Net EV, Open Interest & Split Freeze ([398129], [1251])
        // =========================================================================
        if inp.index_a.open_interest_usd < self.cfg.min_open_interest_usd {
            return GuardDecision::Rejected(GuardRejectReason::Gate6InsufficientOpenInterest {
                leg: LegIndex::LegA,
            });
        }
        if inp.index_b.open_interest_usd < self.cfg.min_open_interest_usd {
            return GuardDecision::Rejected(GuardRejectReason::Gate6InsufficientOpenInterest {
                leg: LegIndex::LegB,
            });
        }

        let quote_a = match inp.intent.leg_a_side {
            Side::Buy => inp.book_a.vwap_buy(inp.intent.target_qty),
            Side::Sell => inp.book_a.vwap_sell(inp.intent.target_qty),
        };
        let Some(vwap_a) = quote_a else {
            return GuardDecision::Rejected(GuardRejectReason::Gate6InsufficientL2Depth {
                leg: LegIndex::LegA,
            });
        };

        let quote_b = match inp.intent.leg_b_side {
            Side::Buy => inp.book_b.vwap_buy(inp.intent.target_qty),
            Side::Sell => inp.book_b.vwap_sell(inp.intent.target_qty),
        };
        let Some(vwap_b) = quote_b else {
            return GuardDecision::Rejected(GuardRejectReason::Gate6InsufficientL2Depth {
                leg: LegIndex::LegB,
            });
        };

        let (buy_vwap, buy_sub_dex, buy_corp, sell_vwap, sell_sub_dex, sell_corp) =
            if inp.intent.leg_a_side == Side::Buy {
                (
                    vwap_a.vwap_price,
                    inp.meta.leg_a.sub_dex,
                    inp.corp_a,
                    vwap_b.vwap_price,
                    inp.meta.leg_b.sub_dex,
                    inp.corp_b,
                )
            } else {
                (
                    vwap_b.vwap_price,
                    inp.meta.leg_b.sub_dex,
                    inp.corp_b,
                    vwap_a.vwap_price,
                    inp.meta.leg_a.sub_dex,
                    inp.corp_a,
                )
            };

        let Some(spread_view) = ScaleAndSubDexNormalizer::evaluate_spread(
            buy_vwap,
            buy_sub_dex,
            buy_corp,
            sell_vwap,
            sell_sub_dex,
            sell_corp,
            self.cfg.max_unconfigured_nominal_spread_bps,
        ) else {
            return GuardDecision::Rejected(GuardRejectReason::Gate6InsufficientL2Depth {
                leg: LegIndex::LegA,
            });
        };

        if spread_view.unconfigured_split_suspected {
            return GuardDecision::Rejected(GuardRejectReason::Gate4UnconfiguredSplitJump {
                raw_spread_bps: spread_view.raw_nominal_spread_bps,
            });
        }

        // Bilateral fee calculation (supports negative Maker rebates such as -1 / -1.5 bps [1251]).
        let fee_a_bps = if inp.intent.leg_a_tif == TimeInForce::PostOnly {
            inp.meta.leg_a.fee_maker_bps
        } else {
            inp.meta.leg_a.fee_taker_bps
        };
        let fee_b_bps = if inp.intent.leg_b_tif == TimeInForce::PostOnly {
            inp.meta.leg_b.fee_maker_bps
        } else {
            inp.meta.leg_b.fee_taker_bps
        };
        let total_fee_cost_bps = fee_a_bps + fee_b_bps;

        // Pro-rated net funding carry/bleed over `expected_hold_secs`:
        // Standard convention: positive funding rate -> Long (`Buy`) pays Short (`Sell`).
        let funding_cost_a_bps = Self::projected_funding_cost_bps(
            inp.intent.leg_a_side,
            inp.funding_a,
            inp.intent.expected_hold_secs,
        );
        let funding_cost_b_bps = Self::projected_funding_cost_bps(
            inp.intent.leg_b_side,
            inp.funding_b,
            inp.intent.expected_hold_secs,
        );

        // Include scheduled corporate dividend differential when applicable.
        let dividend_net_bps = if inp.intent.leg_a_side == Side::Buy {
            inp.corp_a.upcoming_dividend_bps - inp.corp_b.upcoming_dividend_bps
        } else {
            inp.corp_b.upcoming_dividend_bps - inp.corp_a.upcoming_dividend_bps
        };

        let net_ev_bps = spread_view.normalized_gross_spread_bps + dividend_net_bps
            - total_fee_cost_bps
            - funding_cost_a_bps
            - funding_cost_b_bps;

        if net_ev_bps < self.cfg.min_net_ev_bps {
            return GuardDecision::Rejected(GuardRejectReason::Gate6InsufficientNetEv {
                net_ev_bps,
                min_net_ev_bps: self.cfg.min_net_ev_bps,
            });
        }

        // =========================================================================
        // GATE 7: Anti-ADL Asymmetric Long/Short Routing ([408447], [408493], [394945])
        // On high-ADL / manipulated altcoins (e.g. BULLA), the Long (`Buy`) leg MUST
        // reside on Tier-1 deep liquidity (`Binance` or `Okx`) via `ExecutionRoute::Native`
        // so pump-side shorts on small venues or `GateCrossEx` cannot trigger protective ADL
        // against our profitable hedge leg.
        // =========================================================================
        if self.cfg.is_high_adl_risk_altcoin {
            let (long_leg_idx, long_ep) = if inp.intent.leg_a_side == Side::Buy {
                (LegIndex::LegA, &inp.meta.leg_a)
            } else {
                (LegIndex::LegB, &inp.meta.leg_b)
            };

            if !long_ep.venue.is_tier1_deep_liquidity() || long_ep.route != ExecutionRoute::Native {
                return GuardDecision::Rejected(GuardRejectReason::Gate7UnsafeLongLegAdlVenue {
                    leg: long_leg_idx,
                    venue: long_ep.venue,
                    route: long_ep.route,
                });
            }
        }

        if tampered_leg.is_some() {
            GuardDecision::ApprovedDowngradedToGridWave {
                computed_net_ev_bps: net_ev_bps,
            }
        } else {
            GuardDecision::Approved {
                effective_regime: inp.intent.regime,
                computed_net_ev_bps: net_ev_bps,
            }
        }
    }

    fn detect_funding_tamper(
        baseline: Option<&FundingBaseline>,
        live: &FundingSnapshot,
        leg: LegIndex,
    ) -> Option<LegIndex> {
        let base = baseline?;
        let cap_changed = base.expected_cap_bps.raw() > 0 && live.rate_cap_bps != base.expected_cap_bps;
        let interval_changed =
            base.expected_interval_secs > 0 && live.interval_secs != base.expected_interval_secs;
        let formula_changed = live.base_rate_bps != base.expected_base_rate_bps
            || live.damper_bps != base.expected_damper_bps;

        if cap_changed || interval_changed || formula_changed {
            Some(leg)
        } else {
            None
        }
    }

    fn projected_funding_cost_bps(side: Side, funding: &FundingSnapshot, hold_secs: u32) -> Bps {
        if hold_secs == 0 || funding.interval_secs == 0 {
            return Bps::ZERO;
        }
        // Positive rate costs Buy/Long and pays Sell/Short.
        let signed_rate = match side {
            Side::Buy => funding.predicted_next_rate_bps.raw() as i64,
            Side::Sell => -(funding.predicted_next_rate_bps.raw() as i64),
        };
        // Round up elapsed funding intervals conservatively if hold crosses settlement window.
        let intervals_num = (hold_secs as i64 + (funding.interval_secs as i64) - 1)
            / (funding.interval_secs as i64);
        Bps((signed_rate * intervals_num.max(1)) as i32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hedge_types::{HlSubDex, LegAccountState, LegEndpoint, OrderType, PriceLevel, VenueCapabilities};

    struct TestFixture {
        cfg: SevenGateConfig,
        meta: PairMetadata,
        intent: DualLegOrderIntent,
        book_a: L2BookSnapshot,
        book_b: L2BookSnapshot,
        index_a: IndexSnapshot,
        index_b: IndexSnapshot,
        funding_a: FundingSnapshot,
        funding_b: FundingSnapshot,
        corp_a: CorporateActionNotice,
        corp_b: CorporateActionNotice,
        portfolio: PortfolioView,
    }

    impl TestFixture {
        fn valid_default() -> Self {
            let now_ns = 10_000_000_000;
            let baseline = FundingBaseline {
                expected_cap_bps: Bps(33),
                expected_interval_secs: 14_400,
                expected_base_rate_bps: Bps(1),
                expected_damper_bps: Bps(5),
            };
            let cfg = SevenGateConfig {
                pair_type: ArbitragePairType::FutFut,
                max_book_staleness_ns: 1_500_000_000,
                max_configured_leverage_x100: 300,
                rwa_corporate_action_leverage_cap_x100: 500,
                high_adl_altcoin_leverage_cap_x100: 300,
                min_crossex_isolated_margin_buffer_bps: Bps(1_500),
                max_index_divergence_bps: Bps(120),
                max_unconfigured_nominal_spread_bps: Bps(8_000),
                min_open_interest_usd: FixedI64::from_int(500_000),
                min_net_ev_bps: Bps(25),
                is_rwa_corporate_action: false,
                is_high_adl_risk_altcoin: false,
                baseline_funding_a: Some(baseline),
                baseline_funding_b: Some(baseline),
            };

            let meta = PairMetadata {
                symbol_id: 1,
                symbol_name: "SKHYNIX".to_string(),
                pair_type: ArbitragePairType::FutFut,
                tick_size: FixedI64::from_f64_lossy(0.01),
                lot_size: FixedI64::from_int(1),
                leg_a: LegEndpoint {
                    venue: VenueId::Binance,
                    route: ExecutionRoute::Native,
                    sub_dex: HlSubDex::Main,
                    fee_maker_bps: Bps(0),
                    fee_taker_bps: Bps(4),
                },
                leg_b: LegEndpoint {
                    venue: VenueId::Hyperliquid,
                    route: ExecutionRoute::Native,
                    sub_dex: HlSubDex::Xyz,
                    fee_maker_bps: Bps(1),
                    fee_taker_bps: Bps(4),
                },
            };

            let mut book_a = L2BookSnapshot {
                venue: VenueId::Binance,
                sub_dex: HlSubDex::Main,
                symbol_id: 1,
                seq_id: 100,
                exchange_ts_ns: now_ns,
                local_recv_ts_ns: now_ns,
                status: TradingStatus::Trading,
                ..L2BookSnapshot::default()
            };
            book_a.bids[0] = PriceLevel {
                price: FixedI64::from_int(99),
                qty: FixedI64::from_int(100),
            };
            book_a.bid_len = 1;
            book_a.asks[0] = PriceLevel {
                price: FixedI64::from_int(100),
                qty: FixedI64::from_int(100),
            };
            book_a.ask_len = 1;

            let mut book_b = L2BookSnapshot {
                venue: VenueId::Hyperliquid,
                sub_dex: HlSubDex::Xyz,
                symbol_id: 1,
                seq_id: 101,
                exchange_ts_ns: now_ns,
                local_recv_ts_ns: now_ns,
                status: TradingStatus::Trading,
                ..L2BookSnapshot::default()
            };
            // 100.80 bid vs 100.00 ask -> +80 bps gross spread
            book_b.bids[0] = PriceLevel {
                price: FixedI64::from_f64_lossy(100.80),
                qty: FixedI64::from_int(100),
            };
            book_b.bid_len = 1;
            book_b.asks[0] = PriceLevel {
                price: FixedI64::from_f64_lossy(101.00),
                qty: FixedI64::from_int(100),
            };
            book_b.ask_len = 1;

            let index_a = IndexSnapshot {
                index_price: FixedI64::from_int(100),
                mark_price: FixedI64::from_int(100),
                open_interest_usd: FixedI64::from_int(2_000_000),
                short_volatility_bps: Bps(20),
                trade_imbalance_bps: Bps(0),
                updated_at_ns: now_ns,
            };
            let index_b = IndexSnapshot {
                index_price: FixedI64::from_f64_lossy(100.30),
                mark_price: FixedI64::from_f64_lossy(100.80),
                open_interest_usd: FixedI64::from_int(1_500_000),
                short_volatility_bps: Bps(25),
                trade_imbalance_bps: Bps(0),
                updated_at_ns: now_ns,
            };

            let funding = FundingSnapshot {
                current_rate_bps: Bps(1),
                predicted_next_rate_bps: Bps(1),
                rate_cap_bps: Bps(33),
                interval_secs: 14_400,
                base_rate_bps: Bps(1),
                damper_bps: Bps(5),
                next_settlement_ts_ns: now_ns + 7_200_000_000_000,
            };

            let leg_acct = LegAccountState {
                signed_position_qty: FixedI64::ZERO,
                avg_entry_price: FixedI64::ZERO,
                available_margin_usd: FixedI64::from_int(50_000),
                isolated_margin_buffer_bps: Bps(3_000),
                leverage_readback: LeverageReadbackState::Confirmed {
                    actual_x100: 250,
                    confirmed_at_ns: now_ns,
                },
                capabilities: VenueCapabilities::default(),
            };

            let portfolio = PortfolioView {
                leg_a: leg_acct,
                leg_b: leg_acct,
                net_delta_usd: FixedI64::ZERO,
                unhedged_since_ns: None,
                realized_pnl_usd: FixedI64::ZERO,
                peak_equity_usd: FixedI64::from_int(100_000),
                current_equity_usd: FixedI64::from_int(100_000),
            };

            let intent = DualLegOrderIntent {
                intent_id: 1,
                regime: ExecutionRegime::PassiveMakerTaker,
                leg_a_side: Side::Buy,
                leg_a_tif: TimeInForce::PostOnly,
                leg_a_price: FixedI64::from_int(100),
                leg_b_side: Side::Sell,
                leg_b_tif: TimeInForce::Ioc,
                leg_b_price: FixedI64::from_f64_lossy(100.80),
                target_qty: FixedI64::from_int(20),
                expected_hold_secs: 3_600,
                reduce_only: false,
            };

            let _ = OrderType::Limit; // ensure unused import warnings never arise

            Self {
                cfg,
                meta,
                intent,
                book_a,
                book_b,
                index_a,
                index_b,
                funding_a: funding,
                funding_b: funding,
                corp_a: CorporateActionNotice::default(),
                corp_b: CorporateActionNotice::default(),
                portfolio,
            }
        }

        fn eval(&self) -> GuardDecision {
            let guard = SevenGatePreTradeGuard::new(self.cfg.clone());
            guard.evaluate(&GuardCheckInput {
                now_ns: 10_000_000_000,
                meta: &self.meta,
                intent: &self.intent,
                book_a: &self.book_a,
                book_b: &self.book_b,
                index_a: &self.index_a,
                index_b: &self.index_b,
                funding_a: &self.funding_a,
                funding_b: &self.funding_b,
                corp_a: &self.corp_a,
                corp_b: &self.corp_b,
                portfolio: &self.portfolio,
            })
        }
    }

    #[test]
    fn approves_healthy_dual_leg_arbitrage_order() {
        let fx = TestFixture::valid_default();
        match fx.eval() {
            GuardDecision::Approved {
                effective_regime,
                computed_net_ev_bps,
            } => {
                assert_eq!(effective_regime, ExecutionRegime::PassiveMakerTaker);
                // +80 bps gross - 4 bps Taker fee = +76 bps net EV (>= 25 bps threshold)
                assert_eq!(computed_net_ev_bps, Bps(76));
            }
            other => panic!("expected Approved, got {other:?}"),
        }
    }

    #[test]
    fn gate1_blocks_bybit_halt_single_leg_naked_open() {
        let mut fx = TestFixture::valid_default();
        fx.book_b.status = TradingStatus::Halted;
        assert_eq!(
            fx.eval(),
            GuardDecision::Rejected(GuardRejectReason::Gate1LegNotTradable {
                leg: LegIndex::LegB,
                status: TradingStatus::Halted,
            })
        );
    }

    #[test]
    fn gate2_blocks_gate_silent_100x_leverage_fallback() {
        let mut fx = TestFixture::valid_default();
        fx.portfolio.leg_b.leverage_readback = LeverageReadbackState::FailedFallbackDefault {
            exchange_default_x100: 10_000, // 100x blowup trap [396963]
        };
        assert_eq!(
            fx.eval(),
            GuardDecision::Rejected(GuardRejectReason::Gate2LeverageUnconfirmed {
                leg: LegIndex::LegB,
            })
        );
    }

    #[test]
    fn gate3_blocks_okx_asymmetric_market_sell_disabled_trap() {
        let mut fx = TestFixture::valid_default();
        fx.portfolio.leg_a.capabilities.allow_market_sell = false;
        assert_eq!(
            fx.eval(),
            GuardDecision::Rejected(GuardRejectReason::Gate3AsymmetricExitCapability {
                leg: LegIndex::LegA,
                allow_buy: true,
                allow_sell: false,
                allow_ioc: true,
            })
        );
    }

    #[test]
    fn gate4_blocks_evaa_broken_bridge_index_divergence() {
        let mut fx = TestFixture::valid_default();
        // EVAA case [408466]: Venue A index 0.2419 vs Venue B index 0.4117
        fx.index_a.index_price = FixedI64::from_f64_lossy(0.2419);
        fx.index_b.index_price = FixedI64::from_f64_lossy(0.4117);
        match fx.eval() {
            GuardDecision::Rejected(GuardRejectReason::Gate4IndexDivergence { .. }) => {}
            other => panic!("expected Gate4IndexDivergence, got {other:?}"),
        }
    }

    #[test]
    fn gate5_blocks_aster_funding_cap_tamper_on_convergence_hold() {
        let mut fx = TestFixture::valid_default();
        // ASTER case [394779]: Exchange cuts funding cap from 33 bps (0.33%) to 10 bps (0.10%)
        fx.funding_b.rate_cap_bps = Bps(10);
        assert_eq!(
            fx.eval(),
            GuardDecision::Rejected(GuardRejectReason::Gate5FundingParameterTampered {
                leg: LegIndex::LegB,
            })
        );

        // Short-horizon (<1800s) trade is allowed ONLY as downgraded GridWaveOnly!
        fx.intent.expected_hold_secs = 600;
        match fx.eval() {
            GuardDecision::ApprovedDowngradedToGridWave { .. } => {}
            other => panic!("expected ApprovedDowngradedToGridWave, got {other:?}"),
        }
    }

    #[test]
    fn gate6_blocks_cost_shallow_l2_book_slippage() {
        let mut fx = TestFixture::valid_default();
        // COST case [398129]: Top level only has 2 units @ 100.80, rest is way down @ 98.50 (-228 bps wipeout)
        fx.book_b.bids[0] = PriceLevel {
            price: FixedI64::from_f64_lossy(100.80),
            qty: FixedI64::from_int(2),
        };
        fx.book_b.bids[1] = PriceLevel {
            price: FixedI64::from_f64_lossy(98.50),
            qty: FixedI64::from_int(50),
        };
        fx.book_b.bid_len = 2;

        match fx.eval() {
            GuardDecision::Rejected(GuardRejectReason::Gate6InsufficientNetEv { .. }) => {}
            other => panic!("expected Gate6InsufficientNetEv, got {other:?}"),
        }
    }

    #[test]
    fn gate7_enforces_tier1_native_long_leg_on_high_adl_altcoin() {
        let mut fx = TestFixture::valid_default();
        fx.cfg.is_high_adl_risk_altcoin = true;
        // Put Long (Buy) on GateCrossEx instead of Tier-1 Native -> must reject (BULLA ADL lesson [408493], [394945])
        fx.meta.leg_a.venue = VenueId::Gate;
        fx.meta.leg_a.route = ExecutionRoute::GateCrossEx;
        assert_eq!(
            fx.eval(),
            GuardDecision::Rejected(GuardRejectReason::Gate7UnsafeLongLegAdlVenue {
                leg: LegIndex::LegA,
                venue: VenueId::Gate,
                route: ExecutionRoute::GateCrossEx,
            })
        );
    }
}
