# Day 5 reduction results

Day 5 starts from merged main at `27c5aa0`. The Day 4 replay and Day 3 audit
commands remain available. The first commit adds the supplied repository guidance.

```bash
cargo run --locked -p vt -- demo --out target/day5/demo
cargo run --locked -p vt -- shrink fixtures/noisy.toml --out target/day5/reduced.toml --seed 42 --budget 250
```

The demo writes both scenarios, both paired replay exports, a JSON finding,
and an offline HTML report. The standalone shrink command writes the reduced
TOML. Use fresh output paths for either command.

| Evidence | Noisy | Reduced |
| --- | --- | --- |
| Removable inputs | 3 | 0 |
| Readiness and clear receipt | +20 ms, +0 ms | +20 ms, +0 ms |
| Eager first B and qualifying ack | +20 ms (#10), +80 ms (#12) | +20 ms (#8), +80 ms (#10) |
| Gated first B and qualifying ack | +80 ms (#11), +80 ms (#9) | +80 ms (#9), +80 ms (#7) |
| Eager verdict and exposure | FAIL early_write, 60,000 µs | FAIL early_write, 60,000 µs |
| Gated verdict and added wait | PASS normal_release, 60,000 µs | PASS normal_release, 60,000 µs |
| Eager and gated session outcomes | completed, completed | completed, completed |

The noisy traces contained the stale A1 marker, wrong-stream acknowledgement,
and duplicate matching acknowledgement before reduction. The observed run used
one unique candidate evaluation, zero cache hits, and a budget of 250.
All three allowed deletions were retained as a group. With no removable
inputs left, the result is one-minimal. The reducer can retain inputs when
their deletion changes the observed failure. Budget exhaustion yields the best
verified candidate with minimality unknown. Baseline replay and export
verification are separate from the candidate budget.

Scenario bytes were reread from disk for final replay. Each experiment matched
its own prior trace digests and audit results. The noisy and reduced digests
differed as expected. Standalone audit of the exported reduced traces returned
exit 1 for eager and exit 0 for gated. Running the reduced TOML alone through
replay reproduced the reduced bundle's paired evidence.

Formatting, strict workspace Clippy, all 78 Rust tests, and the diff check
passed locally. Tests covered zero budget, a retained-input predicate,
same-tick ordering, unsupported and invalid baselines, overwrite protection,
HTML escaping, and byte-identical exports under different paths. The demo
and standalone shrink produced the same reduced TOML.

One-minimality covers deletion of the three supported optional fields.
The timelines describe synthetic ordering and simulated wait. They retain the
v1 audit rule and identify the eager and gated producers separately.
