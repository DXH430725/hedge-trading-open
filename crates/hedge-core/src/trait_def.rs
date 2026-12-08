use crate::action::ActionBuffer;
use hedge_types::{
    CorporateActionNotice, FundingSnapshot, IndexSnapshot, L2BookSnapshot, LegIndex, OrderEvent,
    PairMetadata, PortfolioView,
};
use serde::de::DeserializeOwned;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StrategyError {
    #[error("invalid strategy configuration: {0}")]
    InvalidConfig(&'static str),
    #[error("unsupported pair type for strategy core: {0}")]
    UnsupportedPairType(&'static str),
}

/// Immutable zero-copy market snapshot bundle passed to `StrategyCore::on_book_tick`.
pub struct TickContext<'a> {
    pub now_ns: u64,
    pub updated_leg: LegIndex,
    pub meta: &'a PairMetadata,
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

/// Pluggable, deterministic, lock-free strategy logic interface.
///
/// Hot-path contract:
/// - Implementations MUST NOT perform network I/O, syscalls, mutex locking, or heap allocations
///   inside `on_book_tick`, `on_order_event`, or `on_timer`.
/// - Production deployment monomorphizes `StaticStrategyRunner<S>` so all callbacks inline with zero vtable cost.
pub trait StrategyCore: Send + 'static {
    type Config: DeserializeOwned + Clone + Send + 'static;

    fn name(&self) -> &'static str;

    fn init(cfg: Self::Config, meta: &PairMetadata) -> Result<Self, StrategyError>
    where
        Self: Sized;

    /// Triggered on every L2 incremental book update from either leg.
    fn on_book_tick(&mut self, ctx: &TickContext<'_>, out: &mut ActionBuffer);

    /// Triggered immediately when private WebSocket reports fill, partial fill, cancel, or reject.
    fn on_order_event(&mut self, ev: &OrderEvent, portfolio: &PortfolioView, out: &mut ActionBuffer);

    /// Triggered when venue funding rate, cap, interval, or formula parameters update.
    fn on_funding_update(
        &mut self,
        _leg: LegIndex,
        _funding: &FundingSnapshot,
        _portfolio: &PortfolioView,
        _out: &mut ActionBuffer,
    ) {
    }

    /// Triggered when corporate action metadata (424B4 share count, split ratio, OKX `dividensize`) updates.
    fn on_corporate_action(
        &mut self,
        _leg: LegIndex,
        _notice: &CorporateActionNotice,
        _portfolio: &PortfolioView,
        _out: &mut ActionBuffer,
    ) {
    }

    /// Periodic high-resolution heartbeat timer (drives T-1h dividend entry windows & quickbrake checks).
    fn on_timer(&mut self, _now_ns: u64, _portfolio: &PortfolioView, _out: &mut ActionBuffer) {}
}

/// Monomorphized zero-vtable runner binding a concrete `StrategyCore` to its reusable stack `ActionBuffer`.
pub struct StaticStrategyRunner<S: StrategyCore> {
    strategy: S,
    action_buf: ActionBuffer,
    shadow_only: bool,
}

impl<S: StrategyCore> StaticStrategyRunner<S> {
    pub fn new(strategy: S, shadow_only: bool) -> Self {
        Self {
            strategy,
            action_buf: ActionBuffer::new(),
            shadow_only,
        }
    }

    #[inline]
    pub fn is_shadow_only(&self) -> bool {
        self.shadow_only
    }

    #[inline]
    pub fn strategy(&self) -> &S {
        &self.strategy
    }

    #[inline]
    pub fn strategy_mut(&mut self) -> &mut S {
        &mut self.strategy
    }

    #[inline]
    pub fn step_book_tick(&mut self, ctx: &TickContext<'_>) -> &ActionBuffer {
        self.action_buf.clear();
        self.strategy.on_book_tick(ctx, &mut self.action_buf);
        &self.action_buf
    }

    #[inline]
    pub fn step_order_event(&mut self, ev: &OrderEvent, portfolio: &PortfolioView) -> &ActionBuffer {
        self.action_buf.clear();
        self.strategy
            .on_order_event(ev, portfolio, &mut self.action_buf);
        &self.action_buf
    }

    #[inline]
    pub fn step_timer(&mut self, now_ns: u64, portfolio: &PortfolioView) -> &ActionBuffer {
        self.action_buf.clear();
        self.strategy.on_timer(now_ns, portfolio, &mut self.action_buf);
        &self.action_buf
    }
}
