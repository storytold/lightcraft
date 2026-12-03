"""Exercise the actual desktop and its isolated child printer on private file queues."""
import json
from pathlib import Path
import socket
import struct
import subprocess
import sys
import time
import zlib

binary, color_queue, gray_queue, output = sys.argv[1:]
out = Path(output)
png = out / "selected-photo.png"
width, height = 256, 192

def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))

rows = b"".join(b"\x00" + bytes(v for x in range(width) for v in (x, y, (x + y) % 256)) for y in range(height))
png.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)) +
                chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))

with socket.socket() as reserve:
    reserve.bind(("127.0.0.1", 0))
    port = reserve.getsockname()[1]

def call(method, params=None):
    with socket.create_connection(("127.0.0.1", port), timeout=12) as conn:
        conn.sendall((json.dumps({"id": 1, "method": method, "params": params or {}}) + "\n").encode())
        with conn.makefile("rb") as stream:
            reply = json.loads(stream.readline())
    if not reply["ok"]:
        raise RuntimeError(f"{method}: {reply}")
    return reply["result"]

def command(name, params=None):
    return call("engine.execute", {"command": name, "params": params or {}})

with (out / "desktop.log").open("wb") as log:
    app = subprocess.Popen([binary, "--memory", "--no-demo", "--control", str(port), str(png)],
                           stdout=log, stderr=subprocess.STDOUT)
    try:
        until = time.monotonic() + 120
        while True:
            if app.poll() is not None:
                raise RuntimeError(f"desktop exited at startup with status {app.returncode}")
            try:
                command("library.selectAll")
                if len(call("ui.inspect")["selection"]) == 1:
                    break
            except (OSError, RuntimeError) as err:
                print(err, flush=True)
            if time.monotonic() > until:
                raise RuntimeError("expected one imported photo")
            time.sleep(1)
        for label, paper, gray, queue in [("letter-color", "letter", False, color_queue), ("a4-gray", "a4", True, gray_queue)]:
            command("print.set", {"layout": {"page": {"paper": paper}}, "job": {"ppi": 100.0, "grayscale": gray}})
            started = command("app.printQueue", {"printer": queue})
            assert started["background"] is True, started
            until = time.monotonic() + 150
            while True:
                state = call("ui.inspect")
                result = state["export"]["last"]
                if state["export"]["running"] is None:
                    assert result and not result["cancelled"], state
                    assert len(result["files"]) == 1, result
                    job = result["files"][0]
                    assert job["pages"] == job["photos"] == 1 and job["printer"] == queue and "spooled 1 sheet" in job["receipt"], result
                    (out / f"{label}-receipt.json").write_text(json.dumps(result, indent=2))
                    break
                if time.monotonic() > until:
                    raise RuntimeError(f"{label} timed out")
                time.sleep(0.5)
        call("app.quit")
    finally:
        try:
            app.wait(timeout=12)
        except subprocess.TimeoutExpired:
            app.terminate()
            app.wait(timeout=12)
