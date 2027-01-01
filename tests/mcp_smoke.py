"""Black-box stdio tests for the shipped binary. Python is only a test driver."""
import argparse
import json
import os
import queue
import subprocess
import tempfile
import threading
import time
from pathlib import Path


def run(exe, auth, live):
    with tempfile.TemporaryDirectory() as folder:
        args = [exe, "mcp", "--output", folder]
        if auth:
            args.extend(["--auth", auth])
        with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, encoding="utf-8") as p:
            messages = queue.Queue()

            def reader():
                for line in p.stdout:
                    messages.put(line)
                messages.put(None)

            threading.Thread(target=reader, daemon=True).start()
            seq = 0

            def send(method, params, notify=False):
                nonlocal seq
                seq += 1
                req = {"jsonrpc": "2.0", "method": method, "params": params}
                if not notify:
                    req["id"] = seq
                p.stdin.write(json.dumps(req) + "\n")
                p.stdin.flush()
                if notify:
                    return
                while True:
                    line = messages.get(timeout=45)
                    if line is None:
                        raise RuntimeError("Server stopped: " + p.stderr.read()[:350])
                    msg = json.loads(line)
                    if "id" in msg:
                        assert msg["id"] == seq
                        return msg

            def call(name, **kwargs):
                msg = send("tools/call", {"name": name, "arguments": kwargs})
                assert "result" in msg, msg
                return msg["result"]["structuredContent"]

            try:
                hello = send("initialize", {"protocolVersion": "2025-11-25", "capabilities": {},
                                           "clientInfo": {"name": "smoke", "version": "1"}})
                assert hello["result"]["serverInfo"]["name"] == "biliskiff"
                send("notifications/initialized", {}, True)
                tools = send("tools/list", {})["result"]["tools"]
                names = {tool["name"] for tool in tools}
                assert names == {"search", "list_favorites", "inspect_video", "start_download", "get_download",
                                 "control_download", "list_downloads", "login_status",
                                 "request_login", "logout"}
                assert "sessdata" not in json.dumps(tools).lower()
                status = call("login_status")
                assert status["signed_in"] is False and not status["pending"]
                assert status["available"] == (auth != "disabled")
                if auth == "disabled":
                    assert "error" in call("request_login")
                assert call("list_favorites")["needs_login"]
                assert "error" in call("search", keyword="")
                assert "error" in call("inspect_video", url="http://localhost/")
                assert "error" in call("start_download", url="av23", threads=15)
                assert "error" in call("get_download", job_id=999)
                bad = send("tools/call", {"name": "start_download",
                                          "arguments": {"url": "av23", "output": "../outside"}})
                assert "error" in bad or bad["result"]["isError"]
                assert call("list_downloads")["jobs"] == []
                # This is rejected locally before any request for private data.
                folder_job = call("start_download", url="ml123456")["job_id"]
                for _ in range(50):
                    state = call("get_download", job_id=folder_job)
                    if state["status"] == "needs_login":
                        break
                    time.sleep(0.1)
                assert state["status"] == "needs_login", state
                assert not state["outcome"]["saved"]
                assert call("control_download", job_id=folder_job, action="remove")["removed"]
                if live:
                    videos = call("search", keyword="Blender")
                    assert videos["videos"][0]["url"] and not videos["authors"]
                    authors = call("search", keyword="哔哩哔哩漫画", author=True)
                    assert authors["authors"][0]["name"]
                    sample = "BV1UT4y1Q7GV"
                    meta = call("inspect_video", url=sample, page=2)
                    assert meta["catalog"]["selected"] == 2 and meta["formats"]
                    assert ".bilivideo." not in json.dumps(meta)
                    job = call("start_download", url=sample, pages="2", quality="lowest",
                               mode="audio", threads=3, nfo=True)["job_id"]
                    for _ in range(180):
                        state = call("get_download", job_id=job)
                        if state["status"] not in {"queued", "running", "stopping"}:
                            break
                        time.sleep(1)
                    assert state["status"] == "completed", state
                    output = state["outcome"]
                    for name in output["saved"] + output["extras"]:
                        assert Path(name).name == name and (Path(folder) / name).is_file()
                    assert len(output["saved"]) == len(output["extras"]) == 1
                    assert call("control_download", job_id=job, action="remove")["removed"]
                assert not call("logout")["signed_in"]
                p.stdin.close()
                assert p.wait(15) == 0
                assert not p.stderr.read().strip(), "Unexpected stderr"
            finally:
                if p.poll() is None:
                    p.kill()
    print("MCP smoke passed", auth or "default", "live" if live else "offline")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("exe", type=os.path.abspath)
    parser.add_argument("--live", action="store_true")
    parser.add_argument("--window", action="store_true")
    opts = parser.parse_args()
    run(opts.exe, "disabled", opts.live)
    run(opts.exe, "terminal", False)
    if opts.window:
        run(opts.exe, None, False)
