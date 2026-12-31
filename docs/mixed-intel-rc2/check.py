"""Check the recorded fixture outputs and recompute the tables with Python 3."""
import json
import math
from pathlib import Path

HERE = Path(__file__).resolve().parent
MODES = ("warm", "cold", "native")


def load(name):
    return json.loads((HERE / name).read_text())


def rank(data, fraction):
    return sorted(data)[math.ceil(len(data) * fraction) - 1] / 1000


def check(batch, jobs):
    assert batch["succeeded"] == batch["jobs"] == len(batch["results"]) == jobs
    assert batch["failed"] == 0 and batch["templates"] == ["go", "rust"]
    assert batch["forks"] == (jobs if batch["mode"] == "warm" else 0)
    assert 0 <= batch["peak_observed_vms"] <= batch["workers"]
    assert batch["attempts"] == jobs + batch["retries"] == sum(r["attempts"] for r in batch["results"])
    assert batch["total_us"] >= batch["run_us"] > 0
    assert batch["elapsed_with_prepare_us"] >= batch["total_us"]
    for i, job in enumerate(batch["results"], 1):
        assert job["id"] == f"job-{i:03}" and job["value"] == i
        assert job["template"] == ("go" if i % 2 else "rust")
        r = job["result"]
        assert r["total"] == ((125 if i < 25 else 110) * i if i % 2 else 12 * i + 100)
        assert 0 <= r["ready_us"] <= r["first_result_us"]


def report(rows):
    b = rows[0]
    results = [job["result"] for trial in rows for job in trial["results"]]
    times = [r["first_result_us"] for r in results]
    rates = [len(results) * 1e6 / sum(trial[key] for trial in rows)
             for key in ("total_us", "elapsed_with_prepare_us")]
    print(b["mode"], b["jobs"], b["workers"], max(r["peak_observed_vms"] for r in rows),
          sum(r["retries"] for r in rows), rank([r["ready_us"] for r in results], .5),
          rank(times, .5), rank(times, .95), *(round(rate, 3) for rate in rates),
          round(max(r["peak_sampled_pss_kib"] for r in rows) / 1024, 1) if b["jobs"] == 8 else "-")


def main():
    if not __debug__:
        raise SystemExit("Run without optimization to enable assertions")
    matrix = load("matrix.json")
    larger = [load(mode + "50.json") for mode in MODES]
    assert len(matrix) == 27
    for row in matrix:
        check(row, 8)
        assert row["retries"] == 0
    for mode, row in zip(MODES, larger):
        check(row, 50)
        assert row["mode"] == mode and row["workers"] == 4
    archives = [row["kernel_archive_sha256"] for row in matrix + larger if row["mode"] != "native"]
    assert all(pair == archives[0] and set(pair) == {"go", "rust"} for pair in archives)
    print("mode jobs width peak retries ready50 result50 result95 jobs/s with_prep/s max_sampled_PSS_MiB")
    for mode in MODES:
        for width in (1, 2, 4):
            group = [r for r in matrix if r["mode"] == mode and r["workers"] == width]
            assert sorted(r["round"] for r in group) == [1, 2, 3]
            report(group)
    for row in larger:
        report([row])


if __name__ == "__main__":
    main()
