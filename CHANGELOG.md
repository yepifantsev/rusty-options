# Changelog

All notable changes to this project will be documented in this file.

## [0.2.0] - 2026-12-16

### Bug Fixes

- **ci**: Step-level env check for live smoke test
- **scanner**: Addressing rounding and filtering out min bid that is too low

### Code Refactoring

- **broker**: Standardize monetary fields on rust_decimal

### Features

- **broker**: Add Alpaca Paper API client
- **scanner**: Add covered call scanner with OCC parsing and spot/basis strike floor
- **scanner**: Add cash-secured put scanner and buying power filter
- **exec**: Add --execute-paper covered call and GTC BTC loop
- **pages**: Add JSON report exporter, static dashboard, and scheduled workflow

