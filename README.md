# DynoLens

> **Alpha.** Expect rough edges; please report problems in Issues.

**See what your engine did.** DynoLens is a free, open-source desktop app for engine-management data
logs: graph every channel, find full-throttle pulls, turn a pull into a virtual dyno curve, read the
tune that was in the ECU, and export clean CSVs. Haltech
Nexus/Elite logs (`.hlgzip` / `.hlg`) are supported today.

This project is heavily inspired by:
https://github.com/ImMrTea/NSP_Dyno

## Features
- **Graphs**: every logged channel in real units (metric or imperial), stacked and linked in time.
- **Pulls**: finds wide-open-throttle runs that stay in one gear, longest first.
- **Virtual dyno**: wheel power and torque from how fast the car gains speed, smoothed for 10–20 Hz
  logs; compare two runs; match a real dyno sheet with one number.
- **ECU settings**: read-only list of the tune saved inside the log, with tables and their axes
  (uses the ECU definition files the vendor's software installs).
- **CSV export** in the same layout as the vendor's own export.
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

## How it works
[MECHANICS.md](MECHANICS.md) documents the file formats, unit conversions, pull rules and dyno maths,
with where each value comes from.

## Download
Windows: grab `dynolens-<version>-windows-x64.zip` from [Releases](https://github.com/linman0x90/dynolens/releases),
unzip, and run `dynolens.exe` (no installer). Windows may warn that the program is unsigned.

## Credits
The virtual dyno's approach (road speed from RPM and gearing, tricube LOESS smoothing, drag model,
dyno-brand factors) follows [NSP_Dyno](https://github.com/ImMrTea/NSP_Dyno), re-implemented here.

## License
MIT, see [LICENSE](LICENSE).

## Trademarks
DynoLens is an independent project, not affiliated with or endorsed by Haltech or any other ECU maker.
Brand names are used only to say which log files the app reads.
