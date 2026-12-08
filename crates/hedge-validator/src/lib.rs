#![forbid(unsafe_code)]

use hedge_types::{Bps, FixedI64, L2BookSnapshot, Side};
use serde::{Deserialize, Serialize};

/// Queue-aware & RTT-penalized shadow execution model distilled from `2 SIGMA` benchmarks:
/// - Accounts for co-location network RTT (e.g., AWS Tokyo `ap-northeast-1 az4` `< 5ms` vs remote `80ms` [1277], [1447]).
/// - Requires visible queue ahead at our limit price to deplete before crediting a passive Maker fill,
///   preventing naive top-of-book backtest illusions ([1320], [1413]).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct QueueAwareShadowModel {
    pub one_way_latency_ns: u64,
    /// Conservative adverse-selection haircut in bps applied to passive fills when toxic flow hits.
    pub adverse_selection_haircut_bps: Bps,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowFillOutcome {
    pub filled_qty: FixedI64,
    pub effective_price: FixedI64,
    pub remaining_queue_ahead_qty: FixedI64,
}

impl QueueAwareShadowModel {
    pub const fn tokyo_az4_default() -> Self {
        Self {
            // 2.2 ms one-way (~4.4 ms RTT inside AWS Tokyo ap-northeast-1)
            one_way_latency_ns: 2_200_000,
            adverse_selection_haircut_bps: Bps(2),
        }
    }

    /// Simulates passive Maker queue depletion when cumulative traded volume at or through `limit_price` arrives.
    pub fn evaluate_passive_maker(
        &self,
        order_placed_ns: u64,
        event_ts_ns: u64,
        side: Side,
        limit_price: FixedI64,
        order_qty: FixedI64,
        queue_ahead_qty: FixedI64,
        traded_volume_at_or_through: FixedI64,
    ) -> ShadowFillOutcome {
        // Order has not yet reached matching engine before `order_placed_ns + one_way_latency_ns`.
        if event_ts_ns < order_placed_ns.saturating_add(self.one_way_latency_ns) {
            return ShadowFillOutcome {
                filled_qty: FixedI64::ZERO,
                effective_price: limit_price,
                remaining_queue_ahead_qty: queue_ahead_qty,
            };
        }

        if traded_volume_at_or_through <= queue_ahead_qty {
            return ShadowFillOutcome {
                filled_qty: FixedI64::ZERO,
                effective_price: limit_price,
                remaining_queue_ahead_qty: queue_ahead_qty - traded_volume_at_or_through,
            };
        }

        let excess_vol = traded_volume_at_or_through - queue_ahead_qty;
        let filled_qty = excess_vol.min(order_qty);
        let effective_price = match side {
            Side::Buy => limit_price + limit_price.apply_bps(self.adverse_selection_haircut_bps),
            Side::Sell => limit_price - limit_price.apply_bps(self.adverse_selection_haircut_bps),
        };

        ShadowFillOutcome {
            filled_qty,
            effective_price,
            remaining_queue_ahead_qty: FixedI64::ZERO,
        }
    }

    /// Simulates Taker IOC hedge against the delayed L2 book snapshot observed after `one_way_latency_ns`.
    pub fn evaluate_delayed_taker(
        &self,
        delayed_book: &L2BookSnapshot,
        side: Side,
        target_qty: FixedI64,
    ) -> Option<FixedI64> {
        let quote = match side {
            Side::Buy => delayed_book.vwap_buy(target_qty)?,
            Side::Sell => delayed_book.vwap_sell(target_qty)?,
        };
        Some(quote.vwap_price)
    }
}

/// Discrete arbitrage trade sample used by the statistical anti-overfitting gate ([654]).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct TradeReturnSample {
    pub entry_bucket_idx: u64,
    pub hold_buckets: u64,
    pub day_index: u32,
    pub net_pnl_bps: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationReport {
    pub non_overlapping_count: usize,
    pub total_net_pnl_bps: i64,
    pub mean_net_pnl_bps: i32,
    pub bootstrap_p05_mean_bps: i32,
    pub pnl_after_drop_top_1_bps: i64,
    pub pnl_after_drop_top_3_bps: i64,
    pub pnl_after_drop_top_5_bps: i64,
    pub passed_all_gates: bool,
}

/// Enforces `non-overlapping` sample spacing (`gap_h`, default 5 bars/windows) so overlapping
/// high-frequency signals do not artificially inflate t-stats ([654]).
pub fn filter_non_overlapping(samples: &[TradeReturnSample], gap_h: u64) -> Vec<TradeReturnSample> {
    let mut accepted = Vec::new();
    let mut next_allowed_bucket: u64 = 0;

    for s in samples {
        if accepted.is_empty() || s.entry_bucket_idx >= next_allowed_bucket {
            accepted.push(*s);
            next_allowed_bucket = s
                .entry_bucket_idx
                .saturating_add(s.hold_buckets.max(1))
                .saturating_add(gap_h);
        }
    }
    accepted
}

/// Checks cumulative PnL resilience after removing the single best 1, 3, and 5 outlier trades (`Drop-Top-1/3/5` [654]).
pub fn drop_top_k_net_pnl(samples: &[TradeReturnSample], k: usize) -> i64 {
    if samples.len() <= k {
        return 0;
    }
    let mut pnls: Vec<i64> = samples.iter().map(|s| s.net_pnl_bps as i64).collect();
    pnls.sort_unstable_by(|a, b| b.cmp(a)); // descending
    pnls.into_iter().skip(k).sum()
}

/// Deterministic 30-day block bootstrap (`resamples` iterations, e.g. 2,000) using SplitMix64 PRNG
/// so zero external RNG crates are required and CI runs are 100% reproducible ([654]).
pub fn block_bootstrap_30d_p05_mean_bps(
    samples: &[TradeReturnSample],
    block_days: u32,
    resamples: usize,
    seed: u64,
) -> i32 {
    if samples.is_empty() || resamples == 0 {
        return 0;
    }
    let min_day = samples.iter().map(|s| s.day_index).min().unwrap_or(0);
    let max_day = samples.iter().map(|s| s.day_index).max().unwrap_or(0);
    let span_days = max_day.saturating_sub(min_day) + 1;
    let eff_block = block_days.max(1).min(span_days);
    let max_start_offset = span_days.saturating_sub(eff_block);
    let blocks_per_draw = ((span_days + eff_block - 1) / eff_block).max(1);

    let mut rng_state = seed ^ 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || -> u64 {
        rng_state = rng_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };

    let mut means = Vec::with_capacity(resamples);
    for _ in 0..resamples {
        let mut sum: i64 = 0;
        let mut cnt: i64 = 0;
        for _ in 0..blocks_per_draw {
            let offset = if max_start_offset == 0 {
                0
            } else {
                (next_u64() % ((max_start_offset as u64) + 1)) as u32
            };
            let start_day = min_day + offset;
            let end_day = start_day + eff_block;
            for s in samples {
                if s.day_index >= start_day && s.day_index < end_day {
                    sum += s.net_pnl_bps as i64;
                    cnt += 1;
                }
            }
        }
        let mean = if cnt > 0 { (sum / cnt) as i32 } else { 0 };
        means.push(mean);
    }

    means.sort_unstable();
    let p05_idx = ((resamples as f64) * 0.05).floor() as usize;
    means[p05_idx.min(means.len() - 1)]
}

/// Runs the full `2 SIGMA` pre-deployment statistical gate:
/// 1. `non-overlapping` filter (`gap_h = 5`)
/// 2. `30d Block Bootstrap` 5th-percentile mean > 0 bps
/// 3. `Drop-Top-3` and `Drop-Top-5` cumulative net PnL > 0 bps
pub fn evaluate_strategy_gate(samples: &[TradeReturnSample], gap_h: u64) -> ValidationReport {
    let clean = filter_non_overlapping(samples, gap_h);
    let total_net_pnl_bps: i64 = clean.iter().map(|s| s.net_pnl_bps as i64).sum();
    let mean_net_pnl_bps = if clean.is_empty() {
        0
    } else {
        (total_net_pnl_bps / (clean.len() as i64)) as i32
    };
    let bootstrap_p05_mean_bps = block_bootstrap_30d_p05_mean_bps(&clean, 30, 2_000, 42);
    let drop1 = drop_top_k_net_pnl(&clean, 1);
    let drop3 = drop_top_k_net_pnl(&clean, 3);
    let drop5 = drop_top_k_net_pnl(&clean, 5);

    let passed_all_gates = clean.len() >= 10
        && total_net_pnl_bps > 0
        && bootstrap_p05_mean_bps > 0
        && drop3 > 0
        && drop5 > 0;

    ValidationReport {
        non_overlapping_count: clean.len(),
        total_net_pnl_bps,
        mean_net_pnl_bps,
        bootstrap_p05_mean_bps,
        pnl_after_drop_top_1_bps: drop1,
        pnl_after_drop_top_3_bps: drop3,
        pnl_after_drop_top_5_bps: drop5,
        passed_all_gates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_single_outlier_dependent_strategy() {
        // 15 trades: 1 lucky +500 bps outlier, 14 losing -10 bps trades -> fails Drop-Top-1/3/5.
        let mut raw = Vec::new();
        for i in 0..15 {
            raw.push(TradeReturnSample {
                entry_bucket_idx: i * 10,
                hold_buckets: 2,
                day_index: (i * 3) as u32,
                net_pnl_bps: if i == 0 { 500 } else { -10 },
            });
        }
        let report = evaluate_strategy_gate(&raw, 5);
        assert!(report.total_net_pnl_bps > 0);
        assert!(report.pnl_after_drop_top_1_bps < 0);
        assert!(!report.passed_all_gates);
    }

    #[test]
    fn passes_consistent_positive_ev_strategy() {
        let mut raw = Vec::new();
        for i in 0..24 {
            raw.push(TradeReturnSample {
                entry_bucket_idx: i * 8,
                hold_buckets: 1,
                day_index: (i * 4) as u32,
                net_pnl_bps: if i % 5 == 0 { -8 } else { 22 },
            });
        }
        let report = evaluate_strategy_gate(&raw, 5);
        assert!(report.passed_all_gates);
        assert!(report.bootstrap_p05_mean_bps > 0);
        assert!(report.pnl_after_drop_top_5_bps > 0);
    }
}
