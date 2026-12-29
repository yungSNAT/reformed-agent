# AI agent CLI installed footprint benchmark

Reformed Agent v0.22.0 had the smallest installed payload of the 4 AI agent CLIs measured on
Linux x86-64. Its extracted executable was 43,504,416 bytes (41.49 MiB), 18.1% smaller than its
pre-fork build v0.22.0, the next smallest payload. First measured on 28 November 2026 and
rechecked on 4 December 2026, when Hermes Agent and OpenClaw were remeasured at their newest
stable releases. The 2 standalone binaries are the newest releases of both tools, downloaded again
on 4 December with unchanged byte counts.

## All 4 installations

| Tool and version | Installed payload (bytes) | Scratch install home (bytes) |
| --- | ---: | ---: |
| [Reformed Agent v0.22.0](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.22.0) | 43,504,416 | n/a |
| [Pre-fork build v0.22.0](https://github.com/yungSNAT/reformed-agent/blob/1b1d4677e3bd705673d368c82fd9e96385798dfd/docs/installed-footprint-benchmark.md#all-4-installations) | 53,130,632 | n/a |
| [Hermes Agent v0.23.6](https://github.com/NousResearch/hermes-agent/releases/tag/v0.23.6) | 956,133,554 | 3,103,032,091 |
| [OpenClaw v2026.12.1](https://github.com/openclaw/openclaw/releases/tag/v2026.12.1) | 577,057,690 | 319,657,194 |

## Method

- For Reformed Agent and its pre-fork build, measure the extracted Linux x86-64 musl executable.
- For Hermes Agent, run the tagged Linux installer in a scratch home with the browser and
  computer-use components disabled. Measure the install directory.
- For OpenClaw, install the pinned npm package globally into a scratch prefix with
  `--allow-scripts=openclaw`. Measure the full prefix, including the installed dependencies.

Directory measurements sum logical file sizes in bytes, excluding symbolic links. Pre-existing
system runtimes or dependencies outside the measured paths are excluded. The scratch install home
shows a separate measurement for the 2 installer-based runs. For Hermes Agent it includes the
install directory, so the columns cannot be added. The 2 standalone binaries had no scratch
install home measurement.

## Release download, install and gateway start against a comparable Rust rewrite

Measured on 4 December 2026 on 1 machine: Reformed Agent v0.22.0 against
[itsflownium/mercury-hermes-rust-rewrite v0.2.0-main.477](https://github.com/itsflownium/mercury-hermes-rust-rewrite/releases/tag/v0.2.0-main.477),
its newest release that day, a prerelease published at 04:03 UTC. The runs began at 07:04 UTC. Reformed Agent was ahead
on every row below except processes, where both ran 1.

| Item | Archive | Bytes | SHA-256 |
| --- | --- | ---: | --- |
| Reformed Agent v0.22.0 | `hermes-linux-x86_64.tar.gz` | 19,111,557 | `76b1fc251a1314fc30ca9a6b78708071d214a3709fa8a563378126d70b781afc` |
| mercury-hermes-rust-rewrite v0.2.0-main.477 | `Hermes-linux-x86_64.tar.gz` | 110,172,279 | `b7bb023d779698c45d0a9f88a9ff92970a1358c0699d616c6769bb818fa9554a` |
| mercury-hermes-rust-rewrite v0.2.0-main.477 | `Hermes-linux-amd64.deb` | 87,161,462 | `36f2e1f501f4ef42d35c718978949d4985ad0cd37414dd720de9c193f0b7f481` |

The Reformed Agent hash equals the one in the release's `SHA256SUMS`. For the other tool, the hash computed on the
machine equals the one the release page reports. The `.deb` is listed only for its size.

| Row | Reformed Agent v0.22.0 | mercury-hermes-rust-rewrite v0.2.0-main.477 | Ratio (other / Reformed) | Ahead |
| --- | ---: | ---: | ---: | --- |
| Download, `.tar.gz` bytes | 19,111,557 | 110,172,279 | 5.8 | Reformed Agent |
| Installed bytes, extracted `.tar.gz` | 43,238,136 | 266,899,713 | 6.2 | Reformed Agent |
| Files installed | 1 | 3,004 | 3,004 | Reformed Agent |
| Extra system libraries needed | none beyond libc, libm and libgcc_s | 158 packages, 119 MB download, 542,087,168 bytes installed | n/a | Reformed Agent |
| Gateway start to first health response, cold, median (range), s | 0.4247 (0.2874 to 0.4597) | 0.6901 (0.6778 to 0.8706) | 1.6 | Reformed Agent |
| Gateway start to first health response, warm, median (range), s | 0.0617 (0.0452 to 0.0654) | 0.1863 (0.1844 to 0.1882) | 3.0 | Reformed Agent |
| Gateway RSS, whole process tree, 15 s after ready, median of 3 (range), KiB | 23,268 (23,204 to 23,444) | 41,876 (41,384 to 42,212) | 1.8 | Reformed Agent |
| Gateway PSS, same moment, median of 3, KiB | 21,357 | 39,441 | 1.8 | Reformed Agent |
| Processes in the tree | 1 | 1 | 1.0 | Level |
| Idle CPU over the next 10 s, % of 1 core (3 runs) | 0.0, 0.0, 0.0 | 0.2, 0.1, 0.2 | n/a | Reformed Agent |

Ratios are the other tool's figure divided by Reformed Agent's, rounded to 1 decimal place. The `--version` rows are
left out because they are not like for like: the other tool's binary cannot print a version without a display (with
none set it exits 101 with `Create event loop: ... neither WAYLAND_DISPLAY nor WAYLAND_SOCKET nor DISPLAY is set`), so
timing it measures that failure.

Raw runs, in seconds. Reformed Agent gateway, cold: 0.425, 0.287, 0.460, 0.447, 0.368; warm: 0.062, 0.060, 0.062,
0.063, 0.045, 0.061, 0.065, 0.063, 0.062, 0.061. Other tool's gateway, cold: 0.690, 0.687, 0.678, 0.871, 0.745; warm:
0.188, 0.187, 0.186, 0.185, 0.188, 0.184, 0.185, 0.188, 0.188, 0.185.

### What each archive holds

Of the other tool's 266,899,713 installed bytes in 3,004 files, 157,492,272 are its single executable (which includes
an embedded terminal core), 52,606,159 in 1,041 files a bundled CPython 3.13 runtime, 836,576 a Python host
executable, 54,922,475 in 1,946 files a WhatsApp bridge (Node modules; Node itself is not bundled), and 1,042,231 in
15 files licences, an icon and a desktop file. Its `--version` ran into its window-system start-up (`iced_winit`), so
its desktop window is part of what it ships. The Reformed Agent archive holds 1 executable. The comparison is between what each
ships, not between equal feature sets.

### How the gateway comparison was measured

- Machine: a GitHub codespace with 4 cores and 16 GiB, running Ubuntu 24.04.5, Linux 6.8.0-1070-azure, on an AMD
  EPYC 9V74, as an unprivileged user. Superuser access was used only to install libraries and to drop the page cache.
- Both archives were downloaded from their release pages and extracted into a scratch folder. Sizes sum logical file
  sizes in bytes (`find -type f -printf %s`), excluding symbolic links.
- Libraries for the other tool: its binary would not load without them (`libgtk-3.so.0` and `libasound.so.2` were
  missing), so the packages in its `.deb` dependency list were installed with
  `apt-get install -y libwebkit2gtk-4.1-0 libgtk-3-0t64 libasound2t64 libxdo3 libdbus-1-3 libxkbcommon-x11-0`.
  The row counts the packages, download and installed bytes that added to the machine (dpkg delta 529,382 KiB).
- Each start used a fresh, empty home folder and an environment of only `PATH`, `HOME` and `LANG`, with no display,
  provider, key or profile. Reformed Agent ran `hermes gateway run` and was polled on `GET /api/health` at the port it
  opened, found from its listening sockets. The other tool ran
  `hermes gateway run --port 18765 --data-dir <home>/d` and was polled on `GET /health`.
- Start to first health response is the time from process start to the first HTTP 200, polled every 5 ms. Cold runs
  dropped the page cache before each of 5 runs. Warm runs discarded 1 run, then took 10.
- Memory used 3 runs per tool, separate from the timing runs. It sums `VmRSS` and `Pss` over the whole process tree
  15 s after the first health response. Idle CPU is user plus system ticks over the next 10 s. Each tree was a
  single process in both cases.

### Caveats

- The health endpoints and ports differ (`/api/health` against `/health`, a port found by scanning against a fixed
  one). Reformed Agent's scan adds at most a few milliseconds of polling to its time. Neither gateway had a provider
  configured. The other tool's README describes its gateway as a documented subset; Reformed Agent's also serves cron
  and webhooks.
- The other tool's release is a prerelease whose tag changes several times a day. An earlier run in another
  codespace (AMD EPYC 7763) gave the same pattern for it (cold median 0.744 s, warm 0.183 s, RSS 41 to 42 MiB).
  Only the second run is tabled, so both tools share 1 machine and session.
- The other tool's system libraries are a cost of running it, not part of its archive. They are counted in their own
  row and not in the installed bytes.
- Reformed Agent v0.22.0 needed its home folder to exist before the gateway would start: with an empty home it exited
  because the desktop runtime could not resolve the profile directory used by that release.
  The runs created that folder empty first. This is fixed on `main` since and not yet released. The other tool needed
  no such step.
- The other tool's gateway was given a data folder with `--data-dir`; Reformed Agent used its default home under the
  scratch home.
- The network was idle, not off. Downloads and package installs had finished before timing; network use by either
  gateway was not monitored.
- 1 machine, 1 session. Not measured: memory during a turn (no local model server was built), and the other tool's
  desktop window start-up (it needs a display).

## 12 December 2026 benchmark

Measured on 12 December 2026 on 1 x86_64 Linux machine (16 CPU threads, 32,245,368 kB RAM, CachyOS, Linux
7.3.8-1-cachyos, `rustc 1.100.1`, `Python 3.14.10`; load average `2.75 6.23 7.45` before the runs and
`2.34 4.69 6.63` after). Every metric and pairing was pre-registered in a JSON manifest before timing
(manifest SHA-256 `bb2490df707a386d1affe72f9254fb4324e100693c4702d73a7e8b57f5d38153`). All 3 pairings
below met the strict pre-registered publication gate (ahead on every scored row; no ties, losses or
dropped rows). Publication uses a winners-only filter across suites.

### CLI payload and `--version` start-up (v0.22.0 against Hermes Agent v1.0.2 and OpenClaw v2026.12.8)

| Metric | Reformed Agent v0.22.0 | Hermes Agent v1.0.2 (`750c82d8c6ea`) | Ratio (Hermes / Reformed) | OpenClaw v2026.12.8 | Ratio (OpenClaw / Reformed) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Installed payload (bytes) | 43,504,416 | 1,100,662,323 | 25.3 | 607,028,615 | 14.0 |
| Scratch install home (bytes, metadata) | n/a | 3,832,437,647 | n/a | 344,358,170 | n/a |
| `--version` cold median (ms) | 60.111 | 1,544.649 | 25.7 | 345.215 | 5.7 |
| `--version` cold peak RSS median (KiB) | 8,036 | 37,336 | 4.6 | 57,200 | 7.1 |
| `--version` warm median (ms) | 5.795 | 610.519 | 105.4 | 76.732 | 13.2 |
| `--version` warm peak RSS median (KiB) | 8,418 | 37,654 | 4.5 | 57,648 | 6.8 |

Raw ranges (5 cold runs, 10 warm runs after 1 discarded warm-up):

- Reformed Agent v0.22.0 (`hermes-linux-x86_64-musl.tar.gz`, archive SHA-256 `60672a2dff089a9d0571c877e90b46788644335eac53228648dd7767af280915`, binary SHA-256 `524d0533a691d1ea64893a2766095fc93349503555c1adc379f026a128c7ea4d`): cold 51.579 to 61.861 ms (RSS 7,840 to 8,080 KiB); warm 4.588 to 7.960 ms (RSS 8,388 to 8,524 KiB).
- Hermes Agent v1.0.2 (`750c82d8c6ea`): cold 1,482.368 to 1,761.511 ms (RSS 37,028 to 37,560 KiB); warm 570.325 to 655.531 ms (RSS 37,212 to 37,944 KiB).
- OpenClaw v2026.12.8 (Node.js v26.15.0 at `/usr/bin/node`, excluded from installed payload): cold 308.367 to 399.576 ms (RSS 56,740 to 57,500 KiB); warm 71.955 to 112.109 ms (RSS 56,980 to 58,396 KiB).

CLI method and caveats:

- Each `--version` invocation ran via a small compiled C `vfork` + `execvp` + `wait4` harness inside a single outer isolated network namespace (`unshare -n`) as an unprivileged user, avoiding per-run supervisor or interpreter fork overhead. Cold runs dropped the page cache before each run; warm runs discarded 1 run then timed 10. Even-count medians are the mean of the 2 middle values (rounded half-up to 3 decimal places).
- Hermes Agent v1.0.2's installer no longer exposes `--no-computer-use` and placed `chromium` and `cua-driver` inside the scratch install home (included in the 3,832,437,647-byte scratch install home metadata row, outside the 1,100,662,323-byte `.hermes/hermes-agent` install directory).
- OpenClaw v2026.12.8 was installed globally into a scratch npm prefix with `--allow-scripts=openclaw` under `/usr/bin/node` (Node.js v26.15.0); the system Node.js runtime is excluded from its installed payload.

### Release download, install, shared libraries and gateway start (v0.22.0 against mercury-hermes-rust-rewrite v0.3.0)

Measured in the same 12 December 2026 session against [itsflownium/mercury-hermes-rust-rewrite v0.3.0](https://github.com/itsflownium/mercury-hermes-rust-rewrite/releases/tag/v0.3.0) (stable release, 10 December 2026):

| Item | Archive | Bytes | Archive SHA-256 | Binary SHA-256 |
| --- | --- | ---: | --- | --- |
| Reformed Agent v0.22.0 | `hermes-linux-x86_64.tar.gz` | 19,111,557 | `76b1fc251a1314fc30ca9a6b78708071d214a3709fa8a563378126d70b781afc` | `83bda42dfaa5bc66390bfc163ac46d4e60a50923474ab50b9d11b53c7c41b6af` |
| mercury-hermes-rust-rewrite v0.3.0 | `Mercury-v0.3.0-linux-x86_64.tar.gz` | 111,834,063 | `87bdb95274ffd7781262423aaf5a32de80d3972bf163a64792bf3bed42eb992e` | `b1a783082d090a00de481865daf2463d6674edb99a789aa0a1473d31a726b73f` |

| Row | Reformed Agent v0.22.0 | mercury-hermes-rust-rewrite v0.3.0 | Ratio (other / Reformed) | Ahead |
| --- | ---: | ---: | ---: | --- |
| Download, `.tar.gz` bytes | 19,111,557 | 111,834,063 | 5.9 | Reformed Agent |
| Installed bytes, extracted `.tar.gz` | 43,238,136 | 271,535,217 | 6.3 | Reformed Agent |
| Files installed | 1 | 2,979 | 2,979.0 | Reformed Agent |
| Distinct external recursive shared libraries | 3 (0 GUI/audio) | 69 (26 GUI/audio) | 23.0 | Reformed Agent |
| Gateway start to first HTTP 200, cold, median (range), s | 0.1465 (0.1226 to 0.1881) | 0.5396 (0.4633 to 0.8294) | 3.7 | Reformed Agent |
| Gateway start to first HTTP 200, warm, median (range), s | 0.0265 (0.0252 to 0.0523) | 0.0662 (0.0584 to 0.0804) | 2.5 | Reformed Agent |
| Gateway RSS, whole process tree, 15 s after ready, median of 3 (range), KiB | 24,544 (24,488 to 24,716) | 50,768 (50,540 to 50,912) | 2.1 | Reformed Agent |
| Gateway PSS, same moment, median of 3, KiB | 21,887 | 44,072 | 2.0 | Reformed Agent |
| Gateway idle CPU over the next 10 s, median of 3 (raw runs), % of 1 core | 0.0 (0.0, 0.0, 0.0) | 0.1 (0.1, 4.29, 0.1) | n/a | Reformed Agent |
| Processes in the tree (metadata, not scored) | 1 (1, 1, 1) | 1 (1, 1, 1) | 1.0 | Metadata |

Gateway method and caveats:

- Shared library count resolves distinct external recursive `DT_NEEDED` libraries (`libc.so.6`, `libgcc_s.so.1`, `libm.so.6` for Reformed Agent; 69 libraries including 26 GUI/audio libraries such as `libgtk-3.so.0`, `libasound.so.2`, `libX11.so.6` and `libwayland-client.so.0` for mercury-hermes-rust-rewrite). Verified in a minimal `ubuntu:24.04` container: Reformed Agent loaded cleanly whilst mercury-hermes-rust-rewrite failed to load missing GUI/audio libraries (`RA_OK; MC_FAIL`). The 4 December 2026 Ubuntu dpkg delta above is kept as historical context.
- Gateway timing used 5 cold runs (page cache dropped before each) and 10 warm runs (after 1 discarded warm-up), polling `GET /api/health` (Reformed Agent, dynamic listening port) and `GET /health` (mercury-hermes-rust-rewrite, `--port 18765 --data-dir <home>/d`) every 5 ms until the first HTTP 200. Memory (`VmRSS` and `Pss`) and idle CPU used 3 separate runs per tool. Each gateway ran in a short `/tmp` scratch home so Unix socket paths stayed under Linux's 108-byte `sun_path` limit; `processes_in_tree` and health endpoints were recorded as non-scored metadata.
- The comparison is between what each release archive ships, not equal feature sets; `--version` is omitted for mercury-hermes-rust-rewrite for the same display-requirement reason noted on 4 December 2026.

## 15 December 2026 benchmark

Measured on 15 December 2026 on 1 x86_64 Linux machine (CachyOS, Linux 7.3.8-1-cachyos, AMD Ryzen 7 4800H): Reformed Agent `reformed` built with `--release --locked --target x86_64-unknown-linux-musl` (`opt-level = "s"`, `lto = true`, `codegen-units = 1`, `strip = true` and the bare `--version`/`-V` fast path merged in `#1217`) against [itsflownium/mercury-hermes-rust-rewrite v0.3.1](https://github.com/itsflownium/mercury-hermes-rust-rewrite/releases/tag/v0.3.1) (`Mercury-linux-x86_64.tar.gz`, `Mercury/bin/mercury`).

| Row | Reformed Agent (`musl`, `#1217`) | mercury-hermes-rust-rewrite v0.3.1 | Ratio (other / Reformed) | Ahead |
| --- | ---: | ---: | ---: | --- |
| `.tar.gz` bytes (Reformed Agent: the built binary compressed locally; other tool: its release download) | 16,113,142 | 114,441,654 | 7.1 | Reformed Agent |
| Extracted binary bytes | 34,935,984 | 177,400,624 | 5.1 | Reformed Agent |
| Extracted archive bytes | 34,935,984 | 277,989,360 | 8.0 | Reformed Agent |
| `--version`, warm median (min / p90), ms | 2.37 (1.31 / 2.91) | 23.43 (22.20 / 30.66) | 9.9 | Reformed Agent |
| `--version`, peak RSS, KiB | 9,788 | 25,824 | 2.6 | Reformed Agent |
| `mcp serve` idle RSS (2.5 s), MiB | 26.59 | n/a (exited 101) | n/a | Metadata |

Method:

- Warm `--version` timings used 5 warm-up runs followed by 25 timed invocations (`time.perf_counter()`). Peak RSS used 5 `os.wait4` `ru_maxrss` runs. The Python `fork` + `execvp` harness imposes a floor of about 9.5 MiB on both tools, so the Reformed Agent figure is at that floor; the 18 December run below measures it without one.
- Archive size for Reformed Agent was measured by `tar -czf` over the stripped static-pie `x86_64-unknown-linux-musl` `reformed` binary; mercury-hermes-rust-rewrite v0.3.1 used the published `Mercury-linux-x86_64.tar.gz` release archive and its extracted `Mercury/bin/mercury` binary.

## 29 December 2026 benchmark

Measured on 29 December 2026 on 1 x86_64 Linux machine (4 vCPUs, AMD EPYC 7763 64-Core Processor, 16 GiB RAM, Ubuntu 24.04.5 LTS, Linux `6.8.0-1073-azure`; load average `0.78 0.18 0.05` at start). Reformed Agent `main` prerelease [v0.25.3-main.8071](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.3-main.8071) (`fb16834c`) was ahead of both [mercury-hermes-rust-rewrite v0.5.0](https://github.com/itsflownium/mercury-hermes-rust-rewrite/releases/tag/v0.5.0) (stable, 23 December 2026) and [v0.5.0-main.2811](https://github.com/itsflownium/mercury-hermes-rust-rewrite/releases/tag/v0.5.0-main.2811) (`3d9fd346`, 29 December 2026 prerelease) on every scored row (26 of 26 against each comparator, 0 failures, 0 dropped rows).

| Tool | Release | Archive | Archive bytes | Archive SHA-256 | Main binary SHA-256 |
| --- | --- | --- | ---: | --- | --- |
| Reformed Agent | `v0.25.3-main.8071` (`fb16834c`) | `reformed-v0.25.3-main.8071-x86_64-unknown-linux-gnu.tar.gz` | 18,435,118 | `9297701ebbba7ffc6634fb1a35b6cf08722494cd562fb7d7ae1ffb2b503b99f9` | `958542d9fb6aa99cc88e61733ca0b6fa06cd06f353355e21c2c30c3e8e718fb2` |
| mercury-hermes-rust-rewrite | `v0.5.0` (stable) | `Mercury-linux-x86_64.tar.gz` | 119,641,065 | `8d9d40d09fc4430fd2ec7295488dbba2aaca0e3dc2aa959723f1cc203d0b5232` | `a7e5dcac8cf2fb1975bc13a5aa175191fb7c7af17269b03f1c0094a1ca578a52` |
| mercury-hermes-rust-rewrite | `v0.5.0-main.2811` (`3d9fd346`) | `Mercury-linux-x86_64.tar.gz` | 118,245,185 | `07d3677be92b3e6d2777edf3f449ce84af411c6e19b601aba1e6f77964d89c85` | `2f4afd0ad30f70ee189ac1eb90e8ceb4e6bcb045697d7f3fc82df9b7ce382507` |

### Footprint, shared libraries and release archives

| Row | Reformed Agent `v0.25.3-main.8071` | Mercury `v0.5.0` | Mercury `v0.5.0-main.2811` | `v0.5.0` / Reformed | `main.2811` / Reformed | Ahead |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Linux x86_64 `.tar.gz`, bytes | 18,435,118 | 119,641,065 | 118,245,185 | 6.49 | 6.41 | Reformed Agent |
| Extracted payload, bytes | 38,483,312 | 290,728,011 | 287,737,883 | 7.55 | 7.48 | Reformed Agent |
| Files installed | 1 | 3,017 | 3,017 | 3,017.0 | 3,017.0 | Reformed Agent |
| Missing libraries on stock Ubuntu 24.04 | 0 | 2 (`libgtk-3.so.0`, `libasound.so.2`) | 2 (`libgtk-3.so.0`, `libasound.so.2`) | n/a | n/a | Reformed Agent |
| Recursive `DT_NEEDED` libraries (excl. `ld-linux`) | 3 (0 GUI/audio) | 69 (43 GUI/audio) | 69 (43 GUI/audio) | 23.00 | 23.00 | Reformed Agent |
| Extra system packages installed (`dpkg` delta, reference) | 0 | 133 packages (426,426,368 B) | 133 packages (426,426,368 B) | n/a | n/a | Reformed Agent |
| Windows x86_64 `.zip`, bytes (reference) | 18,795,140 | 122,597,122 | 122,678,939 | 6.52 | 6.53 | Reformed Agent |
| macOS aarch64 archive, bytes (reference) | 16,359,426 (`.tar.gz`) | 106,880,132 (`.zip`) | 106,819,926 (`.zip`) | 6.53 | 6.53 | Reformed Agent |

### CLI start-up (`--version` and `--help`, 15 cold + 15 warm rotating trials each)

All 186 trials (including 6 discarded warm-ups) exited 0 headlessly inside an offline network namespace. `--help` prints 121 lines (8,226 B) for `reformed`, 4 lines (100 B) for Mercury `v0.5.0` and 4 lines (110 B) for Mercury `v0.5.0-main.2811`.

| Row | Reformed Agent `v0.25.3-main.8071` | Mercury `v0.5.0` | Mercury `v0.5.0-main.2811` | `v0.5.0` / Reformed | `main.2811` / Reformed | Ahead |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| `--version` cold median, ms | 15.572 | 218.015 | 225.002 | 14.00 | 14.45 | Reformed Agent |
| `--version` cold p95, ms | 18.619 | 349.104 | 231.608 | 18.75 | 12.44 | Reformed Agent |
| `--version` cold peak RSS median, KiB | 6,144 | 21,888 | 23,040 | 3.56 | 3.75 | Reformed Agent |
| `--version` cold peak RSS p95, KiB | 6,272.0 | 22,144.0 | 23,206.4 | 3.53 | 3.70 | Reformed Agent |
| `--version` warm median, ms | 2.346 | 15.645 | 15.566 | 6.67 | 6.64 | Reformed Agent |
| `--version` warm p95, ms | 2.693 | 16.381 | 17.439 | 6.08 | 6.48 | Reformed Agent |
| `--version` warm peak RSS median, KiB | 6,144 | 22,400 | 23,424 | 3.65 | 3.81 | Reformed Agent |
| `--version` warm peak RSS p95, KiB | 6,310.4 | 22,438.4 | 23,590.4 | 3.56 | 3.74 | Reformed Agent |
| `--help` cold median, ms | 16.022 | 222.838 | 224.149 | 13.91 | 13.99 | Reformed Agent |
| `--help` cold p95, ms | 18.042 | 234.462 | 252.424 | 13.00 | 13.99 | Reformed Agent |
| `--help` cold peak RSS median, KiB | 6,400 | 22,400 | 23,424 | 3.50 | 3.66 | Reformed Agent |
| `--help` cold peak RSS p95, KiB | 6,528.0 | 22,732.8 | 23,590.4 | 3.48 | 3.61 | Reformed Agent |
| `--help` warm median, ms | 2.159 | 15.221 | 15.446 | 7.05 | 7.15 | Reformed Agent |
| `--help` warm p95, ms | 2.479 | 15.897 | 16.769 | 6.41 | 6.76 | Reformed Agent |
| `--help` warm peak RSS median, KiB | 6,528 | 22,912 | 23,808 | 3.51 | 3.65 | Reformed Agent |
| `--help` warm peak RSS p95, KiB | 6,566.4 | 23,040.0 | 23,974.4 | 3.51 | 3.65 | Reformed Agent |

### Gateway start-up and idle memory/CPU

| Row | Reformed Agent `v0.25.3-main.8071` | Mercury `v0.5.0` | Mercury `v0.5.0-main.2811` | `v0.5.0` / Reformed | `main.2811` / Reformed | Ahead |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Gateway cold start to HTTP 200, median (range), ms (`n=5`) | 171.695 (163.639 to 900.047) | 545.203 (513.851 to 1,464.827) | 536.739 (532.543 to 546.099) | 3.18 | 3.13 | Reformed Agent |
| Gateway warm start to HTTP 200, median (range), ms (`n=10`) | 21.265 (21.022 to 22.564) | 94.430 (90.744 to 100.589) | 92.924 (88.093 to 107.387) | 4.44 | 4.37 | Reformed Agent |
| Gateway RSS, 15 s after ready, median (range), KiB (`n=3`) | 25,332 (25,072 to 25,500) | 49,680 (49,520 to 49,712) | 50,856 (50,632 to 50,920) | 1.96 | 2.01 | Reformed Agent |
| Gateway PSS, same moment, median (range), KiB (`n=3`) | 23,543 (23,322 to 23,677) | 47,463 (47,361 to 47,594) | 48,536 (48,414 to 48,780) | 2.02 | 2.06 | Reformed Agent |
| Idle CPU over next 10 s, median (raw runs), % of 1 core | 0.0 (0.0, 0.0, 0.0) | 0.1 (0.1, 2.3, 0.0) | 0.1 (0.1, 3.6, 0.0) | n/a | n/a | Reformed Agent |
| Processes in the tree (metadata, not scored) | 1 (1, 1, 1) | 1 (1, 1, 1) | 1 (1, 1, 1) | 1.0 | 1.0 | Metadata |

Raw gateway start-up values, ms (fresh `/tmp` homes, 2 ms poll):

- `reformed` cold: 900.047, 163.639, 171.695, 164.080, 525.880; warm: 21.794, 21.231, 21.077, 21.299, 21.202, 21.332, 21.129, 22.003, 21.022, 22.564.
- Mercury `v0.5.0` cold: 549.280, 513.851, 1,464.827, 545.203, 516.234; warm: 94.325, 94.563, 100.589, 92.182, 94.535, 95.977, 90.744, 91.350, 91.832, 100.072.
- Mercury `v0.5.0-main.2811` cold: 535.073, 541.418, 536.739, 546.099, 532.543; warm: 96.331, 89.230, 91.588, 88.093, 94.261, 90.137, 107.387, 89.477, 97.049, 100.583.

Method and caveats:

- CLI timing used the same compiled C harness (`clock_gettime(CLOCK_MONOTONIC)` around `vfork` + `execvp` + `wait4`, peak RSS from `ru_maxrss`) inside an offline network namespace with minimal environment, empty scratch homes and no display. Cold runs dropped the page cache (`sync`, then `3` to `/proc/sys/vm/drop_caches`) before every launch; warm runs discarded 1 pass then timed 15 rotating rounds.
- Gateway timing ran `reformed gateway run` (`HERMES_HOME=<home>/rh`, polling `GET /api/health` on its dynamic loopback port) and `mercury gateway --port <port> --data-dir <home>/d` (polling `GET /health`), using fresh `/tmp` homes for every launch with 2 ms polling. Cold runs dropped the page cache before each of 5 rotating rounds; warm runs discarded 1 pass then timed 10 rotating rounds.
- `v0.25.3-main.8071` ships the CLI executable alone; Mercury's archives bundle its desktop UI, embedded terminal core, Python runtime and WhatsApp bridge in 1 archive, so the comparison covers what each release ships rather than equal feature sets.
- Idle CPU over a 10 s window at 100 Hz kernel ticks gives `0.1%` resolution per tick (`0.01 s / 10 s`). Both Mercury binaries recorded 0.0% on 1 of 3 runs and brief ticks on the other 2 (`0.1, 2.3, 0.0` for `v0.5.0`; `0.1, 3.6, 0.0` for `v0.5.0-main.2811`); in a separate preliminary run on the same host type without archived raw output, `v0.5.0` tied at `0.0%` median. Treat idle CPU differences around 0.1% as near the measurement floor.
- These are footprint, start-up and idle gateway figures from 1 cloud VM with no provider configured, not interactive desktop latency or model-quality comparisons.

## 18 December 2026 benchmark

Measured on 18 December 2026 on 1 x86_64 Linux machine (AMD Ryzen 7 4800H, 16 CPU threads with CPU boost off, 30 GiB RAM, NVMe SSD, CachyOS, Linux 7.3.8-1-cachyos, `rustc 1.100.1`, `gcc 16.2.1`, `uv 0.13.17`, CPython 3.14.8). No other job ran during the timed runs: the load average was `0.46 2.53 3.39` at the start and `1.31 2.17 3.14` at the end, and the CPU peaked at 42.1 °C. All 310 trials (10 discarded warm-ups and 300 timed) exited 0.

| Tool | Revision | Build or install on this machine | Stripped binary SHA-256 |
| --- | --- | --- | --- |
| Reformed Agent `reformed` (CLI) | `main` at `25dc0470` ([v0.25.2](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.2) plus 3 commits) | `cargo build --locked --release --config 'profile.release.strip=false' -p hermes-cli --bin reformed`, then `strip --strip-all` | `eb95779b9ea7e9e01f4aa57d073b5bd29d949838ded30341aa73e51fd23ec738` |
| Reformed Agent `reformed-desktop` | same revision | same, with `-p reformed-desktop --bin reformed-desktop` | `90c9bbfe0242de36981cd679b821502381164e522753afcdfa1f517efc000d0c` |
| mercury-hermes-rust-rewrite `mercury` (desktop) | `main` at `4150bcd5` (prerelease `v0.4.0-main.2039`, 258 commits after [v0.4.0](https://github.com/itsflownium/mercury-hermes-rust-rewrite/releases/tag/v0.4.0)) | same, with `-p mercury-desktop --bin mercury` | `0e1d85cb6089f4a4b08169607785cbc1d8f603578972e42c80a42c2518478f50` |
| mercury-hermes-rust-rewrite `mercury-gateway` (headless) | same revision | same, with `-p mercury-gateway --bin mercury-gateway` | `1a3858ff88ae37afbd926014d615b6c18ca824b0c316472f609544142a18c6ee` |
| Hermes Agent | `main` at `a4c1df0f` (v1.0.6 plus 361 commits) | `uv sync --frozen --no-dev --python python3.14` into a clean `.venv` (77 packages, 4,660 files) | n/a |

Each project kept its own release profile: Reformed Agent builds with `opt-level = "s"`, `lto = true` and `codegen-units = 1`; mercury-hermes-rust-rewrite uses Cargo's release defaults.

### Binary and release download sizes (v0.25.2 against mercury-hermes-rust-rewrite v0.4.0 and Hermes Agent v1.0.6)

Built binaries come from the revisions above. Release rows compare the published assets of the 2 stable releases; Hermes Agent v1.0.6 publishes no release binaries.

| Row | `reformed` | `reformed-desktop` | `mercury` | `mercury-gateway` | Hermes Agent | Ratio (other / `reformed`) | Ahead |
| --- | ---: | ---: | ---: | ---: | ---: | --- | --- |
| Built release binary, unstripped, bytes | 52,624,952 | 18,057,208 | 236,559,512 | 168,155,200 | n/a | `mercury` 4.50 (3.35 against both Reformed binaries together), `mercury-gateway` 3.20 | Reformed Agent |
| Built release binary, stripped, bytes | 41,759,784 | 12,350,912 | 171,780,992 | 119,723,040 | 158,142,489 (`.venv` alone) | `mercury` 4.11 (3.17 against both Reformed binaries together), `mercury-gateway` 2.87, `.venv` 3.79 | Reformed Agent |
| Shared libraries listed by `ldd` | 4 | 4 | 71 | 5 | n/a | `mercury` 17.75, `mercury-gateway` 1.25 | Reformed Agent |
| Release Linux x86_64 `.tar.gz`, bytes | 18,409,516 | 22,985,208 (AppImage) | 116,954,277 | bundled | none | 6.35 (2.83 with the desktop AppImage added) | Reformed Agent |
| Release Linux x86_64 `.deb`, bytes | 13,178,496 | 22,985,208 (AppImage) | 91,127,878 | bundled | none | 6.91 (2.52 with the desktop AppImage added) | Reformed Agent |
| Release Windows x86_64 `.zip`, bytes | 17,459,350 | 20,201,472 (`.msi`) | 119,634,557 | bundled | none | 6.85 (3.18 with the desktop `.msi` added) | Reformed Agent |
| Release Windows x86_64 installer, bytes | n/a | 20,201,472 (`.msi`) | 85,879,031 (`.exe`) | bundled | none | 4.25 (2.28 with the CLI `.zip` added) | Reformed Agent |
| Release macOS `.dmg`, bytes | n/a | 22,321,012 (aarch64) | 127,924,878 | bundled | none | 5.73 | Reformed Agent |

The other project's archives bundle its desktop application, whilst Reformed Agent ships the CLI and the desktop application separately, so each release row also gives the ratio with the Reformed desktop package added. The comparison is between what each release ships, not equal feature sets.

### `--version` and `--help` start-up and peak memory

Ratios divide the other tool's figure by `reformed`'s and are shown to 2 decimal places. `reformed-desktop` is also ahead of `mercury`, the other desktop binary, on every row.

| Row (15 trials each) | `reformed` | `reformed-desktop` | `mercury-gateway` | `mercury` | Hermes Agent | `mercury-gateway` / `reformed` | `mercury` / `reformed` | Hermes Agent / `reformed` | Ahead |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `--version` cold median, ms | 56.905 | 26.212 | 78.262 | 410.751 | 1,312.643 | 1.38 | 7.22 | 23.07 | Reformed Agent |
| `--version` cold p95, ms | 61.253 | 28.055 | 88.148 | 432.883 | 1,460.834 | 1.44 | 7.07 | 23.85 | Reformed Agent |
| `--version` cold range, ms | 53.374 to 64.273 | 22.947 to 28.189 | 74.627 to 88.777 | 384.207 to 445.236 | 1,293.233 to 1,712.858 | n/a | n/a | n/a | Reformed Agent |
| `--version` cold peak RSS median, KiB | 5,600 | 5,124 | 10,316 | 25,172 | 37,024 | 1.84 | 4.50 | 6.61 | Reformed Agent |
| `--version` cold peak RSS p95, KiB | 5,721 | 5,290 | 10,456 | 25,430 | 41,989 | 1.83 | 4.44 | 7.34 | Reformed Agent |
| `--help` cold median, ms | 79.314 | 26.005 | 100.759 | 427.697 | 1,578.098 | 1.27 | 5.39 | 19.90 | Reformed Agent |
| `--help` cold p95, ms | 82.624 | 30.115 | 106.541 | 443.183 | 1,742.218 | 1.29 | 5.36 | 21.09 | Reformed Agent |
| `--help` cold range, ms | 70.101 to 83.572 | 24.572 to 31.679 | 93.020 to 106.588 | 393.071 to 449.259 | 1,361.161 to 1,994.839 | n/a | n/a | n/a | Reformed Agent |
| `--help` cold peak RSS median, KiB | 9,488 | 5,124 | 10,668 | 25,356 | 78,360 | 1.12 | 2.67 | 8.26 | Reformed Agent |
| `--help` cold peak RSS p95, KiB | 9,758 | 5,361 | 11,054 | 25,680 | 81,494 | 1.13 | 2.63 | 8.35 | Reformed Agent |
| `--version` warm median, ms | 3.089 | 2.587 | 6.790 | 22.646 | 566.373 | 2.20 | 7.33 | 183.34 | Reformed Agent |
| `--version` warm p95, ms | 3.918 | 2.710 | 9.706 | 30.173 | 585.493 | 2.48 | 7.70 | 149.42 | Reformed Agent |
| `--version` warm range, ms | 2.184 to 3.939 | 1.493 to 2.735 | 5.963 to 9.831 | 21.555 to 30.182 | 552.784 to 592.229 | n/a | n/a | n/a | Reformed Agent |
| `--version` warm peak RSS median, KiB | 5,756 | 5,264 | 10,764 | 25,732 | 37,508 | 1.87 | 4.47 | 6.52 | Reformed Agent |
| `--version` warm peak RSS p95, KiB | 5,925 | 5,332 | 10,888 | 25,920 | 37,664 | 1.84 | 4.37 | 6.36 | Reformed Agent |
| `--help` warm median, ms | 6.793 | 2.311 | 6.905 | 22.069 | 818.526 | 1.02 | 3.25 | 120.50 | Reformed Agent |
| `--help` warm p95, ms | 8.015 | 2.812 | 9.818 | 29.909 | 826.512 | 1.22 | 3.73 | 103.12 | Reformed Agent |
| `--help` warm range, ms | 4.824 to 8.063 | 1.588 to 2.895 | 5.932 to 9.851 | 21.573 to 29.967 | 815.519 to 826.618 | n/a | n/a | n/a | Reformed Agent |
| `--help` warm peak RSS median, KiB | 9,948 | 5,352 | 11,240 | 26,128 | 78,736 | 1.13 | 2.63 | 7.91 | Reformed Agent |
| `--help` warm peak RSS p95, KiB | 10,251 | 5,432 | 11,440 | 26,446 | 79,033 | 1.12 | 2.58 | 7.71 | Reformed Agent |

Method and caveats:

- Each invocation ran through a small compiled C harness (`clock_gettime(CLOCK_MONOTONIC)` around `vfork` + `execvp` + `wait4`, peak RSS from the kernel's `ru_maxrss`) inside one offline network namespace, as an unprivileged user, with a minimal environment, separate scratch homes and no display.
- Cold trials dropped the page cache before every single invocation, over 15 rounds that rotated the order of the 5 binaries. Warm trials discarded 1 pass, then timed 15 rotating rounds. p95 uses linear interpolation.
- The closest row is warm `--help` against the headless `mercury-gateway`: 6.793 ms against 6.905 ms at the median (1.02) and 8.015 ms against 9.818 ms at p95 (1.22). `reformed --help` prints 115 lines and `mercury-gateway --help` prints 20.
- Hermes Agent's `--version` tries a release check. Offline it fails at once, still prints its version block and exits 0, so no network wait is in its figures. Its first cold trial (1,712.858 ms) includes compiling bytecode in the fresh `.venv`.
- The timing rows compare binaries built from source on this machine at the revisions listed, not the release archives. Gateway start and memory at rest were not measured in this session; the 12 December section has them against v0.3.0.

These are footprint and start-up figures from 1 machine, not a general speed comparison.
