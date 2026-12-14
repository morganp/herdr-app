#!/usr/bin/env python3
# herdr-app relay stand-in: installed by Herdr (agent_relay in settings.json) on a
# machine it reaches over ssh. It sends commands to the Herdr window on the person's
# computer through ~/.herdr-app/app.sock, which Herdr's ssh connection forwards there.
# Herdr replaces this file while the relay is on; edit nothing here.
import json
import os
import socket
import sys
from typing import NoReturn

HOME = os.path.join(os.path.expanduser("~"), ".herdr-app")
SOCK = os.path.join(HOME, "app.sock")
USAGE = "usage: herdr-app ls | herdr-app commands | herdr-app status | herdr-app shot [file.png] | herdr-app do <command> [--arg value ... | json] | herdr-app --skill"


def fail(message) -> NoReturn:
    print(json.dumps({"error": message}, indent=2))
    sys.exit(1)


def read(name) -> str:
    try:
        with open(os.path.join(HOME, name), encoding="utf-8") as f:
            return f.read()
    except OSError as e:
        fail("cannot read %s: %s" % (name, e))


def parse_args(rest):
    # The same rules as herdr-app itself: one JSON object, or --key value pairs whose
    # values are JSON when they parse as something other than a string.
    if not rest:
        return None
    if len(rest) == 1 and rest[0].lstrip().startswith("{"):
        try:
            return json.loads(rest[0])
        except ValueError as e:
            fail("args are not JSON: %s" % e)
    out, i = {}, 0
    while i < len(rest):
        flag = rest[i]
        if not flag.startswith("--"):
            fail("expected --<arg>, got %s" % json.dumps(flag))
        if i + 1 >= len(rest):
            fail("--%s needs a value" % flag[2:])
        value = rest[i + 1]
        try:
            parsed = json.loads(value)
            out[flag[2:]] = value if isinstance(parsed, str) else parsed
        except ValueError:
            out[flag[2:]] = value
        i += 2
    return out


def send(cmd):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(90)
    try:
        s.connect(SOCK)
    except OSError as e:
        fail("no Herdr window reachable at %s: %s (the relay is down: is Herdr open on the person's computer, with this machine in agent_relay?)" % (SOCK, e))
    s.sendall((json.dumps(cmd) + "\n").encode())
    data = b""
    while not data.endswith(b"\n"):
        try:
            chunk = s.recv(65536)
        except socket.timeout:
            fail("the window did not answer")
        if not chunk:
            break
        data += chunk
    try:
        return json.loads(data or b"null")
    except ValueError:
        fail("the window hung up")


def main(argv):
    if not argv or argv[0] in ("-h", "--help", "help"):
        print(USAGE)
        print("This machine reaches Herdr on the person's computer through a relay. Read: herdr-app --skill")
        return 0
    verb, rest = argv[0], argv[1:]
    if verb == "--skill":
        sys.stdout.write(read("SKILL.md"))
        return 0
    if verb == "commands":
        sys.stdout.write(read("commands.json"))
        return 0
    if verb == "ls" and not rest:
        cmd = {"ls": True}
    elif verb == "status" and not rest:
        cmd = {"status": True}
    elif verb == "feedback" and len(rest) == 1:
        cmd = {"do": "app.feedback", "args": {"message": rest[0], "from": "agent"}}
    elif verb == "shot" and len(rest) <= 1:
        path = os.path.abspath(rest[0] if rest else "herdr-shot.png")
        if not path.lower().endswith(".png"):
            fail("screenshot path must end in .png")
        cmd = {"shot": path}
    elif verb == "do" and rest:
        args = parse_args(rest[1:])
        # A page opens in the space of the terminal that asked for it.
        me = os.environ.get("HC_TERMINAL_ID", "")
        if rest[0] == "browser.open" and me and not (isinstance(args, dict) and any(k in args for k in ("pane", "terminal", "space"))):
            args = dict(args or {})
            args["terminal"] = me
        # Paths name files on this machine: Herdr copies the picture here.
        if rest[0] == "browser.screenshot" and isinstance(args, dict) and isinstance(args.get("path"), str):
            args["path"] = os.path.abspath(args["path"])
        cmd = {"do": rest[0], "args": args}
    else:
        print(USAGE, file=sys.stderr)
        return 2
    reply = send(cmd)
    print(json.dumps(reply, indent=2, ensure_ascii=False))
    return 1 if isinstance(reply, dict) and "error" in reply else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
