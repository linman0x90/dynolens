# DynoLens

> **Alpha.** Expect rough edges; please report problems in Issues.

**See what your engine did.** DynoLens is a free, open-source desktop app for engine-management data
logs: graph every channel, find full-throttle pulls, turn a pull into a virtual dyno curve, read the
tune that was in the ECU, and export clean CSVs. Haltech
Nexus/Elite logs (`.hlgzip` / `.hlg`) are supported today.

This project is heavily inspired by:
https://github.com/ImMrTea/NSP_Dyno

## Features
- **Log Management**: bulk view, repair, and error checking in full folder trees containing logs.
- **Graphs**: every logged channel in real units (metric or imperial), stacked and linked in time.
- **Pulls**: finds wide-open-throttle runs that stay in one gear, longest first.
- **Virtual dyno**: wheel power and torque from how fast the car gains speed, smoothed for 10–20 Hz
  logs; compare two runs; match a real dyno sheet with one number.
- **ECU settings**: read-only list of the tune saved inside the log, with tables and their axes
  (uses the ECU definition files the vendor's software installs).
- **CSV export** in the same layout as the vendor's own export.
- **Dashboard** for a whole folder of logs: reads each log's date and log number from its file name
  (check all logs, logs from a date on, or logs from a number up), runs a library of checks
  (opens in Haltech NSP, lean at full throttle, knock, fuel/oil pressure, temperatures, over-rev,
  battery...) and shows how many logs fail each one. Add your own rule checks, and share them as JSON.
- **Repair logs Haltech NSP won't open** ("Packet read error"): ECU-stored logs stamp their slower
  channel groups with a fixed clock offset; DynoLens removes it (and fills a missing date from the
  file name).
- **Backups first, always**: before DynoLens changes or overwrites any file it makes a backup (or
  verifies an existing one by checksum) in a "DynoLens backup" folder, and refuses if it can't. Every
  changed file gets a "Revert to backup" button (Log info tab, and "Changed files" on the Dashboard).
- **Log list**: every log in the folder with its date, log number, size, pulls found, highest RPM,
  highest boost and failed checks; open it in DynoLens or in Haltech NSP from the row.
- **Knock threshold table**: averages the logged knock signal on the tune's Knock Threshold Table grid
  and suggests a table a margin (5 dB) above it, ready to copy and paste into NSP.
- **Open in NSP**: hands the log to Haltech NSP (when installed) the same way as dragging it onto NSP.
- **AI and script friendly**: a built-in MCP server (`dynolens mcp`) and a JSON command line
  (`dynolens call <tool> '<json>'`). See [AI_TOOLS.md](AI_TOOLS.md).

  <img width="1358" height="890" alt="image" src="https://github.com/user-attachments/assets/3c3f2b12-170f-44c1-b98d-e8fb3a7900fa" />


## Build
Requires Rust (the toolchain version is pinned in `rust-toolchain.toml`).
```
cargo build --release
target/release/dynolens            # opens the window
target/release/dynolens <log>      # opens a log directly
```

## Download
Windows: grab the zip for your PC from [Releases](https://github.com/linman0x90/dynolens/releases):
`dynolens-<version>-windows-x64.zip` for most PCs (Intel/AMD), or `dynolens-<version>-windows-arm64.zip`
for Windows on ARM (for example Snapdragon laptops). Unzip and run `dynolens.exe` (no installer).
Windows may warn that the program is unsigned. Checksums are in `SHA256SUMS.txt`.

Releases are built by GitHub Actions (`.github/workflows/release.yml`) when a `v*` tag is pushed.

## Credits
The virtual dyno's approach (road speed from RPM and gearing, tricube LOESS smoothing, drag model,
dyno-brand factors) follows [NSP_Dyno](https://github.com/ImMrTea/NSP_Dyno), re-implemented here.

## License
MIT, see [LICENSE](LICENSE).

## Trademarks
DynoLens is an independent project, not affiliated with or endorsed by Haltech or any other ECU maker.
Brand names are used only to say which log files the app reads.
