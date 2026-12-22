# RiderCraft

A native .NET IDE written in Rust with [gpui](https://www.gpui.rs), rendered with Vulkan.

Early work in progress. It opens `.sln`, `.slnx` and project files, edits C#, and
builds, runs and tests through the `dotnet` command line.

## Build

Needs a Rust toolchain, the .NET SDK, and a graphics driver with Vulkan support.

```
cargo run -- path/to/App.sln
```

`cargo run --example gpu` opens a small window that shows which GPU and driver are in use.

| Platform | State |
| --- | --- |
| Windows | Main development platform |
| Linux | Vulkan; being brought up |
| macOS | Not supported yet |

Vulkan on Windows comes from patched gpui crates: see [vendor/README.md](vendor/README.md).
