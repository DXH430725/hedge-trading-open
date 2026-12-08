#![forbid(unsafe_code)]

use hedge_core::{
    CorporateActionConfig, CorporateActionCore, EngineAction, StaticStrategyRunner, StrategyCore,
    TickContext,
};
use hedge_oms::{
    DualLegStateMachine, GuardCheckInput, GuardDecision, SevenGateConfig, SevenGatePreTradeGuard,
};
use hedge_types::{
    Bps, CorporateActionNotice, DualLegCardConfig, FixedI64, FundingBaseline, FundingSnapshot,
    HlSubDex, IndexSnapshot, L2BookSnapshot, LegAccountState, LegEndpoint, LegIndex,
    LeverageReadbackState, OkxDividendSize, PairMetadata, PortfolioView, PriceLevel,
    TradingStatus, VenueCapabilities,
};
use hedge_validator::{evaluate_strategy_gate, QueueAwareShadowModel, TradeReturnSample};
use hedge_venues::classify_venue_error;

const EMBEDDED_SAMPLE_CARDS: &str = include_str!("../../../config/sample_cards.json");

fn main() {
    let cards: Vec<DualLegCardConfig> =
        serde_json::from_str(EMBEDDED_SAMPLE_CARDS).expect("valid ASTRO-QUICK-COPY sample_cards.json");
    println!(
        "[hedge-engine] loaded {} distilled arbitrage cards from config/sample_cards.json",
        cards.len()
    );

    let card = &cards[0]; // SKHYNIX (Hyperliquid xyz vs Binance Perp)
    let now_ns: u64 = 1_765_000_000_000_000_000;

    let meta = PairMetadata {
        symbol_id: 101,
        symbol_name: card.name.clone(),
        pair_type: card.pair_type,
        tick_size: FixedI64::from_f64_lossy(0.01),
        lot_size: FixedI64::from_int(1),
        leg_a: LegEndpoint {
            venue: card.buy_ex,
            route: card.buy_route,
            sub_dex: card.effective_hl_sub_dex(),
            fee_maker_bps: Bps(1),
            fee_taker_bps: Bps(4),
        },
        leg_b: LegEndpoint {
            venue: card.sell_ex,
            route: card.sell_route,
            sub_dex: HlSubDex::Main,
            fee_maker_bps: Bps(0),
            fee_taker_bps: Bps(4),
        },
    };

    let baseline = FundingBaseline {
        expected_cap_bps: Bps(33),
        expected_interval_secs: 14_400,
        expected_base_rate_bps: Bps(1),
        expected_damper_bps: Bps(5),
    };
    let guard = SevenGatePreTradeGuard::new(SevenGateConfig::from_card(
        card,
        Some(baseline),
        Some(baseline),
    ));

    let strategy = CorporateActionCore::init(
        CorporateActionConfig {
            order_qty: FixedI64::from_int(15),
            min_entry_spread_bps: Bps(45),
            max_unconfigured_spread_bps: Bps(8_000),
            dividend_entry_lead_secs: 3_600,
            dual_ioc_volatility_threshold_bps: Bps(120),
        },
        &meta,
    )
    .expect("valid CorporateActionCore config");

    let mut runner = StaticStrategyRunner::new(strategy, false);
    let mut oms = DualLegStateMachine::default();
    let shadow_model = QueueAwareShadowModel::tokyo_az4_default();

    // Build live-like L2 books inside T-30m special dividend capture window
    let mut book_a = L2BookSnapshot {
        venue: meta.leg_a.venue,
        sub_dex: meta.leg_a.sub_dex,
        symbol_id: meta.symbol_id,
        seq_id: 1_001,
        exchange_ts_ns: now_ns,
        local_recv_ts_ns: now_ns,
        status: TradingStatus::Trading,
        ..L2BookSnapshot::default()
    };
    book_a.bids[0] = PriceLevel {
        price: FixedI64::from_f64_lossy(199.80),
        qty: FixedI64::from_int(80),
    };
    book_a.bid_len = 1;
    book_a.asks[0] = PriceLevel {
        price: FixedI64::from_f64_lossy(200.00),
        qty: FixedI64::from_int(80),
    };
    book_a.ask_len = 1;

    let mut book_b = L2BookSnapshot {
        venue: meta.leg_b.venue,
        sub_dex: meta.leg_b.sub_dex,
        symbol_id: meta.symbol_id,
        seq_id: 2_045,
        exchange_ts_ns: now_ns,
        local_recv_ts_ns: now_ns,
        status: TradingStatus::Trading,
        ..L2BookSnapshot::default()
    };
    book_b.bids[0] = PriceLevel {
        price: FixedI64::from_f64_lossy(200.90),
        qty: FixedI64::from_int(120),
    };
    book_b.bid_len = 1;
    book_b.asks[0] = PriceLevel {
        price: FixedI64::from_f64_lossy(201.10),
        qty: FixedI64::from_int(120),
    };
    book_b.ask_len = 1;

    let index_a = IndexSnapshot {
        index_price: FixedI64::from_f64_lossy(200.10),
        mark_price: FixedI64::from_f64_lossy(200.00),
        open_interest_usd: FixedI64::from_int(3_500_000),
        short_volatility_bps: Bps(35),
        trade_imbalance_bps: Bps(400),
        updated_at_ns: now_ns,
    };
    let index_b = IndexSnapshot {
        index_price: FixedI64::from_f64_lossy(200.40),
        mark_price: FixedI64::from_f64_lossy(200.90),
        open_interest_usd: FixedI64::from_int(9_200_000),
        short_volatility_bps: Bps(30),
        trade_imbalance_bps: Bps(-200),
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

    // LegA pays 60 bps dividend in T-30m; LegB exempt (<3% small dividend rule)
    let corp_a = CorporateActionNotice {
        upcoming_dividend_bps: Bps(60),
        dividend_settlement_ts_ns: Some(now_ns + 1_800_000_000_000),
        ..CorporateActionNotice::default()
    };
    let corp_b = CorporateActionNotice {
        okx_dividend_size: OkxDividendSize::SmallExemptBelow3Pct,
        ..CorporateActionNotice::default()
    };

    let acct = LegAccountState {
        signed_position_qty: FixedI64::ZERO,
        avg_entry_price: FixedI64::ZERO,
        available_margin_usd: FixedI64::from_int(50_000),
        isolated_margin_buffer_bps: Bps(3_000),
        leverage_readback: LeverageReadbackState::Confirmed {
            actual_x100: 300,
            confirmed_at_ns: now_ns,
        },
        capabilities: VenueCapabilities::default(),
    };
    let portfolio = PortfolioView {
        leg_a: acct,
        leg_b: acct,
        net_delta_usd: FixedI64::ZERO,
        unhedged_since_ns: None,
        realized_pnl_usd: FixedI64::ZERO,
        peak_equity_usd: FixedI64::from_int(100_000),
        current_equity_usd: FixedI64::from_int(100_000),
    };

    let tick_ctx = TickContext {
        now_ns,
        updated_leg: LegIndex::LegA,
        meta: &meta,
        book_a: &book_a,
        book_b: &book_b,
        index_a: &index_a,
        index_b: &index_b,
        funding_a: &funding,
        funding_b: &funding,
        corp_a: &corp_a,
        corp_b: &corp_b,
        portfolio: &portfolio,
    };

    let strategy_name = runner.strategy().name();
    let actions = runner.step_book_tick(&tick_ctx);
    for act in actions.iter() {
        if let EngineAction::SubmitDualLeg(intent) = act {
            let decision = guard.evaluate(&GuardCheckInput {
                now_ns,
                meta: &meta,
                intent: &intent,
                book_a: &book_a,
                book_b: &book_b,
                index_a: &index_a,
                index_b: &index_b,
                funding_a: &funding,
                funding_b: &funding,
                corp_a: &corp_a,
                corp_b: &corp_b,
                portfolio: &portfolio,
            });
            println!(
                "[hedge-engine] strategy={} intent_id={} -> SevenGate decision: {:?}",
                strategy_name,
                intent.intent_id,
                decision
            );

            if let GuardDecision::Approved {
                effective_regime, ..
            } = decision
            {
                let cmds = oms.start_approved_intent(intent, effective_regime, now_ns);
                println!(
                    "[hedge-engine] OMS transitioned to {:?}, emitted {} wire command(s)",
                    oms.state(),
                    cmds.len()
                );
            }
        }
    }

    // Verify venue error classifier & statistical validator link cleanly in binary
    let (classified_err, new_status) =
        classify_venue_error(meta.leg_b.venue, -4517, "Symbol under risk control (-4517)");
    let sample_gate = evaluate_strategy_gate(
        &[TradeReturnSample {
            entry_bucket_idx: 0,
            hold_buckets: 1,
            day_index: 0,
            net_pnl_bps: 42,
        }],
        5,
    );
    println!(
        "[hedge-engine] self-check complete | shadow_one_way_ns={} | -4517->{:?} ({}) | validator_n={}",
        shadow_model.one_way_latency_ns,
        new_status,
        classified_err,
        sample_gate.non_overlapping_count
    );
}
