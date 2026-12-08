use hedge_types::{Bps, DualLegOrderIntent, ExecutionRegime, LegIndex, SingleLegOrderIntent};
use serde::{Deserialize, Serialize};

/// Fixed stack capacity per hot-path callback (zero `Vec` heap allocation).
pub const MAX_ACTIONS_PER_TICK: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlertTopic {
    PreMarketRebaseEscape,
    UnconfiguredSplitFreeze,
    DividendWindowActive,
    FundingCapTampered,
    ToxicityQuotePulled,
    QuickBrakeTriggered,
}

/// Pure `Copy` action enum emitted by `StrategyCore` into the stack-allocated `ActionBuffer`.
/// Keeping `EngineAction: Copy` guarantees zero heap allocation (`malloc`/`free`) on the pinned hot path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EngineAction {
    SubmitDualLeg(DualLegOrderIntent),
    SubmitSingleLeg(SingleLegOrderIntent),
    CancelOrder {
        leg: LegIndex,
        client_order_id: u64,
    },
    CancelAllOnLeg {
        leg: LegIndex,
    },
    CancelAllBothLegs,
    SwitchRegime {
        new_regime: ExecutionRegime,
    },
    FreezePair {
        topic: AlertTopic,
    },
    EmitTelemetryAlert {
        topic: AlertTopic,
        metric_bps: Bps,
    },
}

/// Zero-heap stack buffer passed into every `StrategyCore` callback.
#[derive(Debug, Clone)]
pub struct ActionBuffer {
    slots: [Option<EngineAction>; MAX_ACTIONS_PER_TICK],
    len: usize,
    dropped_overflow: usize,
}

impl Default for ActionBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl ActionBuffer {
    #[inline]
    pub const fn new() -> Self {
        Self {
            slots: [None; MAX_ACTIONS_PER_TICK],
            len: 0,
            dropped_overflow: 0,
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        for slot in &mut self.slots[..self.len] {
            *slot = None;
        }
        self.len = 0;
        self.dropped_overflow = 0;
    }

    #[inline]
    pub fn push(&mut self, action: EngineAction) -> bool {
        if self.len < MAX_ACTIONS_PER_TICK {
            self.slots[self.len] = Some(action);
            self.len += 1;
            true
        } else {
            self.dropped_overflow += 1;
            false
        }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub const fn dropped_overflow(&self) -> usize {
        self.dropped_overflow
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = EngineAction> + '_ {
        self.slots[..self.len].iter().filter_map(|s| *s)
    }
}
