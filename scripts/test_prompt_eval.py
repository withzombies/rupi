"""Offline fixtures for the SQLite prompt comparison helper."""

import json
import runpy
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import zlib
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from unittest.mock import patch


SCRIPT = Path(__file__).resolve().with_name("prompt-eval")
SESSION = "abcd1234abcd1234"


def call(name, args, call_id="a"):
    return {
        "id": call_id,
        "type": "function",
        "function": {"name": name, "arguments": json.dumps(args)},
    }


def response(*calls, text=""):
    message = {"role": "assistant", "content": text, "tool_calls": calls}
    return json.dumps(
        {"choices": [{"message": message, "finish_reason": "tool_calls" if calls else "stop"}]}
    ).encode()


def stream(*parts):
    return (
        b"".join(b"data: " + json.dumps(p).encode() + b"\r\n\r\n" for p in parts)
        + b"data: [DONE]\r\n\r\n"
    )


def stop_stream():
    return stream(
        {"choices": [{"delta": {"reasoning_content": "private", "content": "blocked"}}]},
        {
            "choices": [
                {
                    "delta": {
                        "tool_calls": [
                            {
                                "index": 0,
                                "id": "f",
                                "function": {"name": "finish_", "arguments": '{"status":'},
                            }
                        ]
                    }
                }
            ]
        },
        {
            "choices": [
                {
                    "delta": {
                        "tool_calls": [
                            {
                                "index": 0,
                                "function": {"name": "persistent", "arguments": '"blocked"}'},
                            }
                        ]
                    },
                    "finish_reason": "tool_calls",
                }
            ]
        },
        {"choices": [], "usage": {"prompt_tokens": 123}},
    )


class Replay(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.db = sqlite3.connect(self.root / "sessions.sqlite3")
        self.addCleanup(self.db.close)
        self.db.executescript("""
            PRAGMA user_version=3;
            CREATE TABLE sessions(id,workspace,updated_ns);
            CREATE TABLE events(session_id,turn,kind,data);
            CREATE TABLE requests(session_id,seq,turn,agent,path,body,images_omitted,
                                  state,status,stream,truncated,response_zlib);
            CREATE TABLE inferences(session_id,request_seq,input_tokens,output_tokens);
            CREATE TABLE fragments(id INTEGER PRIMARY KEY, data);
        """)
        self.db.executemany(
            "INSERT INTO sessions VALUES(?,?,?)",
            [(SESSION, str(self.root), 1), ("elsewhere", str(self.root / "other"), 2)],
        )
        self.db.commit()
        self.plan = [
            {"step": "done", "status": "completed"},
            {"step": "linux", "status": "pending"},
        ]
        self.body = {
            "model": "example",
            "stream": True,
            "max_tokens": 4096,
            "messages": [
                {"role": "system", "content": "private prompt mentions finish_persistent"},
                {"role": "user", "content": "please improve"},
                {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [call("update_plan", {"plan": self.plan})],
                },
                {"role": "tool", "tool_call_id": "a", "content": "Plan updated"},
            ],
            "tools": [
                {"type": "function", "function": {"name": name}}
                for name in ("finish_persistent", "update_plan", "subagent")
            ],
        }

    def record(self, seq, reply, agent="lead", state="completed", omitted=0, truncated=0):
        def fragment(data):
            stored = json.dumps(data)
            existing = self.db.execute(
                "SELECT id FROM fragments WHERE data=?", (stored,)
            ).fetchone()
            if existing:
                return existing[0]
            return self.db.execute("INSERT INTO fragments(data) VALUES(?)", (stored,)).lastrowid

        body = dict(
            self.body,
            messages=list(map(fragment, self.body["messages"])),
            tools=fragment(self.body["tools"]),
        )
        self.db.execute(
            "INSERT INTO requests VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
            (
                SESSION,
                seq,
                2,
                agent,
                "chat/completions",
                json.dumps(body),
                omitted,
                state,
                200,
                reply.startswith(b"data:"),
                truncated,
                zlib.compress(reply),
            ),
        )
        self.db.commit()

    def workflow(self, *args):
        return subprocess.run(
            [sys.executable, "-B", str(SCRIPT.with_name("workflow-plan")),
             "--session-dir", ".", "--session", SESSION, "--out", "plan.json", *args],
            cwd=self.root, text=True, capture_output=True, timeout=10,
        )

    def test_workflow_plan_preserves_full_scope_and_never_dispatches(self):
        shared = "common" * 190
        objective = "implement" * 120
        self.record(1, response(call("subagent", {"name": "code", "task": objective, "shared": shared})))
        self.record(2, response(call("subagent", {"tasks": [
            {"name": "check", "task": "tests", "reuse_for": None},
            {"name": "docs", "task": "docs"},
        ]}), text="unrelated model prose"))
        result = self.workflow("1", "2", "--after", "check=code", "--after", "docs=check,code")
        self.assertEqual(result.returncode, 0, result.stderr)
        dest = self.root / "plan.json"
        self.assertEqual(dest.stat().st_mode & 0o077, 0)
        self.assertNotIn(shared, result.stdout)
        self.assertNotIn("unrelated model prose", dest.read_text())
        tasks = json.loads(dest.read_text())["tasks"]
        self.assertEqual([t["name"] for t in tasks], ["code", "check", "docs"])
        self.assertIn(shared, tasks[0]["task"])
        self.assertIn(objective, tasks[0]["task"])
        self.assertEqual(tasks[1], {"name": "check", "task": "tests", "after": ["code"]})
        self.assertEqual(tasks[2]["after"], ["check", "code"])
        self.assertNotEqual(self.workflow("1").returncode, 0)
        self.assertEqual(json.loads(dest.read_text())["tasks"], tasks)

    def test_workflow_export_preserves_recorded_handoffs_and_ownership(self):
        self.record(1, response(call("subagent", {"tasks": [
            {"name": "join", "task": "verify", "after": ["api", "tests"], "inputs": ["api.rs"]},
            {"name": "tests", "task": "cover", "inputs": ["./api.rs", "types.rs"]},
            {"name": "api", "task": "build", "outputs": ["api.rs", "types.rs"]},
        ]})))
        result = self.workflow("1")
        self.assertEqual(result.returncode, 0, result.stderr)
        join, tests, api = json.loads((self.root / "plan.json").read_text())["tasks"]
        self.assertEqual(join["after"], ["api", "tests"])
        self.assertEqual(join["after_write"]["api"], {"files": ["api.rs"], "report": True})
        self.assertEqual(tests["after"], ["api"])
        self.assertEqual(tests["after_write"]["api"], {"files": ["api.rs", "types.rs"], "report": False})
        self.assertIn("api.rs", api["task"])
        self.assertIn("types.rs", api["task"])

    def test_workflow_export_reproduces_reserved_reviewer_repair(self):
        self.record(1, response(call("subagent", {"tasks": [
            {"name": "review", "task": "inspect"},
            {"name": "check", "task": "verify", "after": ["review"]},
        ]})))
        result = self.workflow("1")
        self.assertEqual(result.returncode, 0, result.stderr)
        author, check = json.loads((self.root / "plan.json").read_text())["tasks"]
        self.assertEqual(author["name"], "batch-review")
        self.assertEqual(check["after"], ["batch-review"])

    def test_workflow_export_rejects_unresolved_recorded_dependencies(self):
        for i, bad in enumerate([
            {"after": ["unknown"]}, {"outputs": ["./file"]}, {"inputs": ["absent"]},
            {"inputs": "file"}, {"outputs": ["../file"]}, {"inputs": ["self"], "outputs": ["self"]},
        ], 1):
            self.record(i, response(call("subagent", {"tasks": [
                {"name": "api", "task": "build", "outputs": ["file"]},
                {"name": "other", "task": "work", **bad},
            ]})))
            result = self.workflow(str(i))
            self.assertNotEqual(result.returncode, 0, bad)
            self.assertNotIn("Traceback", result.stderr)
            self.assertFalse((self.root / "plan.json").exists())

    def test_workflow_export_rejects_partial_or_ambiguous_plans(self):
        for index, agent in enumerate(("lead", "lead", "worker"), 1):
            self.record(index, response(call("subagent", {"name":"code","task":"fix"})), agent)
        self.record(4, response(call("subagent", {"tasks":[{"name":"test","task":"test","reuse_for":"src"}]})))
        for args in (("1","2"), ("3",), ("4",), ("1","9"), ("1","--after","code=unknown"),
                     ("1","--after","code=code"), ("1","--after","unknown=code")):
            result = self.workflow(*args)
            self.assertNotEqual(result.returncode, 0, args)
            self.assertNotIn("Traceback", result.stderr)
            self.assertFalse((self.root / "plan.json").exists())

    def record_launch(self):
        self.body["messages"][0]["content"] = "You are rupi, the swarm lead. Preserve permissions."
        self.body["messages"].append({"role": "user", "content": (
            "[rupi] Use up to 5 workers. To build, fix or improve, assign most workers to code."
            " Some results are excerpts. Only you can access result_page."
            "\n\nUser request\nUse two. To build, fix or improve, keep this text."
        )})
        self.body["tools"] = [{"type": "function", "function": {
            "name": "subagent", "parameters": {"properties": {
                "shared": {"type": "string"},
                "tasks": {"maxItems": 5, "items": {
                    "properties": {"name": {"type": "string"}, "task": {"type": "string"}},
                    "required": ["name","task"],
                }},
            }},
        }}]
        self.record(1, response(call("subagent", {"tasks": [{"name": "code", "task": "do it"}]})))

    def probe(self, variant, *args):
        return subprocess.run(
            [sys.executable, "-B", str(SCRIPT.with_name("workflow-probe")), "--session-dir", ".",
             "--session", SESSION, "--request", "1", "--variant", variant, *args],
            cwd=self.root, text=True, capture_output=True, timeout=10,
        )

    def test_workflow_probe_preserves_recorded_input_and_never_dispatches(self):
        self.record_launch()
        tasks = [
            {"name": "api", "task": "private code", "outputs": ["api.rs"], "after": []},
            {"name": "test", "task": "verify", "outputs": ["test.rs"], "after": ["api"]},
        ]
        reply = response(call("subagent", {"tasks": tasks, "shared": "private plan"}), text="discard me")
        live = self.local_server(reply, reply)
        dry = self.probe("owners", *live[1:])
        self.assertEqual(dry.returncode, 0, dry.stderr)
        self.assertEqual(self.sent, [])
        self.assertNotIn("private", dry.stdout)
        path = self.root / "proposal.json"
        actual = self.probe("interfaces", *live, "--out", str(path), "--seed", "941")
        self.assertEqual(actual.returncode, 0, actual.stderr)
        self.assertNotIn("private", actual.stdout)
        score = json.loads(actual.stdout)["score"]
        self.assertEqual((score["n"], score["roots"], score["dependencies"], score["authors"]), (2,1,1,2))
        self.assertEqual(score["errors"], [])
        self.assertEqual(len(self.sent), 1)
        self.assertEqual(self.sent[0]["messages"][1:-1], self.body["messages"][1:-1])
        self.assertIn("Preserve permissions.", self.sent[0]["messages"][0]["content"])
        hint = self.sent[0]["messages"][-1]["content"]
        self.assertTrue(hint.endswith(self.body["messages"][-1]["content"].split("code.")[-1]))
        self.assertNotIn("private prompt", path.read_text())
        self.assertNotIn("discard me", path.read_text())
        self.assertEqual(json.loads(path.read_text())["proposal"]["tasks"], tasks)
        self.assertEqual(path.stat().st_mode & 0o077, 0)
        self.assertEqual(self.sent[0]["seed"], 941)
        schema = self.sent[0]["tools"][0]["function"]["parameters"]["properties"]["tasks"]
        self.assertEqual(schema["maxItems"], 5)
        self.assertIn("after", schema["items"]["required"])
        self.assertIn("outputs", schema["items"]["required"])
        self.assertNotEqual(self.probe("control", *live, "--out", str(path)).returncode, 0)
        self.assertEqual(len(self.sent), 1)
        control = self.probe("control", *live)
        self.assertEqual(control.returncode, 0, control.stderr)
        self.assertEqual(self.sent[-1], self.body)

    def test_launch_format_preserves_scope_and_uses_only_the_recorded_tool(self):
        self.body.update(reasoning_effort="low", stream_options={"include_usage": True})
        self.record_launch()
        tasks = [{"name": "api", "task": "private patch", "outputs": ["api.rs"]}]
        answer = response(call("subagent", {"tasks": tasks}))
        live = self.local_server(answer, answer, answer)
        for mode in ("direct", "arguments", "schema"):
            result = self.probe("control", "--launch-format", mode, *live)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertNotIn("private", result.stdout)
            self.assertEqual(json.loads(result.stdout)["score"]["roots"], 1)
            body = self.sent[-1]
            self.assertFalse(body["enable_thinking"])
            self.assertNotIn("reasoning_effort", body)
            self.assertEqual(body["tools"], self.body["tools"])
            self.assertEqual(body["max_tokens"], self.body["max_tokens"])
            self.assertEqual(body["messages"][:-1], self.body["messages"][:-1])
            if mode == "direct":
                self.assertEqual(body["messages"], self.body["messages"])
                self.assertTrue(body["stream"])
                continue
            self.assertTrue(body["messages"][-1]["content"].endswith(
                "\n\nUser request\nUse two. To build, fix or improve, keep this text."))
            self.assertIn("JSON", body["messages"][-1]["content"])
            self.assertFalse(body["stream"])
            self.assertNotIn("stream_options", body)
            self.assertEqual(body["tool_choice"]["function"]["name"], "subagent")
            if mode == "schema":
                self.assertEqual(body["response_format"]["json_schema"]["schema"],
                                 body["tools"][0]["function"]["parameters"])
            else:
                self.assertNotIn("response_format", body)

    def test_probe_scores_the_recovered_reviewer_but_exports_the_real_call(self):
        self.record_launch()
        tasks = [{"name": "review", "task": "inspect"},
                 {"name": "check", "task": "verify", "after": ["review"]}]
        alias = {"name": "batch-review", "task": "overlap"}
        live = self.local_server(*(
            response(call("subagent", {"tasks": jobs})) for jobs in
            [tasks, tasks + [alias], [tasks[0], dict(tasks[1], after=["batch-review"])]]
        ))
        path = self.root / "proposal.json"
        result = self.probe("control", *live, "--out", str(path))
        self.assertEqual(result.returncode, 0, result.stderr)
        score = json.loads(result.stdout)["score"]
        self.assertEqual(score["errors"], [])
        self.assertEqual((score["n"], score["roots"]), (2, 1))
        self.assertEqual(json.loads(path.read_text())["proposal"]["tasks"], tasks)
        for _ in range(2):
            self.assertIn("name", json.loads(self.probe("control", *live).stdout)["score"]["errors"])

    def test_workflow_probe_counts_malformed_plans_without_filling_in_missing_work(self):
        self.record_launch()
        tasks = [
            {"name": "a", "task": "new", "outputs": ["a.rs"], "after": ["b"]},
            {"name": "b", "task": "test", "outputs": ["a.rs"], "after": ["a", "unknown"]},
            {"name": "c", "task": "missing"},
        ]
        live = self.local_server(response(call("subagent", {"tasks": tasks})), response(text="no plan"))
        result = self.probe("owners", *live)
        self.assertEqual(result.returncode, 0, result.stderr)
        score = json.loads(result.stdout)["score"]
        self.assertEqual(score["conflicts"], 1)
        self.assertEqual(set(score["errors"]), {"cycle", "dangling", "missing-after", "missing-outputs"})
        result = self.probe("deps", *live)
        self.assertIn("tool", json.loads(result.stdout)["score"]["errors"])

    def test_workflow_probe_replays_older_launch_even_when_the_model_attempted_to_read(self):
        self.record_launch()
        self.db.execute("DELETE FROM requests")
        self.body["messages"][-1]["content"]="[rupi] Inspection is over. Launch the workers."
        self.body["tools"][0]["function"]["parameters"]["properties"].pop("shared")
        self.record(1,response(call("read",{"path":"code.rs"})))
        valid = [{"name":"api","task":"create","outputs":["api.rs"]},
                 {"name":"checks","task":"cover","inputs":["api.rs"]}]
        invalid = [{"name":"api","task":"draft","inputs":["other.rs"],"outputs":["api.rs"]},
                   {"name":"test","task":"test","inputs":["api.rs"],"outputs":["other.rs"]}]
        live=self.local_server(*(response(call("subagent",{"tasks":a})) for a in [valid,invalid]))
        result=self.probe("scheduled",*live)
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertEqual(self.sent[0]["messages"][:-1],self.body["messages"][:-1])
        self.assertTrue(self.sent[0]["messages"][-1]["content"].startswith(self.body["messages"][-1]["content"]))
        score=json.loads(result.stdout)["score"]
        self.assertEqual((score["roots"],score["dependencies"],score["authors"]),(1,1,1))
        self.assertIn("cycle",json.loads(self.probe("scheduled",*live).stdout)["score"]["errors"])

    def test_workflow_probe_refuses_unrelated_requests_offline(self):
        self.record(1, response(call("update_plan", {"plan": self.plan})))
        live = self.local_server()
        result = self.probe("deps", *live)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("Traceback", result.stderr)
        self.assertEqual(self.sent, [])

    def invoke(self, *args, ok=True):
        result = subprocess.run(
            [sys.executable, "-B", str(SCRIPT), "--session-dir", ".", *args],
            cwd=self.root,
            text=True,
            capture_output=True,
            timeout=10,
        )
        if not ok:
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("Traceback", result.stderr)
            return result.stderr
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("private", result.stdout)
        return [json.loads(line) for line in result.stdout.splitlines()]

    def test_find_real_lead_calls_without_expanding_the_conversation(self):
        self.record(1, response(text="finish_persistent"))
        self.record(2, stop_stream(), agent="worker")
        self.record(3, stop_stream())
        self.record(4, stop_stream(), truncated=1)
        self.record(5, stop_stream(), state="retry")
        self.db.execute("INSERT INTO inferences VALUES(?,?,?,?)", (SESSION, 3, 123, 45))
        self.db.execute("DELETE FROM fragments")
        self.db.commit()
        [row] = self.invoke("--agent", "lead", "--tool", "finish_persistent")
        self.assertEqual((row["session"], row["turn"], row["seq"]), (SESSION, 2, 3))
        self.assertEqual(row["calls"], ["finish_persistent"])
        self.assertEqual(row["finish"], "blocked")
        self.assertEqual((row["input_tokens"], row["output_tokens"]), (123, 45))

    def add_times(self, starts):
        self.db.execute("ALTER TABLE events ADD COLUMN seq INTEGER DEFAULT 1")
        self.db.execute("ALTER TABLE requests ADD COLUMN started_ns")
        self.db.execute("ALTER TABLE requests ADD COLUMN elapsed_us")
        self.db.executemany(
            "UPDATE requests SET started_ns=?,elapsed_us=? WHERE seq=?",
            [(t * 1000000000, 2000000, i) for i, t in enumerate(starts, 1)],
        )
        self.db.commit()

    def test_profile_distinguishes_worker_startup_from_later_turns_and_queueing(self):
        for i, who in enumerate(("lead", "api", "api", "test", "api"), 1):
            self.record(i, response(text="ok"), agent=who)
        self.add_times([1,2,3,4,5])
        self.db.execute("UPDATE requests SET turn=3 WHERE seq=5")
        self.db.execute("CREATE TABLE request_metrics(session_id,seq,queue_us,first_output_us,cached_tokens)")
        self.db.executemany("INSERT INTO request_metrics VALUES(?,?,?,?,?)", [
            (SESSION,1,0,999,0),(SESSION,2,10,100,0),(SESSION,3,0,800,0),(SESSION,5,5,50,0)])
        self.db.commit()
        startup=self.invoke("--profile")[-1]["profile"]["worker_startup"]
        self.assertEqual(startup["attempts"],3)
        self.assertEqual(startup["first_output_us"]["samples"],2)
        self.assertEqual(startup["first_output_us"]["p95"],100)
        self.assertEqual(startup["including_queue_us"]["p95"],110)

    def test_profile_identifies_changed_schema_and_measures_overlapping_attempts(self):
        read = response(call("read", {"path": "private"}))
        self.body["tools"][2]["function"]["parameters"] = {"properties": {"tasks": {"maxItems": 6}}}
        self.record(1, read)
        self.record(2, read, agent="audit")
        self.body["messages"].append({"role": "assistant", "content": "private"})
        self.body["tools"][2]["function"]["parameters"]["properties"]["tasks"]["maxItems"] = 5
        self.record(3, response(text="done"))
        self.body["messages"][0]["content"] = "private change"
        self.record(4, response(text="other"), state="retry")
        self.add_times([1, 2, 7, 9])
        self.db.execute(
            "CREATE TABLE request_metrics(session_id,seq,queue_us,first_output_us,cached_tokens)"
        )
        self.db.executemany(
            "INSERT INTO request_metrics VALUES(?,?,?,?,?)",
            [(SESSION, 1, 5, 4500, 80), (SESSION, 3, 1, 99000, 0)],
        )
        self.db.executemany(
            "INSERT INTO inferences VALUES(?,?,?,?)",
            [(SESSION, 1, 100, 10), (SESSION, 2, 500, 20), (SESSION, 3, 300, 40)],
        )
        self.db.execute(
            "INSERT INTO events(session_id,turn,kind,data) VALUES(?,2,'operation',?)",
            (
                SESSION,
                json.dumps(
                    {
                        "status": "completed",
                        "effect": "file_changed",
                        "agent": "audit",
                        "at_ns": 3500000000,
                    }
                ),
            ),
        )
        self.db.commit()
        a, b, c, d, end = self.invoke("--profile")
        self.assertEqual(a["metrics"]["first_output_us"], 4500)
        self.assertEqual(a["metrics"]["output_tokens_per_second"], 5)
        self.assertIsNone(b["prefix"])
        self.assertIsNone(b["metrics"]["cached_tokens"])
        self.assertEqual(c["prefix"]["previous_seq"], 1)
        self.assertEqual(c["prefix"]["shared_messages"], 4)
        self.assertEqual(
            c["prefix"]["changes"], ["tools[2].function.parameters.properties.tasks.maxItems"]
        )
        self.assertEqual(d["prefix"]["changes"], ["messages[0].content"])
        profile = end["profile"]
        self.assertEqual(profile["peak_requests"], 2)
        self.assertEqual(profile["concurrency_us"], {"1": 6000000, "2": 1000000})
        self.assertAlmostEqual(profile["mean_active_requests"], 8 / 7, places=5)
        self.assertEqual(profile["wall_us"], 10000000)
        self.assertEqual(profile["active_us"], 7000000)
        self.assertEqual(profile["output_tokens_per_second"], 7)
        self.assertEqual(profile["active_output_tokens_per_second"], 10)
        self.assertEqual(profile["cached_fraction"], 0.2)
        self.assertEqual(profile["cache_samples"], 2)
        self.assertEqual(profile["queue_us"]["total"], 6)
        self.assertEqual(profile["first_output_us"]["p95"], 99000)
        self.assertEqual(profile["states"], {"completed": 3, "retry": 1})
        self.assertEqual(profile["first_change_us"], 2500000)
        self.assertEqual(profile["repeated_cross_agent_inspections"], 1)
        self.assertIsNone(
            self.invoke("--profile", "--agent", "lead")[-1]["profile"]["first_change_us"]
        )

    def test_uncached_tokens_separate_history_from_growth_and_changes(self):
        self.record(1, response(text="start"))
        self.record(2, response(text="peer"), agent="peer")
        self.body["messages"].append({"role": "assistant", "content": "private"})
        self.record(3, response(text="continue"))
        self.record(4, response(text="more"))
        self.body["messages"][0]["content"] = "private change"
        self.record(5, response(text="changed"))
        self.record(6, response(text="omitted"), omitted=1)
        self.record(7, response(text="missing"))
        self.add_times(range(7))
        self.db.execute(
            "CREATE TABLE request_metrics(session_id,seq,queue_us,first_output_us,cached_tokens)"
        )
        for i, (size, hits) in enumerate(
            [(100, 20), (400, 100), (160, 75), (210, 180), (300, 10), (100, 0)], 1
        ):
            self.db.execute("INSERT INTO inferences VALUES(?,?,?,?)", (SESSION, i, size, 10))
            self.db.execute(
                "INSERT INTO request_metrics VALUES(?,?,?,?,?)", (SESSION, i, 0, 0, hits)
            )
        self.db.commit()
        *rows, end = self.invoke("--profile")
        self.assertEqual(rows[2]["uncached"], {"prior_input": 25, "growth": 60})
        self.assertEqual(rows[3]["uncached"], {"prior_input": 0, "growth": 30})
        self.assertIsNone(rows[-1]["uncached"])
        self.assertEqual(end["profile"]["uncached"], {
            "opening": 380, "prior_input": 25, "growth": 90,
            "changed": 290, "unclassified": 100
        })

    def test_profile_reads_cache_usage_from_historical_streams_and_leaves_timing_unknown(self):
        self.record(
            1,
            stream(
                {"choices": [{"delta": {"content": "ok"}}]},
                {
                    "choices": [],
                    "usage": {
                        "prompt_tokens": 80,
                        "completion_tokens": 4,
                        "prompt_tokens_details": {"cached_tokens": 64},
                    },
                },
            ),
        )
        self.body["messages"].append({"role": "user", "content": "private"})
        self.record(2, response(text="done"))
        self.add_times([1, 3])
        a, b, end = self.invoke("--profile")
        self.assertEqual(a["metrics"]["cached_tokens"], 64)
        self.assertIsNone(a["metrics"]["first_output_us"])
        self.assertEqual(b["prefix"]["changes"], [])
        self.assertEqual(end["profile"]["cached_fraction"], 0.8)
        self.assertIsNone(end["profile"]["first_output_us"]["p50"])
        self.assertEqual(end["profile"]["output_samples"], 1)

    def test_profile_uses_team_event_order_for_shell_freshness_even_when_filtering(self):
        self.record(1, response(text="ok"))
        self.add_times([1])

        def operation(seq, agent, tool, status, effect="unknown", turn=2):
            data = json.dumps(dict(agent=agent, tool=tool, status=status, effect=effect))
            self.db.execute(
                "INSERT INTO events VALUES(?,?,?,?,?)", (SESSION, turn, "operation", data, seq)
            )

        operation(1, "lead", "bash", "completed")
        operation(2, "dev", "bash", "completed")
        operation(3, "lead", "bash", "started")
        operation(4, "lead", "bash", "failed")
        operation(5, "dev", "edit", "completed", "file_changed")
        operation(6, "lead", "bash", "completed", "backgrounded")
        operation(7, "lead", "bash", "completed")
        operation(8, "dev", "write", "completed", "unchanged")
        operation(9, "dev", "edit", "completed", "file_changed", turn=3)
        self.db.commit()
        lead = self.invoke("--agent", "lead", "--profile")[-1]["profile"]
        self.assertEqual(lead["file_changes"], 0)
        self.assertEqual(lead["foreground_successes"], 2)
        self.assertEqual(lead["successes_before_later_edits"], 1)
        all_agents = self.invoke("--profile")[-1]["profile"]
        self.assertEqual(all_agents["foreground_successes"], 3)
        self.assertEqual(all_agents["successes_before_later_edits"], 2)
        self.assertEqual(all_agents["file_changes"], 2)
        self.assertEqual(all_agents["editing_workers"], 1)
        self.assertEqual(all_agents["first_change_us_by_agent"], {"dev": None})

    def test_profile_counts_workers_who_changed_files_and_when(self):
        for seq, name in enumerate(["lead", "logic", "tests", "reader"], 1):
            self.record(seq, response(call("write", {"path": "private"})), agent=name)
        self.add_times([1, 2, 2, 2])
        for seq, (name, status, effect) in enumerate([
            ("reader", "failed", "unknown"),
            ("reader", "completed", "unchanged"),
            ("logic", "completed", "file_changed"),
            ("tests", "completed", "file_changed"),
            ("logic", "completed", "file_changed"),
            ("lead", "completed", "file_changed"),
        ], 1):
            op = dict(agent=name, tool="write", status=status, effect=effect,
                      at_ns=2_000_000_000 + seq * 1_000)
            self.db.execute(
                "INSERT INTO events VALUES(?,?,?,?,?)", (SESSION, 2, "operation", json.dumps(op), seq)
            )
        self.db.commit()
        stats = self.invoke("--profile")[-1]["profile"]
        self.assertEqual(stats["editing_workers"], 2)
        self.assertEqual(stats["file_changes_by_agent"], {"logic": 2, "tests": 1, "lead": 1})
        self.assertEqual(stats["first_change_us_by_agent"], {
            "logic": 1_000_003, "tests": 1_000_004, "lead": 1_000_006,
        })
        tests = self.invoke("--profile", "--agent", "tests")[-1]["profile"]
        self.assertEqual(tests["editing_workers"], 1)
        self.assertEqual(tests["first_change_us_by_agent"], {"tests": 4})
        self.assertEqual(self.invoke("--profile", "--agent", "lead")[-1]["profile"]["editing_workers"], 0)

    def closed_wal(self):
        self.assertEqual(self.db.execute("PRAGMA journal_mode=WAL").fetchone()[0], "wal")
        self.record(1, stop_stream())
        self.assertEqual(self.db.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()[0], 0)
        self.db.close()
        # Rupi's SQLite removes these on clean shutdown. Some system builds
        # keep them and refuse to recreate them on a read-only connection.
        for suffix in ("-wal", "-shm"):
            (self.root / ("sessions.sqlite3" + suffix)).unlink(missing_ok=True)
        return self.root / "sessions.sqlite3"

    def test_closed_wal_recording_without_sidecars_is_still_readable(self):
        path = self.closed_wal()
        original = path.read_bytes()
        self.assertEqual(self.invoke("--request", "1")[0]["finish"], "blocked")
        self.assertEqual(path.read_bytes(), original)

    def test_snapshot_rejects_a_writer_starting_during_the_copy(self):
        path = self.closed_wal()
        recording = runpy.run_path(str(SCRIPT))["recording"]
        copy = shutil.copyfile
        copies = []

        def reopened(src, dst):
            copies.append(dst)
            copy(src, dst)
            (self.root / "sessions.sqlite3-wal").touch()

        error = sqlite3.OperationalError("unable to open database file")
        with (
            patch.object(sqlite3, "connect", side_effect=error),
            patch.object(shutil, "copyfile", side_effect=reopened),
        ):
            with self.assertRaisesRegex(ValueError, "changed"):
                with recording(path):
                    self.fail("opened a racing snapshot")
        self.assertEqual(len(copies), 1)
        self.assertFalse(copies[0].exists())

    def test_live_recording_includes_uncheckpointed_requests(self):
        self.db.execute("PRAGMA journal_mode=WAL")
        self.db.execute("PRAGMA wal_autocheckpoint=0")
        self.record(1, response(text="earlier"))
        self.db.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        self.record(2, stop_stream())
        self.assertGreater((self.root / "sessions.sqlite3-wal").stat().st_size, 0)
        self.assertEqual(self.invoke("--request", "2")[0]["finish"], "blocked")

    def test_one_comparison_observes_one_version_of_a_live_run(self):
        self.db.execute("PRAGMA journal_mode=WAL")
        self.record(1, stop_stream())
        recording = runpy.run_path(str(SCRIPT))["recording"]
        with recording(self.root / "sessions.sqlite3") as reader:
            count = "SELECT count(*) FROM requests"
            self.assertEqual(reader.execute(count).fetchone()[0], 1)
            self.record(2, response(text="later"))
            self.assertEqual(reader.execute(count).fetchone()[0], 1)
        self.assertEqual(len(self.invoke()), 2)

    def local_server(self, *answers, busy=False, pause=False):
        self.sent = []
        responses = iter(answers)
        sent = self.sent

        class Mock(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def send_data(self, data):
                self.send_response(200)
                stream = data.startswith(b"data:")
                self.send_header(
                    "Content-Type", "text/event-stream" if stream else "application/json"
                )
                self.end_headers()
                if pause and stream:
                    self.wfile.write(b'data: {"choices":[{"delta":{"role":"assistant"}}]}\n\n')
                    self.wfile.flush()
                    time.sleep(0.05)
                self.wfile.write(data)

            def do_GET(self):
                self.send_data(
                    {
                        "/health": b'{"status":"ok"}',
                        "/v1/models": b'{"data":[{"id":"example"}]}',
                        "/metrics": f"superalloy_active_requests {int(busy)}\n".encode(),
                    }[self.path]
                )

            def do_POST(self):
                sent.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
                self.send_data(next(responses, response(text="unexpected request")))

        server = HTTPServer(("127.0.0.1", 0), Mock)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True).start()
        return ["--live", "--port", str(server.server_port)]

    def test_live_reports_first_output_after_metadata_and_actual_token_usage(self):
        self.record(1, stop_stream())
        live = self.local_server(
            stream(
                {"choices": [{"delta": {"reasoning_content": "private"}}]},
                {"choices": [{"delta": {"tool_calls": [call("update_plan", {"plan": []})]}}]},
                {
                    "choices": [],
                    "usage": {
                        "prompt_tokens": 100,
                        "completion_tokens": 12,
                        "prompt_tokens_details": {"cached_tokens": 80},
                    },
                },
            ),
            pause=True,
        )
        _, sample = self.invoke("--request", "1", *live)
        metrics = sample["metrics"]
        self.assertGreaterEqual(metrics["first_output_us"], 40000)
        self.assertGreaterEqual(metrics["elapsed_us"], metrics["first_output_us"])
        self.assertEqual(metrics["input_tokens"], 100)
        self.assertEqual(metrics["output_tokens"], 12)
        self.assertEqual(metrics["cached_tokens"], 80)
        self.assertGreater(metrics["output_tokens_per_second"], 0)

    def suite(self, *cases):
        (self.root / "cases.json").write_text(json.dumps(cases))
        (self.root / "new").write_text("private new system")
        return ["--benchmark", "cases.json", "--system", "new"]

    def test_benchmark_scores_next_actions_across_seeds_without_executing_them(self):
        self.record(1, stop_stream())
        self.record(2, response(text="ok"))
        cases = self.suite(
            {"request": 1, "expect": {"tool": "update_plan", "arguments": {"plan": []}}},
            {"request": 2, "expect": {"text": "ok"}},
        )
        correct = response(call("update_plan", {"plan": []}))
        wrong = response(call("update_plan", {"plan": self.plan}))
        ok = response(text="ok")
        bad = response(call("write", {"path": "marker", "content": "private"}))
        live = self.local_server(wrong, correct, correct, correct, bad, ok, ok, bad)
        self.invoke(*cases, *live[1:])
        self.assertEqual(self.sent, [])
        rows = self.invoke(*cases, "--seeds", "7", "23", *live)
        self.assertEqual(len(self.sent), 8)
        self.assertFalse((self.root / "marker").exists())
        self.assertEqual([b["seed"] for b in self.sent], [7, 7, 23, 23] * 2)
        self.assertEqual(
            [b["messages"][0]["content"] == "private new system" for b in self.sent],
            [False, True, True, False] * 2,
        )
        score = rows[-1]["benchmark"]
        self.assertEqual(score["pairs"], 4)
        self.assertEqual(score["improvements"], 3)
        self.assertEqual(score["regressions"], 0)
        self.assertEqual(score["baseline"]["passed"], 1)
        self.assertEqual(score["candidate"]["passed"], 4)
        self.assertEqual(score["candidate"]["elapsed_us"]["samples"], 4)
        self.assertEqual(score["candidate"]["first_output_us"]["samples"], 0)
        self.assertIsNone(score["candidate"]["cached_fraction"])
        self.assertEqual(score["baseline"]["tools"]["write"], 2)
        self.assertIsNone(score["baseline"]["output_tokens_per_second"])
        self.assertEqual(score["paired_delta"]["input_tokens"]["samples"], 0)
        self.assertEqual(score["paired_delta"]["elapsed_us"]["samples"], 4)

    def test_benchmark_reports_only_matched_usage_and_alternates_single_seed_cases(self):
        self.record(1, stop_stream())
        self.record(2, response(text="ok"))
        cases = self.suite(*[{"request": i, "expect": {"text": "ok"}} for i in (1, 2)])

        def answer(n):
            return stream(
                {"choices": [{"delta": {"content": "ok"}}]},
                {
                    "choices": [],
                    "usage": {
                        "prompt_tokens": n,
                        "completion_tokens": 4,
                        "prompt_tokens_details": {"cached_tokens": 50},
                    },
                },
            )

        live = self.local_server(answer(150), answer(100), answer(110), response(text="ok"))
        score = self.invoke(*cases, *live)[-1]["benchmark"]
        self.assertEqual(score["candidate"]["input_tokens"], 210)
        self.assertEqual(score["baseline"]["input_samples"], 1)
        self.assertEqual(score["paired_delta"]["input_tokens"]["samples"], 1)
        self.assertEqual(score["paired_delta"]["input_tokens"]["total"], -50)
        self.assertGreater(score["candidate"]["output_tokens_per_second"], 0)
        self.assertEqual(score["candidate"]["cached_fraction"], round(100 / 210, 6))

    def test_benchmark_rejects_invalid_or_unavailable_cases_before_any_inference(self):
        self.record(1, stop_stream())
        self.record(2, stop_stream(), omitted=1)
        live = self.local_server()
        case = {"request": 1, "expect": {"text": "ok"}}
        for invalid in [
            {"request": 2, "expect": {"text": "ok"}},
            {"request": 3, "expect": {"tool": "update_plan"}},
            {"request": 1, "expect": {"tool": "made_up"}},
            {"request": 1, "expect": {"tool": "update_plan", "args": {}}},
            {"request": 1, "expect": {}},
            {"request": 1, "expect": {"text": "ok", "tool": "update_plan"}},
        ]:
            self.invoke(*self.suite(case, invalid), *live, ok=False)
        self.assertFalse(self.sent)

    def test_benchmark_failed_candidate_exits_nonzero_and_keeps_report(self):
        self.record(1, stop_stream())
        args = self.suite({"request": 1, "expect": {"tool": "update_plan"}})
        invalid = call("update_plan", {})
        invalid["function"]["arguments"] = "oops"
        live = self.local_server(response(call("update_plan", {"plan": []})), response(invalid))
        result = subprocess.run(
            [sys.executable, "-B", str(SCRIPT), "--session-dir", ".", *args, *live],
            cwd=self.root,
            text=True,
            capture_output=True,
            timeout=10,
        )
        self.assertEqual(result.returncode, 1, result.stderr)
        summary = json.loads(result.stdout.splitlines()[-1])["benchmark"]
        self.assertEqual(summary["regressions"], 1)
        self.assertEqual(summary["candidate"]["passed"], 0)

    def test_pair_stop_against_actual_follow_up_then_acknowledge_only_a_plan(self):
        self.record(1, stop_stream())
        self.record(2, response(text="other request"), agent="dev")
        self.body["max_tokens"] = 2048
        self.body["messages"] += [
            {
                "role": "assistant",
                "reasoning_content": "private",
                "content": "blocked",
                "tool_calls": [call("finish_persistent", {"status": "blocked"}, "f")],
            },
            {"role": "tool", "tool_call_id": "f", "content": "[Persistent follow-up] old"},
        ]
        self.record(3, response(text="continued"))
        original = self.invoke()
        (self.root / "new").write_text("new prompt")
        item = {"step": "test timeout", "status": "in_progress"}
        full = response(call("update_plan", {"plan": self.plan + [item]}))
        partial = response(call("update_plan", {"plan": self.plan[1:] + [item]}))
        work = response(
            call("subagent", {"tasks": [{"name": "test", "task": "private assignment"}]})
        )
        review = response(call("read", {"path": "private file"}))
        live = self.local_server(partial, review, full, work, full, work, partial, review)
        rows = self.invoke(
            "--request", "1", "--follow-up", "new", "--next", "--seeds", "7", "23", *live
        )
        self.assertEqual(len(self.sent), 8)
        for j, row in enumerate(rows[1:]):
            old = j in (0, 3)
            seed = 7 if j < 2 else 23
            self.assertEqual(row["variant"], "baseline" if old else "candidate")
            self.assertEqual(row["seed"], seed)
            self.assertEqual(row["plan"]["retained"], 1 if old else 2)
            self.assertEqual(row["plan"]["previous"], 2)
            self.assertEqual(row["next"]["calls"], ["read"] if old else ["subagent"])
            sent = self.sent[2 * j]
            expected = json.loads(json.dumps(self.body))
            expected["seed"] = seed
            if not old:
                expected["messages"][-1]["content"] = "new prompt"
            self.assertEqual(sent, expected)
            follow = self.sent[2 * j + 1]["messages"]
            self.assertEqual(follow[:-2], sent["messages"])
            self.assertEqual(
                follow[-1], {"role": "tool", "content": "Plan updated", "tool_call_id": "a"}
            )
        self.assertEqual(len(rows), 5)
        self.assertEqual(self.invoke(), original)

    def test_terminal_stop_can_try_a_new_result_without_executing_calls(self):
        self.record(1, stop_stream())
        (self.root / "new").write_text("look for tests")
        live = self.local_server(response(call("write", {"path": "marker", "content": "private"})))
        rows = self.invoke("--request", "1", "--follow-up", "new", "--next", *live)
        self.assertFalse((self.root / "marker").exists())
        self.assertEqual(len(self.sent), 1)
        self.assertEqual(rows[1]["calls"], ["write"])
        msgs = self.sent[0]["messages"]
        self.assertEqual(msgs[:-2], self.body["messages"])
        self.assertEqual(msgs[-2]["reasoning_content"], "private")
        self.assertEqual(msgs[-2]["tool_calls"][0]["function"]["name"], "finish_persistent")
        self.assertEqual(
            msgs[-1], {"role": "tool", "tool_call_id": "f", "content": "look for tests"}
        )

    def test_details_show_the_task_and_owner_without_exposing_other_content(self):
        work = {"name": "worker", "task": "Implement a startup regression"}
        self.record(1, response(call("subagent", {"tasks": [work]}), text="private text"))
        [plain] = self.invoke()
        [details] = self.invoke("--details")
        self.assertNotIn("assignments", plain)
        self.assertEqual(plain["worker_count"], 1)
        self.assertEqual(details["assignments"], [work])

    def test_assignment_details_preserve_shared_constraints_per_batch(self):
        writer = {"name": "parser", "task": "Support mixed case"}
        reader = {"name": "compat", "task": "Check case behavior"}
        shared = "Report evidence only. " + "x" * 410
        self.record(
            1,
            response(
                call("subagent", {"tasks": [writer]}),
                call("subagent", {"tasks": [reader], "shared": shared}, "b"),
                text="private text",
            ),
        )
        [plain] = self.invoke()
        self.assertEqual(plain["worker_count"], 2)
        self.assertNotIn("shared", plain)
        [details] = self.invoke("--details")
        self.assertEqual(details["assignments"], [writer, reader])
        self.assertEqual(details["shared"], [{"workers": ["compat"], "text": shared[:400]}])
        self.assertNotIn("private text", json.dumps(details))

    def test_single_assignment_matches_the_runtime_shorthand(self):
        fix = {"name": "parser", "task": "Fix the regression"}
        self.record(1, response(call("subagent", dict(fix, shared="Save changes"))))
        self.record(2, response(call("subagent", dict(fix, unexpected=1))))
        single, invalid = self.invoke("--details")
        self.assertEqual(single["worker_count"], 1)
        self.assertEqual(single["assignments"], [fix])
        self.assertEqual(single["shared"], [{"workers": ["parser"], "text": "Save changes"}])
        self.assertNotIn("worker_count", invalid)

    def test_edited_prompts_keep_recorded_context_schema_and_tool_pairing(self):
        self.body["messages"][2]["reasoning_content"] = "private assistant trace"
        self.body["messages"].append({"role": "user", "content": "Launch now."})
        self.record(1, response(text="ok"))
        flags = ["--request", "1"]
        self.invoke(*flags, "--export-prompts", "trial.json")
        path = self.root / "trial.json"
        self.assertEqual(path.stat().st_mode & 0o077, 0)
        self.assertNotIn("assistant trace", path.read_text())
        prompts = json.loads(path.read_text())
        self.assertEqual((prompts["session"], prompts["request"]), (SESSION, 1))
        entries = prompts["messages"]
        self.assertEqual([m["index"] for m in entries], [0, 1, 3, 4])
        self.assertEqual(entries[2]["role"], "tool")
        self.assertEqual(entries[2]["content"], "Plan updated")
        for i in (0, 2, 3):
            entries[i]["content"] = f"Edited {i} → next"
        path.write_text(json.dumps(prompts))
        opts = [*flags, "--prompts", "trial.json"]
        rows = self.invoke(*opts)
        self.assertEqual([r["variant"] for r in rows[1:]], ["baseline", "candidate"])
        live = self.local_server(response(text="first"), response(text="second"))
        self.invoke(*opts, *live)
        self.assertEqual(self.sent[0], self.body)
        for entry in entries:
            self.body["messages"][entry["index"]]["content"] = entry["content"]
        self.assertEqual(self.sent[1], self.body)
        self.assertIn("exist", self.invoke(*flags, "--export-prompts", "trial.json", ok=False))
        self.assertEqual(json.loads(path.read_text()), prompts)

    def test_invalid_prompt_edits_do_not_contact_the_model(self):
        self.record(1, response(text="ok"))
        self.record(2, response(text="another"))
        path = self.root / "trial.json"
        self.invoke("--request", "1", "--export-prompts", path)
        original = path.read_text()
        live = self.local_server()
        for key, value in [("request", 2), ("session", "elsewhere"), ("messages", [])]:
            path.write_text(json.dumps({**json.loads(original), key: value}))
            self.invoke("--request", "1", "--prompts", path, *live, ok=False)
        for key, value in [("index", 2), ("role", "assistant"), ("content", []), ("extra", 0)]:
            changed = json.loads(original)
            changed["messages"][0][key] = value
            path.write_text(json.dumps(changed))
            self.invoke("--request", "1", "--prompts", path, *live, ok=False)
        self.invoke("--request", "1", "--export-prompts", "no", *live, ok=False)
        self.assertFalse((self.root / "no").exists())
        self.assertEqual(self.sent, [])

    def test_compare_prior_reasoning_in_place_without_printing_or_editing_it(self):
        self.body["messages"][2]["reasoning_content"] = "private trace"
        self.record(1, response(text="ok"))
        path = self.root / "case.json"
        flags = ["--request", "1"]
        self.invoke(*flags, "--export-prompts", path)
        self.assertNotIn("private trace", path.read_text())
        case = json.loads(path.read_text())
        self.assertEqual(case["include_reasoning"], {"2": True})
        live = self.local_server(response(text="first"), response(text="second"))
        for invalid in [{"2": 0}, {"2": True, "0": False}, [], {}]:
            case["include_reasoning"] = invalid
            path.write_text(json.dumps(case))
            self.invoke(*flags, "--prompts", path, *live, ok=False)
        self.assertFalse(self.sent)
        case["include_reasoning"] = {"2": False}
        path.write_text(json.dumps(case))
        self.invoke(*flags, "--prompts", path, *live)
        self.assertEqual(self.sent[0], self.body)
        del self.body["messages"][2]["reasoning_content"]
        self.assertEqual(self.sent[1], self.body)

    def test_use_the_actual_follow_up_even_with_a_later_board_message(self):
        self.record(1, stop_stream())
        self.body["messages"] += [
            {
                "role": "assistant",
                "content": "blocked",
                "tool_calls": [call("finish_persistent", {"status": "blocked"}, "f")],
            },
            {"role": "tool", "tool_call_id": "f", "content": "[Persistent follow-up] old"},
            {"role": "user", "content": "[Swarm] idle workers"},
        ]
        self.record(2, response(text="fine"))
        (self.root / "new").write_text("replacement")
        live = self.local_server(response(text="a"), response(text="b"))
        self.invoke("--request", "1", "--follow-up", "new", *live)
        self.assertEqual(self.sent[0], self.body)
        self.body["messages"][-2]["content"] = "replacement"
        self.assertEqual(self.sent[1], self.body)

    def test_successful_checklist_in_a_batch_counts_even_with_reused_ids(self):
        self.body["messages"][2]["tool_calls"].insert(0, call("ls", {}, "other"))
        self.body["messages"].insert(
            3, {"role": "tool", "tool_call_id": "other", "content": "files"}
        )
        self.body["messages"] += [
            {"role": "assistant", "content": "", "tool_calls": [call("update_plan", {"plan": []})]},
            {"role": "tool", "tool_call_id": "a", "content": "rejected"},
        ]
        self.record(1, response(text="ok"))
        live = self.local_server(response(call("update_plan", {"plan": self.plan})))
        rows = self.invoke("--request", "1", *live)
        self.assertEqual(rows[1]["plan"]["retained"], 2)

    def test_current_turn_aligns_an_edited_user_request_to_the_recorded_boundary(self):
        self.db.execute(
            "INSERT INTO events VALUES(?,2,'prompt',?)",
            (SESSION, json.dumps({"prompt": "please improve"})),
        )
        self.body["messages"][1:1] = [
            {"role": "user", "content": "please improve"},
            {"role": "assistant", "content": "x" * 600000},
        ]
        self.record(1, response(text="done"))
        path = self.root / "edits.json"
        self.invoke("--request", "1", "--export-prompts", path)
        edits = json.loads(path.read_text())
        task = next(m for m in edits["messages"] if m["index"] == 3)
        task["content"] = "Implement the changes and add tests"
        path.write_text(json.dumps(edits))
        live = self.local_server(response(text="a"), response(text="b"))
        rows = self.invoke("--request", "1", "--prompts", path, "--current-turn", *live)
        self.assertEqual([r["dropped_messages"] for r in rows[1:]], [2, 2])
        self.assertEqual([b["messages"][1]["content"] for b in self.sent],
                         ["please improve", task["content"]])
        for body in self.sent:
            self.assertEqual(body["messages"][2:], self.body["messages"][4:])

    def test_current_turn_keeps_the_whole_task_and_all_its_exchanges_on_both_arms(self):
        self.db.execute(
            "INSERT INTO events VALUES(?,2,'prompt',?)",
            (SESSION, json.dumps({"prompt": "please improve"})),
        )
        self.body["messages"][1]["content"] = (
            "README.md\nsource info\n\n[Current task]\nplease improve"
        )
        kept = self.body["messages"].copy()
        self.body["messages"][1:1] = [
            {"role": "user", "content": "please improve"},
            {"role": "assistant", "content": "x" * 600000},
        ]
        self.record(1, stop_stream())
        (self.root / "new").write_text("new")
        (self.root / "old").write_text("old")
        live = self.local_server(response(text="a"), response(text="b"))
        options = [
            "--request",
            "1",
            "--baseline",
            "old",
            "--follow-up",
            "new",
            "--seeds",
            "73",
            *live,
        ]
        self.assertIn("--current-turn", self.invoke(*options, ok=False))
        self.assertEqual(self.sent, [])
        rows = self.invoke(*options, "--current-turn")
        self.assertEqual(len(self.sent), 2)
        for row, body, prompt in zip(rows[1:], self.sent, ["old", "new"]):
            self.assertEqual(row["dropped_messages"], 2)
            self.assertEqual(body["messages"][:-2], kept)
            self.assertEqual(body["messages"][-1]["content"], prompt)
            self.assertEqual(
                row["request_bytes"], len(json.dumps(body, separators=(",", ":")).encode())
            )
            self.assertEqual(body["tools"], self.body["tools"])

    def test_current_turn_does_not_guess_from_injected_user_messages(self):
        self.db.execute(
            "INSERT INTO events VALUES(?,2,'prompt',?)",
            (SESSION, json.dumps({"prompt": "not present"})),
        )
        self.body["messages"].append({"role": "user", "content": "[Swarm] next step"})
        self.record(1, stop_stream())
        live = self.local_server()
        self.assertIn(
            "turn prompt", self.invoke("--current-turn", "--request", "1", *live, ok=False)
        )
        self.assertEqual(self.sent, [])

    def test_incomplete_stream_does_not_advance_a_plan(self):
        self.record(1, stop_stream())
        partial = stream(
            {"choices": [{"delta": {"tool_calls": [call("update_plan", {"plan": self.plan})]}}]}
        )
        live = self.local_server(partial.split(b"data: [DONE]")[0])
        self.assertIn("incomplete", self.invoke("--request", "1", "--next", *live, ok=False))
        self.assertEqual(len(self.sent), 1)

    def test_refuse_a_busy_server_and_stay_offline_by_default(self):
        self.record(1, stop_stream())
        (self.root / "new").write_text("replacement")
        live = self.local_server(busy=True)
        options = ["--request", "1", "--follow-up", "new"]
        preview = self.invoke(*options, *live[1:])
        self.assertEqual(preview[1]["variant"], "candidate")
        self.assertIsNone(preview[1]["follow_up_seq"])
        self.assertIn("busy", self.invoke(*options, *live, ok=False))
        self.assertFalse(self.sent)

    def test_system_changes_only_the_prompt_and_does_not_ack_invalid_plans(self):
        self.record(1, response(text="done"))
        (self.root / "new").write_text("different")
        bad = response(call("update_plan", {"plan": [{"step": "", "status": "in_progress"}]}))
        live = self.local_server(bad, stop_stream())
        rows = self.invoke("--request", "1", "--system", "new", "--next", *live)
        self.assertEqual(len(self.sent), 2)
        self.assertEqual(self.sent[0], self.body)
        self.body["messages"][0]["content"] = "different"
        self.assertEqual(self.sent[1], self.body)
        self.assertEqual(rows[-1]["finish"], "blocked")
        self.assertNotIn("next", rows[1])

    def test_reject_unsafe_or_ambiguous_comparisons_before_inference(self):
        (self.root / "new").write_text("new")
        self.record(1, stop_stream(), omitted=1)
        self.record(2, stop_stream(), truncated=1)
        self.record(3, response(call("finish_persistent", {"status": "user_limit"})))
        self.record(4, stop_stream(), agent="dev")
        self.record(5, stop_stream(), state="incomplete")
        self.body["messages"][0]["content"] = "x" * 800000
        self.record(6, stop_stream())
        live = self.local_server()
        self.assertIn("--request", self.invoke(*live, ok=False))
        for n in range(1, 7):
            self.invoke("--request", str(n), "--follow-up", "new", *live, ok=False)
        self.assertEqual(self.sent, [])

    def test_empty_old_or_foreign_sessions_are_not_replayed(self):
        self.assertIn("workspace", self.invoke("--session", "elsewhere", ok=False))
        self.assertIn("recorded", self.invoke(ok=False))
        self.db.execute("PRAGMA user_version=1")
        self.assertIn("capture", self.invoke(ok=False))


if __name__ == "__main__":
    unittest.main()
