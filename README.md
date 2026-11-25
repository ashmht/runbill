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

This is a single-workspace loopback demo. Checkout and inference are simulated. SQLite serializes writers across the database and balance queries aggregate run history. For higher throughput, maintain budget counters transactionally per workspace, partition by workspace, and independently reconcile counters to the run history. Test one hot workspace separately from aggregate throughput.
