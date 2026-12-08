"""Compare two server variants from alternating load-test trials.

    python3 scripts/ab_stats.py docs/bench/reclaim_ab.jsonl

For each metric: per-variant medians, a two-sided Mann-Whitney U test
(no normality assumption; latency percentiles are skewed and have
outliers), and a 95% bootstrap confidence interval for the difference
in medians. Trials alternate A, B, A, B so slow drifts hit both equally.
"""
import json, sys
import numpy as np
from scipy.stats import mannwhitneyu

rows = [json.loads(l) for l in open(sys.argv[1])]
variants = sorted({r["variant"] for r in rows})
assert len(variants) == 2, variants
a, b = variants
rng = np.random.default_rng(0)

def boot_ci(x, y, n=20000):
    x, y = np.asarray(x), np.asarray(y)
    d = [np.median(rng.choice(y, len(y))) - np.median(rng.choice(x, len(x))) for _ in range(n)]
    return np.percentile(d, [2.5, 97.5])

print(f"{len(rows)} trials: {a} vs {b}")
for m in ["fanout_p50_ms", "fanout_p99_ms", "commit_p99_ms", "strokes_per_sec"]:
    x = [r["result"][m] for r in rows if r["variant"] == a]
    y = [r["result"][m] for r in rows if r["variant"] == b]
    p = mannwhitneyu(x, y, alternative="two-sided").pvalue
    lo, hi = boot_ci(x, y)
    print(f"{m:16s} {a}: median {np.median(x):9.2f}  {b}: median {np.median(y):9.2f}  "
          f"diff {np.median(y)-np.median(x):+8.2f}  95% CI [{lo:+.2f}, {hi:+.2f}]  Mann-Whitney p={p:.4f}")
