# uc-mcp

The UnrealScript language server's code understanding as an MCP server for agents (any client
that speaks MCP over stdio: VS Code agent mode, Claude Desktop, Claude Code, Cursor, ...). It links
the same crates as `uc-lsp` (uc-syntax, uc-sema, uc-crash), so every rule and lookup is the one
the editor shows.

The VS Code extension registers it automatically; this page is for using it from other clients.

## Build

    cargo build --release -p uc-mcp

## Configure a client

Most clients take a JSON entry like this (`.mcp.json`, `claude_desktop_config.json`, ...):

```json
{
  "mcpServers": {
    "unrealscript": {
      "command": "C:\\Tools\\uc-mcp.exe",
      "args": ["--src", "C:\\UDK\\Development\\Src"]
    }
  }
}
```

- `--src` can be given more than once (several source trees). The Config and Localization
  folders next to each `Src` are loaded too, for the ini and int checks.
- `--conventions <file>` serves your project's own code rules as `uc://conventions`.

Indexing 7,000 files takes under a second; files changed on disk are picked up on the next call.

## Tools

Symbols are written `Class`, `Class.Member` or `Class:State.Function`; locations come back as
`Package/Classes/File.uc:LINE` relative to the source root. Answers are about 4,000 characters;
`limit` and `cursor` page through longer ones.

| Group | Tools |
| --- | --- |
| Find and navigate | find_symbol, definition, references, callers, callees, overrides, hierarchy, search_code |
| Understand a class | class_outline, member, replication, states, defaults, writers |
| Check code | diagnostics, explain_rule, check_snippet, lint_report |
| Analyses | attack_surface, tick_cost, clones |
| Crashes | crash_report, log_script_warnings |

Resources: `uc://rules`, `uc://packages`, `uc://conventions`, `uc://class/{name}`,
`uc://file/{path}#L10-40`.

Prompts: `uc-triage-crash`, `uc-review`, `uc-explain`, `uc-port`.

All tools only read. `check_snippet` lints text in memory and never writes to disk.
