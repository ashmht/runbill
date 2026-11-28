# Runbill
Runbill is a Rust billing workbench for metered products. Its contract adjustment workflow answers a finance question: a customer negotiated a lower price effective last month. Which usage changed, what credit is due, and has the customer received it?

## Review a contract amendment

The sample customer pays for records processed. The first 400 million records cost $12.50 per million. Another 800 million were originally billed at that rate. A December 2 amendment sets their price to $10 effective November 15. The original bill is $15,000, the revised bill is $13,000, and the credit is $2,000.

```sh
cargo run --locked --bin adjust -- review examples/metered-invoice.json 2026-12-02 > review.html
cargo run --locked --bin adjust -- approve credits.sqlite examples/metered-invoice.json 2026-12-02 finance
cargo run --locked --bin adjust -- audit credits.sqlite credit:inv_november:2026-12-02
```

Open `review.html` for the line comparison. Use `preview` instead of `review` for machine-readable JSON. Approving with no payment ID records an open invoice credit locally. Audit reads the evidence pinned at approval, reviewer, incremental amount, delivery state and provider reference. A later amendment can increase the cumulative credit. Approval subtracts earlier credits before recording the difference.

### Whop sandbox

For an invoice already collected through Whop, supply the matching sandbox payment ID as the final argument to `approve` in a fresh journal. The payment must belong to the specified sandbox account, carry the matching `metadata.billing_invoice`, and have the invoice's USD total. Use the corresponding invoice fixture and amount when preparing your sandbox payment. The adapter verifies the payment and its refundable balance before submitting the partial refund.

```sh
# Set WHOP_SANDBOX_API_KEY and WHOP_SANDBOX_ACCOUNT_ID locally.
cargo run --locked --bin adjust -- approve paid.sqlite examples/metered-invoice.json 2026-12-02 finance pay_YOUR_PAYMENT
cargo run --locked --bin adjust -- deliver-whop paid.sqlite credit:inv_november:2026-12-02
cargo run --locked --bin adjust -- audit paid.sqlite credit:inv_november:2026-12-02
```

Repeat `deliver-whop` to reconcile. A successful POST acknowledges submission. Confirmation requires a succeeded refund with the same credit reference, payment, account, currency and amount. The adapter follows pagination and sends decimal major units using an exact JSON number. The sandbox key needs `payment:basic:read` and `payment:manage`.

If a worker loses the response, it looks up the refund before retrying. The durable first-attempt timestamp and caller fingerprint bound retries to the original credential and the first 23 hours. Whop retains keys for 24 hours. After that cutoff, an ambiguous operation stays in review until the provider supplies matching evidence. A review record is inspectable with `audit`. An operator can investigate it using the credit and payment references. [Refund payment](https://docs.whop.com/api-reference/payments/refund-payment) · [Idempotent requests](https://docs.whop.com/developer/api/idempotency) · [List refunds](https://docs.whop.com/api-reference/refunds/list-refunds)

### Scope and tradeoffs

Each fixture represents one issued USD invoice line, one customer and one meter, using daily contract boundaries and one merchant per journal. A batch includes immutable usage event IDs, units and service dates. The engine deduplicates identical deliveries, rejects conflicting evidence, and reproduces the issued total before calculating a change. Rate selection uses service date and terms known as of the review date. It accumulates fractional cents across the invoice line, then rounds half up. Customer IDs, meters and contracts are independent of the payment provider.

SQLite keeps the journal and approvals atomic on a single machine. The reviewer is a local operator label. A shared deployment would need authenticated approval, authoritative imports of signed contract terms and invoice/payment mappings, and regularly scheduled reconciliation. Tax adjustments, mixed currencies, partially paid invoices, debit notes, and payout settlement are outside this version. In particular, collecting an open invoice for its corrected balance requires the invoicing system to consume the recorded credit.

## Workspace reservation demo

A separate interactive example lets two agents compete for the remaining workspace budget. Inspect the winner's quote, publish a new price, and deliver usage twice to see the final charge of $0.53.

## Run locally
Install stable Rust with Cargo and a C compiler (for bundled SQLite). From this directory:

    cargo test -- --nocapture
    cargo run

Open http://127.0.0.1:8080. Activate Team, start two agents, publish price v2, then expand the admitted run and deliver final usage. Replay the event. For a fresh workspace, stop the process and run with a new database filename, e.g. `cargo run -- second.sqlite`.

## Design decisions
Each request opens its own SQLite connection. An immediate write transaction serializes admission with settlement. Available budget equals the workspace limit minus open holds and settled usage. Persisting declined decisions gives identical retries a stable outcome. A new attempt needs a new run ID. Final usage is one immutable pair of token counts per run. A conflicting replay fails.

Prices are integer microdollars per token. The model simulator permits at most 20,000 tokens in each direction. At v1 its maximum cost is 800,000 microdollars. Actual usage of 17,000 input and 12,000 output tokens at 10 and 30 microdollars costs 530,000. Settlement joins the version stored at admission, even after v2 doubles both rates. The explorer reads totals and details in one database snapshot.

## Failure and scale boundaries
SQLite transactions roll back interrupted writes. A crash after inference and before settlement leaves the reservation open. The simulator allows the operator to redeliver final usage after restart. A live provider integration would need durable request IDs and reconciliation against provider usage before releasing ambiguous holds.

This is a single-workspace loopback demo. Checkout and inference are simulated. SQLite serializes writers across the database. Separate workspace partitions could increase aggregate throughput while retaining one serialization point per budget. The contention test exercises one hot budget.

## Verify locally

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --locked
python3 tests/http_contract.py
```

## Billing contract

A run ID is the idempotency key for admission and final usage. Send `X-Runbill: demo` on POST requests. Add `Prefer: return=minimal` for a 204 acknowledgement on success. In this mode a declined reservation returns 409, including on replay. The default response includes the full workspace snapshot for existing clients.

| Request | Outcome |
| --- | --- |
| `POST /reserve/{id}` | Persist the first decision and quote. An identical retry returns the same admission decision in run history. |
| `POST /settle/{id}` with `{"inputs":17000,"outputs":12000}` | Settle once, using the quoted rates. A matching replay succeeds. |
| Settlement with different counts, or settlement of a declined run | Return 409 and keep the original decision and charge. |
| Unknown run, malformed JSON, out-of-range usage | Return 404, 400, or 422 respectively. |
| Database busy beyond the writer timeout | Return 503. Retry with the same run ID and payload. |

## Budget integrity and recovery

Admission reads two counters under the writer lock. Database triggers update the counters in the same statement as the run record. A failed counter write rolls back the run change. The first startup on a legacy database backfills counters and installs the triggers in one transaction. Later startups check the schema version.

Run `cargo run -- --reconcile runbill.sqlite` to independently sum the run history and compare it with the counters in a single read snapshot. A mismatch returns a nonzero exit code. Preserve the database and investigate the affected records before attempting a repair. The command opens the database read-only.

The integration tests cover concurrent admission, conflicting final deliveries, zero-cost settlement, injected write failure, restart, legacy migration, and counter drift. The bill explorer reads full history. A large deployment would need pagination and bounded read latency, and workload measurements across many workspaces before choosing a partitioning scheme.
