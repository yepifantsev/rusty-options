use crate::scanner::covered_call::CoveredCallCandidate;
use crate::scanner::put::CashSecuredPutCandidate;
use rust_decimal::Decimal;
use serde::Serialize;
use std::error::Error;
use std::fs;
use std::path::Path;

#[derive(Debug, Serialize, PartialEq)]
pub struct PagesReport {
    pub generated_date_et: String,
    pub horizon_end_et: String,
    pub buying_power: Decimal,
    pub spot_prices: Vec<SpotQuoteSummary>,
    pub covered_calls: Vec<CoveredCallCandidate>,
    pub cash_secured_puts: Vec<CashSecuredPutCandidate>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct SpotQuoteSummary {
    pub symbol: String,
    pub spot_price: Decimal,
}

pub fn write_pages_report<P: AsRef<Path>>(
    path: P,
    report: &PagesReport,
) -> Result<(), Box<dyn Error>> {
    let path_ref = path.as_ref();
    if let Some(parent) = path_ref.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(report)?;
    fs::write(path_ref, format!("{json}\n"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::dec;

    #[test]
    fn serializes_pages_report_to_valid_pretty_json() {
        let report = PagesReport {
            generated_date_et: "2026-12-16".to_string(),
            horizon_end_et: "2027-01-06".to_string(),
            buying_power: dec!(100000.00),
            spot_prices: vec![SpotQuoteSummary {
                symbol: "F".to_string(),
                spot_price: dec!(11.49),
            }],
            covered_calls: Vec::new(),
            cash_secured_puts: Vec::new(),
        };

        let json = serde_json::to_string_pretty(&report).expect("serializes report");
        assert!(json.contains("\"generated_date_et\": \"2026-12-16\""));
        assert!(json.contains("\"symbol\": \"F\""));
    }
}
