#![forbid(unsafe_code)]

use hedge_types::{
    CorporateActionNotice, ExecutionRoute, FundingSnapshot, HlSubDex, IndexSnapshot,
    L2BookSnapshot, LeverageReadbackState, MarginMode, OrderEvent, SingleLegOrderIntent,
    TradingStatus, VenueCapabilities, VenueId,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Hardware-friendly signing abstraction isolating cryptographic schemes per venue:
/// - `Hyperliquid` (`Main` / `xyz` / `io`): EIP-712 typed data secp256k1 signing
/// - `Lighter`: ZK-rollup Poseidon / EdDSA key-indexed pre-signed order payloads
/// - `Paradex` / `EdgeX`: StarkEx / StarkNet Pedersen + ECDSA curve signing
/// - `Backpack`: Ed25519 signing
/// - `Binance` / `Okx` / `Bybit` / `Bitget` / `Gate`: Ed25519 or HMAC-SHA256 WS order frames
pub trait MicrosecondSigner: Send + Sync + 'static {
    fn venue(&self) -> VenueId;

    /// Signs a pre-serialized canonical payload buffer into `sig_out`, returning signature byte length.
    /// Zero heap allocation on the hot path.
    fn sign_into(&self, payload: &[u8], sig_out: &mut [u8; 128]) -> Result<usize, VenueAdapterError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
pub enum VenueAdapterError {
    #[error("binance -4517 risk control: open orders rejected, reduce-only close permitted")]
    BinanceReduceOnlyRiskControl4517,
    #[error("gate APIv4 FORBIDDEN: missing Unified Account or Cross-Exchange trading permission")]
    GateForbiddenMissingCrossExPermission,
    #[error("venue symbol halted or in auction break; new open legs forbidden")]
    SymbolHaltedOrAuction,
    #[error("oracle protection band rejection: limit price outside venue mark/oracle collar")]
    OracleBandRejected,
    #[error("asymmetric market order restriction: market-sell disabled on venue symbol")]
    AsymmetricMarketSellDisabled,
    #[error("leverage readback mismatch: requested {requested_x100}, exchange reported {actual_x100}")]
    LeverageReadbackMismatch {
        requested_x100: u32,
        actual_x100: u32,
    },
    #[error("signing failure: {0}")]
    SigningFailure(String),
    #[error("transport / protocol error ({code}): {message}")]
    Transport { code: i32, message: String },
}

/// Maps raw exchange error codes and messages into actionable OMS state transitions.
///
/// Distilled directly from real trading post-mortems:
/// - Binance `-4517` during BITO split/volatility -> transition leg to `TradingStatus::ReduceOnlyRiskControl` ([395939]).
/// - Gate CrossEx `FORBIDDEN` / `PERMISSION_DENIED` -> surface missing `Account` + `CrossEx` APIv4 scopes.
/// - Bybit / OKX halt or market-sell block -> prevent single-leg naked exposure ([396980], [398452]).
pub fn classify_venue_error(venue: VenueId, code: i32, raw_msg: &str) -> (VenueAdapterError, Option<TradingStatus>) {
    let lower = raw_msg.to_ascii_lowercase();

    if venue == VenueId::Binance && code == -4517 {
        return (
            VenueAdapterError::BinanceReduceOnlyRiskControl4517,
            Some(TradingStatus::ReduceOnlyRiskControl),
        );
    }

    if venue == VenueId::Gate
        && (lower.contains("forbidden")
            || lower.contains("crossex")
            || lower.contains("permission") && lower.contains("account"))
    {
        return (VenueAdapterError::GateForbiddenMissingCrossExPermission, None);
    }

    if lower.contains("market sell") && (lower.contains("disable") || lower.contains("not allow")) {
        return (VenueAdapterError::AsymmetricMarketSellDisabled, None);
    }

    if lower.contains("oracle") || lower.contains("price band") || lower.contains("collar") {
        return (
            VenueAdapterError::OracleBandRejected,
            Some(TradingStatus::OracleProtected),
        );
    }

    if lower.contains("halt") || lower.contains("suspend") || lower.contains("auction") {
        return (
            VenueAdapterError::SymbolHaltedOrAuction,
            Some(TradingStatus::Halted),
        );
    }

    (
        VenueAdapterError::Transport {
            code,
            message: raw_msg.to_string(),
        },
        None,
    )
}

/// Non-blocking I/O boundary implemented by each exchange / Perp-DEX WebSocket & REST connector.
/// Runs on dedicated Tokio I/O cores and communicates with the pinned strategy thread via lock-free SPSC queues.
pub trait VenueConnector: Send + 'static {
    fn venue_id(&self) -> VenueId;
    fn execution_route(&self) -> ExecutionRoute;
    fn sub_dex(&self) -> HlSubDex;

    /// Mandatory pre-flight readback: sets leverage & margin mode, then queries the exchange
    /// position endpoint to confirm actual leverage (blocking silent `100x` default fallbacks [396963]).
    fn configure_and_readback_leverage(
        &mut self,
        symbol: &str,
        target_leverage_x100: u32,
        margin_mode: MarginMode,
        now_ns: u64,
    ) -> Result<LeverageReadbackState, VenueAdapterError>;

    /// Pre-probes whether both market-buy and market-sell / IOC exits are enabled ([398452]).
    fn probe_symbol_capabilities(&self, symbol: &str) -> Result<VenueCapabilities, VenueAdapterError>;

    /// Dispatches a single-leg order frame over persistent WebSocket Order API (or pre-warmed HTTP/2).
    fn submit_order(&mut self, intent: &SingleLegOrderIntent) -> Result<(), VenueAdapterError>;

    /// Cancels an active order by client_order_id.
    fn cancel_order(&mut self, client_order_id: u64) -> Result<(), VenueAdapterError>;

    /// Drains normalized inbound market/order events without blocking the hot loop.
    fn poll_l2_book(&mut self) -> Option<L2BookSnapshot>;
    fn poll_index(&mut self) -> Option<IndexSnapshot>;
    fn poll_funding(&mut self) -> Option<FundingSnapshot>;
    fn poll_corporate_action(&mut self) -> Option<CorporateActionNotice>;
    fn poll_order_event(&mut self) -> Option<OrderEvent>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_binance_4517_to_reduce_only_status() {
        let (err, status) = classify_venue_error(
            VenueId::Binance,
            -4517,
            "ReduceOnly Order is required under risk control",
        );
        assert_eq!(err, VenueAdapterError::BinanceReduceOnlyRiskControl4517);
        assert_eq!(status, Some(TradingStatus::ReduceOnlyRiskControl));
    }

    #[test]
    fn maps_gate_forbidden_to_crossex_permission_diagnostic() {
        let (err, status) = classify_venue_error(
            VenueId::Gate,
            403,
            "FORBIDDEN: missing CrossEx and Unified Account permission",
        );
        assert_eq!(err, VenueAdapterError::GateForbiddenMissingCrossExPermission);
        assert_eq!(status, None);
    }
}
