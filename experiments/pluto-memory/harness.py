"""One chat's experimental, in-memory short-term memory worker."""

from collections import deque
from dataclasses import dataclass
from enum import Enum
from threading import Condition, Thread
from typing import Callable


class Role(str, Enum):
    USER = "user"
    ASSISTANT = "assistant"
    TOOL = "tool"


@dataclass(frozen=True)
class EventInput:
    role: Role
    content: str


@dataclass(frozen=True)
class Event:
    seq: int
    message: EventInput


@dataclass(frozen=True)
class Summary:
    through_seq: int = 0
    text: str = ""


@dataclass(frozen=True)
class MemoryView:
    summary: Summary
    pending: tuple[Event, ...]


class MemoryHarness:
    def __init__(self, summarize: Callable[[MemoryView], str], *, batch_size: int = 3,
                 max_pending_bytes: int = 65536):
        if batch_size < 1 or max_pending_bytes < 1:
            raise ValueError("worker limits must be positive")
        self._summarize = summarize
        self._batch_size = batch_size
        self._max_pending_bytes = max_pending_bytes
        self._pending: deque[tuple[Event, int]] = deque()
        self._pending_bytes = 0
        self._summary = Summary()
        self._head = 0
        self._error: Exception | None = None
        self._closed = False
        self._changed = Condition()
        self._worker = Thread(target=self._run, name="experimental-stm")
        self._worker.start()

    def ingest(self, *messages: EventInput) -> int:
        sizes = tuple(len(message.content.encode("utf-8")) + 128 for message in messages)
        with self._changed:
            if self._closed:
                raise RuntimeError("memory worker is closed")
            if self._pending_bytes + sum(sizes) > self._max_pending_bytes:
                raise BufferError("memory worker queue is full")
            for message, size in zip(messages, sizes):
                self._head += 1
                self._pending.append((Event(self._head, message), size))
                self._pending_bytes += size
            self._changed.notify_all()
            return self._head

    def read(self) -> MemoryView:
        with self._changed:
            return MemoryView(self._summary, tuple(event for event, _ in self._pending))

    def wait(self, through_seq: int, timeout: float) -> Summary:
        with self._changed:
            if not self._changed.wait_for(
                lambda: self._summary.through_seq >= through_seq or self._error or self._closed,
                timeout,
            ):
                raise TimeoutError(f"waiting for summary through event {through_seq}")
            if self._summary.through_seq >= through_seq:
                return self._summary
            if self._error:
                raise RuntimeError("summary update failed") from self._error
            raise RuntimeError("memory worker is closed")

    def retry(self) -> None:
        with self._changed:
            self._error = None
            self._changed.notify_all()

    def close(self) -> None:
        with self._changed:
            self._closed = True
            self._changed.notify_all()
        self._worker.join()

    def _run(self) -> None:
        from itertools import islice

        while True:
            with self._changed:
                self._changed.wait_for(lambda: self._closed or (self._pending and not self._error))
                if self._closed:
                    return
                events = tuple(event for event, _ in islice(self._pending, self._batch_size))
                view = MemoryView(self._summary, events)
            try:
                text = self._summarize(view).strip()
                if not text:
                    raise ValueError("summary is empty")
            except Exception as error:
                with self._changed:
                    self._error = error
                    self._changed.notify_all()
                continue
            with self._changed:
                self._summary = Summary(events[-1].seq, text)
                for _ in events:
                    _, size = self._pending.popleft()
                    self._pending_bytes -= size
                self._changed.notify_all()
