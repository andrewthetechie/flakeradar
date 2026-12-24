#!/usr/bin/env python3
"""A deliberately broken Tracker plugin for the contract check tests.

Run it with `--fault <name>`. The good paths come from the standard-library
sample beside `samples/tracker-plugin/python/plugin.py`; one fault breaks one
part of the contract so `flakeradar tracker check` can name it.
"""

from __future__ import annotations

import argparse
import importlib.util
import os
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[5]
SAMPLE = REPO / "samples" / "tracker-plugin" / "python" / "plugin.py"
spec = importlib.util.spec_from_file_location("tracker_plugin_sample", SAMPLE)
plugin = importlib.util.module_from_spec(spec)
spec.loader.exec_module(plugin)

FAULTS = (
    "contract-version",
    "bad-limits",
    "no-auth",
    "create-503",
    "create-malformed",
    "idempotency-duplicate",
    "bad-url",
    "comment-500",
    "comment-limit-accepted",
    "comment-limit-400",
    "find-outside-destination",
    "states-mismatch",
    "states-guess",
    "close-wrong-state",
    "problem-html",
)


class FaultyStore(plugin.Store):
    """The sample store with one named contract fault turned on."""

    def __init__(self, fault):
        super().__init__()
        self.fault = fault
        self.duplicate_counter = 0

    def describe(self):
        description = super().describe()
        if self.fault == "contract-version":
            description["contract_version"] = "2.0"
        elif self.fault == "bad-limits":
            description["max_state_batch"] = 0
        return description

    def create_issue(self, destination, title, body, label, key, host):
        if self.fault == "create-503":
            raise plugin.Problem(
                503, "Service Unavailable", "the issue system is down", {"Retry-After": "1"}
            )
        if self.fault == "create-malformed":
            return {"key": "broken"}
        if self.fault == "idempotency-duplicate":
            self.duplicate_counter += 1
            return super().create_issue(
                destination, title, body, label, f"{key}-{self.duplicate_counter}", host
            )
        issue = super().create_issue(destination, title, body, label, key, host)
        if self.fault == "bad-url":
            issue["url"] = "ftp://example.invalid/issue"
        return issue

    def comment(self, destination, issue_id, body, key):
        if self.fault == "comment-500":
            raise plugin.Problem(500, "Internal Server Error", "the comment failed")
        super().comment(destination, issue_id, body, key)

    def close(self, destination, issue_id, reason):
        if self.fault == "close-wrong-state":
            self._issue_in(destination, issue_id)
            return
        super().close(destination, issue_id, reason)

    def find(self, destination, key=None, url=None):
        try:
            return super().find(destination, key=key, url=url)
        except plugin.Problem:
            if self.fault != "find-outside-destination":
                raise
            return {
                "id": "outside",
                "key": "OUTSIDE-1",
                "url": f"http://{destination}.invalid/issue/outside",
                "state": "open",
                "close_reason": "none",
            }

    def read_states(self, queries):
        response = super().read_states(queries)
        if self.fault == "states-mismatch":
            response["results"] = response["results"][:1]
        elif self.fault == "states-guess":
            for result in response["results"]:
                if result["outcome"] == "not_found":
                    result["outcome"] = "found"
                    result["issue"] = {
                        "id": result["id"],
                        "key": "GUESS-1",
                        "url": "http://guess.invalid/issue/1",
                        "state": "open",
                        "close_reason": "none",
                    }
        return response


class NoAuthHandler(plugin.PluginHandler):
    def authorized(self):
        return True


class CommentLimitHandler(plugin.PluginHandler):
    def _comment(self):
        fault = getattr(self.server, "fault", "")
        if fault not in ("comment-limit-accepted", "comment-limit-400"):
            return super()._comment()
        data = self._read_json()
        destination = self._destination(data)
        issue_id = self._issue_id(data)
        maximum = self.server.store.describe()["max_body_chars"]
        body = data.get("body")
        if not isinstance(body, str):
            raise plugin.Problem(400, "Bad Request", "body must be a string")
        if len(body) == 0:
            raise plugin.Problem(400, "Bad Request", f"body must be 1..{maximum} characters")
        if len(body) > maximum:
            if fault == "comment-limit-accepted":
                self._send_no_content()
            else:
                self._send_problem(plugin.Problem(400, "Bad Request", "oversized body answered 400"))
            return
        key = plugin._idempotency_key(self.headers)
        self.server.store.comment(destination, issue_id, body, key)
        self._send_no_content()


class HtmlProblemHandler(plugin.PluginHandler):
    def _send_problem(self, problem):
        if getattr(self.server, "fault", "") == "problem-html" and problem.status == 404:
            body = b"<html><body>not found</body></html>"
            self.send_response(problem.status)
            self.send_header("Content-Type", "text/html")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        super()._send_problem(problem)


def make_fault_server(host, port, token, fault):
    handler = plugin.PluginHandler
    if fault == "no-auth":
        handler = NoAuthHandler
    elif fault == "problem-html":
        handler = HtmlProblemHandler
    elif fault in ("comment-limit-accepted", "comment-limit-400"):
        handler = CommentLimitHandler
    server = plugin.make_server(
        host, port, token, store=FaultyStore(fault), handler=handler
    )
    server.fault = fault
    return server


def main(argv=None):
    parser = argparse.ArgumentParser(description="A broken Tracker plugin fixture")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8082)
    parser.add_argument("--fault", choices=FAULTS, required=True)
    args = parser.parse_args(argv)
    token = os.environ.get("PLUGIN_TOKEN", "")
    if not token:
        parser.error("PLUGIN_TOKEN must be set")
    server = make_fault_server(args.host, args.port, token, args.fault)
    actual_host, actual_port = server.server_address[:2]
    sys.stderr.write(f"Listening on http://{actual_host}:{actual_port} ({args.fault})\n")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


if __name__ == "__main__":
    main()
