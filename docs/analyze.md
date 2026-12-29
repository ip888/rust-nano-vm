# Compare measured CI batches

Run `nanovm analyze trials.json` on the machine holding your measurements.
The CLI reads a local JSON file up to 4 MiB. It does not send the data
to a service. A slower snapshot path is a valid result and exits zero.
An invalid comparison exits one.

Use the fastest acceptable baseline for the same isolation contract.
For example, reuse the same prebuilt application image, kernel, runner
and test harness for both paths. If a database transaction rollback or
an already-running service meets the contract, measure that too in a
separate comparison. Alternate run order and repeat on a quiet host.
Retain raw commands, artifact hashes, host details, load and failures.

Each trial compares two independent batches of equal size. Use monotonic
wall time in integer microseconds. Charge all one-time work to `setup_us`,
including boot, warming and snapshot creation when applicable. Put the
full duration of each test, including provisioning, readiness, required
state checks and per-test cleanup, into `cases_us` in execution order.
Each case must take at least one microsecond. If your timer rounds a case to
zero, measure a longer operation. Setup and cleanup may be zero.
Include shared teardown in `cleanup_us`. Keep shared setup and teardown
out of the per-case numbers. Use sequential cases. Summing overlapping
parallel tests would overstate wall time.

Use JSON objects with the field names shown for the report, each trial
and both batches. Positional arrays cannot replace these objects.
The following numbers are synthetic and only demonstrate the format.

```json
{
  "workload": "two isolated read tests",
  "baseline": "prebuilt guest per test",
  "trials": [
    {
      "verified": true,
      "baseline": {"setup_us": 0, "cases_us": [100], "cleanup_us": 0},
      "snapshot": {"setup_us": 120, "cases_us": [40], "cleanup_us": 5}
    },
    {
      "verified": true,
      "baseline": {"setup_us": 0, "cases_us": [100, 100], "cleanup_us": 0},
      "snapshot": {"setup_us": 120, "cases_us": [45, 20], "cleanup_us": 5}
    }
  ]
}
```

Set `verified` only if both batches passed equivalent application,
isolation and cleanup checks. The CLI relies on the supplied assertion.
Keep failed attempts in the raw logs. The input JSON accepts only verified
pairs and rejects the entire file if any pair failed verification.
Supply one pair per tested count,
strictly increasing, and run the tool separately for repeated series.

In this example the snapshot path costs 65 extra microseconds for one case
and saves 10 for two. `first_break_even_cases` is the first tested count
where the snapshot total is at most the baseline total. After any reversal,
`break_even_through_last_tested_cases` starts at the next such count that
holds through the final observed batch. A null result means no qualifying
point. The tool does not interpolate or predict future speedups. The first
case includes its full workload and can be much slower than later cases.

## Estimate the cost of a dedicated CI runner

Supply the same hourly rate for both batches in millionths of one currency
unit. The following example uses a **hypothetical** rate of 3.60 per hour
and rounds each batch to a whole minute.

```sh
nanovm analyze trials.json --runner-micros-per-hour 3600000 --billing-seconds 60
```

Omit `--billing-seconds` for continuous metering. With an increment, treat
each batch as one independently charged job. Round its full measured
duration up once, including setup and cleanup. Use this model only if
your runner is billed that way. An isolated case inside an existing job
may have a different marginal cost.

The report includes `runner_rate` and an `estimated_runner_cost` for
each comparison. The `baseline_micros` and `snapshot_micros` amounts
are rounded to the nearest millionth, with halves rounded up.
`saved_micros` subtracts the snapshot amount from the baseline amount.
A negative value means the snapshot batch cost more. Both batches can
cost the same even when one finishes faster. Break-even fields always
describe elapsed time.

The estimate covers only the supplied durations. Include any required
image preparation in setup. Account separately for idle capacity,
storage, network and other charges. The command uses no external price
list or billing account. Without a rate it emits the original timing
report without any cost fields.
