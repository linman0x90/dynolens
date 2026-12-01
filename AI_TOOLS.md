# Using DynoLens from AI tools and scripts

The same program that opens the window also works without one, so AI assistants and scripts can
read Haltech logs. Everything is read-only except `export_csv` (writes the CSV you name) and `repair_logs` (fixes logs in place after backing them up).

## 1. MCP server (Claude Code, Claude Desktop, Cursor, VS Code…)
`dynolens mcp` speaks the Model Context Protocol over stdin/stdout. Add it to the assistant's
MCP settings (the app's **Log info** tab shows this with the right path and a Copy button):

```json
{ "mcpServers": { "dynolens": { "command": "C:\\path\\to\\dynolens.exe", "args": ["mcp"] } } }
```
Claude Code: `claude mcp add dynolens -- "C:\path\to\dynolens.exe" mcp`

## 2. Command line (scripts, any AI with a terminal)
```
dynolens tools                                   # every tool and its JSON input schema
dynolens call <tool> "<json arguments>"          # run one tool, prints JSON
dynolens call find_pulls "{\"path\": \"C:/logs/example.hlgzip\"}"
dynolens --export-csv <log> <out.csv>            # Haltech-style CSV
```
Errors are printed as `{"error": "…"}` with exit code 1.

## Tools
| Tool | What it returns |
|---|---|
| `list_logs` | Log files in a folder (newest first) |
| `log_info` | Start time, ECU serial, log number, length, logging groups, bundled tune |
| `list_channels` | Every channel: id, name, unit, sample count, min/max (`filter`, `units`) |
| `channel_data` | Time series for channels between `start_s`/`end_s`, thinned to `max_points` |
| `channel_stats` | Min/max (with times) and mean for channels over a time range |
| `values_at` | All (or chosen) channel values at `time_s` |
| `find_pulls` | Full-throttle pulls in one gear (thresholds adjustable, `sort: "longest"`) |
| `dyno` | Peak wheel hp/torque and a curve for pull N; `vehicle` overrides; `known_peak_hp` scales to a real dyno sheet |
| `tune_info` | Tune profile, firmware, definition file, sections with counts |
| `tune_settings` | ECU settings with values in real units (`search`, `section`, paging) |
| `tune_setting` | One setting in full: description, choices, or a table with its axes |
| `folder_logs` | Logs in a folder with date and log number from the file names (`from_date`, `from_log_number`) |
| `list_checks` | The built-in check library with rules and which have a fix action |
| `run_checks` | Runs checks over a folder: failed/passed counts and failing files per check |
| `knock_threshold_table` | Builds a Knock Threshold Table from a folder's logs (average knock signal + margin) with text ready to paste into NSP |
| `check_log` | Whether Haltech NSP can open one log, and why not |
| `repair_logs` | **Changes files**: fixes logs NSP refuses, in place with backups (or `output_path` for a copy) |
| `list_backups` | Files DynoLens changed (folder or one path): backup location, when, can it be reverted |
| `revert_to_backup` | **Changes files**: puts files back from their backups (current version backed up first) |
| `export_csv` | Writes a Haltech-style CSV to `output_path` |

Conventions: `path` is the absolute path of a `.hlgzip`/`.hlg`; channels are given by id (number) or
name (exact or a unique part); times are seconds from the start of the log; `units` is `metric`
(default) or `imperial`; values the ECU marks as invalid come back as `null`.

## 3. Screen readers and UI automation
The window publishes its buttons, tabs, lists and text through Windows UI Automation
(AccessKit), so tools that read or click on-screen controls can see and use them.
Start-up options: `dynolens <log>` or `--open <log>`, `--tab graphs|pulls|dyno|tune|info`.

## 4. More command-line options
```
dynolens --repair <log> [<copy>]       # fix a log (in place with backup, or to a copy)
dynolens --check-folder <folder>       # run the built-in checks and print a summary
dynolens --revert <file>               # put a file back from its backup
dynolens --folder <folder>             # open the window on the Dashboard and check that folder
```

Any tool that changes or overwrites a file first makes (or verifies by SHA-256) a backup in a
"DynoLens backup" folder and records it in that folder's manifest.json; if it can't, nothing is changed.
