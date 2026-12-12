"""Measure the SDK's stdio boundary with compiled first-party executables."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
import os
from pathlib import Path
from queue import Empty, Queue
import statistics
import subprocess
import sys
from threading import Thread
from time import perf_counter_ns


class Plugin:
    def __init__(self, path):
        start = perf_counter_ns()
        self.process = subprocess.Popen(
            [str(path)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL
        )
        self.spawn = perf_counter_ns() - start
        self.frames = Queue(16)
        Thread(target=self.read, daemon=True).start()
        self.next_id = 0

    def read(self):
        for line in self.process.stdout:
            self.frames.put(line, timeout=10)
        self.frames.put(None, timeout=10)

    def send(self, **fields):
        frame = json.dumps({"jsonrpc": "2.0", **fields}, separators=(",", ":"))
        self.process.stdin.write(frame.encode() + b"\n")
        self.process.stdin.flush()

    def receive(self, description):
        try:
            line = self.frames.get(timeout=10)
        except Empty as error:
            raise RuntimeError(f"No frame for {description}") from error
        if line is None:
            raise RuntimeError(f"Plugin exited during {description}")
        return json.loads(line)

    def request(self, method, params):
        self.next_id += 1
        self.send(id=self.next_id, method=method, params=params)
        reply = self.receive(method)
        if reply.get("id") != self.next_id or "error" in reply:
            raise RuntimeError(f"Unexpected reply to {method}: {reply}")
        return reply["result"]

    def initialize(self):
        start = perf_counter_ns()
        init = self.request("initialize", {
            "protocolVersion": 1, "piVersion": "0.12.45", "cwd": os.getcwd(),
            "agentDir": os.getcwd(), "extensionPath": "native:benchmark", "platform": sys.platform,
            "mode": "print", "hasUI": False, "features": [], "flags": {},
        })
        elapsed = perf_counter_ns() - start
        if init["protocolVersion"] != 1:
            raise RuntimeError(f"Unsupported benchmark protocol: {init}")
        self.send(method="initialized", params={})
        return elapsed

    def hello(self, extra=None):
        params = {"name": "Ada"}
        if extra is not None:
            params["padding"] = extra
        result = self.request("tool.execute", {
            "toolCallId": "benchmark", "name": "thispi_hello", "params": params, "ctx": {"cwd": os.getcwd()},
        })
        if result["content"][0]["text"] != "Hello, Ada!":
            raise RuntimeError(f"Incorrect greeting: {result}")

    def start_session(self):
        self.request("event", {
            "name": "session_start", "event": {"type": "session_start"},
            "ctx": {"cwd": os.getcwd(), "mode": "tui", "hasUI": True},
        })

    def __enter__(self):
        return self

    def __exit__(self, kind, *_):
        try:
            if kind is None:
                self.request("shutdown", {})
                self.send(method="exit", params={})
                self.process.stdin.close()
                if self.process.wait(timeout=5) != 0:
                    raise RuntimeError("Plugin shutdown failed")
        finally:
            if self.process.poll() is None:
                self.process.kill()
                self.process.wait(timeout=5)
            self.process.stdout.close()
            self.process.stdin.close()


def memory_kib(pids):
    if os.name == "nt":
        command = "(Get-Process -Id " + ",".join(map(str, pids)) + " | Measure-Object WorkingSet64 -Sum).Sum"
        return int(subprocess.check_output(["powershell", "-NoProfile", "-Command", command], text=True).strip()) // 1024
    result = subprocess.check_output(["ps", "-o", "rss=", "-p", ",".join(map(str, pids))], text=True)
    return sum(int(row) for row in result.split())


def timings(samples):
    ordered = sorted(samples)
    return {"median_ms": round(statistics.median(samples) / 1e6, 3), "max_ms": round(ordered[-1] / 1e6, 3)}


def measure(hello, repeats, concurrency):
    spawn, handshake, calls, large = [], [], [], []
    for _ in range(8):
        with Plugin(hello) as plugin:
            spawn.append(plugin.spawn)
            handshake.append(plugin.initialize())
    with Plugin(hello) as plugin:
        plugin.initialize()
        for _ in range(repeats):
            start = perf_counter_ns()
            plugin.hello()
            calls.append(perf_counter_ns() - start)
        padding = "x" * (256 * 1024)
        for _ in range(8):
            start = perf_counter_ns()
            plugin.hello(padding)
            large.append(perf_counter_ns() - start)
        single_rss = memory_kib([plugin.process.pid])
    with ExitStack() as stack, ThreadPoolExecutor(concurrency) as pool:
        plugins = [stack.enter_context(Plugin(hello)) for _ in range(concurrency)]
        for plugin in plugins:
            plugin.initialize()
        parallel_rss = memory_kib([plugin.process.pid for plugin in plugins])

        def work(plugin):
            for _ in range(repeats):
                plugin.hello()

        start = perf_counter_ns()
        list(pool.map(work, plugins))
        concurrent_rate = concurrency * repeats * 1e9 / (perf_counter_ns() - start)
    return {
        "spawn": timings(spawn), "handshake": timings(handshake), "tool": timings(calls),
        "large_256kib_input": timings(large), "samples_per_plugin": repeats,
        "sequential_calls_per_second": round(repeats * 1e9 / sum(calls)),
        "concurrent_plugins": concurrency, "concurrent_calls_per_second": round(concurrent_rate),
        "single_working_set_kib": single_rss, "concurrent_working_set_kib": parallel_rss,
    }


def measure_background(path):
    with Plugin(path) as plugin:
        plugin.initialize()
        ready_rss = memory_kib([plugin.process.pid])
        start = perf_counter_ns()
        plugin.start_session()
        queued = perf_counter_ns() - start
        waiting_rss = memory_kib([plugin.process.pid])
        notification = plugin.receive("background notification")
        elapsed = perf_counter_ns() - start
        if notification.get("method") != "ui.notify" or "id" not in notification:
            raise RuntimeError(f"Unexpected background frame: {notification}")
        plugin.send(id=notification["id"], result=None)
    return {
        "schedule_ms": round(queued / 1e6, 3), "notification_ms": round(elapsed / 1e6, 3),
        "configured_delay_ms": 3000, "ready_working_set_kib": ready_rss, "waiting_working_set_kib": waiting_rss,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("hello", type=Path, help="Path to the compiled hello example")
    parser.add_argument("--calls", type=int, default=200, choices=range(1, 2001), metavar="1..2000")
    parser.add_argument("--concurrency", type=int, default=4, choices=range(1, 9))
    parser.add_argument("--background", type=Path, help="Path to the compiled background-task example")
    args = parser.parse_args()
    result = measure(args.hello.resolve(strict=True), args.calls, args.concurrency)
    if args.background:
        result["background_task"] = measure_background(args.background.resolve(strict=True))
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
