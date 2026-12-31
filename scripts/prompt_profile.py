"""Offline request diagnostics. Compare interned fragments before loading their contents."""

import json
from collections import Counter
from math import ceil


def difference(a, b, path):
    """Report a location, never message text, reasoning or argument values."""
    if isinstance(a, list) and isinstance(b, list):
        for index, (old, new) in enumerate(zip(a, b)):
            if old != new:
                return difference(old, new, f"{path}[{index}]")
        return f"{path}[{min(len(a), len(b))}]"
    if isinstance(a, dict) and isinstance(b, dict):
        for key in sorted(a.keys() | b.keys(), key=lambda k: (k != "name", k)):
            if key not in a or key not in b:
                return f"{path}.{key}"
            if a[key] != b[key]:
                return difference(a[key], b[key], f"{path}.{key}")
    return path


def prefix(fragment, previous, row):
    body = json.loads(row["body"])
    prior = previous.get(row["agent"])
    previous[row["agent"]] = row["seq"], body, row["images_omitted"]
    if not prior or prior[2] or row["images_omitted"]:
        return None
    seq, old, _ = prior
    changes = []
    for key in (
        "model",
        "system",
        "tools",
        "tool_choice",
        "reasoning_effort",
        "chat_template_kwargs",
    ):
        if old.get(key) == body.get(key):
            continue
        if key in ("system", "tools") and key in body and key in old:
            changes.append(difference(fragment(old[key]), fragment(body[key]), key))
        else:
            changes.append(key)
    shared = 0
    for left, right in zip(old["messages"], body["messages"]):
        if left != right:
            changes.append(difference(fragment(left), fragment(right), f"messages[{shared}]"))
            break
        shared += 1
    else:
        if shared < len(old["messages"]):
            changes.append(f"messages[{shared}]")
    return dict(
        previous_seq=seq,
        previous_messages=len(old["messages"]),
        shared_messages=shared,
        changes=changes,
    )


def rate(tokens, us):
    if tokens is not None and us:
        return round(tokens * 1_000_000 / us, 3)


def distribution(values):
    samples = sorted(n for n in values if n is not None)

    def quantile(f):
        if samples:
            return samples[ceil(len(samples) * f) - 1]

    return dict(
        samples=len(samples),
        total=sum(samples) if samples else None,
        p50=quantile(0.5),
        p95=quantile(0.95),
    )


def summarize(samples):
    """Use only matched cache and input counts in the hit-rate denominator."""
    matched = [
        s
        for s in samples
        if s.get("cached_tokens") is not None and s.get("input_tokens") is not None
    ]
    cached = sum(s["cached_tokens"] for s in matched)
    measured = sum(s["input_tokens"] for s in matched)
    result = dict(
        requests=len(samples),
        cache_samples=len(matched),
        cached_tokens=cached if matched else None,
        cached_fraction=round(cached / measured, 6) if measured else None,
    )
    for name in ("input", "output"):
        counts = [s[name + "_tokens"] for s in samples if s.get(name + "_tokens") is not None]
        result[name + "_tokens"] = sum(counts) if counts else None
        result[name + "_samples"] = len(counts)
    for name in ("elapsed_us", "first_output_us", "queue_us"):
        result[name] = distribution(s.get(name) for s in samples)
    return result


def overlap(intervals):
    """Union of HTTP intervals. A slot ending at t frees it for a start at t."""
    edges = []
    for start, end in intervals:
        if start < end:
            edges.extend(((start, 1), (end, -1)))
    durations = Counter()
    count = last = 0
    for timestamp, delta in sorted(edges):
        if count and timestamp > last:
            durations[count] += timestamp - last
        last = timestamp
        count += delta
    return durations


def operations(db, session, agent, start):
    # Scan backwards so every shell outcome can see later team edits, even
    # when the report selects a single worker. A shell's purpose is unknown.
    rows = db.execute(
        """SELECT turn,data FROM events WHERE session_id=? AND kind='operation'
           ORDER BY seq DESC""",
        (session,),
    )
    failures = successes = before_edits = 0
    changes, first_by_agent = Counter(), {}
    first = None
    edited = set()
    for turn, data in rows:
        op = json.loads(data)
        selected = agent is None or op["agent"] == agent
        if op["status"] == "completed" and op.get("effect") == "file_changed":
            edited.add(turn)
            if selected:
                changes[op["agent"]] += 1
                at = op.get("at_ns")
                first = (at - start) // 1000 if at and at >= start else None
                first_by_agent[op["agent"]] = first
        if not selected:
            continue
        if op["status"] == "failed":
            failures += 1
        elif (
            op["status"] == "completed"
            and op.get("tool") == "bash"
            and op.get("effect") != "backgrounded"
        ):
            successes += 1
            before_edits += turn in edited
    return dict(
        file_changes=sum(changes.values()),
        file_changes_by_agent=changes,
        editing_workers=len(changes.keys() - {"lead"}),
        failed_operations=failures,
        foreground_successes=successes,
        successes_before_later_edits=before_edits,
        first_change_us=first,
        first_change_us_by_agent=first_by_agent,
    )


def uncached(row, sample, comparison, prior):
    """Attribute misses by request shape. Matching JSON does not prove a token match."""
    size, hits = sample["input_tokens"], sample["cached_tokens"]
    if size is None or hits is None or not 0 <= hits <= size:
        return None
    missed = size - hits
    if prior is None or (row["agent"] != "lead" and prior[0] != row["turn"]):
        return {"opening": missed}
    if comparison is None:
        return {"unclassified": missed}
    if comparison["changes"]:
        return {"changed": missed}
    _, old_size, state = prior
    if state != "completed" or old_size is None or not 0 <= old_size <= size:
        return {"unclassified": missed}
    repeated = max(0, old_size - hits)
    return {"prior_input": repeated, "growth": missed - repeated}


def profile(db, rows, agent, fragment):
    previous, inspected = {}, {}
    openings = {}
    states, agents = Counter(), Counter()
    samples, intervals = [], []
    duplicates = 0
    prior_usage, misses = {}, Counter()
    for row, reply, summary in rows:
        session = summary["session"]
        states[row["state"]] += 1
        agents[row["agent"]] += 1
        sample = summary["metrics"]
        if row["agent"] not in ("lead", "review"):
            openings.setdefault((row["turn"], row["agent"]), sample)
        samples.append(sample)
        start = row["started_ns"]
        intervals.append((start, start + (row["elapsed_us"] or 0) * 1000))
        for call in reply.get("tool_calls", []):
            fn = call["function"]
            if fn["name"] not in ("read", "ls", "grep", "find"):
                continue
            try:
                args = json.loads(fn["arguments"])
            except (ValueError, TypeError):
                continue
            key = (row["turn"], fn["name"], json.dumps(args, sort_keys=True))
            if inspected.setdefault(key, row["agent"]) != row["agent"]:
                duplicates += 1
        comparison = prefix(fragment, previous, row)
        parts = uncached(row, sample, comparison, prior_usage.get(row["agent"]))
        prior_usage[row["agent"]] = row["turn"], sample["input_tokens"], row["state"]
        if parts is not None:
            misses.update(parts)
        yield dict(summary, prefix=comparison, uncached=parts)
    durations = overlap(intervals)
    active = sum(durations.values())
    occupied = sum(n * ns for n, ns in durations.items())
    start = min(a for a, _ in intervals)
    wall = (max(b for _, b in intervals) - start) // 1000
    stats = summarize(samples)
    stats.update(
        states=states,
        worker_startup=dict(
            attempts=len(openings),
            first_output_us=distribution(s["first_output_us"] for s in openings.values()),
            including_queue_us=distribution(
                s["first_output_us"] + s["queue_us"] for s in openings.values()
                if s["first_output_us"] is not None and s["queue_us"] is not None
            ),
        ),
        uncached=misses or None,
        requests_by_agent=agents,
        wall_us=wall,
        active_us=active // 1000,
        concurrency_us={n: ns // 1000 for n, ns in sorted(durations.items())},
        peak_requests=max(durations, default=0),
        mean_active_requests=round(occupied / active, 6) if active else None,
        repeated_cross_agent_inspections=duplicates,
        output_tokens_per_second=rate(stats["output_tokens"], wall),
        active_output_tokens_per_second=rate(stats["output_tokens"], active // 1000),
    )
    stats.update(operations(db, session, agent, start))
    yield dict(session=session, profile=stats)
