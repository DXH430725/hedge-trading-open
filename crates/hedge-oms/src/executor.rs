use hedge_types::{
    DualLegOrderIntent, ExecutionRegime, FixedI64, L2BookSnapshot, LegIndex, OrderEvent,
    OrderExecStatus, OrderType, Side, SingleLegOrderIntent, TimeInForce,
};
use serde::{Deserialize, Serialize};

/// Hard `1500ms` unhedged NetDelta fuse preventing 5-minute naked directional blowups ([1431]).
pub const DEFAULT_HEDGE_TIMEOUT_NS: u64 = 1_500_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DualLegOmsState {
    Idle,
    /// Passive Maker order working on LegA; awaiting partial/full fill to fire proportional LegB Taker hedge.
    MakerWorkingLegA {
        intent: DualLegOrderIntent,
        leg_a_order_id: u64,
        leg_a_filled_qty: FixedI64,
        leg_b_hedged_qty: FixedI64,
    },
    /// Dual price-capped IOC legs dispatched simultaneously during high volatility / news spikes ([398843]).
    DualIocInFlight {
        intent: DualLegOrderIntent,
        leg_a_order_id: u64,
        leg_b_order_id: u64,
        dispatched_at_ns: u64,
        leg_a_filled_qty: FixedI64,
        leg_b_filled_qty: FixedI64,
        leg_a_done: bool,
        leg_b_done: bool,
    },
    /// LegA filled (partially or fully) and LegB hedge order is currently in flight; monitored by 1500ms fuse.
    HedgingLegB {
        intent: DualLegOrderIntent,
        leg_b_order_id: u64,
        dispatched_at_ns: u64,
        target_hedge_qty: FixedI64,
        hedged_so_far_qty: FixedI64,
    },
    /// 1500ms hedge fuse tripped or venue rejected hedge leg -> emergency Reduce-Only unwind on exposed leg.
    EmergencyUnwinding {
        exposed_leg: LegIndex,
        unwind_order_id: u64,
        remaining_unhedged_qty: FixedI64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OmsCommand {
    SendOrder(SingleLegOrderIntent),
    CancelOrder {
        leg: LegIndex,
        client_order_id: u64,
    },
    RaiseCriticalUnhedgedAlert {
        exposed_leg: LegIndex,
        unhedged_qty: FixedI64,
        elapsed_ns: u64,
    },
}

/// Deterministic, allocation-minimal state machine orchestrating Maker-Taker, Dual-IOC,
/// partial-fill proportional hedging, and the `1500ms` hard NetDelta rollback fuse.
pub struct DualLegStateMachine {
    state: DualLegOmsState,
    hedge_timeout_ns: u64,
    next_client_order_id: u64,
}

impl Default for DualLegStateMachine {
    fn default() -> Self {
        Self::new(DEFAULT_HEDGE_TIMEOUT_NS)
    }
}

impl DualLegStateMachine {
    pub const fn new(hedge_timeout_ns: u64) -> Self {
        Self {
            state: DualLegOmsState::Idle,
            hedge_timeout_ns,
            next_client_order_id: 10_000,
        }
    }

    #[inline]
    pub const fn state(&self) -> &DualLegOmsState {
        &self.state
    }

    #[inline]
    fn alloc_order_id(&mut self) -> u64 {
        let id = self.next_client_order_id;
        self.next_client_order_id += 1;
        id
    }

    /// Accepts a pre-approved `DualLegOrderIntent` (already cleared by `SevenGatePreTradeGuard`)
    /// and emits concrete single-leg order commands according to `effective_regime`.
    pub fn start_approved_intent(
        &mut self,
        intent: DualLegOrderIntent,
        effective_regime: ExecutionRegime,
        now_ns: u64,
    ) -> Vec<OmsCommand> {
        if !matches!(self.state, DualLegOmsState::Idle) {
            return Vec::new();
        }

        let mut patched_intent = intent;
        patched_intent.regime = effective_regime;

        match effective_regime {
            ExecutionRegime::AggressiveDualIoc | ExecutionRegime::ReduceOnlyExit => {
                let id_a = self.alloc_order_id();
                let id_b = self.alloc_order_id();
                self.state = DualLegOmsState::DualIocInFlight {
                    intent: patched_intent,
                    leg_a_order_id: id_a,
                    leg_b_order_id: id_b,
                    dispatched_at_ns: now_ns,
                    leg_a_filled_qty: FixedI64::ZERO,
                    leg_b_filled_qty: FixedI64::ZERO,
                    leg_a_done: false,
                    leg_b_done: false,
                };
                vec![
                    OmsCommand::SendOrder(SingleLegOrderIntent {
                        client_order_id: id_a,
                        leg: LegIndex::LegA,
                        side: patched_intent.leg_a_side,
                        order_type: OrderType::Limit,
                        tif: TimeInForce::Ioc,
                        limit_price: patched_intent.leg_a_price,
                        qty: patched_intent.target_qty,
                        reduce_only: patched_intent.reduce_only
                            || effective_regime == ExecutionRegime::ReduceOnlyExit,
                    }),
                    OmsCommand::SendOrder(SingleLegOrderIntent {
                        client_order_id: id_b,
                        leg: LegIndex::LegB,
                        side: patched_intent.leg_b_side,
                        order_type: OrderType::Limit,
                        tif: TimeInForce::Ioc,
                        limit_price: patched_intent.leg_b_price,
                        qty: patched_intent.target_qty,
                        reduce_only: patched_intent.reduce_only
                            || effective_regime == ExecutionRegime::ReduceOnlyExit,
                    }),
                ]
            }
            ExecutionRegime::PassiveMakerTaker | ExecutionRegime::GridWaveOnly => {
                let id_a = self.alloc_order_id();
                self.state = DualLegOmsState::MakerWorkingLegA {
                    intent: patched_intent,
                    leg_a_order_id: id_a,
                    leg_a_filled_qty: FixedI64::ZERO,
                    leg_b_hedged_qty: FixedI64::ZERO,
                };
                vec![OmsCommand::SendOrder(SingleLegOrderIntent {
                    client_order_id: id_a,
                    leg: LegIndex::LegA,
                    side: patched_intent.leg_a_side,
                    order_type: OrderType::Limit,
                    tif: TimeInForce::PostOnly,
                    limit_price: patched_intent.leg_a_price,
                    qty: patched_intent.target_qty,
                    reduce_only: patched_intent.reduce_only,
                })]
            }
        }
    }

    /// Processes private WebSocket execution reports, firing proportional Taker hedges on partial Maker fills
    /// or triggering immediate Reduce-Only rollback if a hedge leg rejects/cancels with residual delta.
    pub fn on_order_event(
        &mut self,
        ev: &OrderEvent,
        book_a: &L2BookSnapshot,
        book_b: &L2BookSnapshot,
    ) -> Vec<OmsCommand> {
        let mut cmds = Vec::new();

        match self.state {
            DualLegOmsState::Idle => {}

            DualLegOmsState::MakerWorkingLegA {
                intent,
                leg_a_order_id,
                leg_a_filled_qty: _,
                leg_b_hedged_qty,
            } => {
                if ev.leg == LegIndex::LegA && ev.client_order_id == leg_a_order_id {
                    match ev.status {
                        OrderExecStatus::Accepted => {}
                        OrderExecStatus::PartiallyFilled | OrderExecStatus::Filled => {
                            let leg_a_filled_qty = ev.cum_filled_qty;
                            let delta_to_hedge = leg_a_filled_qty - leg_b_hedged_qty;

                            if delta_to_hedge.is_positive() {
                                let hedge_id = self.alloc_order_id();
                                cmds.push(OmsCommand::SendOrder(SingleLegOrderIntent {
                                    client_order_id: hedge_id,
                                    leg: LegIndex::LegB,
                                    side: intent.leg_b_side,
                                    order_type: OrderType::Limit,
                                    tif: TimeInForce::Ioc,
                                    limit_price: intent.leg_b_price,
                                    qty: delta_to_hedge,
                                    reduce_only: intent.reduce_only,
                                }));

                                if ev.status == OrderExecStatus::Filled {
                                    self.state = DualLegOmsState::HedgingLegB {
                                        intent,
                                        leg_b_order_id: hedge_id,
                                        dispatched_at_ns: ev.recv_ts_ns,
                                        target_hedge_qty: delta_to_hedge,
                                        hedged_so_far_qty: FixedI64::ZERO,
                                    };
                                } else {
                                    self.state = DualLegOmsState::MakerWorkingLegA {
                                        intent,
                                        leg_a_order_id,
                                        leg_a_filled_qty,
                                        leg_b_hedged_qty: leg_b_hedged_qty + delta_to_hedge,
                                    };
                                }
                            } else if ev.status == OrderExecStatus::Filled {
                                self.state = DualLegOmsState::Idle;
                            }
                        }
                        OrderExecStatus::Canceled | OrderExecStatus::Rejected { .. } => {
                            self.state = DualLegOmsState::Idle;
                        }
                    }
                }
            }

            DualLegOmsState::HedgingLegB {
                intent,
                leg_b_order_id,
                dispatched_at_ns,
                target_hedge_qty,
                hedged_so_far_qty: _,
            } => {
                if ev.leg == LegIndex::LegB && ev.client_order_id == leg_b_order_id {
                    match ev.status {
                        OrderExecStatus::Accepted => {}
                        OrderExecStatus::PartiallyFilled => {
                            let hedged_so_far_qty = ev.cum_filled_qty;
                            self.state = DualLegOmsState::HedgingLegB {
                                intent,
                                leg_b_order_id,
                                dispatched_at_ns,
                                target_hedge_qty,
                                hedged_so_far_qty,
                            };
                        }
                        OrderExecStatus::Filled => {
                            self.state = DualLegOmsState::Idle;
                        }
                        OrderExecStatus::Canceled | OrderExecStatus::Rejected { .. } => {
                            let unhedged = target_hedge_qty - ev.cum_filled_qty;
                            if unhedged.is_positive() {
                                cmds.extend(self.trigger_emergency_unwind(
                                    LegIndex::LegA,
                                    intent.leg_a_side.opposite(),
                                    unhedged,
                                    book_a,
                                    ev.recv_ts_ns.saturating_sub(dispatched_at_ns),
                                ));
                            } else {
                                self.state = DualLegOmsState::Idle;
                            }
                        }
                    }
                }
            }

            DualLegOmsState::DualIocInFlight {
                intent,
                leg_a_order_id,
                leg_b_order_id,
                dispatched_at_ns,
                mut leg_a_filled_qty,
                mut leg_b_filled_qty,
                mut leg_a_done,
                mut leg_b_done,
            } => {
                let is_terminal = matches!(
                    ev.status,
                    OrderExecStatus::Filled
                        | OrderExecStatus::Canceled
                        | OrderExecStatus::Rejected { .. }
                );
                if ev.leg == LegIndex::LegA && ev.client_order_id == leg_a_order_id {
                    leg_a_filled_qty = ev.cum_filled_qty;
                    leg_a_done |= is_terminal;
                } else if ev.leg == LegIndex::LegB && ev.client_order_id == leg_b_order_id {
                    leg_b_filled_qty = ev.cum_filled_qty;
                    leg_b_done |= is_terminal;
                }

                if leg_a_done && leg_b_done {
                    if leg_a_filled_qty == leg_b_filled_qty {
                        self.state = DualLegOmsState::Idle;
                    } else if leg_a_filled_qty > leg_b_filled_qty {
                        let diff = leg_a_filled_qty - leg_b_filled_qty;
                        cmds.extend(self.trigger_emergency_unwind(
                            LegIndex::LegA,
                            intent.leg_a_side.opposite(),
                            diff,
                            book_a,
                            ev.recv_ts_ns.saturating_sub(dispatched_at_ns),
                        ));
                    } else {
                        let diff = leg_b_filled_qty - leg_a_filled_qty;
                        cmds.extend(self.trigger_emergency_unwind(
                            LegIndex::LegB,
                            intent.leg_b_side.opposite(),
                            diff,
                            book_b,
                            ev.recv_ts_ns.saturating_sub(dispatched_at_ns),
                        ));
                    }
                } else {
                    self.state = DualLegOmsState::DualIocInFlight {
                        intent,
                        leg_a_order_id,
                        leg_b_order_id,
                        dispatched_at_ns,
                        leg_a_filled_qty,
                        leg_b_filled_qty,
                        leg_a_done,
                        leg_b_done,
                    };
                }
            }

            DualLegOmsState::EmergencyUnwinding {
                exposed_leg,
                unwind_order_id,
                remaining_unhedged_qty,
            } => {
                if ev.leg == exposed_leg && ev.client_order_id == unwind_order_id {
                    let rem = remaining_unhedged_qty - ev.cum_filled_qty;
                    if !rem.is_positive() || ev.status == OrderExecStatus::Filled {
                        self.state = DualLegOmsState::Idle;
                    } else {
                        self.state = DualLegOmsState::EmergencyUnwinding {
                            exposed_leg,
                            unwind_order_id,
                            remaining_unhedged_qty: rem,
                        };
                    }
                }
            }
        }

        cmds
    }

    /// High-resolution watchdog timer enforcing the `1500ms` hard NetDelta hedge fuse ([1431]).
    pub fn on_timer(
        &mut self,
        now_ns: u64,
        book_a: &L2BookSnapshot,
        _book_b: &L2BookSnapshot,
    ) -> Vec<OmsCommand> {
        let mut cmds = Vec::new();

        if let DualLegOmsState::HedgingLegB {
            intent,
            leg_b_order_id,
            dispatched_at_ns,
            target_hedge_qty,
            hedged_so_far_qty,
        } = self.state
        {
            let elapsed = now_ns.saturating_sub(dispatched_at_ns);
            if elapsed >= self.hedge_timeout_ns {
                let unhedged = target_hedge_qty - hedged_so_far_qty;
                cmds.push(OmsCommand::CancelOrder {
                    leg: LegIndex::LegB,
                    client_order_id: leg_b_order_id,
                });
                if unhedged.is_positive() {
                    cmds.extend(self.trigger_emergency_unwind(
                        LegIndex::LegA,
                        intent.leg_a_side.opposite(),
                        unhedged,
                        book_a,
                        elapsed,
                    ));
                } else {
                    self.state = DualLegOmsState::Idle;
                }
            }
        }

        cmds
    }

    fn trigger_emergency_unwind(
        &mut self,
        exposed_leg: LegIndex,
        unwind_side: Side,
        unhedged_qty: FixedI64,
        exposed_book: &L2BookSnapshot,
        elapsed_ns: u64,
    ) -> Vec<OmsCommand> {
        let unwind_id = self.alloc_order_id();
        let fallback_price = match unwind_side {
            Side::Buy => exposed_book
                .best_ask()
                .map(|l| l.price)
                .unwrap_or(FixedI64::ONE),
            Side::Sell => exposed_book
                .best_bid()
                .map(|l| l.price)
                .unwrap_or(FixedI64::ONE),
        };

        self.state = DualLegOmsState::EmergencyUnwinding {
            exposed_leg,
            unwind_order_id: unwind_id,
            remaining_unhedged_qty: unhedged_qty,
        };

        vec![
            OmsCommand::RaiseCriticalUnhedgedAlert {
                exposed_leg,
                unhedged_qty,
                elapsed_ns,
            },
            OmsCommand::SendOrder(SingleLegOrderIntent {
                client_order_id: unwind_id,
                leg: exposed_leg,
                side: unwind_side,
                order_type: OrderType::Market,
                tif: TimeInForce::Ioc,
                limit_price: fallback_price,
                qty: unhedged_qty,
                reduce_only: true,
            }),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hedge_types::PriceLevel;

    fn sample_book() -> L2BookSnapshot {
        let mut b = L2BookSnapshot::default();
        b.bids[0] = PriceLevel {
            price: FixedI64::from_int(99),
            qty: FixedI64::from_int(100),
        };
        b.bid_len = 1;
        b.asks[0] = PriceLevel {
            price: FixedI64::from_int(101),
            qty: FixedI64::from_int(100),
        };
        b.ask_len = 1;
        b
    }

    #[test]
    fn trips_1500ms_hard_fuse_and_unwinds_reduce_only() {
        let mut oms = DualLegStateMachine::default();
        let book_a = sample_book();
        let book_b = sample_book();

        let intent = DualLegOrderIntent {
            intent_id: 1,
            regime: ExecutionRegime::PassiveMakerTaker,
            leg_a_side: Side::Buy,
            leg_a_tif: TimeInForce::PostOnly,
            leg_a_price: FixedI64::from_int(100),
            leg_b_side: Side::Sell,
            leg_b_tif: TimeInForce::Ioc,
            leg_b_price: FixedI64::from_int(101),
            target_qty: FixedI64::from_int(10),
            expected_hold_secs: 900,
            reduce_only: false,
        };

        let start_cmds = oms.start_approved_intent(intent, ExecutionRegime::PassiveMakerTaker, 1_000);
        assert_eq!(start_cmds.len(), 1);

        // LegA Maker fills completely at t = 1_000_000 ns
        let hedge_cmds = oms.on_order_event(
            &OrderEvent {
                client_order_id: 10_000,
                leg: LegIndex::LegA,
                side: Side::Buy,
                status: OrderExecStatus::Filled,
                last_fill_price: FixedI64::from_int(100),
                last_fill_qty: FixedI64::from_int(10),
                cum_filled_qty: FixedI64::from_int(10),
                remaining_qty: FixedI64::ZERO,
                reduce_only: false,
                recv_ts_ns: 1_000_000,
            },
            &book_a,
            &book_b,
        );
        assert_eq!(hedge_cmds.len(), 1);
        assert!(matches!(oms.state(), DualLegOmsState::HedgingLegB { .. }));

        // 1500ms later, LegB is still unacknowledged/unfilled -> hard fuse fires Reduce-Only unwind on LegA!
        let timer_cmds = oms.on_timer(1_000_000 + DEFAULT_HEDGE_TIMEOUT_NS, &book_a, &book_b);
        assert_eq!(timer_cmds.len(), 3);
        assert!(matches!(oms.state(), DualLegOmsState::EmergencyUnwinding { .. }));

        if let OmsCommand::SendOrder(unwind_order) = timer_cmds[2] {
            assert_eq!(unwind_order.leg, LegIndex::LegA);
            assert_eq!(unwind_order.side, Side::Sell);
            assert!(unwind_order.reduce_only);
            assert_eq!(unwind_order.qty, FixedI64::from_int(10));
        } else {
            panic!("expected Reduce-Only unwind SendOrder");
        }
    }
}
