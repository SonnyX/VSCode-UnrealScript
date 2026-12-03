# Changelog

## 1.1.0

- Members after a macro (`` `EngineObj.Core.Bind(x)``) now resolve: go to definition, hover,
  references and completion work through the macro's body, including macros with arguments and
  macros that use other macros.
- Names inside macro arguments (`` `log("x" @ Foo.Bar)``) are found by references, go to definition
  and hover.
- `new(Outer) Seats[i].LightClass` resolves the member after the index.
- Diagnostics no longer depend on the order files were indexed in: which of two same-named classes
  wins, subclass lookups and the copy named by duplicate-code/drifted-copy are now stable between
  runs. timer-params no longer fires when only some subclasses' versions of the function need
  arguments.
- Names inside `` `define`` bodies resolve where they are written: go to definition, hover and
  references work in .uci files, and functions only called from a macro are no longer reported as
  unused.
- References on a macro (its `` `define`` or any `` `Name`` use) list every use, including uses in
  other macros; the MCP `references` tool does the same for `` `Name``.
- A wrong literal argument is reported once (arg-type), not also as type-mismatch.
- Go to definition on a compiler-added `<PREFIX>_MAX` enum value lands on the enum.
- MCP: tool calls no longer pay ~1.7 s for the change scan on large trees; edits to UTF-16 and
  Latin-1 files are picked up; `definition` and `find_symbol` know macros; `search_code` searches
  .uci files; symbols accept `Class.EnumValue` and `Class.Struct.Field`; a cursor past the end of an
  answer says so.

## 1.0.0

First Marketplace release.

- Native language server for UnrealScript (UE3/UDK) on Windows, Linux and macOS (x64 and arm64):
  workspace index, hover, navigation, completion, rename, refactorings, formatting, semantic
  colouring, code lens and inlay hints.
- More than 100 lint rules plus the errors UCC would report, each with an explanation and many with
  a quick fix.
- MCP server for chat agents, registered with VS Code automatically.
- Crash report viewer for crash dumps and Launch logs.
- make / make -full build tasks with compiler errors in the Problems panel.
