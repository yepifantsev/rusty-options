use rust_decimal::{Decimal, dec};
use rusty_options::broker::alpaca::{
    AlpacaPaperClient, OpenOrder, OptionChainQuery, OptionContractType, OptionOrderRequest,
    Position,
};
use rusty_options::output::pages::{PagesReport, SpotQuoteSummary, write_pages_report};
use rusty_options::scanner::covered_call::{
    CoveredCallCandidate, CoveredCallRule, OccSymbol, scan_covered_calls,
};
use rusty_options::scanner::put::{
    CashSecuredPutCandidate, CashSecuredPutRule, scan_cash_secured_puts,
};
use std::collections::HashMap;
use std::error::Error;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::sleep;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let _ = dotenvy::dotenv();

    let client = AlpacaPaperClient::from_env()?;
    let account = client.get_account().await?;

    let execute_paper = std::env::args().any(|arg| arg == "--execute-paper");
    let positions = if execute_paper {
        client.get_positions().await?
    } else {
        Vec::new()
    };
    let open_orders = if execute_paper {
        client.get_open_orders().await?
    } else {
        Vec::new()
    };

    println!(
        "Connected to Alpaca Paper Account {} | Status: {} | Options Level: {:?}",
        account.id, account.status, account.options_approved_level
    );

    let (today_ymd, exp_lte) = current_et_date_and_horizon(21);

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
    let mut all_covered_calls: Vec<CoveredCallCandidate> = Vec::new();

    for (ticker, rule) in &holdings {
        let spot_price = client.get_underlying_price(ticker).await?;
        spot_prices.insert(ticker, spot_price);

        let min_strike = rule.cost_basis.max(spot_price);

        let query = OptionChainQuery {
            expiration_date: None,
            expiration_date_lte: Some(&exp_lte),
            contract_type: Some(OptionContractType::Call),
            strike_price_gte: Some(min_strike),
            strike_price_lte: None,
        };

        let chain = client.get_option_chain(ticker, &query).await?;
        let candidates = scan_covered_calls(&chain, &today_ymd, spot_price, rule)?;

        println!(
            "\n{} Covered Call Candidates (spot: ${:.2}, basis: ${}, min strike: ${:.2}, {} OTM matches):",
            ticker,
            spot_price,
            rule.cost_basis,
            min_strike,
            candidates.len()
        );

        if execute_paper {
            execute_covered_call_paper(&client, ticker, &candidates, &positions, &open_orders)
                .await?;
        }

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

        all_covered_calls.extend(candidates);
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

    let mut all_puts: Vec<CashSecuredPutCandidate> = Vec::new();

    for (ticker, max_entry_price, max_spread) in put_targets {
        if let Some(&spot) = spot_prices.get(ticker) {
            let puts = run_put_scan(
                &client,
                ticker,
                spot,
                max_entry_price,
                max_spread,
                available_cash,
                &today_ymd,
                &exp_lte,
            )
            .await?;
            all_puts.extend(puts);
        }
    }

    if let Some(export_path) = parse_export_json_arg() {
        let mut spot_list: Vec<SpotQuoteSummary> = spot_prices
            .iter()
            .map(|(&sym, &price)| SpotQuoteSummary {
                symbol: sym.to_string(),
                spot_price: price,
            })
            .collect();
        spot_list.sort_by(|a, b| a.symbol.cmp(&b.symbol));

        let report = PagesReport {
            generated_date_et: today_ymd,
            horizon_end_et: exp_lte,
            buying_power: available_cash,
            spot_prices: spot_list,
            covered_calls: all_covered_calls,
            cash_secured_puts: all_puts,
        };

        write_pages_report(&export_path, &report)?;
        println!("\nExported dashboard data to {export_path}");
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
) -> Result<Vec<CashSecuredPutCandidate>, Box<dyn Error>> {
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

    Ok(affordable)
}

async fn execute_covered_call_paper(
    client: &AlpacaPaperClient,
    ticker: &str,
    candidates: &[CoveredCallCandidate],
    positions: &[Position],
    open_orders: &[OpenOrder],
) -> Result<(), Box<dyn Error>> {
    // 1. Check if we already hold a short call on this ticker -> if so, ensure GTC BTC order exists
    for pos in positions {
        if pos.asset_class == "us_option"
            && let Ok(occ) = OccSymbol::parse(&pos.symbol)
            && occ.underlying == ticker
            && occ.contract_type == OptionContractType::Call
        {
            let qty_num: i32 = pos.qty.parse().unwrap_or(0);
            if qty_num < 0 {
                let has_open_btc = open_orders
                    .iter()
                    .any(|o| o.symbol == pos.symbol && o.side == "buy");
                if has_open_btc {
                    println!(
                        "  [Paper Exec] {ticker}: Short position {} already has an active BTC order.",
                        pos.symbol
                    );
                } else if let Some(matching) = candidates.iter().find(|c| c.symbol == pos.symbol) {
                    let btc_req = OptionOrderRequest {
                        symbol: pos.symbol.clone(),
                        qty: qty_num.unsigned_abs().to_string(),
                        side: "buy".to_string(),
                        position_intent: "buy_to_close".to_string(),
                        order_type: "limit".to_string(),
                        time_in_force: "gtc".to_string(),
                        limit_price: matching.btc_target_price,
                    };
                    let resp = client.submit_option_order(&btc_req).await?;
                    println!(
                        "  [Paper Exec] Staged missing GTC Buy-to-Close for {} @ ${} (Order ID: {})",
                        pos.symbol, matching.btc_target_price, resp.id
                    );
                }
                return Ok(());
            }
        }
    }

    // 2. Skip if there is already a pending Sell-to-Open order on this underlying
    let has_pending_sto = open_orders.iter().any(|o| {
        o.side == "sell"
            && OccSymbol::parse(&o.symbol)
                .map(|occ| occ.underlying == ticker)
                .unwrap_or(false)
    });
    if has_pending_sto {
        println!("  [Paper Exec] {ticker}: Pending Sell-to-Open order already exists; skipping.");
        return Ok(());
    }

    // 3. Verify underlying share collateral (>= 100 shares in paper account)
    let share_qty = positions
        .iter()
        .find(|p| p.symbol == ticker && p.asset_class == "us_equity")
        .and_then(|p| Decimal::from_str(&p.qty).ok())
        .unwrap_or(Decimal::ZERO);

    let max_contracts = (share_qty / dec!(100)).floor();
    if max_contracts < Decimal::ONE {
        println!(
            "  [Paper Exec] {ticker}: Insufficient paper shares ({share_qty} held; need >= 100) to sell covered calls."
        );
        return Ok(());
    }

    let Some(best) = candidates.first() else {
        println!("  [Paper Exec] {ticker}: No qualifying covered call candidates.");
        return Ok(());
    };

    // 4. Submit Sell-to-Open limit order at midpoint (1 contract for safe paper testing)
    let sto_req = OptionOrderRequest {
        symbol: best.symbol.clone(),
        qty: "1".to_string(),
        side: "sell".to_string(),
        position_intent: "sell_to_open".to_string(),
        order_type: "limit".to_string(),
        time_in_force: "day".to_string(),
        limit_price: best.midpoint,
    };

    let sto_resp = client.submit_option_order(&sto_req).await?;
    println!(
        "  [Paper Exec] Submitted Sell-to-Open: 1x {} @ ${} (Order ID: {}, Status: {})",
        best.symbol, best.midpoint, sto_resp.id, sto_resp.status
    );

    // 5. Poll briefly (up to 6s) for immediate fill; if filled, stage paired GTC Buy-to-Close
    for _ in 0..3 {
        sleep(Duration::from_secs(2)).await;
        let status_check = client.get_order(&sto_resp.id).await?;
        if status_check.status == "filled" {
            let btc_req = OptionOrderRequest {
                symbol: best.symbol.clone(),
                qty: "1".to_string(),
                side: "buy".to_string(),
                position_intent: "buy_to_close".to_string(),
                order_type: "limit".to_string(),
                time_in_force: "gtc".to_string(),
                limit_price: best.btc_target_price,
            };
            let btc_resp = client.submit_option_order(&btc_req).await?;
            println!(
                "  [Paper Exec] STO Filled! Paired GTC Buy-to-Close placed @ ${} (Order ID: {})",
                best.btc_target_price, btc_resp.id
            );
            return Ok(());
        }
    }

    println!(
        "  [Paper Exec] STO still pending fill. Re-run with --execute-paper once filled to stage GTC BTC @ ${}.",
        best.btc_target_price
    );

    Ok(())
}

fn format_days_to_ymd(days_since_epoch: i64) -> String {
    // Inverse of Howard Hinnant civil-from-days algorithm
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

fn current_et_date_and_horizon(horizon_days: i64) -> (String, String) {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs() as i64;
    // Offset UTC by -5 hours for US Eastern (EST) market date
    let et_days = (now_secs - 5 * 3600).div_euclid(86_400);
    (
        format_days_to_ymd(et_days),
        format_days_to_ymd(et_days + horizon_days),
    )
}

fn parse_export_json_arg() -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--export-json" {
            return args.next();
        }
        if let Some(val) = arg.strip_prefix("--export-json=") {
            return Some(val.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_civil_days_to_ymd_accurately() {
        // Unix epoch baseline (1970-01-01 = day 0)
        assert_eq!(format_days_to_ymd(0), "1970-01-01");

        // Year-end rollover verification (2026-12-16 + 21 days -> 2027-01-06)
        // 2026-12-16 is 20,803 days since 1970-01-01
        assert_eq!(format_days_to_ymd(20_803), "2026-12-16");
        assert_eq!(format_days_to_ymd(20_803 + 21), "2027-01-06");

        // Leap-year date verification (2028-02-29 = day 21,243)
        assert_eq!(format_days_to_ymd(21_243), "2028-02-29");
    }

    #[test]
    fn current_et_date_and_horizon_returns_valid_ymd_pair() {
        let (today, horizon) = current_et_date_and_horizon(21);
        assert_eq!(today.len(), 10);
        assert_eq!(horizon.len(), 10);
        assert_eq!(&today[4..5], "-");
        assert_eq!(&today[7..8], "-");
        assert_ne!(today, horizon);
    }
}
