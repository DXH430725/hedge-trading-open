#![forbid(unsafe_code)]

pub mod executor;
pub mod guards;

pub use executor::{DualLegOmsState, DualLegStateMachine, OmsCommand, DEFAULT_HEDGE_TIMEOUT_NS};
pub use guards::{
    GuardCheckInput, GuardDecision, GuardRejectReason, SevenGateConfig, SevenGatePreTradeGuard,
};
