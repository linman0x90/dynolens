# How Haltech NSP files work — the numbers this app is built on

## 0. Where the code is (decompilation map)
**NSP.exe (native, x86) is only the .NET launcher.** Opened with core_target_open (sha256 b4f52bd6…)
and decompiled:
- `sub_4020e0` (0x4020e0) reads the embedded application name `NSP.dll` (string at 0x41e330),
  converts it with `MultiByteToWideChar(CP_UTF8)` and checks it against the 32-byte placeholder hash.
- `sub_4024c0` (0x4024c0) locates `hostfxr.dll` (string 0x418684), resolves
  `hostfxr_main_bundle_startupinfo` / `hostfxr_main_startupinfo` / `hostfxr_main` (0x4185cc, 0x418608,
  0x418624) and calls it to start NSP.dll.
- A search of NSP.exe's strings for hlg, HEPS, nexmap and hdef found nothing (evidence ev_478faa37…);
  none of the log, tune or encryption logic lives there.
- Ghidra pseudo-C, read one function at a time (round 3):
  - `entry` 0x40f5a0 → `___security_init_cookie` then CRT start-up `FUN_0040f412`.
  - `FUN_00402dc0` 0x402dc0 (main): logs "--- Invoked apphost [version: 9.0.14 @Commit:
    19c07820…] main = {", redirects errors, calls `FUN_004024c0`, flushes stdout/stderr.
  - `FUN_004024c0` 0x4024c0: resolves its own path, calls `FUN_004020e0`, finds `hostfxr.dll`, then
    `hostfxr_main_startupinfo` (or `hostfxr_main_bundle_startupinfo` / `hostfxr_main`) with
    "Host path", "Dotnet path", "App path"; error texts such as "The application to execute does not
    exist".
  - `FUN_004020e0` 0x4020e0: "The managed DLL bound to this executable is: '%s'" — reads the UTF-8
    name at 0x41e330 (`NSP.dll`), refuses names over 0x400 characters, and refuses the unbound
    placeholder (32-byte hash compared at 0x419214 / 0x4191f0).
  - A second string search for the CSV export's text (`%DataLog%`, `DisplayMaxMin`, `Log Source`,
    `Log Number`, `.csv`) and for `HALTECH`, `Rfc2898` and `Aes` matched only "Haltech" in the version
    resource (evidence ev_d0c5b777…). The CSV writer is NSP.dll `B.Be.B` (section 8).
  - So NSP.exe holds no values, formulas or rules this app uses; the build takes them all from
    NSP.dll (table below).

**NSP.dll (.NET 9 IL, obfuscated) holds every feature.** Decompiled with ILSpy. Its strings are
stored encrypted in `<PrivateImplementationDetails>.55B49A5E…` (byte XOR `index ^ 0xAA`); decoded,
6373 strings. Addresses below are IL method RVAs in NSP.dll (sha256 4172a00d…), class names as
obfuscated:

| Feature | Class.method | RVA |
|---|---|---|
| HEPS encrypt/decrypt (PBKDF2 + AES) | `A.r.A(Stream,string,Stream)` decrypt | 0x12bdc |
| | `A.r.A(byte[],string,Stream,byte[])` encrypt | 0x12ad0 |
| | `A.r.A(Stream)` read IV length + IV | 0x12cd4 |
| | `A.r..cctor` salt `DI` | 0x12d26 |
| HEPS magic check / wrapper | `A.S.A(byte[])` | 0x12e4c |
| | `A.S.a(string,string)` open file | 0x12f38 |
| | `A.S..cctor` (`DJ`, `Dj` IV) | 0x12f9a |
| Passwords | `A.M.A()` tune | 0xf470 |
| | `A.M.a()` definitions | 0xf520 |
| | `A.M.B()` logs | 0xf5d0 |
| | `A.M.A(byte[])` hex | 0xf42c |
| PC log writer | `C.Cm.A()` StartPCLogging (zip + header) | 0x18716c |
| | `C.Cm.A(Stream,List)` channel definitions | 0x187aa0 |
| | `C.Cm.B()` data record | 0x187df8 |
| | `C.Cm.A(uint[,],ushort)` knock trace | 0x18801c |
| Log reader / playback | `a.aC.A(ref uint,bool)` record reader | 0x6a1f4 |
| | `B.Be.A(...)` GetLogNumbersFromLogFile | 0xd5808 |
| CSV export ("CreateLegacyVersionOfLogFile") | `B.Be.B(object,DoWorkEventArgs)` | 0xdae58 |
| Tune zip (WinZip AES, Ionic.Zip) | `A.R.A(Stream,string,out Stream,string)` | 0x11d44 |
| Definition loader | `b.bV.A()` FrameworkLoader.ParseXML | 0x153654 |
| Unit table | `b.bS.C()` | 0x14651c |
| | `b.bS.D()` pressure | 0x149b1c |
| | `b.bS.e()` temperature | 0x14c1c0 |

Nothing here is copied code; it describes the behaviour, re-implemented in Rust.

## 1. Encrypted container "HEPS" (class `A.S`, `A.r`)
- Header: ASCII `HEPS` + `0x00` (5 bytes), then a little-endian int32 IV length (16), then the IV
  (NSP always writes IV `5B1EB801DB0C374653B6C7F3341E0707`, field `A.S.Dj`).
- Body: AES (256-bit key, CBC, PKCS7). Key = PBKDF2-HMAC-SHA1(password, salt `35osnfivndufue`,
  1000 iterations, 32 bytes) — `A.r.A(Stream,string,Stream)`, salt from string `bz()`.
- Passwords (`A.M.A/a/B`): `MD5(second + third+seed + "-" + first+seed + "-" + fourth+seed)` as
  upper-case hex:
  - logs (`M.B`, seed `XVLD`, words Log/Trace/Samples/Playback) → `3EEBEB31F9E48875C92EE99475B60585`
  - tunes (`M.A`, seed `Incorrect`, words Off by/Maybe/Nissian/Toyota) → `F974C0B7F6C02748249C0722B8BCAD10`
  - definitions (`M.a`, seed `Find`, words Pulses/CAM Control/6 Cylinder/Boost) → `1A07CEECFB4234FEE6F49402715BC0AE`

## 2. `.hlgzip` (class `c.cM` writer, `B.BE` reader)
Decrypted with the log password it is a ZIP holding `<name>.hlg` (the log) and
`<name>.nexS2-x-y-z.nexmap` (the tune that was in the ECU when logging started).

## 3. `.hlg` records (`c.cM.A()`, `c.cM.B()`, `B.BE` "GetLogNumbersFromLogFile")
Stream of records; `0xFF` bytes between records are padding. Each record: type byte, big-endian
uint32 total length (including these 5 bytes), payload. Low nibble = record kind, high nibble = logging
group (ECU-stored logs use groups 0–3 at different rates; PC logs use group 0).
- `x1` header (length 73): `HALTECH1`, 4 zero bytes, 32-byte serial (PC) / binary serial at offset 17
  (ECU), hour/min/sec at record offsets 49–51, year (BE16) 53–54, month 55, day 56, ECU log number
  (BE32) at 57–60.
- `x6` channel list: big-endian uint16 channel ids.
- `x9` channel definitions (or `0x0D` + BE16 group when > 16 groups), per channel:
  BE16 unit type, int8 units order, BE32 display min, BE32 display max, short name\0, long name\0,
  description\0.
- `x7` data: BE32 milliseconds, then one BE int32 raw value per channel in list order.
- `0x0A` (16011 bytes): knock trace (BE32 ms, BE16, 4×1000 BE32) — `C.Cm` 0x18801c; ignored.
- `0x0B` / `0x0C` / `0x0D`: channel list / data / definitions with a BE16 group number after the
  length, used when there are more than 16 groups (`C.Cm` 0x187aa0, `a.aC` 0x6a1f4). Supported.
- `0x02`: embedded file record (written out by the playback reader); skipped.
- Stop rule (`a.aC` 0x6a1f4): a length of 0 or 0xFFFFFFFF, or over 131072 bytes on anything other than
  x9 / 0x0D / 0x02, ends the log. The header must read `HALTECH0` or `HALTECH1`.
- Verified: decoded values equal the CSV export NSP wrote next to a test PC log
  (first rows identical), and the CSV time = header time + record ms.
- Raw values ≤ −2147483000 are status codes (no signal, open circuit…) and are shown as gaps.
- ECU-stored groups 2/3 start with a large clock offset; each group's time is counted from its own
  first sample (estimated; groups with a small offset are aligned to group 0).

## 4. Units (enum `NSP.UnitConversion.UnitType`, table in `B.BS`)
Every unit is a set of (raw, value) points; the app interpolates through them. Full table in
`src/units_table.rs`. Common ones: RPM raw=rpm; Percentage raw/10; Pressure (gauge kPa) (raw−1013)/10;
AbsPressure raw/10 kPa; Temperature (raw−2731)/10 °C; Speed raw/10 km/h; Angle raw/10 °;
AFR/lambda raw/1000; BatteryVoltage raw/1000 V; Time_us raw/1000 ms; Gear raw.
Imperial picks NSP's own alternative entries (°F, mph, psi, hp, ft·lb…).

## 5. Tune and definitions (`A.R` WinZip-AES zips, `B.BV` FrameworkLoader)
- `.nexmap` = ZIP, entry `_map`, WinZip AES-256, tune password. `_map` is XML: `MetaData`
  (SerialNumber, HDEF_MD5, Framework=product, Variant, Version hex text, ProfileName,
  ProfileDescription) and `<G id attrId>hex</G>` values.
- `.hdef` in `C:\ProgramData\Haltech\Nexus\Definitions` = HEPS with the definitions password →
  ZIP with `structure.xml` (UTF-16). The right file is the one whose MD5 equals the tune's HDEF_MD5.
- `<S id name>` settings with `<P>` properties: LongName, Description, Type (8/16/32 bits, negative =
  signed, values big-endian), Dimensions `{slices, rows, cols}`, UnitType (or `id="N:UnitType"`
  pointing at another setting), ListItem_n with `_text`. Tables: an output setting holds a `Data`
  setting and `ColumnAxis`/`RowAxis`/`SliceAxis` objects with `Count`, `Data`, `Chanel` (axis channel id).
  Verified on the base ignition table: rows = RPM axis, columns = MAP axis.

## 6. Pull finder (this app; thresholds from NSP_Dyno `server/parser.js`)
Throttle ≥ 85 % (NSP_Dyno's WOT threshold), length ≥ 1.5 s (NSP_Dyno 0.8 s; raised because the
request asks for long pulls), RPM climb ≥ 1200 (NSP_Dyno), and the gear must stay the same (the
request's "single gear"; a gear change splits the pull). Throttle dips shorter than 0.1 s are ignored
(estimated). All are adjustable in the app.

## 7. Virtual dyno (NSP_Dyno `server/dynoMath.js`, re-implemented)
Road speed v = RPM/60 / overall ratio × tyre circumference. Overall ratio = gear × final drive, or —
default here — measured per pull as the median of RPM/60·circumference / logged speed.
Steps: merge equal timestamps; drop repeated RPM < 0.08 s apart; start at the lowest RPM in the first
1.2 s (+35 RPM / 0.4 s hold); end at the max 3-point-median RPM; trim end spikes (> max(3800,
2.4×p75 slope)). Tricube LOESS fit of v(t); 50–160 evaluation points; then a 25-RPM grid.
**Changed from NSP_Dyno (round 4, the person's bumpy-curve report):** NSP_Dyno fits a straight line
(local-linear) over a full window of max(0.24 + 0.10·s, dt·(5.5 + 1.1·s)) s with ≥ 6 samples. On
Haltech logs that gives a wavy curve: a test ECU log of a real chassis-dyno run (dyno sheet: 229 hp at
7137 RPM, smooth) samples RPM at 10 Hz and its step-to-step change wanders 45–98 RPM on a steady
~620 RPM/s climb, so the slope (acceleration) of a short straight-line fit follows that noise.
This app now fits a **local quadratic** with **half-window max(0.40 + 0.15·s, dt·(3 + 1.5·s)) s**
and **≥ 8 samples** (s = smoothing, default 4 → ±1.0 s). Bumpiness (mean |2nd difference| of the
25-RPM power curve, % of peak) at default smoothing:
| Pull | NSP_Dyno method | Now |
|---|---|---|
| Dyno-run log, pull 1 (gear 4) | 0.134 % | 0.026 % |
| Dyno-run log, pull 2 (gear 4) | 0.155 % | 0.052 % |
| Road auto log, pulls 1/2/3 | 0.535 / 0.402 / 1.121 % | 0.019 / 0.015 / 0.022 % |
Power peak for the dyno-run log's pull 2 moves from a ripple at 7800 to a single crest at 7700 RPM.
- **Match a real dyno sheet:** on a chassis dyno the roller's inertia, not the car's weight, sets the
  acceleration, so the size of the numbers can't come from the log alone. Entering the sheet's peak
  sets Dyno style to Custom with factor = old factor × sheet peak / run A peak (estimated method).
Force = mass × max(0, a) + ½ ρ Cd A v² with ρ = 1.180 kg/m³. Power = F·v / 745.699872 × dyno factor
(Dynojet 1.09, Mustang 0.95, Virtual Dyno 1.00). Torque (lb·ft) = hp × 5252 / RPM. Peaks searched
between 2200 and 7800 RPM.
Vehicle defaults (2900 lb car, 170 lb occupants, 24.9 in tyre, 4.76 final, Civic-Si-style 6-speed
ratios, Cd 0.33, 21.5 sq ft) are estimated placeholders for the person to replace.

## 8. CSV export (NSP.dll `B.Be.B(object, DoWorkEventArgs)`, RVA 0xdae58)
Written with CRLF line ends, UTF-8 without BOM:
```
%DataLog%
DataLogVersion : 1.1
Software : Haltech NSP              (BM.QQ)
SoftwareVersion : 999.999.999.999
DownloadDateTime : yyyyMMdd hh:mm:ss  (export time, 12-hour clock as NSP formats it)
-- for every channel of every group, in channel-list order:
Channel : <long name>
ID : <channel id>
Type : <UnitType name>
DisplayMaxMin : <max>,<min>          (only when not both 0)
-- unknown channel: "Channel : Unknown" / "ID : 0" / "Type : Raw"
Log Source : <header byte 65>
Log Number : <header BE32 at 57>     (one line per different log number met in the file)
Log : yyyyMMdd hh:mm:ss              (first header date, 12-hour clock)
HH:mm:ss.fff,<v>,<v>,...             (one row per timestamp)
```
- Row time = first header date + record milliseconds (24-hour clock).
- A row is written when the next data record has a different timestamp. Cells hold the raw integer
  value if that channel's group was sampled at that timestamp, else stay empty. In the first row
  after a header, empty cells become `0`.
- A later header with a new log number adds a `Log :` line in the data; the rows keep the first date.
- The data record must be exactly 9 + 4×channels bytes (11 + … for 0x0C), else the export stops.
- Verified: a test PC log and a test auto log export byte-identical to the
  CSVs NSP wrote, except DownloadDateTime and one extra final row.
- Two deliberate differences from NSP: (1) NSP leaves out the last sample row; this app writes it.
  (2) NSP stops at the first timestamp that goes backwards, so for ECU-stored logs, whose groups 2/3
  carry a clock offset, its CSV holds one row (test ECU log: 1 row). This app lines the group clocks up as in
  section 3 and exports every row (same log: 585 rows).
