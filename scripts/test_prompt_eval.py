"""Offline fixtures for the SQLite prompt comparison helper."""

import json
import sqlite3
import subprocess
import sys
import tempfile
import unittest
import zlib
from pathlib import Path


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
            "tools": [{"type": "function", "function": {"name": "finish_persistent"}}],
        }

    def record(self, seq, reply, agent="lead", state="completed", omitted=0, truncated=0):
        def fragment(data):
            return self.db.execute(
                "INSERT INTO fragments(data) VALUES(?)", (json.dumps(data),)
            ).lastrowid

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

    def test_empty_old_or_foreign_sessions_are_not_replayed(self):
        self.assertIn("workspace", self.invoke("--session", "elsewhere", ok=False))
        self.assertIn("recorded", self.invoke(ok=False))
        self.db.execute("PRAGMA user_version=1")
        self.assertIn("capture", self.invoke(ok=False))


if __name__ == "__main__":
    unittest.main()
