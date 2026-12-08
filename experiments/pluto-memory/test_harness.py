import unittest
from threading import Event

from harness import EventInput, MemoryHarness, Role


class MemoryHarnessTest(unittest.TestCase):
    def test_in_flight_events_survive_failure_and_retry_in_order(self):
        entered, release = Event(), Event()
        attempts = []

        def summarize(view):
            attempts.append(view)
            if len(attempts) == 1:
                entered.set()
                if not release.wait(5):
                    raise TimeoutError("test did not release the worker")
                raise ValueError("fixture inference failure")
            return f"summary through {view.pending[-1].seq}"

        worker = MemoryHarness(summarize, batch_size=1, max_pending_bytes=275)
        try:
            self.assertEqual(worker.ingest(EventInput(Role.USER, "first")), 1)
            self.assertTrue(entered.wait(5))
            self.assertEqual(worker.ingest(EventInput(Role.USER, "correction")), 2)
            self.assertEqual([event.seq for event in worker.read().pending], [1, 2])
            with self.assertRaises(BufferError):
                worker.ingest(EventInput(Role.USER, "overflow"))
            release.set()
            with self.assertRaisesRegex(RuntimeError, "summary update failed") as failure:
                worker.wait(1, 5)
            self.assertIsInstance(failure.exception.__cause__, ValueError)
            self.assertEqual(worker.read().summary.through_seq, 0)
            self.assertEqual([event.seq for event in worker.read().pending], [1, 2])
            worker.retry()
            self.assertEqual(worker.wait(2, 5).through_seq, 2)
            self.assertEqual(attempts[-1].summary.through_seq, 1)
            self.assertEqual(worker.read().pending, ())
            self.assertEqual(worker.ingest(EventInput(Role.USER, "third")), 3)
        finally:
            release.set()
            worker.close()
