"""Closing the offer window leaves in-flight replies and sometimes a due dispatch."""
import unittest

from listener_verdict import failures


# Ten-second (due, begun, taken) counters for the full 1x reference load.
REFERENCE = [(27101,27101,22824), (25271,25271,29548), (26419,26419,25225),
         (26486,26486,25957), (25523,25523,26424), (25600,25600,26422),
         (26616,26616,25128), (25471,25471,26959), (25779,25779,25779),
         (26767,26767,26767), (25773,25773,25773), (25203,25166,24788)]
SATURATION = [(78791,57272,57173), (77609,50359,50342)]


def reference():
    # Keep the recorded window. Model a successful drain of its last 37-row
    # export and the 378 rows already in flight, with receipts for all of them.
    return dict(intervals=[dict(due=d,begun=b,taken=t) for d,b,t in REFERENCE],
                offered_rows_per_s=2600, seconds=120, rows_due=312009,
                requests_due=1003, requests_begun=1003, backlog_requests=1,
                rows_sent=312009, rows_taken=312009, stored=312009, visible=312009,
                taken_after_window=415, last_answer_ms=120500, lag_ms=dict(p95=706.1,max=1009.1),
                statuses={"200":1003}, words={}, rows_rejected=0, rows_unanswered=0,
                identities_match=True, no_void=True, unpublished=0, journal=0)


class ListenerVerdict(unittest.TestCase):
    def test_reference_load_drains_one_pending_dispatch(self):
        self.assertEqual(failures(reference()), [])

    def test_recorded_saturation(self):
        s = dict(reference(), intervals=[dict(due=d,begun=b,taken=t) for d,b,t in SATURATION],
                 offered_rows_per_s=7800, seconds=20, rows_due=156400, requests_due=513,
                 requests_begun=370, backlog_requests=143, rows_sent=107631, rows_taken=107631,
                 stored=107631, visible=107631, taken_after_window=116, statuses={"200":370},
                 last_answer_ms=20099.6, lag_ms=dict(p95=5404.2,max=6202.8))
        why = " ".join(failures(s))
        self.assertIn("48769 rows", why)
        self.assertIn("143 requests", why)
        self.assertIn("p95", why)

    def test_undispatched_last_export_still_fails(self):
        s = dict(reference(), requests_begun=1002, rows_sent=311972, rows_taken=311972,
                 stored=311972, visible=311972, taken_after_window=378, statuses={"200":1002})
        self.assertTrue(failures(s))

    def test_lag_drain_and_queue_limits(self):
        s = dict(reference(), last_answer_ms=121000, lag_ms=dict(p95=999.9,max=1999.9))
        self.assertEqual(failures(s), [])
        for change in [dict(lag_ms=dict(p95=1000,max=1999.9)), dict(lag_ms=dict(p95=999,max=2000)),
                       dict(lag_ms=dict(p95=None,max=None)), dict(last_answer_ms=121000.1),
                       dict(backlog_requests=2)]:
            with self.subTest(change=change):
                self.assertTrue(failures(dict(s, **change)))

    def test_complete_reconciliation(self):
        for change in [dict(rows_rejected=1), dict(rows_unanswered=1), dict(statuses={"503":1003}),
                       dict(words={"partial success":1}), dict(stored=312010), dict(visible=312008),
                       dict(identities_match=False), dict(taken_after_window=414), dict(no_void=False),
                       dict(unpublished=1), dict(journal=1)]:
            with self.subTest(change=change):
                self.assertTrue(failures(dict(reference(), **change)))


if __name__ == "__main__":
    unittest.main()
