# Project Architecture & AI Agent Guide (`rusty-options`)

## Core Pattern: Separated Data & Execution Pipeline
To allow fast local iteration, safe paper-trading tests, and static GitHub Pages reporting, keep data ingestion, options math, and output generation strictly separated:

1. **Broker & Market Data Layer (`src/broker/*.rs`)**
   - **Responsibility:** Authenticates with broker APIs (e.g., Alpaca Paper/Live REST endpoints) via environment variables (`APCA_API_KEY_ID`, `APCA_API_SECRET_KEY`) and fetches raw option chain snapshots or submits orders.
   - **Rules:** Never hardcode credentials or commit `.env` files. Enforce a hard daily order-message circuit breaker (`MAX_DAILY_ORDERS <= 300`) across all `POST`, `PATCH`, and `DELETE` order calls to stay safely below the CBOE 390-order Professional threshold.

2. **Scanner & Strategy Logic Layer (`src/scanner/*.rs`)**
   - **Responsibility:** Pure domain logic—filters option chains by liquidity (`ask - bid`), calculates implied yields, evaluates covered calls or calendar/vertical spread mispricings, and builds typed view-models.
   - **Rules:** Keep functions pure and deterministic with zero network or file I/O so strategy math can be unit-tested offline without hitting live APIs.

3. **Output & Presentation Layer (`src/output/*.rs` & `docs/`)**
   - **Responsibility:** Serializes scan results into static artifacts (`docs/data.json` or static HTML) for GitHub Pages deployment, or formats CLI/bot alerts.
   - **Rules:** Keep frontend assets in `docs/` dependency-free or lightweight so GitHub Actions can publish static updates cleanly.

## Rust Standards & Safety Rules
- **No Shortcuts:** Do not silence compiler warnings with `#[allow(...)]` or use `.unwrap()` / `.expect()` on fallible network, JSON parsing, or user-input paths. Propagate errors cleanly using `Result<T, E>` and the `?` operator.
- **Explicit Types:** Define strongly typed `struct`s with `#[derive(Debug, Serialize, Deserialize)]` for all API payloads and internal models. When adding live financial calculations, prefer exact decimal types (`rust_decimal`) over floating-point (`f64`) for dollar amounts and strike math.
- **Human-in-the-Loop Default:** Any live order execution path must default to read-only scan mode or paper-trading endpoints (`paper-api.alpaca.markets`) unless explicitly configured otherwise.

## Verification & Quality Gates
Before finishing any task or committing changes, run and pass:
1. `cargo fmt --check`
2. `cargo clippy --all-targets -- -D warnings`
3. `cargo test`
4. `cargo build`

## Checklist: Adding or Updating Features
- Changing broker endpoints, headers, or auth? -> Edit `src/broker/<module>.rs`.
- Changing strike filters, spread formulas, or risk thresholds? -> Edit `src/scanner/<module>.rs` and add unit tests.
- Changing GitHub Pages JSON/HTML output? -> Edit `src/output/<module>.rs` and verify `docs/` output.
- Changing CI schedule or GitHub Pages deployment? -> Edit `.github/workflows/*.yml`.
