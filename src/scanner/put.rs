use crate::broker::alpaca::{OptionChainResponse, OptionContractType, OptionSnapshot};
use crate::scanner::covered_call::{OccSymbol, ScanError, parse_ymd_to_days};
use rust_decimal::{Decimal, RoundingStrategy, dec};
use serde::Serialize;
use std::collections::HashMap;

const CONTRACT_MULTIPLIER: u32 = 100;
const DAYS_PER_YEAR: u32 = 365;

#[derive(Debug, Clone)]
pub struct CashSecuredPutRule {
    /// Maximum strike price you are willing to be assigned shares at (usually `<= spot_price`).
    pub max_strike: Decimal,
    pub max_spread: Decimal,
    pub min_bid: Decimal,
    pub min_dte: u32,
    pub max_dte: u32,
    /// Maximum absolute delta (e.g., `Some(0.30)` filters out puts with delta `< -0.30`).
    pub max_abs_delta: Option<f64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CashSecuredPutCandidate {
    pub symbol: String,
    pub underlying: String,
    pub expiration: String,
    pub dte: u32,
    pub strike: Decimal,
    pub required_collateral: Decimal,
    pub bid: Decimal,
    pub ask: Decimal,
    pub midpoint: Decimal,
    pub spread: Decimal,
    pub gross_credit_per_contract: Decimal,
    pub btc_target_price: Decimal,
    pub annualized_yield_pct: Decimal,
    pub delta: Option<f64>,
    pub implied_volatility_pct: Option<f64>,
}

pub fn scan_cash_secured_puts(
    chain: &OptionChainResponse,
    today_ymd: &str,
    rule: &CashSecuredPutRule,
) -> Result<Vec<CashSecuredPutCandidate>, ScanError> {
    scan_put_snapshots(&chain.snapshots, today_ymd, rule)
}

pub fn scan_put_snapshots(
    snapshots: &HashMap<String, OptionSnapshot>,
    today_ymd: &str,
    rule: &CashSecuredPutRule,
) -> Result<Vec<CashSecuredPutCandidate>, ScanError> {
    let today_days = parse_ymd_to_days(today_ymd)?;
    let mut candidates = Vec::new();

    for (raw_symbol, snapshot) in snapshots {
        let Ok(occ) = OccSymbol::parse(raw_symbol) else {
            continue;
        };

        // Only OTM/target-entry Puts at or below max_strike
        if occ.contract_type != OptionContractType::Put || occ.strike > rule.max_strike {
            continue;
        }

        let Some(quote) = &snapshot.latest_quote else {
            continue;
        };

        if quote.bid_price < rule.min_bid || quote.ask_price < quote.bid_price {
            continue;
        }

        let spread = quote.ask_price - quote.bid_price;
        if spread > rule.max_spread {
            continue;
        }

        let delta = snapshot.greeks.as_ref().and_then(|g| g.delta);
        if let (Some(max_d), Some(d)) = (rule.max_abs_delta, delta)
            && d.abs() > max_d
        {
            continue;
        }

        let exp_days = parse_ymd_to_days(&occ.expiration)?;
        if exp_days < today_days {
            continue;
        }
        let dte = exp_days - today_days;
        if dte < rule.min_dte || dte > rule.max_dte {
            continue;
        }

        let midpoint = ((quote.bid_price + quote.ask_price) / dec!(2))
            .round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
        let gross_credit_per_contract = midpoint * Decimal::from(CONTRACT_MULTIPLIER);
        let required_collateral = occ.strike * Decimal::from(CONTRACT_MULTIPLIER);
        let btc_target_price = (midpoint * dec!(0.25)).round_dp(2).max(dec!(0.01));

        let annualized_yield_pct = if occ.strike > Decimal::ZERO {
            let effective_days = Decimal::from(dte.max(1));
            ((midpoint / occ.strike) * (Decimal::from(DAYS_PER_YEAR) / effective_days) * dec!(100))
                .round_dp(2)
        } else {
            Decimal::ZERO
        };

        candidates.push(CashSecuredPutCandidate {
            symbol: raw_symbol.clone(),
            underlying: occ.underlying,
            expiration: occ.expiration,
            dte,
            strike: occ.strike,
            required_collateral,
            bid: quote.bid_price,
            ask: quote.ask_price,
            midpoint,
            spread,
            gross_credit_per_contract,
            btc_target_price,
            annualized_yield_pct,
            delta,
            implied_volatility_pct: snapshot
                .implied_volatility
                .map(|iv| (iv * 100.0 * 10.0).round() / 10.0),
        });
    }

    candidates.sort_by(|a, b| {
        b.annualized_yield_pct
            .cmp(&a.annualized_yield_pct)
            .then_with(|| b.strike.cmp(&a.strike))
    });

    Ok(candidates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::alpaca::{OptionGreeks, OptionQuote};

    #[test]
    fn filters_above_max_strike_and_high_delta_puts() {
        let mut snapshots = HashMap::new();

        // Strike $11.50 > max_strike $11.00 -> excluded
        snapshots.insert(
            "F261224P00011500".to_string(),
            OptionSnapshot {
                latest_quote: Some(OptionQuote {
                    bid_price: dec!(0.25),
                    bid_size: 40,
                    ask_price: dec!(0.27),
                    ask_size: 40,
                }),
                latest_trade: None,
                greeks: Some(OptionGreeks {
                    delta: Some(-0.55),
                    gamma: None,
                    theta: None,
                    vega: None,
                    rho: None,
                }),
                implied_volatility: Some(0.32),
            },
        );

        // Valid OTM put: Strike $11.00 <= $11.00, delta -0.22 (abs 0.22 <= 0.30), mid $0.09
        snapshots.insert(
            "F261224P00011000".to_string(),
            OptionSnapshot {
                latest_quote: Some(OptionQuote {
                    bid_price: dec!(0.08),
                    bid_size: 80,
                    ask_price: dec!(0.09),
                    ask_size: 60,
                }),
                latest_trade: None,
                greeks: Some(OptionGreeks {
                    delta: Some(-0.22),
                    gamma: None,
                    theta: None,
                    vega: None,
                    rho: None,
                }),
                implied_volatility: Some(0.31),
            },
        );

        let rule = CashSecuredPutRule {
            max_strike: dec!(11.00),
            max_spread: dec!(0.05),
            min_bid: dec!(0.03),
            min_dte: 1,
            max_dte: 21,
            max_abs_delta: Some(0.30),
        };

        let results = scan_put_snapshots(&snapshots, "2026-12-15", &rule).expect("scan succeeds");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].symbol, "F261224P00011000");
        assert_eq!(results[0].required_collateral, dec!(1100.00));
        assert_eq!(results[0].midpoint, dec!(0.09));
        assert_eq!(results[0].btc_target_price, dec!(0.02));
    }
}
