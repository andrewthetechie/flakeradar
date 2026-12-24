"""Unit tests for the standard-library FlakeRadar Tracker plugin sample."""

from __future__ import annotations

import http.client
import json
import threading
import unittest
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import plugin  # noqa: E402

TOKEN = "sample-secret-token"


class PluginTests(unittest.TestCase):
    def setUp(self):
        self.store = plugin.Store()
        self.server = plugin.make_server("127.0.0.1", 0, TOKEN, store=self.store)
        self.port = self.server.server_port
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=2)

    def request(self, method, path, body=None, key=None, token=TOKEN, raw=None):
        headers = {}
        if token is not None:
            headers["Authorization"] = f"Bearer {token}"
        if key is not None:
            headers["Idempotency-Key"] = key
        data = raw
        if body is not None:
            data = json.dumps(body).encode("utf-8")
            headers["Content-Type"] = "application/json"
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
        connection.request(method, path, body=data, headers=headers)
        response = connection.getresponse()
        text = response.read()
        answer = json.loads(text) if text else None
        content_type = response.getheader("Content-Type")
        headers_out = {name.lower(): value for name, value in response.getheaders()}
        connection.close()
        return response.status, content_type, headers_out, answer

    def create(self, destination="QA", key="key-1", **overrides):
        body = {
            "destination": destination,
            "title": "A title",
            "body": "A **Markdown** body",
            "label": "flakeradar",
        }
        body.update(overrides)
        return self.request("POST", "/v1/issues", body, key=key)

    def assert_problem(self, reply, status):
        code, content_type, _, answer = reply
        self.assertEqual(code, status, answer)
        self.assertEqual(content_type, "application/problem+json")
        self.assertEqual(answer["status"], status)
        self.assertIn("type", answer)
        self.assertIn("title", answer)

    def test_describe_requires_the_bearer_token(self):
        self.assert_problem(self.request("GET", "/v1/describe", token=None), 401)
        self.assert_problem(self.request("GET", "/v1/describe", token="wrong"), 401)
        code, content_type, headers, answer = self.request("GET", "/v1/describe")
        self.assertEqual(code, 200)
        self.assertEqual(content_type, "application/json")
        self.assertEqual(self.request("GET", "/v1/describe", token=None)[2].get("www-authenticate"), "Bearer")
        self.assertEqual(answer, self.store.describe())
        self.assertEqual(answer["contract_version"], "1.0")
        self.assertEqual(answer["max_state_batch"], 100)
        self.assertEqual(answer["max_body_chars"], 60000)

    def test_create_is_idempotent_and_returns_the_issue_shape(self):
        self.assert_problem(self.create(key=None), 400)
        code, _, _, issue = self.create()
        self.assertEqual(code, 201)
        self.assertEqual(issue["state"], "open")
        self.assertEqual(issue["close_reason"], "none")
        self.assertEqual(issue["key"], "SAMPLE-1")
        self.assertEqual(issue["url"], f"http://127.0.0.1:{self.port}/issues/1")
        self.assertIn("id", issue)

        again = self.create(key="key-1", title="Changed title", body="Changed body")
        self.assertEqual(again[0], 201)
        self.assertEqual(again[3], issue, "the first result comes back unchanged")
        self.assertEqual(len(self.store.issues), 1)

        other = self.create(key="key-2")
        self.assertEqual(other[0], 201)
        self.assertEqual(other[3]["id"], "2")
        self.assertEqual(len(self.store.issues), 2)

        self.assert_problem(self.create(key="key-3", title="bad\ncontrol"), 400)
        self.assert_problem(self.create(key="key-3", label=""), 400)
        self.assert_problem(self.create(key="bad key"), 400)

    def test_comment_is_idempotent_and_requires_the_issue(self):
        _, _, _, issue = self.create()
        body = {"destination": "QA", "id": issue["id"], "body": "first note"}
        self.assertEqual(self.request("POST", "/v1/issues/comment", body, key="c-1")[0], 204)
        self.assertEqual(self.request("POST", "/v1/issues/comment", body, key="c-1")[0], 204)
        self.assertEqual(self.store.issues[issue["id"]]["comments"], ["first note"])
        changed = {"destination": "QA", "id": issue["id"], "body": "different note"}
        self.assertEqual(self.request("POST", "/v1/issues/comment", changed, key="c-1")[0], 204)
        self.assertEqual(self.store.issues[issue["id"]]["comments"], ["first note"])
        self.assertEqual(self.request("POST", "/v1/issues/comment", body, key="c-2")[0], 204)
        self.assertEqual(len(self.store.issues[issue["id"]]["comments"]), 2)
        missing = {"destination": "QA", "id": "999", "body": "note"}
        self.assert_problem(self.request("POST", "/v1/issues/comment", missing, key="c-3"), 404)

    def test_a_body_over_the_limit_answers_413(self):
        _, _, _, issue = self.create()
        too_long = "x" * 60001
        self.assert_problem(self.create(key="key-large", body=too_long), 413)
        self.assert_problem(
            self.request(
                "POST",
                "/v1/issues/comment",
                {"destination": "QA", "id": issue["id"], "body": too_long},
                key="c-large",
            ),
            413,
        )

    def test_find_works_by_key_and_url_within_the_destination(self):
        _, _, _, issue = self.create()
        for body in [
            {"destination": "QA", "key": issue["key"]},
            {"destination": "QA", "url": issue["url"]},
        ]:
            code, _, _, answer = self.request("POST", "/v1/issues/find", body)
            self.assertEqual(code, 200)
            self.assertEqual(answer, issue)
        self.assert_problem(
            self.request("POST", "/v1/issues/find", {"destination": "QA", "key": "missing"}),
            404,
        )
        self.assert_problem(
            self.request("POST", "/v1/issues/find", {"destination": "ENG", "key": issue["key"]}),
            404,
        )
        self.assert_problem(
            self.request(
                "POST",
                "/v1/issues/find",
                {"destination": "QA", "key": issue["key"], "url": issue["url"]},
            ),
            400,
        )
        self.assert_problem(
            self.request("POST", "/v1/issues/find", {"destination": "QA", "url": "ftp://x"}),
            400,
        )

    def test_states_return_one_result_per_item_in_order(self):
        _, _, _, issue = self.create()
        code, _, _, answer = self.request(
            "POST",
            "/v1/issues/states",
            {"issues": [{"destination": "QA", "id": issue["id"]}, {"destination": "QA", "id": "missing"}]},
        )
        self.assertEqual(code, 200)
        self.assertEqual(
            [result["outcome"] for result in answer["results"]],
            ["found", "not_found"],
        )
        self.assertEqual(answer["results"][0]["id"], issue["id"])
        self.assertEqual(answer["results"][0]["issue"], issue)
        self.assertNotIn("issue", answer["results"][1])

        moved = self.request(
            "POST",
            "/v1/issues/states",
            {"issues": [{"destination": "ENG", "id": issue["id"]}]},
        )
        self.assertEqual(moved[0], 200)
        self.assertEqual(moved[3]["results"][0]["outcome"], "moved")
        self.assertEqual(moved[3]["results"][0]["moved_to"], "QA")
        self.assertEqual(moved[3]["results"][0]["issue"], issue)

        self.assert_problem(self.request("POST", "/v1/issues/states", {"issues": []}), 400)
        self.assert_problem(
            self.request(
                "POST",
                "/v1/issues/states",
                {"issues": [{"destination": "QA", "id": "1"}] * 101},
            ),
            400,
        )

    def test_close_and_reopen_are_idempotent_and_record_the_reason(self):
        _, _, _, issue = self.create()
        target = {"destination": "QA", "id": issue["id"]}

        def closed_state():
            result = self.request(
                "POST", "/v1/issues/states", {"issues": [target]}
            )[3]["results"][0]["issue"]
            return result["state"], result["close_reason"]

        for reason in ("completed", "declined", "none"):
            self.assertEqual(
                self.request("POST", "/v1/issues/close", {**target, "reason": reason})[0],
                204,
            )
            self.assertEqual(closed_state(), ("closed", reason))
            self.assertEqual(
                self.request("POST", "/v1/issues/close", {**target, "reason": "declined"})[0],
                204,
            )
            self.assertEqual(
                closed_state(),
                ("closed", reason),
                "closing again keeps the first close reason",
            )
            self.assertEqual(self.request("POST", "/v1/issues/reopen", target)[0], 204)
            self.assertEqual(closed_state(), ("open", "none"))
            self.assertEqual(self.request("POST", "/v1/issues/reopen", target)[0], 204)

        self.assert_problem(
            self.request("POST", "/v1/issues/close", {**target, "reason": "bogus"}),
            422,
        )
        missing = {"destination": "QA", "id": "999"}
        self.assert_problem(
            self.request("POST", "/v1/issues/close", {**missing, "reason": "completed"}),
            404,
        )
        self.assert_problem(self.request("POST", "/v1/issues/reopen", missing), 404)

    def test_bad_requests_and_unknown_operations_are_problems(self):
        self.assert_problem(self.request("POST", "/v1/issues", raw=b"{"), 400)
        self.assert_problem(self.request("POST", "/v1/issues", raw=b"[]"), 400)
        self.assert_problem(self.request("GET", "/v1/missing"), 404)
        self.assert_problem(self.request("POST", "/v1/missing", {"x": 1}), 404)


if __name__ == "__main__":
    unittest.main()
