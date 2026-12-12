use rusty_options::broker::alpaca::AlpacaPaperClient;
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

    let chain = client.get_option_chain("F", Some("2026-12-18")).await?;
    println!(
        "Fetched {} option contracts for F (2026-12-18):",
        chain.snapshots.len()
    );

    let mut contracts: Vec<_> = chain.snapshots.iter().collect();
    contracts.sort_by_key(|(sym_a, _)| *sym_a);

    for (symbol, snapshot) in contracts.into_iter().take(10) {
        if let Some(quote) = &snapshot.latest_quote {
            println!(
                "  {symbol} | Bid: ${:.2} (x{}) | Ask: ${:.2} (x{}) | IV: {:.1}%",
                quote.bid_price,
                quote.bid_size,
                quote.ask_price,
                quote.ask_size,
                snapshot.implied_volatility.unwrap_or(0.0) * 100.0
            );
        }
    }

    Ok(())
}
