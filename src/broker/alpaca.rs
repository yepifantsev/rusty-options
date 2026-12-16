use reqwest::Client;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::error::Error;
use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};

const PAPER_TRADING_BASE_URL: &str = concat!("https://", "paper-api", ".alpaca.markets");
const MARKET_DATA_BASE_URL: &str = concat!("https://", "data", ".alpaca.markets");
const MAX_DAILY_ORDERS: u32 = 300;

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Position {
    pub symbol: String,
    pub qty: String,
    pub asset_class: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct OpenOrder {
    pub id: String,
    pub symbol: String,
    pub side: String,
    pub status: String,
    pub limit_price: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LatestStockQuoteResponse {
    quote: StockQuote,
}

#[derive(Debug, Deserialize)]
struct StockQuote {
    #[serde(rename = "ap")]
    ask_price: Decimal,
    #[serde(rename = "bp")]
    bid_price: Decimal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionContractType {
    Call,
    Put,
}

impl OptionContractType {
    pub fn as_api_str(self) -> &'static str {
        match self {
            Self::Call => "call",
            Self::Put => "put",
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct OptionChainQuery<'a> {
    pub expiration_date: Option<&'a str>,
    pub expiration_date_lte: Option<&'a str>,
    pub contract_type: Option<OptionContractType>,
    pub strike_price_gte: Option<Decimal>,
    pub strike_price_lte: Option<Decimal>,
}

#[derive(Debug)]
pub enum BrokerError {
    MissingEnvVar(String),
    DailyOrderLimitReached(u32),
    Http(reqwest::Error),
    Api { status: u16, body: String },
}

impl fmt::Display for BrokerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingEnvVar(var) => write!(f, "Missing required environment variable: {var}"),
            Self::DailyOrderLimitReached(count) => {
                write!(
                    f,
                    "Daily order circuit breaker triggered at {count}/{MAX_DAILY_ORDERS}"
                )
            }
            Self::Http(err) => write!(f, "HTTP request failed: {err}"),
            Self::Api { status, body } => write!(f, "Alpaca API error ({status}): {body}"),
        }
    }
}

impl Error for BrokerError {}

impl From<reqwest::Error> for BrokerError {
    fn from(err: reqwest::Error) -> Self {
        Self::Http(err)
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PaperAccount {
    pub id: String,
    pub status: String,
    pub currency: String,
    pub buying_power: String,
    pub options_buying_power: Option<String>,
    pub options_approved_level: Option<u8>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct OptionChainResponse {
    pub snapshots: HashMap<String, OptionSnapshot>,
    pub next_page_token: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct OptionSnapshot {
    #[serde(rename = "latestQuote")]
    pub latest_quote: Option<OptionQuote>,
    #[serde(rename = "latestTrade")]
    pub latest_trade: Option<OptionTrade>,
    pub greeks: Option<OptionGreeks>,
    #[serde(rename = "impliedVolatility")]
    pub implied_volatility: Option<f64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct OptionQuote {
    #[serde(rename = "bp")]
    pub bid_price: Decimal,
    #[serde(rename = "bs")]
    pub bid_size: u64,
    #[serde(rename = "ap")]
    pub ask_price: Decimal,
    #[serde(rename = "as")]
    pub ask_size: u64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct OptionTrade {
    #[serde(rename = "p")]
    pub price: Decimal,
    #[serde(rename = "s")]
    pub size: u64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct OptionGreeks {
    pub delta: Option<f64>,
    pub gamma: Option<f64>,
    pub theta: Option<f64>,
    pub vega: Option<f64>,
    pub rho: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct OptionOrderRequest {
    pub symbol: String,
    pub qty: String,
    pub side: String,
    pub position_intent: String,
    #[serde(rename = "type")]
    pub order_type: String,
    pub time_in_force: String,
    pub limit_price: Decimal,
}

#[derive(Debug, Deserialize)]
pub struct OrderResponse {
    pub id: String,
    pub status: String,
    pub symbol: Option<String>,
}

pub struct AlpacaPaperClient {
    http: Client,
    api_key: String,
    api_secret: String,
    daily_order_count: AtomicU32,
}

impl AlpacaPaperClient {
    pub fn from_env() -> Result<Self, BrokerError> {
        let api_key = env::var("APCA_API_KEY_ID")
            .map_err(|_| BrokerError::MissingEnvVar("APCA_API_KEY_ID".to_string()))?;
        let api_secret = env::var("APCA_API_SECRET_KEY")
            .map_err(|_| BrokerError::MissingEnvVar("APCA_API_SECRET_KEY".to_string()))?;

        if api_key.trim().is_empty() {
            return Err(BrokerError::MissingEnvVar("APCA_API_KEY_ID".to_string()));
        }
        if api_secret.trim().is_empty() {
            return Err(BrokerError::MissingEnvVar(
                "APCA_API_SECRET_KEY".to_string(),
            ));
        }

        Ok(Self {
            http: Client::new(),
            api_key,
            api_secret,
            daily_order_count: AtomicU32::new(0),
        })
    }

    pub async fn get_account(&self) -> Result<PaperAccount, BrokerError> {
        let url = format!("{PAPER_TRADING_BASE_URL}/v2/account");
        let resp = self
            .http
            .get(&url)
            .header("APCA-API-KEY-ID", &self.api_key)
            .header("APCA-API-SECRET-KEY", &self.api_secret)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(BrokerError::Api {
                status: status.as_u16(),
                body,
            });
        }

        Ok(resp.json::<PaperAccount>().await?)
    }

    pub async fn get_option_chain(
        &self,
        underlying_symbol: &str,
        query: &OptionChainQuery<'_>,
    ) -> Result<OptionChainResponse, BrokerError> {
        let url = format!("{MARKET_DATA_BASE_URL}/v1beta1/options/snapshots/{underlying_symbol}");
        let mut all_snapshots = HashMap::new();
        let mut page_token: Option<String> = None;

        for _ in 0..10 {
            let mut req = self
                .http
                .get(&url)
                .header("APCA-API-KEY-ID", &self.api_key)
                .header("APCA-API-SECRET-KEY", &self.api_secret)
                .query(&[("feed", "indicative"), ("limit", "100")]);

            if let Some(exp) = query.expiration_date {
                req = req.query(&[("expiration_date", exp)]);
            }
            if let Some(exp_lte) = query.expiration_date_lte {
                req = req.query(&[("expiration_date_lte", exp_lte)]);
            }
            if let Some(contract_type) = query.contract_type {
                req = req.query(&[("type", contract_type.as_api_str())]);
            }
            if let Some(min_strike) = query.strike_price_gte {
                req = req.query(&[("strike_price_gte", min_strike.to_string())]);
            }
            if let Some(max_strike) = query.strike_price_lte {
                req = req.query(&[("strike_price_lte", max_strike.to_string())]);
            }
            if let Some(ref token) = page_token {
                req = req.query(&[("page_token", token)]);
            }

            let resp = req.send().await?;
            let status = resp.status();
            if !status.is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(BrokerError::Api {
                    status: status.as_u16(),
                    body,
                });
            }

            let page = resp.json::<OptionChainResponse>().await?;
            all_snapshots.extend(page.snapshots);

            match page.next_page_token {
                Some(next) if !next.is_empty() => page_token = Some(next),
                _ => break,
            }
        }

        Ok(OptionChainResponse {
            snapshots: all_snapshots,
            next_page_token: None,
        })
    }

    pub async fn submit_option_order(
        &self,
        order: &OptionOrderRequest,
    ) -> Result<OrderResponse, BrokerError> {
        self.record_order_action()?;

        let url = format!("{PAPER_TRADING_BASE_URL}/v2/orders");
        let resp = self
            .http
            .post(&url)
            .header("APCA-API-KEY-ID", &self.api_key)
            .header("APCA-API-SECRET-KEY", &self.api_secret)
            .json(order)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(BrokerError::Api {
                status: status.as_u16(),
                body,
            });
        }

        Ok(resp.json::<OrderResponse>().await?)
    }

    pub fn record_order_action(&self) -> Result<u32, BrokerError> {
        let current = self.daily_order_count.load(Ordering::SeqCst);
        if current >= MAX_DAILY_ORDERS {
            return Err(BrokerError::DailyOrderLimitReached(current));
        }
        Ok(self.daily_order_count.fetch_add(1, Ordering::SeqCst) + 1)
    }

    pub async fn get_underlying_price(&self, symbol: &str) -> Result<Decimal, BrokerError> {
        let url = format!("{MARKET_DATA_BASE_URL}/v2/stocks/{symbol}/quotes/latest");
        let resp = self
            .http
            .get(&url)
            .header("APCA-API-KEY-ID", &self.api_key)
            .header("APCA-API-SECRET-KEY", &self.api_secret)
            .query(&[("feed", "iex")])
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(BrokerError::Api {
                status: status.as_u16(),
                body,
            });
        }

        let parsed = resp.json::<LatestStockQuoteResponse>().await?;
        if parsed.quote.bid_price > Decimal::ZERO && parsed.quote.ask_price > Decimal::ZERO {
            Ok((parsed.quote.bid_price + parsed.quote.ask_price) / Decimal::from(2))
        } else {
            Ok(parsed.quote.ask_price.max(parsed.quote.bid_price))
        }
    }

    pub async fn get_positions(&self) -> Result<Vec<Position>, BrokerError> {
        let url = format!("{PAPER_TRADING_BASE_URL}/v2/positions");
        let resp = self
            .http
            .get(&url)
            .header("APCA-API-KEY-ID", &self.api_key)
            .header("APCA-API-SECRET-KEY", &self.api_secret)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(BrokerError::Api {
                status: status.as_u16(),
                body,
            });
        }

        Ok(resp.json::<Vec<Position>>().await?)
    }

    pub async fn get_open_orders(&self) -> Result<Vec<OpenOrder>, BrokerError> {
        let url = format!("{PAPER_TRADING_BASE_URL}/v2/orders");
        let resp = self
            .http
            .get(&url)
            .header("APCA-API-KEY-ID", &self.api_key)
            .header("APCA-API-SECRET-KEY", &self.api_secret)
            .query(&[("status", "open")])
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(BrokerError::Api {
                status: status.as_u16(),
                body,
            });
        }

        Ok(resp.json::<Vec<OpenOrder>>().await?)
    }

    pub async fn get_order(&self, order_id: &str) -> Result<OpenOrder, BrokerError> {
        let url = format!("{PAPER_TRADING_BASE_URL}/v2/orders/{order_id}");
        let resp = self
            .http
            .get(&url)
            .header("APCA-API-KEY-ID", &self.api_key)
            .header("APCA-API-SECRET-KEY", &self.api_secret)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(BrokerError::Api {
                status: status.as_u16(),
                body,
            });
        }

        Ok(resp.json::<OpenOrder>().await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::dec;

    #[test]
    fn deserializes_option_chain_snapshot_with_decimals() {
        let raw_json = r#"{
            "snapshots": {
                "F261218C00012500": {
                    "latestQuote": { "bp": 0.03, "bs": 35, "ap": 0.04, "as": 15 },
                    "latestTrade": { "p": 0.04, "s": 2 },
                    "greeks": { "delta": 0.14, "gamma": 0.18, "theta": -0.01, "vega": 0.01, "rho": 0.001 },
                    "impliedVolatility": 0.34
                }
            },
            "next_page_token": null
        }"#;

        let parsed: OptionChainResponse = serde_json::from_str(raw_json).expect("valid test JSON");
        let snap = parsed
            .snapshots
            .get("F261218C00012500")
            .expect("contract present");
        let quote = snap.latest_quote.as_ref().expect("quote present");

        assert_eq!(quote.bid_price, dec!(0.03));
        assert_eq!(quote.ask_price, dec!(0.04));
        assert_eq!(quote.ask_price - quote.bid_price, dec!(0.01));
    }

    #[test]
    fn enforces_daily_order_circuit_breaker() {
        let client = AlpacaPaperClient {
            http: Client::new(),
            api_key: "test_key".to_string(),
            api_secret: "test_secret".to_string(),
            daily_order_count: AtomicU32::new(MAX_DAILY_ORDERS),
        };

        assert!(matches!(
            client.record_order_action(),
            Err(BrokerError::DailyOrderLimitReached(300))
        ));
    }

    #[test]
    fn formats_contract_type_for_api() {
        assert_eq!(OptionContractType::Call.as_api_str(), "call");
        assert_eq!(OptionContractType::Put.as_api_str(), "put");
    }
}
