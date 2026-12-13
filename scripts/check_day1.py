"""Check the Rust day-one CSV against an independent timing specification."""
import csv
import sys
from collections import Counter
from itertools import product

FIELDS = "policy,ready_us,ack_us,first_b_us,b_starts,verdict".split(",")
READY = (0, 20_000, 60_000, 100_000)
ACK = (10_000, 40_000, 80_000, None)
POLICIES = ("eager", "gated")


def reference(policy, ready, ack):
    if policy == "gated" and ack is None:
        return ["", "0", "hold"]
    first = ready if policy == "eager" else max(ready, ack)
    unsafe = ack is None or first < ack
    return [str(first), "1", "risk" if unsafe else "ok"]


def check(stream):
    reader = csv.reader(stream)
    if next(reader, None) != FIELDS:
        raise SystemExit("Invalid or missing header")
    expected = {
        (p, str(r), "" if a is None else str(a)): reference(p, r, a)
        for p, r, a in product(POLICIES, READY, ACK)
    }
    counts = Counter()
    for line, row in enumerate(reader, 2):
        if len(row) != len(FIELDS):
            raise SystemExit(f"Bad column count on line {line}")
        key = tuple(row[:3])
        want = expected.pop(key, None)
        if want is None or row[3:] != want:
            raise SystemExit(f"Line {line}: {key} expected {want}, got {row[3:]}")
        counts[row[0], row[-1]] += 1
    if expected:
        raise SystemExit(f"Missing {len(expected)} rows, e.g. {next(iter(expected))}")
    for p in POLICIES:
        print(p, *(f"{k}={counts[p, k]}" for k in ("ok", "risk", "hold")))
    print("PASS 32/32 rows")


if __name__ == "__main__":
    check(sys.stdin)
