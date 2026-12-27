"""Scriptable language server used by `assumptions_lsp.rs`: `assumptions_lsp_server.py DIR NAME`.

`DIR/NAME.json` is `{"capabilities": {..}, "on": {method: [script, ..]}}`. The n-th message of a
method runs its n-th script (the last one repeats). A script is a list of steps:
  {"wait": gate}                  block until the file `DIR/gate` exists
  {"result": value}               answer the message
  {"error": {..}}                 answer the message with an error
  {"notify": [method, params]}    send a notification
  {"request": [method, params]}   send a request and wait for the answer, at most `timeout` seconds
  {"exit": true}                  die
`$uri`, `$version` and `$line_to_cursor` in params and results are taken from the message.

Everything that happens is appended to `DIR/NAME.log`, one JSON object per line: the messages from
the editor as they are, and `{"note": what, "method": method, ..}` for the rest.
"""

import json
import os
import sys
import threading
import time

DIR, NAME = sys.argv[1:3]
with open(os.path.join(DIR, NAME + ".json")) as file:
    SPEC = json.load(file)
LOG = open(os.path.join(DIR, NAME + ".log"), "a")
lock = threading.Lock()
answers = {}
answered = threading.Condition()
next_id = 0


def log(entry):
    with lock:
        LOG.write(json.dumps(entry) + "\n")
        LOG.flush()


def send(message):
    body = json.dumps({"jsonrpc": "2.0", **message}).encode()
    with lock:
        sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        sys.stdout.buffer.flush()


def fill(value, message):
    if isinstance(value, dict):
        return {fill(key, message): fill(item, message) for key, item in value.items()}
    if isinstance(value, list):
        return [fill(item, message) for item in value]
    if value == "$uri":
        return message["params"]["textDocument"]["uri"]
    if value == "$version":
        return message["params"]["textDocument"]["version"]
    if value == "$line_to_cursor":
        position = message["params"]["position"]
        return {"start": {**position, "character": 0}, "end": position}
    return value


def request(method, params, timeout):
    global next_id
    with answered:
        next_id += 1
        id = "server-%d" % next_id
    send({"id": id, "method": method, "params": params})
    with answered:
        if not answered.wait_for(lambda: id in answers, timeout):
            log({"note": "timeout", "method": method})


def run(script, message):
    method = message["method"]
    for step in script:
        if "wait" in step:
            while not os.path.exists(os.path.join(DIR, step["wait"])):
                time.sleep(0.005)
        elif "result" in step:
            send({"id": message["id"], "result": fill(step["result"], message)})
            log({"note": "answered", "method": method})
        elif "error" in step:
            send({"id": message["id"], "error": step["error"]})
            log({"note": "answered", "method": method})
        elif "notify" in step:
            send({"method": step["notify"][0], "params": fill(step["notify"][1], message)})
        elif "request" in step:
            name, params = step["request"]
            request(name, fill(params, message), step.get("timeout", 60))
        elif "exit" in step:
            os._exit(0)


def default_script(message):
    if "id" not in message:
        return []
    if message["method"] == "initialize":
        return [{"result": {"capabilities": SPEC.get("capabilities", {})}}]
    return [{"result": None}]


def main():
    seen = {}
    while True:
        length = 0
        while True:
            line = sys.stdin.buffer.readline()
            if not line:
                os._exit(0)
            if line == b"\r\n":
                break
            name, value = line.split(b":")
            if name == b"Content-Length":
                length = int(value)
        message = json.loads(sys.stdin.buffer.read(length))
        if "method" not in message:
            log({"note": "editor answered", **message})
            with answered:
                answers[message["id"]] = message
                answered.notify_all()
            continue
        log(message)
        method = message["method"]
        if method == "exit":
            os._exit(0)
        scripts = SPEC.get("on", {}).get(method)
        index = seen.get(method, 0)
        seen[method] = index + 1
        script = scripts[min(index, len(scripts) - 1)] if scripts else default_script(message)
        threading.Thread(target=run, args=(script, message), daemon=True).start()


main()
