use rust_decimal::dec;
use rusty_options::broker::alpaca::{AlpacaPaperClient, OptionChainQuery, OptionContractType};
use rusty_options::scanner::covered_call::{CoveredCallRule, scan_covered_calls};
use std::error::Error;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let _ = dotenvy::dotenv();

    let client = AlpacaPaperClient::from_env()?;
    let account = client.get_account().await?;

    println!(
        "Connected to Alpaca Paper Account {} | Status: {} | Options Level: {:?}",
        account.id, account.status, account.options_approved_level
    );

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

    for (ticker, rule) in &holdings {
        let spot_price = client.get_underlying_price(ticker).await?;
        let min_strike = rule.cost_basis.max(spot_price);

        let query = OptionChainQuery {
            expiration_date: None,
            expiration_date_lte: Some("2027-01-04"),
            contract_type: Some(OptionContractType::Call),
            strike_price_gte: Some(min_strike),
            strike_price_lte: None,
        };

        let chain = client.get_option_chain(ticker, &query).await?;
        let candidates = scan_covered_calls(&chain, "2026-12-14", rule)?;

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

    Ok(())
}
