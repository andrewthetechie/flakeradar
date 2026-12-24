#!/usr/bin/env python3
"""A standard-library FlakeRadar Tracker plugin sample.

The plugin keeps issues, comments and idempotency records in memory. It is for
trying the contract and the `flakeradar tracker check` command; a real plugin
stores issues in its target system and keeps its idempotency records there or
beside them.
"""

from __future__ import annotations

import argparse
import copy
import hmac
import json
import os
import re
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

MAX_REQUEST_BYTES = 1_048_576
KEY_RE = re.compile(r"^[A-Za-z0-9._~-]{1,200}$")
CLOSE_REASONS = {"completed", "declined", "none"}


class Problem(Exception):
    """An RFC 9457 problem answer."""

    def __init__(self, status, title, detail="", headers=None):
        super().__init__(detail or title)
        self.status = status
        self.title = title
        self.detail = detail
        self.headers = headers or {}


def _has_control(value):
    return any(ord(ch) < 32 or ord(ch) == 127 for ch in value)


def _require_object(value):
    if not isinstance(value, dict):
        raise Problem(400, "Bad Request", "the request body must be a JSON object")
    return value


def _require_text(data, field, minimum=1, maximum=255, controls=False):
    value = data.get(field)
    if not isinstance(value, str):
        raise Problem(400, "Bad Request", f"{field} must be a string")
    if len(value) < minimum or len(value) > maximum:
        raise Problem(400, "Bad Request", f"{field} must be {minimum}..{maximum} characters")
    if not controls and _has_control(value):
        raise Problem(400, "Bad Request", f"{field} must not contain control characters")
    return value


def _require_body(data, maximum):
    value = data.get("body")
    if not isinstance(value, str):
        raise Problem(400, "Bad Request", "body must be a string")
    if len(value) < 1:
        raise Problem(400, "Bad Request", f"body must be 1..{maximum} characters")
    if len(value) > maximum:
        raise Problem(413, "Payload Too Large", f"body must be 1..{maximum} characters")
    return value


def _idempotency_key(headers):
    value = headers.get("Idempotency-Key")
    if value is None or not KEY_RE.match(value):
        raise Problem(400, "Bad Request", "Idempotency-Key must be 1..200 URL-safe characters")
    return value


def _status_name(issue):
    if issue["state"] == "open":
        return "Open"
    if issue["close_reason"] == "declined":
        return "Won't Do"
    return "Done"


def _issue_view(issue):
    view = {
        "id": issue["id"],
        "key": issue["key"],
        "url": issue["url"],
        "state": issue["state"],
        "close_reason": issue["close_reason"],
    }
    name = _status_name(issue)
    if name:
        view["status_name"] = name
    return view


class Store:
    """The sample's in-memory issue and idempotency store."""

    def __init__(self, max_state_batch=100, max_body_chars=60000):
        self.lock = threading.RLock()
        self.issues = {}
        self.next_id = 1
        self.idempotency = {}
        self.max_state_batch = max_state_batch
        self.max_body_chars = max_body_chars

    def describe(self):
        return {
            "name": "FlakeRadar Python sample",
            "contract_version": "1.0",
            "max_state_batch": self.max_state_batch,
            "max_body_chars": self.max_body_chars,
        }

    def _issue_in(self, destination, issue_id):
        with self.lock:
            issue = self.issues.get(issue_id)
            if issue is None or issue["destination"] != destination:
                raise Problem(404, "Not Found", "the issue is not in this Destination")
            return issue

    def create_issue(self, destination, title, body, label, key, host):
        with self.lock:
            cache_key = ("create", key)
            if cache_key in self.idempotency:
                return copy.deepcopy(self.idempotency[cache_key])
            issue_id = str(self.next_id)
            self.next_id += 1
            issue = {
                "id": issue_id,
                "key": f"SAMPLE-{issue_id}",
                "url": f"http://{host}/issues/{issue_id}",
                "destination": destination,
                "title": title,
                "body": body,
                "label": label,
                "state": "open",
                "close_reason": "none",
                "comments": [],
            }
            self.issues[issue_id] = issue
            snapshot = _issue_view(issue)
            self.idempotency[cache_key] = snapshot
            return copy.deepcopy(snapshot)

    def comment(self, destination, issue_id, body, key):
        with self.lock:
            issue = self._issue_in(destination, issue_id)
            cache_key = ("comment", key)
            if cache_key in self.idempotency:
                return
            issue["comments"].append(body)
            self.idempotency[cache_key] = None

    def close(self, destination, issue_id, reason):
        with self.lock:
            issue = self._issue_in(destination, issue_id)
            if issue["state"] == "open":
                issue["state"] = "closed"
                issue["close_reason"] = reason

    def reopen(self, destination, issue_id):
        with self.lock:
            issue = self._issue_in(destination, issue_id)
            issue["state"] = "open"
            issue["close_reason"] = "none"

    def find(self, destination, key=None, url=None):
        with self.lock:
            for issue in self.issues.values():
                if issue["destination"] != destination:
                    continue
                if key is not None and issue["key"] == key:
                    return _issue_view(issue)
                if url is not None and issue["url"] == url:
                    return _issue_view(issue)
        raise Problem(404, "Not Found", "the issue is not in this Destination")

    def read_states(self, queries):
        results = []
        with self.lock:
            for query in queries:
                destination = query["destination"]
                issue_id = query["id"]
                issue = self.issues.get(issue_id)
                if issue is None:
                    results.append(
                        {
                            "destination": destination,
                            "id": issue_id,
                            "outcome": "not_found",
                        }
                    )
                elif issue["destination"] != destination:
                    results.append(
                        {
                            "destination": destination,
                            "id": issue_id,
                            "outcome": "moved",
                            "moved_to": issue["destination"],
                            "issue": _issue_view(issue),
                        }
                    )
                else:
                    results.append(
                        {
                            "destination": destination,
                            "id": issue_id,
                            "outcome": "found",
                            "issue": _issue_view(issue),
                        }
                    )
        return {"results": results}


class PluginHandler(BaseHTTPRequestHandler):
    """HTTP transport for the sample Store."""

    server_version = "FlakeRadarPluginSample/1.0"
    protocol_version = "HTTP/1.1"

    def log_message(self, format, *args):
        sys.stderr.write("%s - %s\n" % (self.address_string(), format % args))

    def authorized(self):
        header = self.headers.get("Authorization", "")
        if not header.startswith("Bearer "):
            return False
        token = header[len("Bearer ") :]
        return hmac.compare_digest(token.encode(), self.server.token.encode())

    def _require_auth(self):
        if not self.authorized():
            raise Problem(
                401,
                "Unauthorized",
                "the Bearer token is missing or wrong",
                {"WWW-Authenticate": "Bearer"},
            )

    def _read_json(self):
        raw_length = self.headers.get("Content-Length")
        if raw_length is None:
            raise Problem(400, "Bad Request", "Content-Length is required")
        try:
            length = int(raw_length)
        except ValueError as error:
            raise Problem(400, "Bad Request", "Content-Length is invalid") from error
        if length < 0:
            raise Problem(400, "Bad Request", "Content-Length is invalid")
        if length > MAX_REQUEST_BYTES:
            raise Problem(413, "Payload Too Large", "the request body is too large")
        body = self.rfile.read(length)
        try:
            data = json.loads(body.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as error:
            raise Problem(400, "Bad Request", "the request body is not JSON") from error
        return _require_object(data)

    def _send_json(self, status, payload):
        body = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _send_no_content(self):
        self.send_response(204)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def _send_problem(self, problem):
        payload = {
            "type": "about:blank",
            "title": problem.title,
            "status": problem.status,
        }
        if problem.detail:
            payload["detail"] = problem.detail
        body = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        self.send_response(problem.status)
        self.send_header("Content-Type", "application/problem+json")
        self.send_header("Content-Length", str(len(body)))
        for name, value in problem.headers.items():
            self.send_header(name, value)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def _dispatch(self, method):
        try:
            self._require_auth()
            path = urlsplit(self.path).path
            if method == "GET":
                if path != "/v1/describe":
                    raise Problem(404, "Not Found", "unknown operation")
                self._send_json(200, self.server.store.describe())
                return
            routes = {
                "/v1/issues": self._create,
                "/v1/issues/comment": self._comment,
                "/v1/issues/close": self._close,
                "/v1/issues/reopen": self._reopen,
                "/v1/issues/find": self._find,
                "/v1/issues/states": self._states,
            }
            route = routes.get(path)
            if route is None:
                raise Problem(404, "Not Found", "unknown operation")
            route()
        except Problem as problem:
            self._send_problem(problem)
        except Exception:
            self._send_problem(Problem(500, "Internal Server Error", "the plugin failed"))

    def do_GET(self):
        self._dispatch("GET")

    def do_POST(self):
        self._dispatch("POST")

    def _host(self):
        host = self.headers.get("Host", "")
        if not host or _has_control(host) or "/" in host or " " in host:
            host = f"127.0.0.1:{self.server.server_port}"
        return host

    def _destination(self, data):
        return _require_text(data, "destination", 1, 255)

    def _issue_id(self, data):
        return _require_text(data, "id", 1, 256)

    def _create(self):
        data = self._read_json()
        destination = self._destination(data)
        title = _require_text(data, "title", 1, 512)
        body = _require_body(data, self.server.store.describe()["max_body_chars"])
        label = _require_text(data, "label", 1, 100)
        key = _idempotency_key(self.headers)
        issue = self.server.store.create_issue(destination, title, body, label, key, self._host())
        self._send_json(201, issue)

    def _comment(self):
        data = self._read_json()
        destination = self._destination(data)
        issue_id = self._issue_id(data)
        body = _require_body(data, self.server.store.describe()["max_body_chars"])
        key = _idempotency_key(self.headers)
        self.server.store.comment(destination, issue_id, body, key)
        self._send_no_content()

    def _close(self):
        data = self._read_json()
        destination = self._destination(data)
        issue_id = self._issue_id(data)
        reason = data.get("reason")
        if reason not in CLOSE_REASONS:
            raise Problem(422, "Unprocessable Entity", "reason must be completed, declined or none")
        self.server.store.close(destination, issue_id, reason)
        self._send_no_content()

    def _reopen(self):
        data = self._read_json()
        destination = self._destination(data)
        issue_id = self._issue_id(data)
        self.server.store.reopen(destination, issue_id)
        self._send_no_content()

    def _find(self):
        data = self._read_json()
        destination = self._destination(data)
        has_key = "key" in data
        has_url = "url" in data
        if has_key == has_url:
            raise Problem(400, "Bad Request", "provide exactly one of key or url")
        if has_key:
            key = _require_text(data, "key", 1, 256)
            issue = self.server.store.find(destination, key=key)
        else:
            url = _require_text(data, "url", 1, 2048)
            parsed = urlsplit(url)
            if parsed.scheme not in ("http", "https") or not parsed.netloc:
                raise Problem(400, "Bad Request", "url must be an absolute http or https URL")
            issue = self.server.store.find(destination, url=url)
        self._send_json(200, issue)

    def _states(self):
        data = self._read_json()
        items = data.get("issues")
        if not isinstance(items, list) or not (1 <= len(items) <= self.server.store.describe()["max_state_batch"]):
            raise Problem(400, "Bad Request", "issues must hold 1..max_state_batch items")
        queries = []
        for item in items:
            item = _require_object(item)
            queries.append(
                {
                    "destination": self._destination(item),
                    "id": self._issue_id(item),
                }
            )
        self._send_json(200, self.server.store.read_states(queries))


def make_server(host, port, token, store=None, handler=PluginHandler):
    """Builds a threading HTTP server for the sample store."""
    server = ThreadingHTTPServer((host, port), handler)
    server.store = store if store is not None else Store()
    server.token = token
    return server


def main(argv=None):
    parser = argparse.ArgumentParser(description="FlakeRadar Tracker plugin sample")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8081)
    args = parser.parse_args(argv)
    token = os.environ.get("PLUGIN_TOKEN", "")
    if not token:
        parser.error("PLUGIN_TOKEN must be set to the Bearer token the plugin accepts")
    server = make_server(args.host, args.port, token)
    actual_host, actual_port = server.server_address[:2]
    sys.stderr.write(f"Listening on http://{actual_host}:{actual_port}\n")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
