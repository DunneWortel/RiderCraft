# RiderCraft

A native .NET IDE written in Rust with [gpui](https://www.gpui.rs), rendered with Vulkan.

Early work in progress. It opens `.sln`, `.slnx` and project files, edits C#, and
builds, runs and tests through the `dotnet` command line, and debugs with breakpoints.

## Build

Needs a Rust toolchain, the .NET SDK, and a graphics driver with Vulkan support.

```
cargo run -- path/to/App.sln
```

Completion, hover, go to definition (F12) and live errors in C# come from Microsoft's
[Roslyn language server](https://www.nuget.org/packages/roslyn-language-server). It is downloaded
with `dotnet tool install` the first time a solution opens; set `RIDERCRAFT_CSHARP_SERVER` to use
your own copy.

The debugger is part of RiderCraft: the crate in `debugger/` drives .NET's own debugging interface,
ICorDebug, and runs in a process of its own. It needs Microsoft's library
[dbgshim](https://www.nuget.org/packages/Microsoft.Diagnostics.DbgShim) to find a program's runtime,
which is downloaded from NuGet, and checked against a known hash, the first time you debug; set
`RIDERCRAFT_DBGSHIM` to use your own copy.

Click beside a line number for a breakpoint, or right-click there to give it a condition or a
hit count, to have it print something instead of stopping, to let it wait until another breakpoint
was hit, or to remove it after its first stop. While the program is stopped, hover over code for its
value; double-click a value in the Debug panel to change it. The panel also shows the stacks of all
threads together, memory (the objects on the heap by class, what was added since the last look, and each object), bytes (by address or C#; double-click one to change it), modules and tasks.

Right-click a module to load its symbols. If they are not beside it, RiderCraft downloads them from
Microsoft's symbol server or NuGet's, and keeps them for the next time. Tasks can be listed or drawn
as a graph of what waits for what. That graph and the threads' stacks zoom with Ctrl and the wheel,
Ctrl+= and Ctrl+-; Ctrl+0 fits all of it, and Ctrl+Space goes to the current frame.

Version control is git, through the `git` command. The button with the branch in the title bar has
the branches and what can be done with them; the Commit panel stands where the explorer is. Coloured
marks beside the line numbers show what changed since the last commit; click one to see what was
there, or to take it back.

Files are saved when you switch to another program, unless that program changed them; the settings
can turn this off.

Tests run in the debugger with Debug All and Debug Selected in the Tests panel. Stopping a program
that RiderCraft attached to lets it run on.

| Shortcut | |
| --- | --- |
| F5 | Debug the startup project, or go on after a stop |
| Ctrl+F5 | Run without the debugger |
| Ctrl+Alt+P | Attach to a running .NET program |
| Shift+F5 | Stop |
| F9 | Set or remove a breakpoint |
| F10, F11, Shift+F11 | Step over, into, out |
| Ctrl+F10 | Run to the cursor |
| Ctrl+Shift+F10 | Go on from the cursor, without running what is between |
| Alt+F10 | Apply code changes to the running program |
| Ctrl+T | Search everywhere: types, members and files |
| Ctrl+Shift+F | Find text in all files, also with regular expressions |
| Ctrl+Shift+H | Replace in all files; Alt+A replaces every match |
| Alt+Enter | Fixes and refactorings for the cursor or selection |
| Ctrl+P, Ctrl+Shift+Space | Parameter info; Up and Down choose an overload |
| F12 | Go to definition |
| Ctrl+F12 | Go to implementation |
| Shift+F12 | Find usages |
| Alt+\ | Members of the open file |
| F2 or Ctrl+R, Ctrl+R | Rename in the whole solution |
| Ctrl+K, Ctrl+D | Format the file |
| Ctrl+Alt+K | Commit |
| Ctrl+Shift+K | Push |
| Alt+9 | The log of commits |
| F7, Shift+F7 | Next and previous change in the differences |
| Ctrl+Alt+S | Settings |

The right-click menu has the last three too. Undo takes a rename back only in open files, and
nothing warns about a new name that is already taken.

`cargo test` opens no windows. `cargo test -- --include-ignored` also tests against the real
language server and debugger, which have to be installed.

`cargo run --example gpu` opens a small window that shows which GPU and driver are in use.

| Platform | State |
| --- | --- |
| Windows | Main development platform |
| Linux | Vulkan; being brought up |
| macOS | Not supported yet |

[docs/parity.md](docs/parity.md) compares it with Rider, job by job.

Vulkan on Windows comes from patched gpui crates: see [vendor/README.md](vendor/README.md).

## Credits

The icons in `assets/icons/expui` come from
[IntelliJ IDEA Community Edition](https://github.com/JetBrains/intellij-community), copyright JetBrains
s.r.o. and contributors, under the [Apache License 2.0](assets/icons/expui/LICENSE); files that were
changed say so. The other icons are RiderCraft's own. The fonts are described in
[assets/fonts/README.md](assets/fonts/README.md). RiderCraft is not made or endorsed by JetBrains.
