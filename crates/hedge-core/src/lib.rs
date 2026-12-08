#![forbid(unsafe_code)]

pub mod action;
pub mod plugins;
pub mod trait_def;

pub use action::{ActionBuffer, AlertTopic, EngineAction, MAX_ACTIONS_PER_TICK};
pub use plugins::{
    CorporateActionConfig, CorporateActionCore, ToxicityGridConfig, ToxicityGuardedGridCore,
};
pub use trait_def::{StaticStrategyRunner, StrategyCore, StrategyError, TickContext};
