# RiderCraft and Rider

What Rider does, and how far RiderCraft is. How each part was checked:

- **window**: used in a real window
- **test**: automated tests without a window; how it looks is not checked
- **server**: automated test against the real C# language server
- **no**: written, but not checked yet

| Job | RiderCraft | Checked |
| --- | --- | --- |
| Open solutions and projects | `.sln`, `.slnx`, project files | window, test |
| Solution explorer | Yes; follows the disk | window, test |
| Edit C# with semantic colours | Yes | window |
| Completion | Yes; no icons for kinds | window |
| Completion of `override` | Yes | no |
| Hover, go to definition | Yes | window |
| Framework code | Decompiled by the language server, read-only | no |
| Errors while typing, problems list | Yes | window |
| Search everywhere | Types, members and files; no actions or settings | test, server |
| Find usages | Yes; not grouped by kind of use | test, server |
| Rename | Whole solution; no conflict warning, does not rename the file | test, server |
| Format file | Yes | test, server |
| Find in files | Case, whole words, regular expressions; no file mask | test |
| Replace in files | All matches at once, with .NET groups; not one by one | test |
| Quick fixes and refactorings (Alt+Enter) | What Roslyn offers, also for a whole solution; no preview, no light bulb; cannot rename or move files | test, server |
| Parameter info | Yes | test, server |
| Go to implementation, file structure | Yes | test, server |
| Build, run, test | Through `dotnet`, as text output | window |
| Test explorer | Results by class, failures first, run failed or selected again; tests are listed only after a run, not run from the editor; text output only with Microsoft.Testing.Platform | test, `dotnet test` |
| Files changed by other programs | Reload, or ask which version to keep | test |
| Debugger | Missing | |
| Terminal | Missing | |
| Git | Missing | |
| NuGet | Missing | |
| Settings, themes, key maps | Missing | |
| Plugins | Not planned | |

| Platform | State |
| --- | --- |
| Windows | Main development platform |
| Linux | Window and solution loading checked on Arch; the language server is not |
| macOS | Not started |
