"""Scoring and reporting for paired, non-executing decision replays."""

import json
from collections import Counter

from prompt_profile import distribution, rate, summarize


def cases(path):
    specs = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(specs, list) or not specs:
        raise ValueError("Expected a nonempty JSON array of benchmark cases")
    seen = set()
    for spec in specs:
        if not isinstance(spec, dict) or spec.keys() != {"request", "expect"}:
            raise ValueError("Each case needs request and expect")
        seq = spec["request"]
        if type(seq) is not int or not 0 < seq < 2**63 or seq in seen:
            raise ValueError("Use a unique positive request number for every case")
        seen.add(seq)
        expect = spec["expect"]
        if isinstance(expect, dict):
            if expect.keys() == {"text"} and isinstance(expect["text"], str) and expect["text"]:
                continue
            if (
                expect.keys() <= {"tool", "arguments"}
                and isinstance(expect.get("tool"), str)
                and expect["tool"]
                and isinstance(expect.get("arguments", {}), dict)
            ):
                continue
        raise ValueError(f"Request {seq} needs expected text or a tool with optional arguments")
    return specs


def matches(expect, reply):
    calls = reply.get("tool_calls", [])
    if "text" in expect:
        return not calls and reply.get("content") == expect["text"]
    if len(calls) != 1 or not calls[0].get("id"):
        return False
    fn = calls[0]["function"]
    if fn["name"] != expect["tool"]:
        return False
    try:
        arguments = json.loads(fn["arguments"])
    except (TypeError, ValueError):
        return False
    if not isinstance(arguments, dict):
        return False
    # Strict JSON types, independent of object key order.
    return "arguments" not in expect or json.dumps(arguments, sort_keys=True) == json.dumps(
        expect["arguments"], sort_keys=True
    )


def report(pairs):
    result = dict(pairs=len(pairs), improvements=0, regressions=0)
    for pair in pairs:
        before = pair["baseline"]["passed"]
        after = pair["candidate"]["passed"]
        result["improvements"] += after and not before
        result["regressions"] += before and not after
    for name in ("baseline", "candidate"):
        samples = [pair[name] for pair in pairs]
        result[name] = dict(
            summarize([s["metrics"] for s in samples]),
            passed=sum(s["passed"] for s in samples),
            tools=Counter(tool for s in samples for tool in s["calls"]),
        )
        stats = result[name]
        stats["output_tokens_per_second"] = rate(
            stats["output_tokens"], stats["elapsed_us"]["total"]
        )
    # Compare only samples for which both arms actually reported a value.
    paired = [(p["baseline"]["metrics"], p["candidate"]["metrics"]) for p in pairs]
    result["paired_delta"] = {
        field: distribution(
            b[field] - a[field]
            for a, b in paired
            if a.get(field) is not None and b.get(field) is not None
        )
        for field in (
            "elapsed_us",
            "first_output_us",
            "input_tokens",
            "output_tokens",
            "cached_tokens",
        )
    }
    return result
