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

Requires macOS, an Apple Metal GPU, Command Line Tools, Rust, and Python 3.9+.
No third-party Python packages are required.

```sh
python3 scripts/build.py
python3 -m unittest discover -s tests -v
python3 scripts/validate_gpu.py
```

The build produces `bin/ecdlp-36`, `bin/ecdlp-52`, `bin/ecdlp-64`,
`bin/ecdlp-80` and `bin/ecdlp-96`. To use an existing offline Cargo cache,
add `--offline`.
`--cargo /path/to/cargo` selects a particular toolchain.

The GPU suites compare arithmetic with BigUint, compare GPU walks with CPU
walks, exercise exceptional points and short cycles, recover known scalars,
and save/resume checkpoints. Python tests cover the RFC 6979 reference nonce,
signature identity binding and canonical encoding, wrong-secret rejection,
lost submission responses, nonce conflicts, rate limits, cumulative timing
and daily queue rollover. Completed local
validation records are in `benchmarks/`.

## Run

Solve current puzzles and prepare signatures locally:

```sh
python3 scripts/run.py
```

Enable submissions and continue with new daily challenges:

```sh
python3 scripts/run.py --watch --submit \
  --handle brianstrauch --repo https://github.com/brianstrauch/ecdlp
```

Use your own `--handle` and `--repo` when adapting this project. `--curves`
can select a subset. `--once` performs one pass, giving each unfinished puzzle
one bounded search slice; it can exit with work still pending. Normal operation
continues until the current work is complete, and `--watch` then waits for new
daily targets. A single runner owns each state directory. Searches run
sequentially and periodically yield so smaller daily puzzles and pending work
can proceed. Saved unfinished rounds remain in the queue after midnight UTC.

ECDLP-96 runs after the smaller puzzles finish, in five-minute search slices
by default. At each boundary the runner checks for new daily work. It keeps
working on the oldest unfinished 96-bit target across days; newer 96-bit
targets are saved and queued until that target is solved. There is no 24-hour
cutoff or guarantee of finishing within a day. Checkpoint/resume,
compute-time reporting, signing and automatic submission also cover ECDLP-96.

The runner prevents idle system sleep while a search is active. It releases
that assertion when the solver exits; the display may sleep normally.

## Background service

After building and validating, install the per-user launchd service:

```sh
python3 scripts/service.py install --submit
python3 scripts/service.py status
python3 scripts/service.py stop
python3 scripts/service.py start
```

The service starts at login and restarts after a crash. Its runtime, logs and
authoritative active state live under
`~/Library/Application Support/ecdlp/`. Installation imports current puzzle
state from the checkout on the first installation. Reinstallation preserves
the runtime's existing state. It runs while the user is logged in; a sleeping
or powered-off Mac cannot perform searches.

Read `logs/runner.log`, `logs/errors.log`, and `state/status.json` there for
progress and accepted proof URLs. `service.py stop` asks the solver to save
before stopping. Checkpoints and results are retained.

## State and submissions

Foreground runs default to `state/<curve>/<round>/`. Each task stores:

- `challenge.json`: the curve, daily round and public point.
- `checkpoint.bin`: atomic periodic and interrupt checkpoints.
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

Protocol and mathematical references:

- [Official curve parameters](https://github.com/grittygrease/ecdlp.live/blob/main/worker/src/curves.ts)
- [Official submission handler](https://github.com/grittygrease/ecdlp.live/blob/main/worker/src/index.ts)
- [RFC 6979](https://www.rfc-editor.org/rfc/rfc6979.html)
- [Negation-map cycle handling](https://cryptojedi.org/papers/sect113r2-20160806.pdf)
