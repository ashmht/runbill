# Runbill

Runbill is a Rust billing workbench for metered products. It handles two decisions made at different times. Before a run starts, can the workspace afford it? After an invoice goes out, what credit does a backdated price change justify? In both cases, applying today's price to yesterday's usage can produce a plausible but incorrect bill.

## Architecture

The online reservation service and the invoice adjustment CLI are independently runnable. The service bills simulated token usage. The CLI takes an issued invoice, its usage batches and its contract history as inputs. They use separate SQLite databases. Exporting runs into invoices would require an integration between them.

| Decision | What Runbill records | Why it records it there |
| --- | --- | --- |
| Admit a run | The first decision for the run ID, its price version and maximum cost, under the same writer lock as the budget check. | Two callers can see the same available dollar. Taking the lock before reading the balance gives only one of them the last affordable hold. |
| Settle usage | One final pair of token counts and a charge calculated at the reserved price. | Publishing a new price while the run is in flight cannot change its bill. Identical retries return the charge, while conflicting counts surface an error. |
| Approve a correction | The original invoice facts, the terms known on the review date, the reviewer and the incremental credit. | A later amendment can increase the total owed. Subtracting prior approvals in the same transaction prevents a second credit for the first amendment. |
| Deliver a refund | A durable refund intent before contacting Whop, then the observed provider outcome. | The provider can accept a refund and the caller can lose the reply. Recording intent makes that ambiguity recoverable after restart. |

SQLite gives each workflow one place to commit a financial decision and its evidence. The cost is one writer per database. Across the payment API, a local commit cannot establish that cash moved. Runbill reconciles by credit reference. If the outcome is still ambiguous after the safe retry window, finance must investigate.

The two sets of invariants can be exercised independently. [Budget tests](tests/billing.rs) · [Amendment and refund recovery tests](tests/adjustments.rs)

## Review a contract amendment

The December 1 invoice billed 1.2 billion records at $12.50 per million. On December 2, finance records a $10 rate effective November 15. The calculation selects terms by service date and uses the review date to determine which terms were known. Runbill must reproduce the issued $15,000 before it will calculate a credit. [Example invoice](examples/metered-invoice.json)

| Service date | Units | As issued | After amendment | Credit |
| --- | ---: | ---: | ---: | ---: |
| Nov 14 | 400 million | $5,000 | $5,000 | $0 |
| Nov 15 | 800 million | $10,000 | $8,000 | $2,000 |
| **Total** | **1.2 billion** | **$15,000** | **$13,000** | **$2,000** |

```sh
cargo run --locked --bin adjust -- review examples/metered-invoice.json 2026-12-02 > review.html
cargo run --locked --bin adjust -- approve credits.sqlite examples/metered-invoice.json 2026-12-02 finance
cargo run --locked --bin adjust -- audit credits.sqlite credit:inv_november:2026-12-02
```

Open `review.html` for the line comparison. Use `preview` instead of `review` for machine-readable JSON. Approving with no payment ID records an open invoice credit locally. Audit reads the evidence pinned at approval, reviewer, incremental amount, delivery state and provider reference.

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

### Invoice scope

Each fixture represents one issued USD invoice line, one customer and one meter, using daily contract boundaries and one merchant per journal. A batch includes immutable usage event IDs, units and service dates. The engine deduplicates identical deliveries, rejects conflicting evidence, and reproduces the issued total before calculating a change. Rate selection uses service date and terms known as of the review date. It accumulates fractional cents across the invoice line, then rounds half up. Customer IDs, meters and contracts are independent of the payment provider.

The reviewer is a local operator label. A shared deployment would need authenticated approval, authoritative imports of signed contract terms and invoice/payment mappings, and regularly scheduled reconciliation. Tax adjustments, mixed currencies, partially paid invoices, debit notes, and payout settlement are outside this version. In particular, collecting an open invoice for its corrected balance requires the invoicing system to consume the recorded credit.

## Workspace reservation demo

In the interactive example, two agents compete for the last affordable run in a workspace.

### Run locally

Install stable Rust with Cargo and a C compiler for bundled SQLite. Run these commands from the project root.

    cargo test -- --nocapture
    cargo run

Open http://127.0.0.1:8080. Activate Team, start two agents, publish price v2, then expand the admitted run and deliver final usage. Replay the event. For a fresh workspace, stop the process and run with a new database filename, e.g. `cargo run -- second.sqlite`.

### Why reserve the maximum cost?

The simulator caps each run at 20,000 input and 20,000 output tokens. At v1 rates of 10 and 30 microdollars per token, one run can cost up to $0.80. With a $1 budget, admitting two would promise up to $1.60. Holding the maximum protects the budget, but can turn away work that would have fit at its eventual cost.

In the demo, the admitted run uses 17,000 input and 12,000 output tokens. It settles for $0.53, releases its hold and leaves $0.47 available, even if v2 doubled both rates before settlement. The losing run ID keeps its original decline. A new attempt needs a new ID. The explorer reads totals and details in one database snapshot.

A crash after inference and before settlement leaves the hold open. The simulator allows redelivery after restart. A live integration would need durable provider request IDs and usage reconciliation before releasing ambiguous holds. Separate workspace partitions could serve more independent budgets, but requests for one busy budget would still contend. Checkout and inference are simulated in this single-workspace loopback demo.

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
