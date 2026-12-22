# RiderCraft

A native .NET IDE written in Rust with [gpui](https://www.gpui.rs), rendered with Vulkan.

Early work in progress. It opens `.sln`, `.slnx` and project files, edits C#, and
builds, runs and tests through the `dotnet` command line.

## Build

Needs a Rust toolchain, the .NET SDK, and a graphics driver with Vulkan support.

```
cargo run -- path/to/App.sln
```

Completion, hover, go to definition (F12) and live errors in C# come from Microsoft's
[Roslyn language server](https://www.nuget.org/packages/roslyn-language-server). It is downloaded
with `dotnet tool install` the first time a solution opens; set `RIDERCRAFT_CSHARP_SERVER` to use
your own copy.

| Shortcut | |
| --- | --- |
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

The right-click menu has the last three too. Undo takes a rename back only in open files, and
nothing warns about a new name that is already taken.

`cargo test` opens no windows. `cargo test -- --include-ignored` also tests against the real
language server, which has to be installed.

`cargo run --example gpu` opens a small window that shows which GPU and driver are in use.

| Platform | State |
| --- | --- |
| Windows | Main development platform |
| Linux | Vulkan; being brought up |
| macOS | Not supported yet |

[docs/parity.md](docs/parity.md) compares it with Rider, job by job.

Vulkan on Windows comes from patched gpui crates: see [vendor/README.md](vendor/README.md).
