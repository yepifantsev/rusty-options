use rust_decimal::{Decimal, dec};
use rusty_options::broker::alpaca::{AlpacaPaperClient, OptionChainQuery, OptionContractType};
use rusty_options::scanner::covered_call::{CoveredCallRule, scan_covered_calls};
use rusty_options::scanner::put::{CashSecuredPutRule, scan_cash_secured_puts};
use std::collections::HashMap;
use std::error::Error;
use std::str::FromStr;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let _ = dotenvy::dotenv();

    let client = AlpacaPaperClient::from_env()?;
    let account = client.get_account().await?;

    println!(
        "Connected to Alpaca Paper Account {} | Status: {} | Options Level: {:?}",
        account.id, account.status, account.options_approved_level
    );

    let today_ymd = "2026-12-15";
    let exp_lte = "2027-01-05";

    let holdings = [
        (
            "F",
            CoveredCallRule {
                cost_basis: dec!(12.42),
                min_bid: dec!(0.03), // Filters out $0.01-$0.02 low-premium contracts
                max_spread: dec!(0.05),
                min_dte: 1,
                max_dte: 21,
                max_delta: Some(0.30),
            },
        ),
        (
            "TSLA",
            CoveredCallRule {
                cost_basis: dec!(152.94),
                max_spread: dec!(1.00),
                min_bid: dec!(0.10),
                min_dte: 1,
                max_dte: 21,
                max_delta: Some(0.30),
            },
        ),
    ];

    let mut spot_prices: HashMap<&str, Decimal> = HashMap::new();

    for (ticker, rule) in &holdings {
        let spot_price = client.get_underlying_price(ticker).await?;
        spot_prices.insert(ticker, spot_price);

        let min_strike = rule.cost_basis.max(spot_price);

        let query = OptionChainQuery {
            expiration_date: None,
            expiration_date_lte: Some(exp_lte),
            contract_type: Some(OptionContractType::Call),
            strike_price_gte: Some(min_strike),
            strike_price_lte: None,
        };

        let chain = client.get_option_chain(ticker, &query).await?;
        let candidates = scan_covered_calls(&chain, today_ymd, rule)?;

        println!(
            "\n{} Covered Call Candidates (spot: ${:.2}, basis: ${}, min strike: ${:.2}, {} OTM matches):",
            ticker,
            spot_price,
            rule.cost_basis,
            min_strike,
            candidates.len()
        );

        for c in candidates.iter().take(5) {
            println!(
                "  {} | Exp: {} ({}d) | Strike: ${} | Bid/Ask: ${}/${} | Mid: ${} (+${}/ct) | BTC Target: ${} | Ann. Yield: {}%",
                c.symbol,
                c.expiration,
                c.dte,
                c.strike,
                c.bid,
                c.ask,
                c.midpoint,
                c.gross_credit_per_contract,
                c.btc_target_price,
                c.annualized_yield_pct
            );
        }
    }

    // Put scan flow
    let available_cash = account
        .options_buying_power
        .as_deref()
        .or(Some(account.buying_power.as_str()))
        .and_then(|s| Decimal::from_str(s).ok())
        .unwrap_or(Decimal::ZERO);

    let put_targets = [
        ("F", dec!(11.50), dec!(0.05)),
        ("TSLA", dec!(340.00), dec!(0.50)),
    ];

    for (ticker, max_entry_price, max_spread) in put_targets {
        if let Some(&spot) = spot_prices.get(ticker) {
            run_put_scan(
                &client,
                ticker,
                spot,
                max_entry_price,
                max_spread,
                available_cash,
                today_ymd,
                exp_lte,
            )
            .await?;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_put_scan(
    client: &AlpacaPaperClient,
    symbol: &str,
    spot: Decimal,
    max_entry_price: Decimal,
    max_spread: Decimal,
    available_cash: Decimal,
    today_ymd: &str,
    exp_lte: &str,
) -> Result<(), Box<dyn Error>> {
    // Only sell OTM puts at or below both spot price and your target entry price
    let max_strike = max_entry_price.min(spot);

    let query = OptionChainQuery {
        expiration_date: None,
        expiration_date_lte: Some(exp_lte),
        contract_type: Some(OptionContractType::Put),
        strike_price_gte: None,
        strike_price_lte: Some(max_strike),
    };

    let chain = client.get_option_chain(symbol, &query).await?;

    let rule = CashSecuredPutRule {
        max_strike,
        max_spread,
        min_bid: dec!(0.03),
        min_dte: 1,
        max_dte: 21,
        max_abs_delta: Some(0.30),
    };

    let all_matches = scan_cash_secured_puts(&chain, today_ymd, &rule)?;

    // Filter to contracts your cash buying power can cover (1 contract = strike * 100)
    let affordable: Vec<_> = all_matches
        .into_iter()
        .filter(|c| c.required_collateral <= available_cash)
        .collect();

    println!(
        "\n{symbol} Cash-Secured Put Candidates (spot: ${spot:.2}, max strike: ${max_strike:.2}, buying power: ${available_cash:.2} — {} matches):",
        affordable.len()
    );

    for c in affordable.iter().take(5) {
        let delta_str = c
            .delta
            .map(|d| format!("{d:.2}"))
            .unwrap_or_else(|| "n/a".to_string());
        println!(
            "  {} | Exp: {} ({}d) | Strike: ${:.2} | Collateral: ${:.2} | Bid/Ask: ${:.2}/${:.2} | Mid: ${:.2} (+${:.2}/ct) | Delta: {} | BTC Target: ${:.2} | Ann. Yield: {:.2}%",
            c.symbol,
            c.expiration,
            c.dte,
            c.strike,
            c.required_collateral,
            c.bid,
            c.ask,
            c.midpoint,
            c.gross_credit_per_contract,
            delta_str,
            c.btc_target_price,
            c.annualized_yield_pct
        );
    }

    Ok(())
}
