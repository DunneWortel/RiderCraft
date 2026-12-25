# RiderCraft and Rider

What Rider does, and how far RiderCraft is. How each part was checked:

- **window**: used in a real window, though not every part of the row
- **test**: automated tests without a window; how it looks is not checked
- **server**: automated test against the real language servers
- **no**: written, but not checked yet

| Job | RiderCraft | Checked |
| --- | --- | --- |
| Open solutions and projects | `.sln`, `.slnx`, project files | window, test |
| Unreal Engine projects | `.uproject`: files, modules, plugins, the engine's own files; build, rebuild, clean, run the editor or the game. C++ help from clangd, debugging with LLDB that shows Unreal's types. Link with the editor: play, pause, stop, Live Coding, Blueprints, its log. No checks of `UCLASS` and its kind, no asset files, only Development builds, no automation tests | window, test |
| Solution explorer | Yes; follows the disk | window, test |
| Files and projects | Add, rename and delete files, folders, projects and solutions; project references. Renaming a file offers to rename its type. Files are not moved by dragging | window, test |
| Edit C# with semantic colours | Yes | window |
| Razor | Completion of components, HTML and C#, errors, colours, usages, rename and formatting through Roslyn; tags are ended while typing | test, server |
| F# | Completion, errors, fixes, usages, rename and formatting through FsAutoComplete and Fantomas, downloaded when a solution has F#; far fewer refactorings than Rider's | test, server |
| XAML | For WPF and for Avalonia: completion of elements, properties, events, enum values and names from the project's assemblies, errors in the XML, go to the class; no check of names and bindings, no designer, not for WinUI; read from the real assemblies of WPF only, not yet from those of Avalonia | test |
| XML and project files | Colours, errors in the XML, completion of tags in use and of what MSBuild knows | test |
| Visual Basic | Colours only; its projects load, build and run; breakpoints can be set, but were not tried in a running program | test |
| Split editor | Any number of sides, inside each other, right or down, each resizable; tabs are dragged to another place, another side, or an edge that makes a new side; not out of the window | window, test |
| Recent files | Yes, with the last solutions in the menu | window, test |
| Live templates | C# templates with places to fill in, own ones too; no surrounding of code, no macros | window, test |
| Look | Rider's dark and light colours, its fonts and text sizes; own icons | window |
| Completion | Yes, with icons for kinds, in all languages | window, test, server |
| Completion of `override` | Yes | window, test |
| Hover, go to definition | Yes | window |
| Framework code | Decompiled by the language server, read-only | window |
| Errors while typing, problems list | Yes | window |
| Search everywhere | Types, members, files, actions with their keys, and settings, with tabs; text and Git are not searched, and there is no choice of scope | window, test, server |
| Find usages | In a tree by kind (invocation, read, write, type, `new`, attribute, `nameof` and more), project and file; places outside C# files have no kind, and there is no preview beside the list | window, test, server |
| Call hierarchy | Callers or callees of a member as a tree that opens step by step, with a jump to each call; no filters by solution or project, and the tree is used with the mouse only | window, test, server |
| Bookmarks | Marks beside the code, with numbers and descriptions, in a list; they stay with their line and are kept with the solution. No letters, no groups, and the side of the editor is not clicked to set them | window, test |
| Local history | Versions of a file, folder or the solution at saves, at outside changes to open files, before deletes, rollbacks and refactorings, with labels for builds, test runs, commits and by hand; a version is compared with the file as it is, taken back whole or change by change, and deleted files come back one by one. Kept for 5 days, files up to 4 MB. Changes from outside to files that are not open are not seen, a whole folder is not taken back at once, and there is no history of a selection | window, test |
| Scratch files | Twelve languages, kept outside the solution and shown under “Scratches and Consoles” in the explorer; made from the selection, renamed and deleted like other files; C# runs with `dotnet run` (SDK 10 or later), F# with `dotnet fsi` (no test of that). No changing of the language afterwards other than by renaming, no debugging, no consoles | window, test |
| Type hierarchy | Base types or derived types as a tree that opens step by step; types without source, such as `object`, are left out, and both ways are not shown in one tree | window, test, server |
| Rename | Whole solution, with the files named after the type; warns if it brings new errors, but not if a name silently comes to mean something else | window, test, server |
| Preview of a refactoring | All changes in one comparison, to apply or give up as a whole; from the rename window, or always by a setting | test |
| Uses of the name at the cursor | Marked in the file, with assignments in another colour | test, server |
| Solution-wide analysis | Errors, warnings and suggestions of all files, listed as Roslyn and the inspections find them; next and previous error; the count of errors in the status bar | test |
| Inspections | 28 of Rider's own beside those of Roslyn, with fixes, strengths in the settings and `ReSharper disable` comments; Rider has over a thousand | window, test |
| Code cleanup | Unneeded usings, their order, redundant code, code style and formatting, for a file, folder, project or the solution; what it does is set once, there are no profiles | test, server |
| Format file | Yes | test, server |
| Lines, comments and selections | Comment lines or blocks, repeat and move lines, select the next or every place with the same text, grow a selection by syntax (by words and lines outside C#) | test |
| Find in files | Case, whole words, regular expressions, a file mask, and the whole solution, a project or a folder; only files that belong to the solution | window, test |
| Replace in files | All matches at once, with .NET groups; not one by one | window, test |
| Quick fixes and refactorings (Alt+Enter) | What Roslyn offers, also for a whole solution; a light bulb shows where there is something | window, test, server |
| Parameter info | Yes | window, test, server |
| Go to implementation, file structure | Yes | window, test, server |
| Build, test | Through `dotnet`. Build, rebuild and clean, for the solution or a project; a tree of projects and frameworks with their problems, result and time beside the text, whose places are links. Missing: a choice of Release or platform, and leaving out projects that did not change (ReSharper Build) | window, test |
| Run | In a terminal, so programs can read keys and lines, use colours and move the cursor; several beside each other, each in a tab with stop, rerun and close; Stop asks which one; one configuration does not run twice at once, it asks to start again | window, test |
| Run configurations | One for each launch profile, and own ones with arguments, folder, environment and framework; compounds that start several together (with Debug, the first is debugged and the others run); steps before the start (build the project or the solution, run another configuration, run a program), in order, up to the first that fails. For .NET projects only | test |
| Test explorer | Tests of xUnit, NUnit, MSTest and TUnit, found in the code by their attributes; results by class, failures first; run, debug or cover from the list, the marks beside the code or the menu; by class only, no own test sessions, and no results with Microsoft.Testing.Platform | window, test, `dotnet test` |
| Files changed by other programs | Reload when the window is used again, or ask which version to keep | window, test |
| Debugger | Breakpoints with conditions and hit counts, or that print instead of stopping; stepping, run to cursor, jump to cursor, threads, calls, values and changing them, also shown in the code; watches; stops at unhandled exceptions or at all; one debugged program at a time, beside any number of running ones | window, test, .NET 8, 10 and 11 |
| C# in watches and conditions | Patterns, `switch`, ranges, tuples and the names of their parts, conversions, initializers, `u8` strings (as bytes), named and optional arguments, `ref`/`out`, extension methods and properties, assignments; LINQ and query expressions with lambdas, worked out by the debugger. Not: handing a lambda to a method of the program or `new Func<…>(…)`, `ToLookup`, adding to events, `base.` (acts like `this.`), spans, declaring variables outside patterns and `out`, `..` with a name inside a list pattern, a `{{` right before a hole of a string | test |
| Changing code while debugging | Changed methods (async, iterators, lambdas, generic ones); added methods, fields, properties, events, types and nested types; changed attributes, constants, default values and parameter names, as far as the runtime of the program says it can; also in libraries. What needs a restart is named in the status bar: changed modifiers, base types and signatures of virtual members, field types, new fields in structs, and new methods or lambdas in generic types, which crash the .NET 10 and 11 runtimes | window, test |
| Attach to process | .NET programs of this user, the solution's own first; stopping lets the program run on | window, test |
| Debugging tests | All or selected, also with Microsoft.Testing.Platform; several test programs one after another; also from the editor | window, test |
| Dependent breakpoints, remove once hit | Yes; a breakpoint can wait for another once or each time | window, test |
| Parallel stacks, memory, modules, tasks | Yes; memory counts the objects by class like Rider, and bytes can be read and changed by address or C#; symbols load from the modules list; tasks also as a graph; graphs zoom; no column for decompiled sources | window, test |
| Console of a debugged program | A terminal too | window, test |
| Terminal | Tabs with any shell of this computer, colours, mouse, selection, history; no search, split or links to files | window, test |
| Git | Commit with amend, rollback, branches, tags, merge, rebase, fetch, update, push, the log, differences, marks beside the code | window, test |
| Git: change lists, stash, blame, merging | Files in lists of their own, of which the active one is committed; stash all or some files, look into a stash, apply, pop and drop it; who changed each line, beside the code; conflicts resolved one by one. Lists hold whole files, not parts of one; a merge shows both sides in one text, not three panes to type in | test |
| Files tab | The folder as it is on disk, with the colours of version control | window, test |
| Notifications | Over the window and in a list; what appears where can be chosen | window, test |
| Debug Output | What the program writes for the debugger, and what the debugger tells of modules, symbols and threads | window, test |
| NuGet | Search, install, update and remove, for a project or all; vulnerable and deprecated ones are marked; searching one source; settings for the sources of the solution and the user, with locked up passwords; sizes and clearing of the caches; no source mapping, API keys or login plugins in the settings | window, test |
| Settings | A dialog with search for appearance, notifications, editor, font, indents, completion, hints, inspections, code cleanup, version control, builds, what happens on save, and the terminal; still fewer than Rider's, and code style has no more than indents and line separators: the rest comes from `.editorconfig` | window, test (inspections, code cleanup, code style, completion, saving and the terminal only test) |
| Saving | Takes trailing spaces off changed lines, and if wanted ends the file with a line break, reformats it or cleans it up; also by itself after some seconds; `.editorconfig` decides over the settings | test |
| Questions and unsaved files | Rider's look, inside the window; closing a tab or the window saves without asking, and asks only if a file cannot be saved; no “Don't ask again” | window, test |
| Themes, key maps | Dark, light or as the system; key maps like those of Visual Studio, IntelliJ, ReSharper and VS Code for the commands there are, with the user's own keys on top and clashes marked; Shift twice is not a key, and key maps cannot be imported | window, test |
| Code coverage | Of a run or of tests, by project, type and method, with marks beside the code; measured with Microsoft's `dotnet-coverage`, downloaded after asking. A run replaces the results or is merged into them; several files open at once (Cobertura, XML and `.coverage` of `dotnet-coverage`); export as Cobertura XML and HTML; patterns for assemblies, namespaces, types and files that count or are left out, for all solutions together. No branch coverage; a Cobertura file only knows lines, so its counts are of lines; no filter by attribute, no saved snapshots with several runs side by side | window, test: also with real files of `dotnet-coverage` |
| Profiling | The time of each method, for a program from its start or one that already runs: as a call tree or as hot spots, with or without waiting, and with a jump to the source; a strip with how busy each thread was over time, garbage collections and exceptions, where a stretch of time limits the list; saved to and opened from `.nettrace` files. By sampling only; the strip does not zoom, and shows no file, network or lock events | window, test: also with a real program |
| Memory profiling | Take Memory Snapshot… of a running .NET program (.NET 5 and later): the types on its heap with objects, bytes and what they retain, how that grew since an earlier snapshot, the objects of a type, what each holds, and what keeps it alive up to static fields, locals and handles; the names of the fields between objects and the contents of objects are not told, the class of a static field neither, types within others have only their own name, and snapshots are not saved | window, test |
| Plugins | Programs in any language that add commands, templates and lists, hear of files and builds, and change text; a marketplace that searches, installs and updates those of a list at an address of one's own, with checksums and a question; Rider's own plugins do not work, there is no public list, lists are not signed, no notice of updates, and plugins cannot draw their own windows | window, test |
| HTTP client | `.http` and `.rest` files with variables, environments, bodies from files, answers used in later requests and written to files; status, time, headers and formatted body, and a history that is kept until RiderCraft closes. Scripts before a request and for its answer are not run, `import` and `run` are not known, there is no completion, no gRPC, WebSocket or GraphQL, and no signing in with OAuth | window, test |
| Databases | SQLite, PostgreSQL, SQL Server and MySQL: a tree of schemas, tables, views, columns, keys and indexes; consoles that complete names and run the statement at the cursor or the selection; rows in pages of 500, sorted, exported as CSV or JSON; cells changed, rows added and deleted, and submitted together. A statement shows at most 10,000 rows, and only the connected database of a server is shown. No routines or triggers in the tree, no changing of tables through dialogs, no diagrams, no comparing, no parameters, no SSH tunnels, no filter over the rows, no SQL inside C# | test: SQLite against real files, PostgreSQL against a stand-in server, SQL Server and MySQL only in how values are read |
| Docker | The local engine through the `docker` command: containers, compose projects, images, volumes and networks; start, stop, restart, remove with a question, logs and a shell in the terminal; images built from Dockerfiles, compose files run; colours for Dockerfiles. No other engines or registries, no pulling or pushing, no looking inside a container (files, processes, environment), no run configurations, no debugging in containers, no shell in Windows containers, no completion in Dockerfiles | test: only with a stand-in for the `docker` command; never tried with a real engine |
| Publishing | Publish… on a project: to a folder, with configuration, framework, runtime, self-contained, single file, trimming and ReadyToRun, or as a container image to the local engine through the SDK; kept in `.pubxml` profiles, where settings that are not known stay as they are. Profiles that go to a server or registry are listed but cannot be used; no publishing to IIS, FTP, Azure or a registry, no user name or password in `.pubxml.user` | window, test: real `dotnet publish` to temporary folders, C#, Visual Basic and web projects, and a trimmed single file; publishing a container image was never run |

| Platform | State |
| --- | --- |
| Windows | Main development platform |
| Linux | Window and solution loading checked on Arch; the language servers are not |
| macOS | Not started |
