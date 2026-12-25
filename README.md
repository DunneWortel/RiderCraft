<p align="center">
  <img src="assets/app-icon/ridercraft.png" width="128" height="128" alt="RiderCraft icon: an engraved horse in a bridle on a purple tile">
</p>

<h1 align="center">RiderCraft</h1>

<p align="center">
  <b>A native .NET IDE, written in Rust and drawn with Vulkan.</b>
</p>

<p align="center">
  Open a solution, edit C# with completion and live errors, build, test, debug and commit,
  in one native window. It is built on <a href="https://www.gpui.rs">gpui</a>, has its own
  .NET debugger, and is made to feel familiar if you know JetBrains Rider.
</p>

<p align="center">
  <img alt="Status: early work in progress" src="https://img.shields.io/badge/status-early%20work%20in%20progress-7a14c8?style=flat-square">
  <img alt="Written in Rust" src="https://img.shields.io/badge/written%20in-Rust-b83a24?style=flat-square&logo=rust&logoColor=white">
  <img alt="Drawn with Vulkan" src="https://img.shields.io/badge/drawn%20with-Vulkan-a41e22?style=flat-square&logo=vulkan&logoColor=white">
  <img alt="Runs on Windows; Linux in progress" src="https://img.shields.io/badge/runs%20on-Windows%20%C2%B7%20Linux%20(in%20progress)-555555?style=flat-square">
</p>

<br>

<p align="center">
  <img src="docs/images/debugger.png" alt="RiderCraft stopped at a breakpoint in Cart.cs: changed files and the commit message on the left, C# code with the values of name and price beside it in the middle, and the calls and variables of the program below" width="100%">
  <br><sub><b>Stopped at a breakpoint</b>: changed files, code with live values, calls and variables</sub>
</p>

> [!NOTE]
> RiderCraft is an independent project. It is not made or endorsed by JetBrains.

<p align="center">
  <a href="#a-look-around">A look around</a> ·
  <a href="#why-ridercraft">Why RiderCraft</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#using-it">Using it</a> ·
  <a href="#shortcuts">Shortcuts</a> ·
  <a href="#status">Status</a> ·
  <a href="#license-and-credits">License and credits</a>
</p>

## A look around

<table>
<tr>
<td width="50%" valign="top">
  <img src="docs/images/differences.png" alt="The last commit and the current version of Cart.cs side by side, with added, removed and changed lines coloured" width="100%">
  <p align="center"><sub><b>Differences</b>: the last commit beside your version</sub></p>
</td>
<td width="50%" valign="top">
  <img src="docs/images/log.png" alt="The Git panel with branches and tags on the left and the graph of commits in the middle" width="100%">
  <p align="center"><sub><b>The log</b>: branches, tags and the graph of commits</sub></p>
</td>
</tr>
<tr>
<td width="50%" valign="top">
  <img src="docs/images/branches.png" alt="The branch menu in the title bar, with update, commit, push and fetch above the local and remote branches and tags" width="100%">
  <p align="center"><sub><b>Branches</b>: update, commit, push and switch from the title bar</sub></p>
</td>
<td width="50%" valign="top">
  <img src="docs/images/settings.png" alt="The settings dialog with its search field, the list of pages and the Appearance page" width="100%">
  <p align="center"><sub><b>Settings</b>: with search</sub></p>
</td>
</tr>
</table>

## Why RiderCraft

- **Familiar.** The layout, colours, fonts and text sizes follow Rider and are compared with it side
  by side. Many shortcuts are the ones you know.
- **Native.** One Rust program draws the whole window through Vulkan. There is no browser and no
  Java underneath.
- **Real C#.** Completion, live errors, fixes, refactorings, rename and find usages come from
  Microsoft's Roslyn language server.
- **Its own debugger.** Written in Rust on .NET's debugging interface: breakpoints with conditions,
  changing code while it runs, parallel stacks, memory, modules and tasks.
- **Git built in.** Commit, stash, branch, merge, rebase, push, resolve conflicts, read the log, see
  who changed each line and take back single changes from the edge of the editor.
- **Honest about gaps.** [docs/parity.md](docs/parity.md) compares it with Rider job by job, and says
  how each part was checked.

## Quick start

You need a recent stable Rust toolchain, the .NET SDK, git, and a graphics driver with Vulkan support.

```sh
git clone https://github.com/DunneWortel/RiderCraft
cd RiderCraft

cargo build --release --workspace              # the IDE and its debugger
cargo run --release -- path/to/App.sln         # open a solution, or a .uproject of Unreal
```

There are no ready-made downloads yet. Some parts are fetched when they are first needed:

| Part | When | Use your own copy |
| --- | --- | --- |
| [Roslyn language server](https://www.nuget.org/packages/roslyn-language-server), through `dotnet tool install` | A solution opens | `RIDERCRAFT_CSHARP_SERVER` |
| [FsAutoComplete](https://www.nuget.org/packages/fsautocomplete) and [Fantomas](https://www.nuget.org/packages/fantomas), likewise | The solution has F# | `RIDERCRAFT_FSHARP_SERVER` |
| [dbgshim](https://www.nuget.org/packages/Microsoft.Diagnostics.DbgShim), checked against a known hash | You debug | `RIDERCRAFT_DBGSHIM` |
| [clangd](https://github.com/clangd/clangd/releases), checked against a known hash | You open C++ of an Unreal project | `RIDERCRAFT_CPP_SERVER` |
| [CodeLLDB](https://github.com/vadimcn/codelldb/releases), about 50 MB, likewise | You debug C++ | `RIDERCRAFT_CPP_DEBUGGER` |

## Using it

### Files and projects

Right-click in the explorer to add a class, another file, a folder, a project or a reference, and to
rename or delete what is there. The solution and the projects follow a rename. Deleted files go to the
recycle bin. New projects come from the templates that `dotnet new` knows; **New solution…** is in the
main menu.

### Running

The list beside the run button has a configuration for each profile in `launchSettings.json`, or for
each project that has none. **Edit Configurations…** in it changes their arguments, working directory,
environment and framework, or makes your own. The program runs in a terminal, where it can ask you for
input. Several can run beside each other: each has a tab in the Run panel, and Stop asks which one to
end. Only one is debugged at a time.

**Before launch** in the same dialog lists what is done first, in order: build the project or the whole
solution, run another configuration and wait for it, or run any program. If one fails, nothing starts.
A **compound** (in the menu of the + button) starts several configurations together.

**Build**, **Rebuild** and **Clean** are in the menu of the solution and of each project in the explorer;
Shift+F6 builds the project of the file you are in. The Output panel shows each project, and each
framework of it, with its errors, warnings and time, and beside it the text that `dotnet` printed, in
which a click on a place opens it.

### Packages

The NuGet panel, also **Manage NuGet Packages** on a project, lists the packages of the solution with
their newer versions and known vulnerabilities. Search in it to install another, in one project or in
all of them, and choose there which source to look in.

**Settings | Tools | NuGet Sources and Caches** lists the package sources of the solution's
`nuget.config`, the user's and the computer's, and adds, changes, turns off and removes those of the
first two. On Windows a password is locked up in the file, so that only the same user can read it;
elsewhere, name an environment variable as `%NAME%`. The same page shows how large NuGet's caches are
and clears them.

### Debugging

Click beside a line number for a breakpoint, or right-click there to give it a condition or a
hit count, to have it print something instead of stopping, to let it wait until another breakpoint
was hit, or to remove it after its first stop. While the program is stopped, hover over code for its
value; double-click a value in the Debug panel to change it. The panel also shows the stacks of all
threads together, memory (the objects on the heap by class, what was added since the last look, and
each object), bytes (by address or C#; double-click one to change it), modules and tasks.

Right-click a module to load its symbols. If they are not beside it, RiderCraft downloads them from
Microsoft's symbol server or NuGet's, and keeps them for the next time. Tasks can be listed or drawn
as a graph of what waits for what. That graph and the threads' stacks zoom with Ctrl and the wheel,
Ctrl+= and Ctrl+-; Ctrl+0 fits all of it, and Ctrl+Space goes to the current frame.

Stopping a program that RiderCraft attached to lets it run on.

### Tests

The Tests panel lists the tests in the code before they run. Click the mark beside a test or a class
to run, debug or cover it, or press Ctrl+U Ctrl+R (run) or Ctrl+U Ctrl+D (debug) inside it.

**Run with Coverage**, and Cover All and Cover Selected in the Tests panel, say how much of the code
ran: by project, type and method in the Coverage panel, and by colour beside the lines. It is measured
with Microsoft's `dotnet-coverage`, which RiderCraft offers to download the first time.

A new run replaces the results, or is added to them with Merge Runs; what an older run said of a file
that changed since is dropped then. **Open coverage results…** opens one or more files, also of a build
server: Cobertura XML, and the XML and `.coverage` files of `dotnet-coverage`. Export writes what is
listed as Cobertura XML, or as an HTML page with the source. Filter leaves out the selected row or
counts only that; the patterns are in the settings under Tools | Code Coverage:

| Pattern | What it is about |
|---|---|
| `Shop.*` | An assembly, a namespace with what is in it, or a type |
| `assembly:Shop`, `namespace:Shop.Data`, `type:*.Tests` | Only one of those |
| `file:Migrations/*` | Files, by the end of their path |

**Run with Profiler** says where a program spends its time, and **Profile Process…** does so for one
that already runs. The Profiler panel shows it as a tree of calls, or as a list with the slowest
methods first; double-click a method to go to its source. Time in which a thread only waits is left
out until you ask for it with Waiting. Nothing has to be installed for it.

The strip above the list shows how busy each thread was over time, with garbage collections as bands
and exceptions as red lines; point at one to see what it was. Drag over a stretch of time to list
only what ran in it, and click the strip, or Whole Time, to have all again. **Save…** keeps the
result in a `.nettrace` file, which Visual Studio, PerfView and `dotnet-trace` read too, and
**Open profile…** opens one, from those as well.

**Take Memory Snapshot…**, or Memory in the same panel, lists what a running program has on its heap,
by type, with what would go with those objects (Retained). Take another one later and it says what
grew. Double-click a type for its objects, and to see what keeps one alive.

### Version control

Version control is git, through the `git` command. The button with the branch in the title bar has
the branches and what can be done with them; the Commit panel stands where the explorer is. Coloured
marks beside the line numbers show what changed since the last commit; click one to see what was
there, or to take it back. **Annotate with Git Blame** in the menu of the code or a tab shows who
changed each line; click there to see that change.

The files of the Commit panel can be put in change lists from their menu. Only the active list is
chosen for a commit at first. Files put aside with **Stash changes…** are at the end of the panel.
Double-click a file with conflicts to choose a side for each.

### Editor

**Split Right** and **Split Down** on a tab show two files, or two places of one. Ctrl+E lists the files
that were open last. Type the name of a live template, such as `foreach` or `prop`, and press Tab to
fill it in; Tab goes on to its next place. The settings have the list of templates, where you can
change them and add your own.

The settings also have a light theme, and the Keymap page. Choose there between the keys of Visual
Studio, IntelliJ IDEA, ReSharper and Visual Studio Code, and give any command keys of your own, which
stay when you choose another keymap. Keys that two commands have are marked.

### Languages

C# and Razor get their completion, errors and refactorings from Roslyn, F# from FsAutoComplete. XAML
for WPF and Avalonia is completed from the assemblies of the project, so build it once to have your own
controls listed. Project files know what MSBuild does, and any XML is checked while you type. Visual
Basic only has colours. The C++ of Unreal projects gets its help from clangd.

### Unreal Engine

Open a `.uproject`. Run and Debug start the editor or the game, with breakpoints in C++, and the running
ones are in the list to attach to. Builds are Development ones, so the debugger can't show every local.

An editor that was started from here is linked with the Unreal panel, on the right. The panel plays,
pauses and stops the game, with the number of players and the net mode beside it, compiles changed code
into the running editor (Live Coding, Ctrl+Alt+F11) and opens Blueprints. Below is the log of the editor:
filter it by words, or leave lines out with `-word`, and click a file or an asset in it to open that. In
the editor, right-click an asset or an actor and choose **Show C++ Class in RiderCraft**. The link uses the
editor's own Python plugin, only for that run; the project and the engine are not changed.

### HTTP requests

Write requests in a `.http` or `.rest` file, with `###` between them, and click the mark beside one or
press Ctrl+Enter in it to send it. `@name = value` gives a variable for `{{name}}`; others come from
the environment that is chosen in the HTTP panel, out of `http-client.env.json` and
`http-client.private.env.json`, or are made up, such as `{{$uuid}}` and `{{$timestamp}}`. The panel keeps
the last hundred answers. Scripts in `< {% %}` and `> {% %}` are not run, and the status bar says so.

### Databases

The Database panel shows what is in SQLite, PostgreSQL, SQL Server and MySQL databases; **+** adds one.
Double-click a table for its rows. Double-click a cell or press Enter to change it; new, changed and
deleted rows only reach the database when you submit them, all or none. A console is an `.sql` file that
completes the names in the database: Ctrl+Enter runs the statement at the cursor, or what is selected.
Any other `.sql` file does the same once a data source is chosen for it. Rows can be exported as CSV or
JSON.

Passwords are kept in Windows Credential Manager, or only until RiderCraft closes, and never written to
a file.

### Docker

The Docker panel lists the containers, compose projects, images, volumes and networks of the engine on
this computer, through the `docker` command, which has to be installed. Right-click a row, or choose it
and use the buttons, to start, stop, restart or remove it, to follow its logs, or to open a shell in a
Linux container. Compose files in the solution's and its projects' folders are listed too. In the
explorer, right-click a Dockerfile to build its image, or a compose file to run it; the output is in the
terminal.

### Publishing

Right-click a project and choose **Publish…** to put it in a folder, or in a container image of the
engine on this computer. How it is done (configuration, runtime, self-contained, single file, trimming,
ReadyToRun) is kept in `Properties/PublishProfiles/*.pubxml`, which Rider, Visual Studio and
`dotnet publish` read too. `dotnet` runs in the terminal; close its tab to stop it.

### Files

Saving takes the spaces off the ends of the lines you changed. It can also reformat the file or clean it
up: **Settings | Tools | Actions on Save**. How deep code is indented comes from `.editorconfig`, then
from the file itself, then from the settings.

Files are saved when you switch to another program, unless that program changed them; the settings
can turn this off.

Undo takes a rename back only in open files, and does not move files back.

### Refactoring

A rename takes files along that are named after the type, and asks first if it would bring new errors.
**Preview** in its window shows all changes before they are made; a setting does that for every
refactoring. Where the cursor rests, a light bulb shows that Alt+Enter has something to offer: yellow
for a fix, red if there is an error, gray for a refactoring.

### Plugins

A plugin is a folder with a `plugin.json` and, mostly, a program in any language. It can add commands,
live templates and lists of places, and change text. **Settings | Plugins** installs one from a folder.
It does nothing until you turn it on there: its program can do on your computer whatever you can.

The page also has a marketplace: give it the address of a list of plugins, and search, install, update
and remove them there. There is no public list yet; anyone can put one on a server. A plugin is checked
against its checksum in the list, and a question says what it may do before it is installed.

[docs/plugins.md](docs/plugins.md) says how to write one, and
[examples/plugins/todo](examples/plugins/todo) lists the TODO comments of a solution. Plugins made for
Rider do not work.

## Shortcuts

<details>
<summary><b>With the keymap of Visual Studio; the settings have others and can change each</b></summary>
<br>

| Shortcut | |
| --- | --- |
| F5 | Debug the chosen configuration, or go on after a stop |
| Ctrl+F5 | Run without the debugger |
| Ctrl+Alt+Shift+Insert | New scratch file, with the selected text |
| Ctrl+Alt+P | Attach to a running .NET program |
| Shift+F5 | Stop |
| Ctrl+Shift+B | Build the solution |
| Shift+F6 | Build the project of the open or selected file |
| Alt+F12 | Show the terminal and type there, or hide it |
| F9 | Set or remove a breakpoint |
| F10, F11, Shift+F11 | Step over, into, out |
| Ctrl+F10 | Run to the cursor |
| Ctrl+Shift+F10 | Go on from the cursor, without running what is between |
| Alt+F10 | Apply code changes to the running program |
| Ctrl+T | Search everywhere: types, members, files, actions and settings; Tab goes to the next tab |
| Ctrl+Shift+A, Alt+Shift+T | The same, on the tab of actions or symbols |
| Ctrl+E | Files that were open last |
| Ctrl+Shift+F | Find text in all files, also with regular expressions |
| Ctrl+Shift+H | Replace in all files; Alt+A replaces every match |
| Alt+Enter | Fixes and refactorings for the cursor or selection |
| Ctrl+P, Ctrl+Shift+Space | Parameter info; Up and Down choose an overload |
| F12 | Go to definition |
| Ctrl+F12 | Go to implementation |
| Shift+F12 | Find usages |
| Ctrl+K, Ctrl+T | Call hierarchy: who calls the member at the cursor, and what it calls |
| Ctrl+K, Ctrl+K | Set or remove a bookmark |
| Ctrl+K, Ctrl+N / Ctrl+K, Ctrl+P | Next, previous bookmark |
| Ctrl+Shift+0 … 9, Ctrl+0 … 9 | Set or remove a bookmark with a number, and go to it |
| Alt+\ | Members of the open file |
| F2 or Ctrl+R, Ctrl+R | Rename in the whole solution |
| F2, Delete in the explorer | Rename or delete the selected file, folder or project |
| Ctrl+K, Ctrl+D | Format the file |
| Ctrl+K, Ctrl+E | Clean up the code of the file |
| Alt+Shift+Page Down / Page Up | Next, previous error in the solution |
| Ctrl+/, Ctrl+Shift+/ | Make the lines, or what is selected, a comment or code again |
| Ctrl+D | Repeat the line or the selection |
| Alt+Up, Alt+Down | Move the lines |
| Shift+Alt+., Shift+Alt+; | Also select the next, or every, place with the same text |
| Shift+Alt+=, Shift+Alt+- | Grow the selection by syntax, and shrink it again |
| Tab, Shift+Tab | Fill in a live template, and go between its places |
| Ctrl+Enter | Send the request at the cursor in a `.http` file, or run the statement in an `.sql` file |
| Ctrl+Alt+K | Commit |
| Ctrl+Shift+K | Push |
| Alt+9 | The log of commits |
| F7, Shift+F7 | Next and previous change in the differences |
| Ctrl+Alt+S | Settings |

</details>

## Status

RiderCraft is early work in progress.

| Platform | State |
| --- | --- |
| Windows | Main development platform |
| Linux | Opens and loads solutions on Arch; C# support and the debugger are not checked there yet |
| macOS | Not supported yet |

### Working on it

```sh
cargo test --workspace             # opens no windows
cargo test -- --include-ignored    # also the real language server and debugger, which have to be installed
cargo run --example gpu            # shows which GPU and driver are in use
```

### Installer for Windows

With [NSIS 3](https://nsis.sourceforge.io) and PowerShell 7, on the computer where RiderCraft builds:

```sh
pwsh installer/build.ps1     # makes target/RiderCraft-<version>-setup.exe
```

`-makensis path/to/makensis.exe` uses NSIS from its zip, and `-noBuild` packs the program that was built
last. The installer is for one user and needs no administrator. `/S` installs without questions, with
`/DESKTOP`, `/PATH` and `/OPENWITH` for the choices and `/D=C:\folder` at the end for another folder.
It is not signed, so Windows warns about one that was downloaded.

### Folders

| Folder | |
| --- | --- |
| `src/` | The IDE |
| `debugger/` | The .NET debugger, a program of its own on ICorDebug |
| `vendor/` | Patched gpui crates, for Vulkan on Windows and the look of text: [vendor/README.md](vendor/README.md) |
| `examples/plugins/` | A plugin to start from |
| `installer/` | The Windows installer |
| `scripts/` | Tools that drive the window and compare pictures of it with Rider |

## License and credits

RiderCraft's own code is licensed under either of the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option.

The horse icon was made by [DunneWortel](https://github.com/DunneWortel) with the help of AI.

The crates in `vendor/` are changed copies of parts of gpui, under the Apache License 2.0; each has its
licence next to it.

The icons in `assets/icons/expui` come from
[IntelliJ IDEA Community Edition](https://github.com/JetBrains/intellij-community), copyright JetBrains
s.r.o. and contributors, under the [Apache License 2.0](assets/icons/expui/LICENSE); files that were
changed say so. The other icons are RiderCraft's own. The fonts are described in
[assets/fonts/README.md](assets/fonts/README.md).

JetBrains, Rider and IntelliJ IDEA are trademarks of JetBrains s.r.o.
