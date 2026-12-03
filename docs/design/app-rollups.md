# App metric rollups

Infrensic evaluates counter rates, increases and histogram quantiles per stream. The lab compares the results at each evaluation time with VictoriaMetrics 1.155.

## A range query, one series

Inputs:
- the points of one stream, sorted by time, with times in milliseconds as Victoria keeps them;
- the evaluation times `from, from + step, …, to`;
- the window, which is the `[w]` of the query when given.

Steps:
1. **Staleness.** Points flagged "no recorded value" are left out before any rollup, as Victoria drops its stale markers.
2. **Resets, counters only.** Over the series' points in the whole fetched span, before any window:
   - a value below the one before is a reset;
   - a partial reset: if the drop `d` satisfies `d * 8 < previous`, the correction grows by `previous − value`;
   - a full reset: otherwise, the correction grows by `previous`;
   - every value gets the correction added, and is never let below the one before it.
3. **The scrape interval.** The 0.6 quantile of the last 20 gaps between the series' points. With fewer than two points, the step.
4. **How old the previous point may be (`maxPrevInterval`).** The scrape interval stretched by a tolerance:

   | Scrape interval | `maxPrevInterval` |
   |---|---|
   | up to 2 s | 5 times it |
   | up to 4 s | 3 times |
   | up to 8 s | 2 times |
   | up to 16 s | 1.5 times |
   | up to 32 s | 1.25 times |
   | beyond | 1.125 times |

   For an instant query, it is the step.
5. **The window.** The given `[w]`. Without one, the step, or `maxPrevInterval` if that is longer.
6. **At each evaluation time `t`,** the window is `(t − window, t]`, and:
   - `prev` is the last point at or before `t − window`, if it is newer than `t − window − maxPrevInterval`. Otherwise there is none;
   - `realPrev` is the last point before the window, however old;
   - `realNext` is the first point after `t`.
7. **`increase`**:
   - **With `prev`:** the window's last value minus `prev`. If the window holds no point, 0.
   - **Without `prev`, with an empty window:** none.
   - **Without `prev`, with `realPrev`:** the window's last value minus `realPrev`.
   - **Otherwise,** take `d` as the window's second value minus its first, or `realNext` minus its first, or 0. If `|first| < 10 × (|d| + 1)`, the counter is taken to start from 0, and the answer is last minus 0. If not, the first value is the base, and the answer is last minus first.
8. **`rate`**:
   - **Without `prev`:** none if the window holds 0 or 1 points; otherwise `(last − first) / (t_last − t_first)`.
   - **With `prev`:** 0 if the window holds no point; otherwise `(last − prev) / (t_last − t_prev)`.
   - Times are in seconds, from milliseconds.
9. **Missing answers:** no answer at a time is absent, never 0. A group of series sums only what is present. A group with nothing present has no answer.

## Quantiles from a histogram

For `histogram_quantile(q, sum by (le) (rate(x_bucket[w])))`:
1. **Cumulative counts:** at each point, an OTLP explicit histogram's counts are made cumulative by bound, through the overflow bucket (`le="+Inf"`). This gives one counter per bound per stream, as Prometheus's `_bucket` series are.
2. **Rates:** each such counter gets steps 2 to 8 on its own, resets included.
3. **The sum** by bound across the group's streams.
4. **The interpolation,** Prometheus's:
   - the rank is `q` times the `+Inf` count;
   - find the first bound whose count reaches the rank, and interpolate linearly between it and the bound below;
   - the bound below the first is 0 when the first bound is above 0; otherwise the answer is the first bound;
   - a rank in the overflow bucket answers the highest finite bound;
   - a total of 0 has no answer.
5. **Mixed bounds:** a group whose streams have different bounds is refused, with the reason. Victoria would sum by matching `le` and repair the result; this is a stated divergence.

## Precision, deltas and instant queries

- **Precision:** points are stored in nanoseconds and rolled up in milliseconds, as Victoria does. Of two points in one millisecond, the last is kept, as Victoria keeps it.
- **Deltas:** a delta stream becomes a running sum that starts from zero at its first delta's start time, so a lone delta counts in full. Delta histograms get a running sum per bucket. Victoria converts deltas to cumulative at ingest when told to.
- **Instant queries:** a question with `from = to` is evaluated as Victoria evaluates an instant query, with the step as the previous point's tolerance.

## 5-minute materialized rollups

For multi-hour and multi-day ranges (up to 30 days), ClickHouse maintains 5-minute materialized rollups (`app_points_5m` for OTLP metrics and `metric_samples_5m` for host/cgroup samples) alongside the raw tables:

- Queries spanning long windows read pre-aggregated 5-minute buckets over ClickHouse `RowBinary` while preserving counter-reset handling and stepped-rate evaluation across interior intervals.
- `GET /v1/storage/stats` reports live row counts, compressed and uncompressed disk footprints, compression ratios, engine memory usage, published `K`, and whether the 5-minute rollup tables are active (`rollups_active`). These figures are rendered in the **Data & Storage** view.
