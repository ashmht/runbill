# Runbill
A Rust billing sandbox for an AI workspace. Two agents compete for the last dollar. Inspect the winner's quote, publish a new price, and deliver usage twice to see why the final charge is still $0.53.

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
