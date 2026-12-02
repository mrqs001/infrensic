"""Limits for the finite schedule of whole OTLP exports, at either offered rate."""
P95_LAG_MS = 1000
MAX_LAG_MS = 2000
DRAIN_MS = 1000


def failures(s):
    why = []
    rate, seconds = s["offered_rows_per_s"], s["seconds"]
    due = s["rows_due"]
    intervals = s["intervals"]
    if sum(i["due"] for i in intervals) != due or due < rate * seconds:
        why.append("the interval schedule did not offer the requested volume")

    # Each scheduled dispatch offers one whole export. Count everything still
    # waiting at close, including requests that started during the drain.
    if s["backlog_requests"] > 1:
        waiting = due - sum(i["begun"] for i in intervals)
        why.append(f"{waiting} rows in {s['backlog_requests']} requests awaited dispatch at close (limit 1 request)")
    for name, limit in [("p95", P95_LAG_MS), ("max", MAX_LAG_MS)]:
        lag = s["lag_ms"][name]
        if lag is None or not lag < limit:
            why.append(f"dispatch lag {name} {lag} ms (requires < {limit} ms)")
    if s["last_answer_ms"] > seconds * 1000 + DRAIN_MS:
        why.append(f"last answer at {s['last_answer_ms']} ms (deadline {seconds * 1000 + DRAIN_MS} ms)")

    if (s["statuses"] != {"200":s["requests_due"]} or s["words"]
            or s["rows_rejected"] or s["rows_unanswered"]):
        why.append("some due requests lack a whole successful acknowledgement")
    if not (s["requests_begun"] == s["requests_due"]
            and due == s["rows_sent"] == s["rows_taken"] == s["stored"] == s["visible"]
            and due == sum(i["taken"] for i in intervals) + s["taken_after_window"]):
        why.append("due requests or rows did not reconcile through the drain")
    if not s["identities_match"]:
        why.append("receipts, stored ordinals or visible sources differ")
    if not s["no_void"] or s["journal"] or s["unpublished"]:
        why.append("void, open or unpublished writes remain")
    return why
