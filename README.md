# ecdlp

An Apple Metal solver and daily submission runner for the **prime track** on
[ecdlp.live](https://ecdlp.live), covering ECDLP-36, ECDLP-52, ECDLP-64, ECDLP-80
and ECDLP-96.
It solves on this Mac, verifies each recovered scalar independently, signs the
site's canonical message, and submits the proof with the repository URL in its
metadata. The configured handle is **brianstrauch**.

The retained engine uses negation-map Pollard rho, native 32-bit field words,
one walk per thread, and in-place product-tree inversion. Five executables
specialize the same source for the five fields; the 80-bit engine retains its
measured production configuration. The 96-bit path uses three full 32-bit
field words and 24-bit checkpoint limbs. Its distinguished-point density is
1 in 2^28 to keep long-running collision tables practical.

## Build and verify

Requires macOS, an Apple Metal GPU, Command Line Tools, and Rust.

```sh
cargo build --release --locked --features tooling --bin ecdlpctl
target/release/ecdlpctl build
cargo test --locked --features tooling --bin ecdlpctl
target/release/ecdlpctl validate-gpu
```

The build produces `bin/ecdlp-36`, `bin/ecdlp-52`, `bin/ecdlp-64`,
`bin/ecdlp-80` and `bin/ecdlp-96`. To use an existing offline Cargo cache,
add `--offline`.
`--cargo /path/to/cargo` selects a particular toolchain.

The GPU suites compare arithmetic with BigUint, compare GPU walks with CPU
walks, exercise exceptional points and short cycles, recover known scalars,
and save/resume checkpoints. Rust tooling tests cover the RFC 6979 reference nonce,
signature identity binding and canonical encoding, wrong-secret rejection,
lost submission responses, nonce conflicts, rate limits, cumulative timing
and daily queue rollover. Completed local
validation records are in `benchmarks/`.

## Run

Solve current puzzles and prepare signatures locally:

```sh
target/release/ecdlpctl run
```

Enable submissions and continue with new daily challenges:

```sh
target/release/ecdlpctl run --watch --submit \
  --handle brianstrauch --repo https://github.com/brianstrauch/ecdlp
```

Use your own `--handle` and `--repo` when adapting this project. `--curves`
can select a subset. `--once` performs one pass, giving each unfinished puzzle
one bounded search slice; it can exit with work still pending. Normal operation
continues until the current work is complete, and `--watch` then waits for new
daily targets. A single runner owns each state directory. Searches run
sequentially and periodically yield so smaller daily puzzles and pending work
can proceed. Saved unfinished 36–80-bit rounds remain in the queue after
midnight UTC; older 96-bit checkpoints are retained but deferred.

ECDLP-96 runs after the smaller puzzles finish, in five-minute search slices
by default. At each boundary the runner checks for new daily work. Before the
advertised daily drop, it interrupts the active solver five seconds early to
save its checkpoint, then polls the catalog once per second until the new
round appears. It abandons the old queue pass and gives the new smaller puzzles
priority. Network failures retain the normal retry backoff; checkpoint I/O,
API availability and solver initialization still affect actual start time.
Each new daily 96-bit target replaces the previous day's search after the
smaller puzzles finish. Older checkpoints remain on disk and are not
automatically resumed, even when today's target is solved. Finishing within
one day is not guaranteed. Checkpoint/resume,
compute-time reporting, signing and automatic submission also cover ECDLP-96.

The runner prevents idle system sleep while a search is active and throughout
watch mode, including the wait for a new round. It releases those assertions
when it stops; the display may sleep normally.
Challenge-detail requests run concurrently once the catalog announces a round;
validation and state writes retain deterministic curve order.

For one live drop with warmed 36/52/64/80-bit workers, use
`target/release/ecdlpctl next-drop --drop <UTC-unix-timestamp> --submit`.
`his command requires the latency binaries, the `bsgs36-large` table, and the
`precompute64` table. It starts the workers immediately, keeps the Mac awake,
and saves benchmark records and receipts under `state/latency/live-drop/`.

## Background service

After building and validating, install the per-user launchd service:

```sh
target/release/ecdlpctl service install --submit
target/release/ecdlpctl service status
target/release/ecdlpctl service stop
target/release/ecdlpctl service start
```

The service starts at login and restarts after a crash. Its runtime, logs and
authoritative active state live under
`~/Library/Application Support/ecdlp/`. Installation imports current puzzle
state from the checkout on the first installation. Reinstallation preserves
the runtime's existing state. It runs while the user is logged in; a sleeping
or powered-off Mac cannot perform searches.

Read `logs/runner.log`, `logs/errors.log`, and `state/status.json` there for
progress and accepted proof URLs. `ecdlpctl service stop` asks the solver to save
before stopping. Checkpoints and results are retained.

## State and submissions

Foreground runs default to `state/<curve>/<round>/`. Each task stores:

- `challenge.json`: the curve, daily round and public point.
- `checkpoint.bin`: atomic periodic and interrupt checkpoints.
- `cancelled.json`: skips a cancelled round so deleted search work is not recreated.
- `solution.json`: the independently checked scalar, kept locally.
- `submission.json`: the exact signed payload and acceptance information.
- `receipt.json`: the accepted proof, verified again from the public bundle.
- `solver.log` and `worker-timing.json`: local progress and completed process times.

State, solved scalars, checkpoints and binaries are ignored by Git. The service
keeps runtime state private to the user. Existing version-2 80-bit checkpoints
remain compatible, and searches validate the curve, target and daily round
before resuming. Cycle windows restart on resume while the saved scalar
equations remain valid. Importing a checkpoint with fewer walkers expands it
to the selected configuration while retaining all existing walkers, points,
scalar equations and completed-step counters.

The signature is fixed-width P1363 ECDSA-SHA256, uses RFC 6979 nonces and low-s
canonicalization, and binds this exact message:

```text
ecdlp.live|v1|<curve-id>|<round>|brianstrauch
```

Metadata contains `https://github.com/brianstrauch/ecdlp` and a short algorithm
description. A lost HTTP response is reconciled with the site's accepted proof
before a receipt is recorded. Retries reuse the saved payload; an explicitly
rejected nonce commitment produces a fresh deterministic candidate. Network
and rate-limit failures back off without repeating a completed search.
Public submissions report `compute_ms` as cumulative solver process wall time
in integer milliseconds, including shader compilation, initialization,
checkpoint loading/saving, search, and the solver's scalar verification across
all timed invocations. Pauses between runs, queue time, HTTP requests and
signature submission are excluded. The value is frozen with the first saved
submission and retained across network and nonce-conflict retries.

An active timing marker is written before each worker starts. If a worker or
runner is killed before its duration is saved, or an imported checkpoint has
untimed historical work, the incomplete sum is not reported as a full compute
time. Already accepted proofs cannot be amended through the public API.

Targets are fetched over HTTPS and checked for curve membership, subgroup
membership and identity consistency. The runner does not independently
authenticate the drand BLS beacon or rederive its hash-to-curve point.

## Performance

The selected 80-bit profile measured about **655 million curve steps/s** on an
Apple M5 in repeated short comparisons, about **24% faster** than the previous
batch-8 configuration. Its ideal random-walk mean search estimate is roughly
25 minutes. This is an estimate, not a guaranteed completion time; actual
collision work varies. Setup, checkpoint I/O and verification add costs.

`bin/ecdlp-80 benchmark --seconds 20` measures a known-target search separately
from actual challenge solves. The production smoke measurement and validation
records are retained in `benchmarks/`.

New searches initialize their scalar equations using fixed-position windows
and batched projective normalization. Independent affine checks and seeded
state comparisons cover all five fields; the checkpoint format is unchanged.
The reusable-table, precomputed-rho, persistent-worker, and Metal tuning trials
are documented in [experiments/latency](experiments/latency/README.md), with raw
results in [benchmarks/latency](benchmarks/latency/). The table and persistent
worker implementations remain isolated from the submission runner.

Protocol and mathematical references:

- [Official curve parameters](https://github.com/grittygrease/ecdlp.live/blob/main/worker/src/curves.ts)
- [Official submission handler](https://github.com/grittygrease/ecdlp.live/blob/main/worker/src/index.ts)
- [RFC 6979](https://www.rfc-editor.org/rfc/rfc6979.html)
- [Negation-map cycle handling](https://cryptojedi.org/papers/sect113r2-20160806.pdf)
