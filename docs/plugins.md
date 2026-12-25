# Writing a plugin

A plugin is a folder with a `plugin.json`. Most also have a program, in any language, that RiderCraft
starts and talks to over standard input and output. [examples/plugins/todo](../examples/plugins/todo) is
a small one in Python that uses most of what is described here.

Install it with **Settings | Plugins | Install from Disk…**, which copies the folder, then turn it on and
press OK. While you work on it, copy or link your folder into the plugins folder yourself
(**Open Plugins Folder**), and turn the plugin off and on to start its program again.

A plugin's program runs as you, with nothing held back. Turn on only plugins that you trust.

## plugin.json

```json
{
  "api": 1,
  "id": "todo",
  "name": "TODO List",
  "version": "1.0.0",
  "description": "Lists the TODO comments of the solution.",
  "author": "You",
  "run": ["uv", "run", "--no-project", "todo.py"],
  "commands": [{ "id": "list", "title": "Show TODOs", "keys": ["ctrl-alt-shift-t"] }],
  "events": ["solution", "saved"],
  "snippets": [{ "name": "todo", "about": "a TODO comment", "place": "anywhere", "body": "// TODO: $0" }]
}
```

Only `id` is required.

| Field | |
| --- | --- |
| `api` | The version of this description: 1 |
| `id` | Small letters, digits, `-`, `_` and `.` |
| `run` | The program and its arguments, started in the plugin's folder. The program is one of the plugin's files or one on the `PATH`. For a different one on each system: `{ "windows": […], "linux": […], "macos": […] }` |
| `commands` | They are in the main menu and under **Settings \| Keymap**. Keys that another command has already are left out |
| `events` | What the program wants to hear of: `solution`, `opened`, `saved`, `built`. With any of them it starts with RiderCraft, otherwise at its first command |
| `snippets` | Live templates. `place` is `statement`, `member`, `type` or `anywhere`; `$1` and `${1:text}` are filled in, and the cursor ends at `$0` |

## A list of plugins

**Settings | Plugins | Marketplace** installs from a list: a JSON file on any web server. RiderCraft knows
no public one; enter the address of yours there. It has to start with `https://`, or be on the same
computer, such as `http://127.0.0.1:8000/plugins.json`.

```json
{
  "plugins": [
    {
      "id": "todo",
      "name": "TODO List",
      "version": "1.0.0",
      "description": "Lists the TODO comments of the solution.",
      "author": "You",
      "download": "todo-1.0.0.zip",
      "sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
    }
  ]
}
```

| Field | |
| --- | --- |
| `id`, `version` | The same as in the `plugin.json` of the plugin. If an id is there more than once, the latest version counts |
| `download` | A zip file with the plugin's folder, or with what is in it. It can start at the address of the list |
| `sha256` | The checksum of the zip file, such as from `sha256sum` or `certutil -hashfile todo-1.0.0.zip SHA256` |
| `api` | Optional, as in `plugin.json`: plugins that need a newer RiderCraft are not listed |

Entries without `id`, `version`, `download` or `sha256` are left out. Nothing is unpacked if the checksum
is not the right one, and nothing is installed before the user has read what the plugin may do and said
yes. The checksum protects the download, not the list: whoever can change the list can change both.

## Messages

Each message is JSON on one line, in the form of [JSON-RPC 2.0](https://www.jsonrpc.org/specification).
Lines on standard output that are not JSON, and everything on standard error, go to RiderCraft's log; the
last of them are shown if the program fails. Remember to flush.

Lines and columns count from 1, and columns count characters. Relative files start at the folder of the
solution.

### What the program is told

| Method | Parameters |
| --- | --- |
| `start` | `api`, `version` of RiderCraft, `solution`. Always the first |
| `command` | `command`: its id, `solution`; and for the file in front `file`, `line`, `column`, `selection`: its text, `start` and `end`: places like `{ "line": 1, "column": 1 }`. `file` is `null` if none is open |
| `solution` | `file`, `folder` and `name` of the solution that was opened |
| `opened`, `saved` | `file` |
| `built` | `succeeded`, `errors`: how many |

`solution` in the first two is `null`, or has `file`, `folder` and `name`.

The program ends when its input does: that is how RiderCraft says goodbye. After two seconds it is
stopped. A program that ends by itself with code 0 is started again at the next command; any other code is
shown as a failure.

### What it can ask for

A message with an `id` gets an answer with `result` or `error`.

| Method | Parameters | Result |
| --- | --- | --- |
| `notify` | `title`, `text`, `level`: `info`, `success`, `warning` or `error` | `true` |
| `status` | `text` for the status bar | `true` |
| `show` | `title`, `rows` of `{ text, file, line, column }` or plain `text`, `quiet`. Fills a page in the Plugins panel, in the place of one with the same title. The panel opens, unless `quiet` | `true` |
| `open` | `file`, `line`, `column` | `true` |
| `files` | | The files of the solution |
| `read` | `file` | Its text, with changes that are not saved yet |
| `edit` | `file`, and `edits` of `{ start, end, text }` or the whole new `text`, which can also be a new file | Whether something changed |
| `ask` | `title`, `value` to start with | A line of text, or `null` if the user cancelled |
| `confirm` | `title`, `text` | `true` or `false` |
| `build` | | Whether a build was started |

For example:

```
→ {"jsonrpc":"2.0","method":"command","params":{"command":"list","file":null,…}}
← {"id":1,"method":"files"}
→ {"jsonrpc":"2.0","id":1,"result":["C:\\Shop\\Shop.slnx","C:\\Shop\\Program.cs"]}
← {"id":2,"method":"show","params":{"title":"TODOs","rows":[{"text":"TODO: tea","file":"Program.cs","line":3}]}}
→ {"jsonrpc":"2.0","id":2,"result":true}
```

Good to know:

- All `edits` of one message are about the text as it is before them, and must not overlap. Wait for the
  answer before you work out the next change.
- An edit does not save an open file. The user can undo it, and decides.
- Other messages can arrive while you wait for an answer. Keep them for later.
- Only one question is asked at a time. Another `ask` meanwhile gets `null`.
- A plugin that changes files when they are saved has to see to it that this does not go on forever.
