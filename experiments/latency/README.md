# Latency experiments

This is an isolated harness for generated, full-width known targets. It has no
submission code. Binaries and reusable tables live in ignored `state/latency/`;
measurements are retained under `benchmarks/latency/`.

```sh
cargo build --release --locked --features tooling --bin ecdlpctl
target/release/ecdlpctl build --latency
target/release/ecdlpctl bench workers
target/release/ecdlpctl bench discovery
target/release/ecdlpctl bench bsgs
target/release/ecdlpctl bench bsgs36-large
target/release/ecdlpctl bench precompute64
target/release/ecdlpctl bench precompute80
target/release/ecdlpctl bench sweep
target/release/ecdlpctl verify
```

The build accepts `--cargo /path/to/cargo` and `--bits 36 52 64 80 96`, supports `--offline`, and runs CPU tests before copying each binary.
For an isolated toolchain, also set `RUSTC` and `CARGO_HOME` to its compiler and
dependency cache as needed.
Metal commands need access to the Mac's GPU. Run timing trials sequentially,
with other solver searches stopped. The discovery experiment performs HTTPS
GET requests for the current five prime challenges; all other trials are local.
`ecdlpctl verify` rebuilds both binary sets, repeats setup timings without a compiler
running, runs the Rust tooling tests and all five production GPU suites, and solves
independently generated 36/52/64-bit targets through the production CLI. It
never uses or resumes the public challenge queue.

## What each trial measures

- **BSGS:** fixed generator multiples, with batched projective arithmetic and
  sorted x-coordinate lookups. Both signs are checked against the target with
  independent affine multiplication. The 52-bit table uses 1 GiB before
  serialization overhead. Query timeouts are failures to solve within the
  budget, not successful latency samples. Larger 36-bit tables test the
  storage/latency tradeoff.
- **Precomputed rho:** a prototype using a target-independent walk whose jumps
  and saved endpoints have known logarithms to G. The same table is reused for
  all target queries. The `base-g` control uses the identical jump table and
  distinguished-point density with the saved endpoints removed. All modes use
  the same targets and per-target seeds. This is a bounded prototype, not a
  reproduction of competitors' optimized Bernstein–Lange implementations.
- **Workers:** the same targets and seeds are sent to a fresh process and to a
  persistent process. Startup includes Metal pipeline construction or table
  loading. Warm sample zero includes startup and must be excluded when
  reporting steady-state request latency. `serve` is an experimental JSON-lines
  worker; it does not yet implement the daily runner's checkpoint, interruption,
  or cumulative submission-timing protocol.
- **Setup:** fixed-position scalar windows and batched inversion are compared
  to the original affine initializer. The tested seeded search states must
  serialize identically, including coefficients, jump tables, and RNG state.
  Separate tests cover infinity, negation, doubling, and random full-width pairs.
- **Metal sweep:** four threadgroup sizes and four walker populations run the
  same target and seed. The second repetition reverses configuration order.
  Report measured steps per second separately from setup time. Short throughput
  runs do not establish a distribution of complete 80-bit solve times.

Each recovered scalar is independently verified. Small synthetic subgroup
tests also exercise checkpoint/resume and exceptional GPU arithmetic. Existing
version-2 production checkpoints retain their serialization and equations.

Offline table construction and loading can dominate a single query. Any online
latency advantage assumes tables are built in advance and retained in memory.
The published records describe this Mac and these seeds, not guaranteed daily
challenge times.

## Results on Apple M5, 2026-12-07

Seven fixed full-width targets were used for each small-curve comparison.
Worker medians below use the same six target/seed pairs after excluding sample
zero from both cold and warm runs.

| Experiment | Result |
| --- | --- |
| 36-bit warm rho worker | 14.65 ms median request, versus 65.50 ms with a fresh process |
| 36-bit warm BSGS, 2^24 entries | 1.32 ms median request; 256 MiB table; 2.73 s build/save; about 0.21 s startup/load |
| 52-bit warm rho worker | 207.10 ms median request, versus 257.45 ms with a fresh process |
| 52-bit CPU BSGS, 2^26 entries | 1 GiB table, 11.38 s build/save, 0.86 s load; six queries timed out at 20 s and one solved in 15.71 s |
| 64-bit ordinary rho | 7.41 s median search; all seven solved |
| 64-bit same fixed-G walk, no saved endpoints | 4.79 s median search; all seven solved |
| 64-bit precomputed rho | 1.47 s median search, 1.57 s including per-query setup; all seven solved |
| 64-bit precomputation cost | 18.19 s for 262,144 endpoints, 17.76 billion steps, about 20 MiB serialized |
| 80-bit bounded precomputation | 65,536 endpoints, 26.96 s build, about 5 MiB; no recovery in three 10 s queries in each of the ordinary, empty-table, and precomputed modes |
| Five challenge-detail GETs | Serial 0.626/0.317 s; concurrent 0.157/0.085 s, in serial/concurrent/concurrent/serial order |

80-bit throughput, in million steps/second, averaged over two 5-second runs
with reversed configuration order:

| Threadgroup | 8,192 walkers | 32,768 walkers | 131,072 walkers | 524,288 walkers |
| ---: | ---: | ---: | ---: | ---: |
| 128 | 456.5 | 502.5 | 531.1 | 524.8 |
| 256 | 511.1 | 592.7 | 636.0 | 633.1 |
| 512 | 500.6 | 644.4 | 683.8 | 676.5 |
| 1024 | 514.2 | 658.4 | 686.2 | 671.6 |

The apparent 4.2% gain for 131,072 walkers did not persist in the longer ABBA
comparison: the two 20-second runs averaged **646.0 M steps/s** with 32,768
walkers and **646.6 M steps/s** with 131,072. Rates drifted downward during the
comparison, so a 0.1% difference is not compelling evidence of an improvement.
The existing group-1024 / 32,768-walker production default is retained. Larger
populations also cost more setup time; these trials do not measure complete
80-bit solve-time distributions.

The production changes selected from these trials are prepared initialization
and concurrent challenge fetching. BSGS, precomputed rho, and the persistent
worker remain local prototypes; their performance numbers do not describe the
installed submission service. In particular, their integration would need to
preserve interruption, checkpoint recovery, and cumulative compute-time
reporting before enabling them in the daily queue.

Final verification passed all five production Metal suites, 28 Python tests,
the CPU checks, and full-width generated 36/52/64-bit recoveries through the
production CLI. The service was updated with the two selected changes and
returned to its idle watcher state. All 19 protected receipt, cancellation,
and checkpoint files were unchanged; both cancelled 96-bit rounds remained
cancelled, and the previously deleted checkpoint remained absent. See
`verification.json` and `service-update.json` under `benchmarks/latency/`.

The isolated confirmation run produced identical seeded state for both the
prototype and production initializer, at the full production walker counts:

| Curve | Walkers | Original setup | Production prepared setup |
| --- | ---: | ---: | ---: |
| 36 | 256 | 19.61 ms | 0.60 ms |
| 52 | 8,192 | 856.63 ms | 16.36 ms |
| 64 | 32,768 | 4.210 s | 75.90 ms |
| 80 | 32,768 | 8.544 s | 138.14 ms |
| 96 | 32,768 | 11.603 s | 170.23 ms |

These production timings include preparing a fresh fixed-G window per
invocation. `setup-confirmation.json` contains the isolated measurements;
`setup.json` retains the earlier exploratory run, which overlapped compilation.
The independent state-equality and arithmetic checks are the correctness
evidence. Timing results remain observations on this machine, not guarantees.
