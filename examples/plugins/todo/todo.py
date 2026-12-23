"""A plugin for RiderCraft that lists TODO comments. See docs/plugins.md."""

import itertools
import json
import re
import sys
from collections import deque

MARK = re.compile(r"\b(?:TODO|FIXME|HACK)\b.*")
CODE = (".cs", ".razor", ".cshtml", ".xaml", ".axaml", ".js", ".ts", ".css", ".csproj", ".props", ".targets")

numbers = itertools.count(1)
waiting = deque()  # what arrived while waiting for an answer


def hear():
    line = sys.stdin.readline()
    if not line:
        sys.exit()  # RiderCraft closed, or the plugin was turned off
    return json.loads(line)


def ask(method, **params):
    """Asks RiderCraft for something, and waits for the answer."""
    number = next(numbers)
    print(json.dumps({"id": number, "method": method, "params": params}), flush=True)
    while True:
        message = hear()
        if "method" in message:
            waiting.append(message)
        elif message.get("id") == number:
            if "error" in message:
                raise RuntimeError(message["error"]["message"])
            return message["result"]


def rows():
    for file in ask("files"):
        if not file.lower().endswith(CODE):
            continue
        try:
            with open(file, encoding="utf-8-sig", errors="replace") as text:
                for number, line in enumerate(text, 1):
                    if found := MARK.search(line):
                        yield {"text": found[0].strip(), "file": file, "line": number, "column": found.start() + 1}
        except OSError:
            pass  # deleted in the meantime


def show(quiet):
    ask("show", title="TODOs", rows=list(rows()), quiet=quiet)


def add(at):
    if not at["file"]:
        return ask("notify", title="Open a file first", level="warning")
    text = ask("ask", title="What is there to do?")
    if not text:
        return  # cancelled
    line = ask("read", file=at["file"]).split("\n")[at["line"] - 1]
    indent = line[: len(line) - len(line.lstrip())]
    start = {"line": at["line"], "column": 1}
    ask("edit", file=at["file"], edits=[{"start": start, "end": start, "text": f"{indent}// TODO: {text}\n"}])


while True:
    message = waiting.popleft() if waiting else hear()
    try:
        match message.get("method"):
            case "command" if message["params"]["command"] == "list":
                show(quiet=False)
            case "command":
                add(message["params"])
            case "start" if not message["params"]["solution"]:
                pass  # it is told once one is open
            case "start" | "solution" | "saved":
                show(quiet=True)
    except RuntimeError as error:
        ask("notify", title="That did not work", text=str(error), level="error")
