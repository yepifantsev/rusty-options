use crate::broker::alpaca::{OptionChainResponse, OptionContractType, OptionSnapshot};
use rust_decimal::{Decimal, RoundingStrategy, dec};
use serde::Serialize;
use std::collections::HashMap;
use std::fmt;

/*
    Keep this module completely decoupled from HTTP calls (pure domain logic) to
    - parses OCC option symbols,
    - filter out illiquid/wide-spread strikes below cost basis,
    - calculates exact Decimal midpoint credits, yiels, and a 25% take-profit limit
*/

const CONTRACT_MULTIPLIER: u32 = 100;
const DAYS_PER_YEAR: u32 = 365;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OccSymbol {
    pub underlying: String,
    pub expiration: String,
    pub contract_type: OptionContractType,
    pub strike: Decimal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanError {
    InvalidOccSymbol(String),
    InvalidExpirationDate(String),
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOccSymbol(sym) => write!(f, "Invalid OCC option symbol: {sym}"),
            Self::InvalidExpirationDate(date) => write!(f, "Invalid YYYY-MM-DD date: {date}"),
        }
    }
}

impl std::error::Error for ScanError {}

impl OccSymbol {
    /// Parses a standard 21-char padded or unpadded OCC option symbol (e.g. `F261224C00012500`).
    pub fn parse(raw: &str) -> Result<Self, ScanError> {
        let trimmed = raw.trim();
        if trimmed.len() < 16 {
            return Err(ScanError::InvalidOccSymbol(raw.to_string()));
        }

        let suffix_start = trimmed.len() - 15;
        let underlying = trimmed[..suffix_start].trim().to_string();
        if underlying.is_empty() {
            return Err(ScanError::InvalidOccSymbol(raw.to_string()));
        }

        let suffix = &trimmed[suffix_start..];
        let yy = &suffix[0..2];
        let mm = &suffix[2..4];
        let dd = &suffix[4..6];
        let cp = &suffix[6..7];
        let strike_thousandths = &suffix[7..15];

        if !yy.bytes().all(|b| b.is_ascii_digit())
            || !mm.bytes().all(|b| b.is_ascii_digit())
            || !dd.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(ScanError::InvalidOccSymbol(raw.to_string()));
        }

        let contract_type = match cp {
            "C" => OptionContractType::Call,
            "P" => OptionContractType::Put,
            _ => return Err(ScanError::InvalidOccSymbol(raw.to_string())),
        };

        let raw_strike: i64 = strike_thousandths
            .parse()
            .map_err(|_| ScanError::InvalidOccSymbol(raw.to_string()))?;

        Ok(Self {
            underlying,
            expiration: format!("20{yy}-{mm}-{dd}"),
            contract_type,
            strike: Decimal::new(raw_strike, 3),
        })
    }
}

#[derive(Debug, Clone)]
pub struct CoveredCallRule {
    pub cost_basis: Decimal,
    pub max_spread: Decimal,
    pub min_bid: Decimal,
    pub min_dte: u32,
    pub max_dte: u32,
    pub max_delta: Option<f64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CoveredCallCandidate {
    pub symbol: String,
    pub underlying: String,
    pub expiration: String,
    pub dte: u32,
    pub strike: Decimal,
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

pub fn scan_covered_calls(
    chain: &OptionChainResponse,
    today_ymd: &str,
    spot_price: Decimal,
    rule: &CoveredCallRule,
) -> Result<Vec<CoveredCallCandidate>, ScanError> {
    scan_snapshots(&chain.snapshots, today_ymd, spot_price, rule)
}

pub fn scan_snapshots(
    snapshots: &HashMap<String, OptionSnapshot>,
    today_ymd: &str,
    spot_price: Decimal,
    rule: &CoveredCallRule,
) -> Result<Vec<CoveredCallCandidate>, ScanError> {
    let today_days = parse_ymd_to_days(today_ymd)?;
    let min_strike = rule.cost_basis.max(spot_price);
    let mut candidates = Vec::new();

    for (raw_symbol, snapshot) in snapshots {
        let Ok(occ) = OccSymbol::parse(raw_symbol) else {
            continue;
        };

        // Enforce strict strike floor: max(cost_basis, spot_price)
        if occ.contract_type != OptionContractType::Call || occ.strike < min_strike {
            continue;
        }

        if occ.contract_type != OptionContractType::Call || occ.strike < rule.cost_basis {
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
        if let (Some(max_d), Some(d)) = (rule.max_delta, delta)
            && d > max_d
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

        //let midpoint = ((quote.bid_price + quote.ask_price) / dec!(2)).round_dp(2);
        // With consistent half-up rounding ($0.085 -> $0.09):
        let midpoint = ((quote.bid_price + quote.ask_price) / dec!(2))
            .round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
        let gross_credit_per_contract = midpoint * Decimal::from(CONTRACT_MULTIPLIER);

        // Target Buy-to-Close at 25% of opening midpoint credit, floored at $0.01
        let btc_target_price = (midpoint * dec!(0.25)).round_dp(2).max(dec!(0.01));

        let capital_at_risk = rule.cost_basis.max(spot_price);
        let annualized_yield_pct = if capital_at_risk > Decimal::ZERO {
            let effective_days = Decimal::from(dte.max(1));
            ((midpoint / capital_at_risk)
                * (Decimal::from(DAYS_PER_YEAR) / effective_days)
                * dec!(100))
            .round_dp(2)
        } else {
            Decimal::ZERO
        };

        candidates.push(CoveredCallCandidate {
            symbol: raw_symbol.clone(),
            underlying: occ.underlying,
            expiration: occ.expiration,
            dte,
            strike: occ.strike,
            bid: quote.bid_price,
            ask: quote.ask_price,
            midpoint,
            spread,
            gross_credit_per_contract,
            btc_target_price,
            annualized_yield_pct,
            delta: snapshot.greeks.as_ref().and_then(|g| g.delta),
            implied_volatility_pct: snapshot
                .implied_volatility
                .map(|iv| (iv * 100.0 * 10.0).round() / 10.0),
        });
    }

    candidates.sort_by(|a, b| {
        b.annualized_yield_pct
            .cmp(&a.annualized_yield_pct)
            .then_with(|| a.strike.cmp(&b.strike))
    });

    Ok(candidates)
}

/// Converts a `YYYY-MM-DD` date string into civil days since 1970-01-01 (Howard Hinnant algorithm).
pub(crate) fn parse_ymd_to_days(ymd: &str) -> Result<u32, ScanError> {
    let parts: Vec<&str> = ymd.split('-').collect();
    if parts.len() != 3 {
        return Err(ScanError::InvalidExpirationDate(ymd.to_string()));
    }

    let year: i64 = parts[0]
        .parse()
        .map_err(|_| ScanError::InvalidExpirationDate(ymd.to_string()))?;
    let month: u32 = parts[1]
        .parse()
        .map_err(|_| ScanError::InvalidExpirationDate(ymd.to_string()))?;
    let day: u32 = parts[2]
        .parse()
        .map_err(|_| ScanError::InvalidExpirationDate(ymd.to_string()))?;

    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err(ScanError::InvalidExpirationDate(ymd.to_string()));
    }

    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u32;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + i64::from(doe) - 719_468;

    u32::try_from(days).map_err(|_| ScanError::InvalidExpirationDate(ymd.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::alpaca::{OptionGreeks, OptionQuote};

    #[test]
    fn parses_occ_symbol_correctly() {
        let parsed = OccSymbol::parse("F261224C00012500").expect("valid Ford call");
        assert_eq!(parsed.underlying, "F");
        assert_eq!(parsed.expiration, "2026-12-24");
        assert_eq!(parsed.contract_type, OptionContractType::Call);
        assert_eq!(parsed.strike, dec!(12.50));

        let tsla = OccSymbol::parse("TSLA261218C00160000").expect("valid TSLA call");
        assert_eq!(tsla.underlying, "TSLA");
        assert_eq!(tsla.strike, dec!(160.00));
    }

    #[test]
    fn filters_illiquid_and_below_basis_calls_and_ranks_yield() {
        let mut snapshots = HashMap::new();

        // Below cost basis ($12.00 < $12.42) -> excluded
        snapshots.insert(
            "F261218C00012000".to_string(),
            OptionSnapshot {
                latest_quote: Some(OptionQuote {
                    bid_price: dec!(0.35),
                    bid_size: 50,
                    ask_price: dec!(0.37),
                    ask_size: 40,
                }),
                latest_trade: None,
                greeks: None,
                implied_volatility: Some(0.32),
            },
        );

        // Valid liquid OTM call ($12.50 >= $12.42, spread $0.01) -> included
        snapshots.insert(
            "F261218C00012500".to_string(),
            OptionSnapshot {
                latest_quote: Some(OptionQuote {
                    bid_price: dec!(0.03),
                    bid_size: 100,
                    ask_price: dec!(0.04),
                    ask_size: 80,
                }),
                latest_trade: None,
                greeks: Some(OptionGreeks {
                    delta: Some(0.18),
                    gamma: None,
                    theta: None,
                    vega: None,
                    rho: None,
                }),
                implied_volatility: Some(0.35),
            },
        );

        // Zero-bid illiquid call ($13.00) -> excluded
        snapshots.insert(
            "F261218C00013000".to_string(),
            OptionSnapshot {
                latest_quote: Some(OptionQuote {
                    bid_price: dec!(0.00),
                    bid_size: 0,
                    ask_price: dec!(0.03),
                    ask_size: 10,
                }),
                latest_trade: None,
                greeks: None,
                implied_volatility: None,
            },
        );

        let rule = CoveredCallRule {
            cost_basis: dec!(12.42),
            max_spread: dec!(0.05),
            min_bid: dec!(0.02),
            min_dte: 1,
            max_dte: 30,
            max_delta: None,
        };

        let results =
            scan_snapshots(&snapshots, "2026-12-14", dec!(11.00), &rule).expect("scan succeeds");
        assert_eq!(results.len(), 1);

        let best = &results[0];
        assert_eq!(best.symbol, "F261218C00012500");
        assert_eq!(best.dte, 4);
        assert_eq!(best.midpoint, dec!(0.04));
        assert_eq!(best.gross_credit_per_contract, dec!(4.00));
        assert_eq!(best.btc_target_price, dec!(0.01));
        assert_eq!(best.annualized_yield_pct, dec!(29.39));
    }

    #[test]
    fn test_midpoint_half_up_rounding_and_min_bid_filter() {
        let mut snapshots = HashMap::new();

        // Given bid $0.08 and ask $0.09, raw midpoint is $0.085 -> should round to $0.09
        snapshots.insert(
            "F261218C00012500".to_string(),
            OptionSnapshot {
                latest_quote: Some(OptionQuote {
                    bid_price: dec!(0.08),
                    bid_size: 50,
                    ask_price: dec!(0.09),
                    ask_size: 40,
                }),
                latest_trade: None,
                greeks: None,
                implied_volatility: Some(0.32),
            },
        );

        // Given bid $0.01 and ask $0.02, min_bid ($0.03) should filter it out
        snapshots.insert(
            "F261218C00013000".to_string(),
            OptionSnapshot {
                latest_quote: Some(OptionQuote {
                    bid_price: dec!(0.01),
                    bid_size: 100,
                    ask_price: dec!(0.02),
                    ask_size: 80,
                }),
                latest_trade: None,
                greeks: None,
                implied_volatility: Some(0.32),
            },
        );

        let rule = CoveredCallRule {
            cost_basis: dec!(12.42),
            min_bid: dec!(0.03),
            max_spread: dec!(0.10),
            min_dte: 1,
            max_dte: 21,
            max_delta: None,
        };

        let results =
            scan_snapshots(&snapshots, "2026-12-14", dec!(11.00), &rule).expect("scan succeeds");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].symbol, "F261218C00012500");
        assert_eq!(results[0].midpoint, dec!(0.09));
    }

    #[test]
    fn uses_spot_price_for_yield_when_above_cost_basis() {
        let mut snapshots = HashMap::new();
        snapshots.insert(
            "TSLA261216C00372500".to_string(),
            OptionSnapshot {
                latest_quote: Some(OptionQuote {
                    bid_price: dec!(1.87),
                    bid_size: 20,
                    ask_price: dec!(1.91),
                    ask_size: 20,
                }),
                latest_trade: None,
                greeks: None,
                implied_volatility: Some(0.45),
            },
        );

        let rule = CoveredCallRule {
            cost_basis: dec!(152.94),
            max_spread: dec!(1.00),
            min_bid: dec!(0.10),
            min_dte: 1,
            max_dte: 21,
            max_delta: None,
        };

        let results =
            scan_snapshots(&snapshots, "2026-12-15", dec!(365.97), &rule).expect("scan succeeds");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].midpoint, dec!(1.89));
        // ($1.89 / $365.97) * 365 * 100 = 188.50% (instead of 451.06% using $152.94 basis)
        assert_eq!(results[0].annualized_yield_pct, dec!(188.50));
    }
}
