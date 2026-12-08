#![forbid(unsafe_code)]

pub mod fixed;
pub mod market;
pub mod order;
pub mod venue;

pub use fixed::{Bps, FixedI64, SCALE_1E8};
pub use market::{
    CorporateActionNotice, FundingBaseline, FundingSnapshot, IndexSnapshot, L2BookSnapshot,
    NormalizedSpreadView, OkxDividendSize, PriceLevel, ScaleAndSubDexNormalizer, VwapQuote,
    MAX_L2_DEPTH,
};
pub use order::{
    ArbitragePairType, DualLegCardConfig, DualLegOrderIntent, ExecutionRegime, LegAccountState,
    LegEndpoint, LegIndex, OrderEvent, OrderExecStatus, OrderType, PairMetadata, PortfolioView,
    Side, SingleLegOrderIntent, TimeInForce, VenueCapabilities,
};
pub use venue::{ExecutionRoute, HlSubDex, LeverageReadbackState, MarginMode, TradingStatus, VenueId};
