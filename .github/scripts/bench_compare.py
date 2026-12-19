#!/usr/bin/env python3
"""Compare the benchmarks of two builds of xdiffy and report regressions.

Usage: bench_compare.py BASE_BENCH HEAD_BENCH REPORT.md

Both binaries are the `bench` example, built from the same harness source.
Each benchmark runs several rounds, base and head in turn, and the fastest
round of each counts: on a shared CI machine the fastest run is the one least
disturbed by neighbours. A phase is flagged when head is slower than base by
more than BENCH_TOLERANCE percent (default 20).

This never fails the build. Regressions become GitHub warning annotations,
a line in $GITHUB_OUTPUT (`regressed=true`) and a Markdown report.
"""

import json
import os
import subprocess
import sys
import tempfile

TOLERANCE = float(os.environ.get("BENCH_TOLERANCE", "20"))
ROUNDS = int(os.environ.get("BENCH_ROUNDS", "5"))
# name, arguments of the bench example, what it measures
BENCHMARKS = [
    ("corpus", ["30"], "average over the workbook pairs in tests/corpus"),
    ("large", ["5", "large"], "one generated pair of workbooks, 3 sheets x 12,000 rows"),
    ("docx", ["30", "docx"], "average over the document pairs in tests/corpus"),
    ("large-docx", ["5", "large-docx"], "one generated pair of documents, 4,000 paragraphs and 10 tables"),
]
PHASES = ["read", "diff", "render", "total"]
# A phase that is a sliver of the run is all noise: report it, do not judge it.
MIN_SHARE = 0.05


def run(binary, args):
    with tempfile.NamedTemporaryFile(suffix=".json") as out:
        env = dict(os.environ, XDIFFY_BENCH_OUT=out.name)
        subprocess.run([binary, *args], check=True, env=env, stdout=subprocess.DEVNULL)
        return json.load(open(out.name))


def fastest(binary, args, best):
    timings = run(binary, args)
    return {p: min(timings[p], best.get(p, float("inf"))) for p in PHASES}


def pretty(us):
    return f"{us / 1000:.1f} ms" if us >= 1000 else f"{us:.1f} µs"


def main():
    base_bin, head_bin, report_path = sys.argv[1:4]
    rows, regressions = [], []
    for name, args, what in BENCHMARKS:
        base, head = {}, {}
        for _ in range(ROUNDS):
            base = fastest(base_bin, args, base)
            head = fastest(head_bin, args, head)
        for phase in PHASES:
            change = (head[phase] / base[phase] - 1) * 100
            judged = base[phase] >= MIN_SHARE * base["total"]
            slower = judged and change > TOLERANCE
            mark = "⚠️ slower" if slower else ("" if judged else "not judged (too short)")
            rows.append(f"| {name} | {phase} | {pretty(base[phase])} | {pretty(head[phase])} | {change:+.1f}% | {mark} |")
            if slower:
                regressions.append(f"{name} / {phase}: {pretty(base[phase])} -> {pretty(head[phase])} ({change:+.1f}%)")

    lines = ["### Benchmarks", ""]
    if regressions:
        lines += [f"⚠️ **Slower than the base branch by more than {TOLERANCE:g}%:**", ""]
        lines += [f"- {r}" for r in regressions]
        lines += ["", "This is a warning, not a failure: check whether the slowdown is real and intended."]
    else:
        lines += [f"No phase is more than {TOLERANCE:g}% slower than the base branch."]
    lines += ["", "| Benchmark | Phase | Base | This change | Change | |", "|---|---|---:|---:|---:|---|", *rows, ""]
    lines += [f"- **{name}**: {what}" for name, _, what in BENCHMARKS]
    lines += ["", f"Fastest of {ROUNDS} rounds each, base and head built and run on the same machine."]
    report = "\n".join(lines) + "\n"
    with open(report_path, "w") as f:
        f.write(report)
    print(report)

    for r in regressions:
        print(f"::warning title=Benchmark regression::{r}")
    if os.environ.get("GITHUB_OUTPUT"):
        with open(os.environ["GITHUB_OUTPUT"], "a") as f:
            f.write(f"regressed={'true' if regressions else 'false'}\n")


if __name__ == "__main__":
    main()
