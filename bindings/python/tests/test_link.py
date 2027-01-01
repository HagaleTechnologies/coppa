"""The Python Link: version, ABI check, an in-process pair, and scenario 1
(two OS processes hold a link over a socketpair)."""

import ctypes
import json
import os
import random
import re
import socket
import subprocess
import sys
import threading
import unittest
from array import array
from collections import Counter
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import coppa  # noqa: E402
from coppa import _ffi  # noqa: E402

REPO = Path(__file__).resolve().parents[3]
EXAMPLE = REPO / "bindings" / "python" / "examples" / "two_process_link.py"
PAYLOAD = b"hello from process A\x00\xff\xfe\n"
BLOCK = 960


def workspace_version():
    text = (REPO / "Cargo.toml").read_text(encoding="utf-8")
    section = text.split("[workspace.package]", 1)[1]
    return re.search(r'^version\s*=\s*"([^"]+)"', section, re.M).group(1)


class _FakeFunc:
    def __init__(self, value):
        self.value = value

    def __call__(self):
        return self.value


class _FakeLib:
    def __init__(self, packed):
        self.coppa_abi_version = _FakeFunc(packed)


def _record_connect_request():
    """The audio of one real CONNECT request, from N0CCC calling N0DDD
    (which never answers)."""
    gen = coppa.Link("N0CCC")
    frame = array("f")
    try:
        gen.connect("N0DDD", 0)
        started = False
        for tick in range(500):
            tx, active = gen.process(tick * 20, b"", BLOCK)
            if active:
                started = True
                frame.extend(tx[:active])
            if started and active < BLOCK:
                break
    finally:
        gen.close()
    return frame


def _looped_blocks(frame):
    """Yield BLOCK-sample arrays of ``frame`` repeated with no gap."""
    pos = 0
    while True:
        block = array("f")
        while len(block) < BLOCK:
            take = min(BLOCK - len(block), len(frame) - pos)
            block.extend(frame[pos : pos + take])
            pos = (pos + take) % len(frame)
        yield block


class LinkTests(unittest.TestCase):
    def test_version_and_abi(self):
        self.assertEqual(coppa.version(), workspace_version())
        self.assertEqual(coppa.abi_version(), (1, 4))

    def test_air_protocol_and_host_api_versions(self):
        # COP-178: separate fields, the same values TCP and WebSocket report.
        self.assertEqual(coppa.air_protocol_version(), 1, "air protocol v1")
        self.assertEqual(coppa.host_api_version(), 1, "host API v1")
        self.assertIsInstance(coppa.version(), str)

    def test_abi_check_rejects_older_minor_before_resolving_new_symbols(self):
        # An ABI 1.2 library lacks coppa_link_set_busy_wait and
        # coppa_link_channel_busy (COP-309), an ABI 1.1 library also lacks
        # coppa_link_stats (COP-308) and an ABI 1.0 library also lacks
        # coppa_air_protocol_version: the check must refuse each by its ABI
        # number, before any symbol is resolved. _FakeLib has only
        # coppa_abi_version, so resolving any other symbol would fail with
        # AttributeError instead.
        self.assertEqual(_ffi.REQUIRED_ABI, (1, 3))
        for minor in (2, 1, 0):
            with self.subTest(minor=minor):
                with self.assertRaises(coppa.CoppaError) as cm:
                    _ffi.check_abi(_FakeLib((1 << 16) | minor), "/old/libcoppa_ffi.so")
                self.assertIn(f"has ABI 1.{minor}", str(cm.exception))
                self.assertIn("x >= 3", str(cm.exception))

    def test_abi_check_rejects_old_library(self):
        with self.assertRaises(coppa.CoppaError) as cm:
            _ffi.check_abi(object(), "/old/libcoppa_ffi.so")
        self.assertIn("is too old", str(cm.exception))
        with self.assertRaises(coppa.CoppaError) as cm:
            _ffi.check_abi(_FakeLib(2 << 16), "/new/libcoppa_ffi.so")
        self.assertIn("has ABI 2.0", str(cm.exception))
        self.assertEqual(_ffi.check_abi(_FakeLib((1 << 16) | 3), "x"), (1, 3))

    def test_busy_wait_ms_rejects_bad_values_before_allocating(self):
        # COP-309: out of the uint32_t range or not an int; the check runs
        # before coppa_link_new, so ctypes never wraps the value.
        for value in (-1, 4294967296, 2**64):
            with self.subTest(value=value):
                with self.assertRaises(ValueError) as cm:
                    coppa.Link("N0AAA", busy_wait_ms=value)
                self.assertEqual(str(cm.exception), "busy_wait_ms must be between 0 and 4294967295")
        for value in (200.0, "200", None, True):
            with self.subTest(value=value):
                with self.assertRaises(TypeError):
                    coppa.Link("N0AAA", busy_wait_ms=value)
        with self.assertRaises(TypeError):
            coppa.Link("N0AAA", None, 0, 0, 200)  # keyword-only

    def test_speed_level_outside_a_byte_is_refused_before_allocating(self):
        # COP-363: the C field is a uint8_t; ctypes would keep the low 8 bits,
        # so 260 would open as level 4.
        for value in (-1, 256, 260, 512, 2**31):
            with self.subTest(value=value):
                with mock.patch.object(
                    _ffi.lib, "coppa_link_new", side_effect=AssertionError("coppa_link_new called")
                ) as link_new:
                    with self.assertRaises(ValueError) as cm:
                        coppa.Link("N0AAA", speed_level=value)
                self.assertEqual(str(cm.exception), f"speed_level {value} outside 0..255")
                link_new.assert_not_called()

    def test_library_still_judges_speed_levels_that_fit(self):
        for value in (0, 1, 9):
            with self.subTest(value=value):
                coppa.Link("N0AAA", speed_level=value).close()
        for value in (10, 255):
            with self.subTest(value=value):
                with self.assertRaises(coppa.CoppaError) as cm:
                    coppa.Link("N0AAA", speed_level=value)
                self.assertEqual(cm.exception.code, coppa.ERR_INVALID_PARAM)
                self.assertIn(f"Invalid speed level: {value}", str(cm.exception))

    def test_turnaround_ms_outside_32_bits_is_refused_before_allocating(self):
        # COP-379: the C field is a uint32_t; ctypes would keep the low 32
        # bits, so 4294967296 would open as 0 and -1 as 4294967295.
        for value in (-1, 4294967296, 2**64):
            with self.subTest(value=value):
                with mock.patch.object(
                    _ffi.lib, "coppa_link_new", side_effect=AssertionError("coppa_link_new called")
                ) as link_new:
                    with self.assertRaises(ValueError) as cm:
                        coppa.Link("N0AAA", turnaround_ms=value)
                self.assertEqual(str(cm.exception), f"turnaround_ms {value} outside 0..4294967295")
                link_new.assert_not_called()

    def test_turnaround_ms_that_fits_reaches_the_library_unchanged(self):
        real_link_new = _ffi.lib.coppa_link_new
        for value in (0, 1, 4294967295):
            with self.subTest(value=value):
                seen = []

                def spy(cfg_ref, value_seen=seen):
                    cfg = ctypes.cast(cfg_ref, ctypes.POINTER(_ffi.LinkConfigStruct)).contents
                    value_seen.append(cfg.turnaround_ms)
                    return real_link_new(cfg_ref)

                with mock.patch.object(_ffi.lib, "coppa_link_new", side_effect=spy):
                    coppa.Link("N0AAA", turnaround_ms=value).close()
                self.assertEqual(seen, [value])

    def test_busy_wait_ms_accepts_range_ends(self):
        for value in (0, 1, 4294967295):
            with self.subTest(value=value):
                link = coppa.Link("N0AAA", busy_wait_ms=value)
                try:
                    self.assertIs(link.channel_busy, False)
                finally:
                    link.close()
        link = coppa.Link("N0AAA")
        link.close()
        with self.assertRaises(coppa.CoppaError) as cm:
            link.channel_busy
        self.assertEqual(cm.exception.code, coppa.ERR_NULL_ARG)

    def test_busy_wait_reports_channel_busy(self):
        """COP-309: a link built with busy_wait_ms hears another station's
        real CONNECT request, reads busy, dials, keys nothing and ends the call
        with DisconnectReason.CHANNEL_BUSY once the 200 ms bound runs out."""
        frame = _record_connect_request()
        self.assertGreater(len(frame), BLOCK)
        rng = random.Random(309)
        link = coppa.Link("N0AAA", busy_wait_ms=200)
        try:
            self.assertIs(link.channel_busy, False)
            now = 0
            for _ in range(100):  # 2 s of quiet bed
                now += 20
                bed = array("f", (rng.uniform(-0.001, 0.001) for _ in range(BLOCK)))
                link.process(now, bed, BLOCK)
            self.assertIs(link.channel_busy, False)

            blocks = _looped_blocks(frame)
            for _ in range(500):  # the other station's frame, until busy
                now += 20
                link.process(now, next(blocks), BLOCK)
                if link.channel_busy:
                    break
            self.assertIs(link.channel_busy, True)

            dial_ms = now
            link.connect("N0BBB", dial_ms)
            self.assertEqual(link.state, coppa.LinkState.CONNECTING)
            keyed = 0
            events = []
            for _ in range(150):  # the frame keeps playing
                now += 20
                _, active = link.process(now, next(blocks), BLOCK)
                keyed += active
                while (ev := link.poll_event()) is not None:
                    events.append((now, ev))
                if events:
                    break
            for _ in range(50):
                now += 20
                _, active = link.process(now, next(blocks), BLOCK)
                keyed += active
            self.assertIsNone(link.poll_event())
            self.assertEqual(keyed, 0, "the held CONNECT request keyed")
            self.assertEqual(len(events), 1, events)
            at, ev = events[0]
            self.assertGreaterEqual(at, dial_ms + 200)
            self.assertEqual(ev, coppa.LinkEvent(coppa.EventKind.DISCONNECTED, "N0BBB", coppa.DisconnectReason.CHANNEL_BUSY))
            self.assertEqual(link.state, coppa.LinkState.IDLE)
        finally:
            link.close()

    def test_stats_idle_link_has_heard_nothing(self):
        # COP-308: a new link has decoded no frame and counted nothing.
        link = coppa.Link("N0AAA")
        try:
            self.assertEqual(link.stats, coppa.LinkStats(None, 0, 0))
        finally:
            link.close()

    def test_in_process_pair_connects_and_delivers(self):
        a = coppa.Link("N0AAA")
        b = coppa.Link("N0BBB")
        b.listen(True)
        a.connect("N0BBB", 0)
        a_rx = array("f", bytes(4 * BLOCK))
        b_rx = array("f", bytes(4 * BLOCK))
        events = {"a": [], "b": []}
        got = bytearray()
        sent = False
        for tick in range(1, 6001):
            now = tick * 20
            a_tx, _ = a.process(now, a_rx, BLOCK)
            b_tx, _ = b.process(now, b_rx, BLOCK)
            a_rx, b_rx = b_tx, a_tx
            for name, link in (("a", a), ("b", b)):
                while (ev := link.poll_event()) is not None:
                    events[name].append(ev)
            if not sent and a.state == coppa.LinkState.CONNECTED:
                a.send(PAYLOAD)
                sent = True
            got.extend(b.recv())
            if sent and len(got) >= len(PAYLOAD) and a.pending_bytes == 0 and a.state == coppa.LinkState.CONNECTED:
                a.disconnect(now)
            if len(events["a"]) >= 2 and len(events["b"]) >= 2:
                break
        # COP-308: read after DISCONNECTED, so this also shows the report
        # survives the end of the session.
        stats = {"a": a.stats, "b": b.stats}
        a.close()
        b.close()
        self.assertEqual(bytes(got), PAYLOAD)
        self.assertEqual([e.kind for e in events["a"]], [coppa.EventKind.CONNECTED, coppa.EventKind.DISCONNECTED])
        self.assertEqual([e.kind for e in events["b"]], [coppa.EventKind.CONNECTED, coppa.EventKind.DISCONNECTED])
        self.assertEqual(events["a"][0].remote, "N0BBB")
        self.assertEqual(events["b"][0].remote, "N0AAA")
        self.assertEqual(events["a"][1].reason, coppa.DisconnectReason.LOCAL)
        self.assertEqual(events["b"][1].reason, coppa.DisconnectReason.REMOTE)
        for name, s in stats.items():
            with self.subTest(link=name):
                self.assertIsInstance(s.last_frame, coppa.FrameSignal)
                self.assertEqual(s.last_frame.speed_level, 1)
                self.assertGreater(s.last_frame.snr_db, 15)
                self.assertLess(abs(s.last_frame.cfo_hz), 1)
                self.assertEqual(s.frames_retransmitted, 0)
                self.assertEqual(s.frames_failed, 0)

    def test_in_process_pair_recovers_from_a_restarted_caller(self):
        """COP-272: the caller's app restarts 35 s after the listener connected
        and dials again without disconnecting. The listener reports the old
        session's end (REMOTE), then the new connection, and the new caller's
        bytes arrive intact."""
        payload = bytes((i * 37 + 11) % 256 for i in range(200))
        a = coppa.Link("N0AAA")
        b = coppa.Link("N0BBB")
        a_events = []
        b_events = []
        got = bytearray()
        try:
            b.listen(True)
            a.connect("N0BBB", 0)
            a_rx = array("f", bytes(4 * BLOCK))
            b_rx = array("f", bytes(4 * BLOCK))
            b_connected_at = None
            restarted = sent = False
            for tick in range(1, 6001):
                now = tick * 20
                a_tx, _ = a.process(now, a_rx, BLOCK)
                b_tx, _ = b.process(now, b_rx, BLOCK)
                a_rx, b_rx = b_tx, a_tx
                while (ev := a.poll_event()) is not None:
                    a_events.append(ev)
                while (ev := b.poll_event()) is not None:
                    b_events.append(ev)
                    if b_connected_at is None and ev.kind == coppa.EventKind.CONNECTED:
                        b_connected_at = now
                if not restarted and b_connected_at is not None and now - b_connected_at >= 35_000:
                    # The app is killed: no disconnect(), so nothing is keyed.
                    a.close()
                    a = coppa.Link("N0AAA")
                    a.connect("N0BBB", now)
                    # The old caller's last block must not reach the listener.
                    b_rx = array("f", bytes(4 * BLOCK))
                    self.assertEqual([e.kind for e in a_events], [coppa.EventKind.CONNECTED])
                    a_events = []
                    restarted = True
                if restarted and not sent and a.state == coppa.LinkState.CONNECTED:
                    a.send(payload)
                    sent = True
                got.extend(b.recv())
                if len(got) >= len(payload):
                    break
        finally:
            a.close()
            b.close()
        self.assertTrue(restarted, "the listener never connected")
        self.assertEqual(bytes(got), payload)
        self.assertEqual(
            [e.kind for e in b_events],
            [coppa.EventKind.CONNECTED, coppa.EventKind.DISCONNECTED, coppa.EventKind.CONNECTED],
        )
        self.assertEqual(
            [e.reason for e in b_events],
            [coppa.DisconnectReason.NONE, coppa.DisconnectReason.REMOTE, coppa.DisconnectReason.NONE],
        )
        self.assertEqual([e.remote for e in b_events], ["N0AAA"] * 3)
        self.assertEqual([(e.kind, e.remote) for e in a_events], [(coppa.EventKind.CONNECTED, "N0BBB")])

    def test_two_threads_recv_get_each_byte_once(self):
        """The thread rule: two threads calling recv() on one Link get every
        delivered byte exactly once between them."""
        payload = bytes(i % 251 for i in range(680))
        # Speed level 8 delivers the payload in a few frames; the race is in
        # recv(), not on the air.
        a = coppa.Link("N0AAA", speed_level=8)
        b = coppa.Link("N0BBB", speed_level=8)
        got = [bytearray(), bytearray()]
        try:
            b.listen(True)
            a.connect("N0BBB", 0)
            a_rx = array("f", bytes(4 * BLOCK))
            b_rx = array("f", bytes(4 * BLOCK))
            sent = False
            for tick in range(1, 30001):
                now = tick * 20
                a_tx, _ = a.process(now, a_rx, BLOCK)
                b_tx, _ = b.process(now, b_rx, BLOCK)
                a_rx, b_rx = b_tx, a_tx
                if not sent and a.state == coppa.LinkState.CONNECTED:
                    a.send(payload)
                    sent = True
                if sent and a.pending_bytes == 0:
                    break
            self.assertTrue(sent and a.pending_bytes == 0, "payload was not delivered")

            errors = []

            def drain(out):
                try:
                    while chunk := b.recv(1):
                        out.extend(chunk)
                except Exception as e:  # noqa: BLE001 - asserted after join
                    errors.append(e)

            threads = [threading.Thread(target=drain, args=(out,)) for out in got]
            for t in threads:
                t.start()
            for t in threads:
                t.join()
        finally:
            a.close()
            b.close()
        self.assertEqual(errors, [])
        self.assertEqual(len(got[0]) + len(got[1]), len(payload))
        self.assertEqual(Counter(got[0] + got[1]), Counter(payload))

    def test_two_processes_connect_and_send(self):
        """Scenario 1: two processes using the binding on a loopback channel;
        one connects and sends, the other receives the bytes."""
        a, b = socket.socketpair()
        env = os.environ.copy()
        procs = {}
        try:
            for role, sock in (("listen", b), ("send", a)):
                fd = sock.fileno()
                procs[role] = subprocess.Popen(
                    [sys.executable, str(EXAMPLE), "--role", role, "--fd", str(fd)],
                    pass_fds=[fd],
                    env=env,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                )
        finally:
            a.close()
            b.close()
        outs = {}
        for role, p in procs.items():
            out, err = p.communicate(timeout=300)
            outs[role] = out
            self.assertEqual(p.returncode, 0, f"{role} failed:\n{out}\n{err}")
        listener_lines = [l for l in outs["listen"].splitlines() if l.startswith("{")]
        self.assertTrue(listener_lines, outs["listen"])
        result = json.loads(listener_lines[-1])
        self.assertEqual(bytes.fromhex(result["received_hex"]), PAYLOAD)
        pids = {procs["listen"].pid, procs["send"].pid, os.getpid()}
        self.assertEqual(len(pids), 3)
        self.assertEqual(result["pid"], procs["listen"].pid)
        self.assertIn("connected to N0BBB", outs["send"])
        self.assertIn("connected to N0AAA", outs["listen"])


if __name__ == "__main__":
    unittest.main()
