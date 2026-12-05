#!/usr/bin/env python3
"""Loopback-only, bounded intake for WritePilot's allowlisted diagnostics schema v1."""

import argparse
from collections import deque
from http import HTTPStatus
from http.server import HTTPServer
import json
import math
import os
from pathlib import Path
import re
import signal
from socketserver import BaseRequestHandler
import stat
import sys
import time
import uuid

HOST = "127.0.0.1"
PORT = 8794
MAX_BODY = 64 * 1024
MAX_HEADERS = 8 * 1024
REQUEST_TIMEOUT = 5.0
RETENTION_SECONDS = 14 * 24 * 60 * 60
MAX_STORAGE = 100 * 1024 * 1024
MAX_TIMESTAMP = 2 ** 53 - 1
MAX_NUMBER = 2 ** 31 - 1
TOP_KEYS = {"schema", "report_id", "session_id", "version", "started_ms", "observed_ms",
            "previous_unclean", "clean_exit", "events"}
EVENT_NAMES = frozenset([
    "start", "runtime", "first_run", "hint_geometry", "suggestion_window", "hide_from_capture",
    "window_error", "start_error", "settings_broken", "update_check", "update_download", "update_ready",
    "update_apply", "update_done", "update_error", "update_manifest_rejected", "update_package_rejected",
    "update_rollback", "update_recovery", "process_exit", "previous_unclean",
])
EVENT_NUMBERS = frozenset(["acceptance_context_bits", "latency_ms", "shown_ms", "dpi", "percent", "chars", "line_step",
                           "baseline_y", "exception_code", "error_code"])
EVENT_BOOLS = frozenset(["replay_requested", "first_suggestion", "reading_held", "suggestion_replaced", "caret_known",
                         "field_known", "webview2", "portable", "font_guessed", "backdrop_available"])
EVENT_ENUMS = {
    "acceptance_cancel_reason": frozenset(["shutdown", "settings_changed", "key_passed", "focus_changed",
        "reading_target_changed", "reading_context_changed", "window_moving",
        "result_target_changed", "result_cancelled", "deadline_expired"]),
    "engine": frozenset(["starting", "ready", "restarting", "stopped", "unavailable"]),
    "hook": frozenset(["installed", "reinstalled", "unavailable", "stopped"]),
    "hook_notice": frozenset(["accept_key_expired", "delayed_replay_rejected", "barrier_overflow",
        "recovery_click_failed", "sibling_actions_suppressed", "barrier_field_changed",
        "barrier_replay_rejected", "barrier_batch_incomplete", "barrier_input_stale",
        "delayed_key_target_changed", "barrier_key_target_changed"]),
    "input_barrier": frozenset(["cleanup_unconfirmed", "clear"]),
    "rewrite": frozenset(["started", "restarted", "done", "failed", "replaced", "refused", "cancelled"]),
    "rewrite_passed": frozenset(["focus_may_move", "no_field", "unreadable", "composing", "password", "elevated",
        "app_excluded", "terminal", "selection_unknown", "selection_not_restorable", "not_replaceable",
        "nothing_to_rewrite", "recheck_unavailable"]),
    "drawn": frozenset(["line", "wrapped", "panel"]),
    "renderer": frozenset(["dcomp", "layered"]),
    "accelerator": frozenset(["cpu", "cuda", "vulkan"]),
    "level": frozenset(["uia", "msaa", "gui_thread_info", "none"]),
}
EVENT_KEYS = {"unix_ms", "event"} | EVENT_NUMBERS | EVENT_BOOLS | EVENT_ENUMS.keys()
IDENTIFIER = re.compile(r"[0-9a-f]{32}")
# X.Y.Z, or the X.Y.Z-YYYYMMDD-<commit> of earlier releases.
VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+(-[0-9]{8}-[0-9a-f]{7,40})?")
REPORT_FILE = re.compile(r"[0-9a-f]{32}\.json")
PENDING_FILE = re.compile(r"\.pending-[0-9a-f]{32}")
HEADER_NAME = re.compile(rb"[!#$%&'*+.^_`|~0-9A-Za-z-]+")


class InvalidReport(ValueError):
    pass


class ReportConflict(ValueError):
    pass


class StorageFull(OSError):
    pass


def _uint(value):
    return type(value) is int and 0 <= value <= MAX_TIMESTAMP


def validate_report(value):
    if type(value) is not dict or value.keys() != TOP_KEYS:
        raise InvalidReport()
    if type(value["schema"]) is not int or value["schema"] != 1:
        raise InvalidReport()
    for key in ("report_id", "session_id"):
        if type(value[key]) is not str or IDENTIFIER.fullmatch(value[key]) is None:
            raise InvalidReport()
    if type(value["version"]) is not str or VERSION.fullmatch(value["version"]) is None:
        raise InvalidReport()
    if not _uint(value["started_ms"]) or not _uint(value["observed_ms"]):
        raise InvalidReport()
    if type(value["previous_unclean"]) is not bool or type(value["clean_exit"]) is not bool:
        raise InvalidReport()
    if type(value["events"]) is not list or len(value["events"]) > 128:
        raise InvalidReport()
    for event in value["events"]:
        if type(event) is not dict or not {"unix_ms", "event"} <= event.keys() or not event.keys() <= EVENT_KEYS:
            raise InvalidReport()
        if not _uint(event["unix_ms"]) or type(event["event"]) is not str or event["event"] not in EVENT_NAMES:
            raise InvalidReport()
        for key, item in event.items():
            if key in EVENT_NUMBERS:
                if key == "acceptance_context_bits" and (type(item) is not int or not 0 <= item <= 63):
                    raise InvalidReport()
                if type(item) not in (int, float) or not abs(item) <= MAX_NUMBER or not math.isfinite(item):
                    raise InvalidReport()
            elif key in EVENT_BOOLS:
                if type(item) is not bool:
                    raise InvalidReport()
            elif key in EVENT_ENUMS:
                if type(item) is not str or item not in EVENT_ENUMS[key]:
                    raise InvalidReport()
    return value


def _pairs(pairs):
    value = {}
    for key, item in pairs:
        if key in value:
            raise InvalidReport()
        value[key] = item
    return value


def _constant(_value):
    raise InvalidReport()


def decode_report(body):
    if len(body) > MAX_BODY:
        raise InvalidReport()
    try:
        value = json.loads(body.decode("utf-8"), object_pairs_hook=_pairs, parse_constant=_constant)
        return validate_report(value)
    except (ValueError, UnicodeError, RecursionError, OverflowError):
        # Neither exception messages nor the untrusted body may reach logs or responses.
        raise InvalidReport() from None


def canonical_report(value):
    validate_report(value)
    data = json.dumps(value, ensure_ascii=False, allow_nan=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
    if len(data) > MAX_BODY:
        raise InvalidReport()
    return data


class ReportStore:
    """Single-writer private store; retention is based on server receipt time, never client time."""

    def __init__(self, path, *, max_bytes=MAX_STORAGE, clock=time.time):
        self.path = Path(path)
        self.max_bytes = max_bytes
        self.clock = clock
        self.path.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.fd = os.open(self.path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            os.fchmod(self.fd, 0o700)
            self.block_size = os.fstatvfs(self.fd).f_frsize or 4096
            self.cleanup()
        except Exception:
            self.close()
            raise

    def close(self):
        if self.fd >= 0:
            os.close(self.fd)
            self.fd = -1

    def cleanup(self, reserve=0):
        now = self.clock()
        entries = []
        total = 0
        with os.scandir(self.fd) as files:
            for entry in files:
                info = entry.stat(follow_symlinks=False)
                if not stat.S_ISREG(info.st_mode):
                    continue
                if PENDING_FILE.fullmatch(entry.name):
                    os.unlink(entry.name, dir_fd=self.fd)
                    continue
                size = max(info.st_size, info.st_blocks * 512)
                if REPORT_FILE.fullmatch(entry.name):
                    if stat.S_IMODE(info.st_mode) != 0o600:
                        fd = os.open(entry.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=self.fd)
                        try:
                            if not stat.S_ISREG(os.fstat(fd).st_mode):
                                raise OSError()
                            os.fchmod(fd, 0o600)
                        finally:
                            os.close(fd)
                    if info.st_mtime <= now - RETENTION_SECONDS:
                        os.unlink(entry.name, dir_fd=self.fd)
                        continue
                    entries.append((info.st_mtime, entry.name, size))
                # Unknown regular files are charged to the quota but never removed.
                total += size
        for _, name, size in sorted(entries):
            if total + reserve <= self.max_bytes:
                break
            os.unlink(name, dir_fd=self.fd)
            total -= size
        if total + reserve > self.max_bytes:
            raise StorageFull()

    def _same_existing(self, name, data):
        try:
            fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=self.fd)
        except FileNotFoundError:
            return None
        with os.fdopen(fd, "rb") as source:
            info = os.fstat(source.fileno())
            if not stat.S_ISREG(info.st_mode):
                raise OSError()
            os.fchmod(source.fileno(), 0o600)
            previous = source.read(MAX_BODY + 1)
        if previous != data:
            raise ReportConflict()
        return False

    def put(self, value):
        data = canonical_report(value)
        if len(data) > self.max_bytes:
            raise StorageFull()
        self.cleanup()
        name = value["report_id"] + ".json"
        existing = self._same_existing(name, data)
        if existing is not None:
            return existing
        reserve = ((len(data) + self.block_size - 1) // self.block_size) * self.block_size
        self.cleanup(reserve=reserve)
        temporary = ".pending-" + uuid.uuid4().hex
        fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=self.fd)
        try:
            with os.fdopen(fd, "wb") as output:
                os.fchmod(output.fileno(), 0o600)
                output.write(data)
                output.flush()
                os.fsync(output.fileno())
            now = self.clock()
            os.utime(temporary, (now, now), dir_fd=self.fd, follow_symlinks=False)
            try:
                # Atomic exclusive publication: never overwrite an existing report or follow a symlink.
                os.link(temporary, name, src_dir_fd=self.fd, dst_dir_fd=self.fd, follow_symlinks=False)
            except FileExistsError:
                return self._same_existing(name, data)
            os.fsync(self.fd)
            return True
        finally:
            os.unlink(temporary, dir_fd=self.fd)


class RateLimit:
    def __init__(self, *, clock=time.monotonic):
        self.clock = clock
        self.arrivals = deque()

    def allow(self):
        now = self.clock()
        while self.arrivals and self.arrivals[0] <= now - 60:
            self.arrivals.popleft()
        if len(self.arrivals) >= 60:
            return False
        self.arrivals.append(now)
        return True


class RequestRejected(Exception):
    def __init__(self, status):
        self.status = status


class ReportHandler(BaseRequestHandler):
    def _recv(self, limit, deadline):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise RequestRejected(408)
        self.request.settimeout(remaining)
        try:
            data = self.request.recv(limit)
        except TimeoutError:
            raise RequestRejected(408) from None
        if not data:
            raise RequestRejected(400)
        return data

    def _read(self):
        deadline = time.monotonic() + self.server.request_timeout
        raw = bytearray()
        while True:
            boundary = raw.find(b"\r\n\r\n")
            if boundary >= 0:
                if boundary + 4 > MAX_HEADERS:
                    raise RequestRejected(431)
                break
            if len(raw) > MAX_HEADERS:
                raise RequestRejected(431)
            raw.extend(self._recv(MAX_HEADERS + 1 - len(raw), deadline))
        lines = bytes(raw[:boundary]).split(b"\r\n")
        try:
            method, path, version = lines[0].decode("ascii").split(" ")
        except (UnicodeError, ValueError):
            raise RequestRejected(400) from None
        if version not in ("HTTP/1.0", "HTTP/1.1"):
            raise RequestRejected(400)
        if path != "/v1/reports":
            raise RequestRejected(404)
        if method != "POST":
            raise RequestRejected(405)
        headers = {}
        for line in lines[1:]:
            name, separator, value = line.partition(b":")
            if not separator or not HEADER_NAME.fullmatch(name) or any(c < 32 or c >= 127 for c in value):
                raise RequestRejected(400)
            name = name.lower()
            if name in headers:
                raise RequestRejected(400)
            headers[name] = value.strip()
        if b"transfer-encoding" in headers:
            raise RequestRejected(400)
        if b"content-encoding" in headers:
            raise RequestRejected(415)
        length = headers.get(b"content-length")
        if length is None:
            raise RequestRejected(411)
        if not length.isdigit() or len(length) > 6:
            raise RequestRejected(400)
        length = int(length)
        if length > MAX_BODY:
            raise RequestRejected(413)
        if headers.get(b"content-type", b"").lower() not in (b"application/json", b"application/json; charset=utf-8"):
            raise RequestRejected(415)
        body = raw[boundary + 4:boundary + 4 + length]
        while len(body) < length:
            body.extend(self._recv(length - len(body), deadline))
        return bytes(body)

    def _respond(self, status):
        message = (f"HTTP/1.1 {status} {HTTPStatus(status).phrase}\r\n"
                   "Content-Length: 0\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n").encode("ascii")
        try:
            self.request.settimeout(0.2)
            self.request.sendall(message)
        except OSError:
            pass

    def handle(self):
        if not self.server.rate.allow():
            self._respond(429)
            return
        try:
            report = decode_report(self._read())
            self.server.store.put(report)
            status = 204
        except RequestRejected as error:
            status = error.status
        except InvalidReport:
            status = 400
        except ReportConflict:
            status = 409
        except OSError:
            status = 503
        except Exception:
            # Fixed response only; no exception text, request bytes, address or traceback.
            status = 500
        self._respond(status)


class IntakeServer(HTTPServer):
    request_queue_size = 16
    allow_reuse_address = True

    def __init__(self, address, store, *, request_timeout=REQUEST_TIMEOUT):
        if address[0] != HOST:
            raise ValueError("diagnostics intake must bind to loopback")
        self.store = store
        self.request_timeout = request_timeout
        self.rate = RateLimit()
        self.next_cleanup = time.monotonic() + 60
        super().__init__(address, ReportHandler)

    def handle_error(self, request, client_address):
        # The standard TCPServer implementation logs a traceback and peer address.
        pass

    def service_actions(self):
        now = time.monotonic()
        if now >= self.next_cleanup:
            self.store.cleanup()
            self.next_cleanup = now + 60


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data-dir", type=Path, required=True)
    parser.add_argument("--port", type=int, default=PORT)
    args = parser.parse_args()
    if not 1 <= args.port <= 65535:
        parser.error("port must be between 1 and 65535")

    def stop(_signal, _frame):
        raise KeyboardInterrupt()

    signal.signal(signal.SIGTERM, stop)
    store = None
    try:
        store = ReportStore(args.data_dir)
        with IntakeServer((HOST, args.port), store) as server:
            server.serve_forever(poll_interval=0.5)
    except KeyboardInterrupt:
        return 0
    except Exception:
        print("diagnostics service unavailable", file=sys.stderr)
        return 1
    finally:
        if store is not None:
            store.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
