# Reformed Agent: Agent-Readable Release Changelog

- Package: `reformed-agent` (`hermes-cli` binary `reformed`, desktop binary `reformed-desktop`)
- Latest stable release: `https://github.com/yungSNAT/reformed-agent/releases/latest`
- Licence: MIT
- Releases: `https://github.com/yungSNAT/reformed-agent/releases`
- Verification: file assets (`.tar.gz`, `.zip`, `.deb`, `.rpm`, `.msi`, `.dmg`, `.AppImage` and `.mcpb`) carry `SHA256SUMS`, cosign 3 `.sigstore.json` bundles and `gh attestation verify` SLSA provenance, with CycloneDX SBOM attestations on CLI archives, `.deb`/`.rpm` packages and desktop installers. Container images (from `v0.24.0`) are signed by OCI digest with cosign and attested with SLSA build provenance and CycloneDX SBOM attestations (no `SHA256SUMS` or `.sigstore.json` blob bundles).
- Supported versions for security fixes: latest release and `main` (`SECURITY.md`).

> **Critical upgrade action:** Upgrade to the [latest release](https://github.com/yungSNAT/reformed-agent/releases/latest). `v0.25.3`, `v0.25.4` and `v0.25.5` contain security fixes, and `v0.25.3` and `v0.25.4` change some defaults, so read the upgrade actions of each release after yours first. On `v0.25.1`, upgrade before running `reformed sessions prune` to prevent unintended snapshot deletion.

## Release Index

Dates are the UTC dates on which the releases were published on GitHub.

| Tag | Date | Commit | Key change | Upgrade action | Release notes |
| --- | --- | --- | --- | --- | --- |
| `v0.25.5` | 2026-12-23 | `9482f334` | Security fixes for the messaging gateway; current DeepSeek model name | Upgrade if you run the gateway or use a DeepSeek API key; check DeepSeek reasoning and cost settings | [Release page](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.5) |
| `v0.25.4` | 2026-12-23 | `7284d384` | Security and data loss fixes: project `.env` files, group chats, credentials in commands, stored chats | Move project `.env` keys, set group allowlists and list the credentials that commands need | [Release page](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.4) |
| `v0.25.3` | 2026-12-22 | `42d2474f` | Security and data loss fixes: local API, imports, profile exports, snapshot restore | Set an API token for other users and containers; take a new snapshot | [`v0.25.3.md`](./v0.25.3.md) |
| `v0.25.2` | 2026-12-17 | `1ebbb27a` | Safe `sessions prune`, backup size limits, media context budgets | Upgrade before pruning sessions | [`v0.25.2.md`](./v0.25.2.md) |
| `v0.25.1` | 2026-12-16 | `cc84674b` | Linux AppImage built on Ubuntu 24.04 (`glibc` 2.39 baseline) | Replace `v0.25.0` AppImage if `GLIBC_2.43` missing | [`v0.25.1.md`](./v0.25.1.md) |
| `v0.25.0` | 2026-12-16 | `a2d7351c` | In-process PDF/Office/ODF extraction, extra architectures, MCP resources & `.mcpb` | Check API server token, TLS key permissions, cron commands and skill/tool policy | [`v0.25.0.md`](./v0.25.0.md) |
| `v0.24.0` | 2026-12-14 | `6d95853e` | First container image (`ghcr.io`), Windows `--attach-gateway`, bounded subagent results | Review provider key/endpoint bindings, TTS gateway mode and Photon Node.js version | [`v0.24.0.md`](./v0.24.0.md) |
| `v0.23.1` | 2026-12-13 | `0b4dceff` | Static Visual C++ runtime on Windows desktop MSI | Upgrade `v0.23.0` Windows desktop in place | [`v0.23.1.md`](./v0.23.1.md) |
| `v0.23.0` | 2026-12-13 | `eadd9f10` | First desktop installers (MSI, DMG, AppImage); prevents duplicate scheduled runs | Use matching desktop/CLI builds; read `v0.22.0` migration guide if upgrading from `v0.22.0` | [Release page](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.23.0) |
| `v0.22.0` | 2026-11-24 | `3e3e09d4` | Earlier baseline release with checksummed, cosign-signed archives (`hermes-ultra` naming) | Stop legacy gateway and set `HERMES_HOME` before moving to `v0.23.0+` | [Release page](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.22.0) |

## v0.25.5 (2026-12-23)

- status: `stable`
- commit: `9482f334` (tag object `58a70e9b`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.25.4...v0.25.5`
- notes: `https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.5`
- upgrade_action:
  - Upgrade if you run the messaging gateway or use a DeepSeek API key. From a version before `v0.25.4`, read the `v0.25.4` upgrade actions first.
  - `/sethome` is no longer a chat command. The command-line `/sethome` does not change.
  - You do not need to edit a configuration that names `deepseek-chat` or `deepseek-reasoner`; requests to DeepSeek now use `deepseek-flash`. If your own server under the `deepseek` provider serves a model with either retired name, give that model another name.
  - `deepseek-flash` thinks before it answers, so replies may be slower and cost more than with `deepseek-chat`. In the terminal, `/reasoning low` reduces thinking, but `/reasoning none` does not turn it off. To turn it off in chats, set `llm_providers.deepseek.extra_body.reasoning.enabled: false` in `config.yaml`; helper requests, such as summaries of long chats, do not read this setting.
- fixed:
  - Each conversation sees and cancels only its own background tasks with `/background list`, `/background status`, `/background cancel` and `/stop`. People who share one group conversation still share its tasks.
  - A chat can no longer point itself at any folder on the gateway's computer with `/sethome`.
  - Setup saves `deepseek-flash` instead of the retired `deepseek-chat`, and that name is no longer changed back.
  - A chat that started with another model can move to a DeepSeek thinking model, including one from another provider.
- changed:
  - Costs and spend limits use DeepSeek's peak prices of 23 December 2026. Off-peak use costs half as much, so the cost shown can be higher than the bill.

## v0.25.4 (2026-12-23)

- status: `superseded`
- commit: `7284d384` (tag object `737656c9`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.25.3...v0.25.4`
- notes: `https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.4`
- upgrade_action:
  - Move keys from a project folder's `.env` to the `.env` in the Reformed Agent home; the folder's file is no longer loaded or rewritten. `HERMES_ENABLE_PROJECT_ENV=1`, set in the starting environment, loads it for one run; use it only in a folder you trust.
  - On Telegram, DingTalk and WeCom callback, a bot with no allowed users or chats now ignores group messages. List user IDs in `allow_from`, or set `group_policy: open` to keep the old behaviour. Once a list exists, strangers who send a direct message get a pairing code only if `unauthorized_dm_behavior: pair` is set.
  - Local terminal commands, gateway hooks and gateway quick commands no longer receive variables whose names look like credentials. List the ones a command or skill needs in `terminal.env_passthrough`, but never the agent's own provider or gateway keys.
  - `execute_code` and `ultra-feature-13` are withheld, and no setting restores them. Add `terminal` to any platform whose only toolset is `code_execution`.
  - Without a token, the local API answers `403` to requests addressed to any name other than `localhost` or a loopback IP address, and to web pages not served from the same computer. Set `platforms.api_server.auth_token` for clients that can send a Bearer token.
  - If you use the Photon helper, run `npm install` again in `plugins/platforms/photon/sidecar`.
- fixed:
  - The first turn after `/new`, an automatic reset, the idle sweep or a gateway restart no longer replaces the chat's stored conversation. `/new` does not erase a conversation; delete it with `reformed sessions delete <id>`.
  - `/background` runs are saved as their own sessions and `/btw` side questions are not saved; both used to replace the chat's stored history.
  - Several chats that start at once in a new home are each saved.
  - In chats, the agent asks its questions in the reply instead of holding the chat with the `clarify` tool.
  - `es-toolkit`, `domutils` and `parse5` are updated to versions without known security advisories.
- known_limits:
  - A bot that lists only `allowed_chats` or `allowed_channels` stays open to every member of those chats, and anyone allowed in a Telegram group can still approve their own flagged commands.
  - Cron scripts and quick commands run from the CLI still inherit the full environment. An inline cron script created from a local CLI session still runs without the terminal's approval checks.
  - The tool calls and results of earlier turns are still dropped from the stored copy when the next turn is saved. `/compress` and `/undo` also shorten the stored copy.

## v0.25.3 (2026-12-22)

- status: `superseded`
- commit: `42d2474f` (tag object `c88712dc`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.25.2...v0.25.3`
- notes: `docs/releases/v0.25.3.md`
- upgrade_action:
  - On Linux, the local API without a token answers only the user who runs the gateway; health checks, containers and other accounts, including root, get `403`. Set `platforms.api_server.auth_token` and send it as a Bearer token to let them in. On macOS and Windows, set it if other people use the computer.
  - The gateway refuses to start if `token` or `auth_token` under `platforms.api_server` refers to a variable that is not set.
  - Take a new snapshot after upgrading, because earlier snapshots have no checksums.
  - On Linux and macOS, run `chmod 600` on `mcp_auth.json` in the Reformed Agent home and in each folder under `profiles/`.
  - Check a profile export before sharing it; credentials are replaced with `[REDACTED]`, but some secrets are not detected. An export is no longer a full backup of a profile that holds keys.
- fixed:
  - The local API checks which user owns a connection when no token is set, on Linux (`#1403`).
  - Backup import cannot write outside the declared provider folders (`#1218`), and skill snapshot import cannot replace files outside `skills/` (`#1420`).
  - Profile exports replace credentials that they recognise (`#1535`).
  - The vision tool refuses credential files and unsupported image formats (`#1350`).
  - Commands already refused for `sd` disks are also refused for `vd`, `xvd` and `mmcblk` disks (`#1201`).
  - `reformed mcp login` saves tokens so that only your account can read them (`#1374`).
  - `matrix-sdk-crypto` is updated to 0.20.1 for RUSTSEC-2026-0699 to RUSTSEC-2026-0702 (`#1526`).
  - Restoring a snapshot refuses missing, shortened or swapped files and leaves live data in place (`#1527`).
  - `reformed mcp login` and `reformed skills config` no longer overwrite a settings file that they cannot read (`#1374`, `#1430`).

## v0.25.2 (2026-12-17)

- status: `superseded`
- commit: `1ebbb27a` (tag object `aff756cc`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.25.1...v0.25.2`
- notes: `docs/releases/v0.25.2.md`
- upgrade_action: Upgrade from `v0.25.1` before running `reformed sessions prune`; verify `reformed --version`.
- fixed:
  - `sessions prune 365` and `sessions prune --older-than 365` now enforce the same cutoff; rejects blank sources, conflicting ages, invalid day counts, session ID flags and export options before deleting files.
  - Keeps snapshots linked to sessions with no recorded end time (including named copies) when `state.db` is present, and aborts if selection changes during confirmation.
  - Backup restoration enforces per-file and total archive size limits (`#1255`).
  - Context budgets account for media and keep tool calls paired with their results (`#1308`).
  - Prevents a late save from overwriting a cancelled continuation (`#1301`).

## v0.25.1 (2026-12-16)

- status: `superseded` (`sessions prune` fixed in `v0.25.2`)
- commit: `cc84674b` (tag object `bbecca74`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.25.0...v0.25.1`
- notes: `docs/releases/v0.25.1.md`
- upgrade_action: Replace the `v0.25.0` Linux AppImage if it reports missing `GLIBC_2.43`.
- fixed:
  - Desktop AppImage and bundled engine now build on Ubuntu 24.04 (`#1319`); release CI rejects binaries requiring newer than `glibc` 2.39.
  - Opening a session skips an unnecessary search index read when the insert trigger is intact, and includes SQLite's extended error code on failure (`#1310`).
  - Valid namespace mounts outside the profile no longer block uninstall on Linux (`#1313`).

## v0.25.0 (2026-12-16)

- status: `superseded`
- commit: `a2d7351c` (tag object `567c74a0`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.24.0...v0.25.0`
- notes: `docs/releases/v0.25.0.md`
- upgrade_action:
  - Non-loopback API server requires `platforms.api_server.token` (or `auth_token`) between 32 and 512 bytes with no embedded ASCII whitespace or control characters (`#1254`). Explicit loopback tokens are also capped at 512 bytes.
  - TLS private key must be a regular PEM file of at most 64 KiB (owner-only on Unix, e.g. `0600`, `#1254`).
  - Remove scheduled commands that stop or restart their own gateway (`#1138`).
  - Verify configured skill guard and tool policy before startup; CLI now honours them at startup (`#1203`, `#1223`).
- added:
  - In-process `read_file` extraction on local backend for PDF, EPUB, `.ipynb`, `.docx`, `.docm`, `.xlsx`, `.xlsm`, `.pptx`, `.pptm`, `.ppsx`, `.ppsm`, `.odt`, `.odp` and `.ods` (`#1165`).
  - Linux static musl archives for `aarch64`, `armv7` hard float, `i686` and `riscv64`; Windows archives for `aarch64` and `i686` (`#1149`).
  - Linux container adds `arm/v7`, `386` and `riscv64` alongside `amd64` and `arm64` (`#1239`).
  - `reformed gateway migrate --multiplex --dry-run` (`--json` supported, `#1166`).
  - MCP resource and prompt tools (`#1215`), read/write/external tool annotations on `reformed mcp serve` (`#1129`) and `reformed-agent.mcpb` package for Linux and macOS (`x86_64`, `arm64`, `#1283`).
  - `/approvals`, `/autoprune status`, `/battery on` and `/refine` commands (`#1169`).
  - Closest-match hints on failed patches (`#1202`), full OAuth URL handling on Windows (`#1171`), desktop machine info and file listing (`#1259`), Rust `1.100.1` build support documented.
- library:
  - Session store records per-request token counts and prompt cache usage (`#1213`).
  - Managed skill promotion archives and restores verified revisions under policy checks (`#1211`).

## v0.24.0 (2026-12-14)

- status: `superseded`
- commit: `6d95853e` (tag object `3b068ec9`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.23.1...v0.24.0`
- notes: `docs/releases/v0.24.0.md`
- upgrade_action:
  - Saved provider keys no longer follow changed endpoints, commands, arguments or provider names (`reformed config set` requires removing or replacing the old credential first).
  - `tts` with `use_gateway: true` no longer falls back to direct OpenAI or ElevenLabs keys.
  - Photon sidecar requires Node.js `20.19+` (20.x) or `22.12+` (Node.js 18 and 21 dropped).
  - Windows `--attach-gateway` requires matching `reformed.exe` and `reformed-desktop.exe` from `v0.24.0` or later.
- added:
  - First Linux container image: `ghcr.io/yungsnat/reformed-agent:0.24.0` (`amd64` and `arm64`, Debian 13 slim, user `10000`, `/data`, cosign + SLSA provenance + CycloneDX SBOM).
  - Windows desktop `--attach-gateway` support via named pipe restricted to same user, sign-in session, elevation and integrity level; `reformed gateway ensure|status|stop|restart` on Windows; turn persistence across window close/reopen.
  - Subagent result budgets sharing half of parent remaining context (2,000 to 24,000 characters per result; full text archived owner-only under `cache/pruned`).
  - Profile-edit locking to prevent lost concurrent updates.
- fixed:
  - Scrubbed environment and 60-second limit for ffmpeg video-frame extraction; partial-clone `GIT_NO_LAZY_FETCH` probe for git `2.43.0`; named-profile bot relay roster path; Windows skill flush confinement; linked-worktree build revision handling; SQLite WAL truncation; Photon sidecar `protobufjs` and `css-what` updates.
- library:
  - `hermes-core::reasoning_recovery` and `hermes-provider-runtime::routing_policy` added (not yet wired into agent).

## v0.23.1 (2026-12-13)

- status: `superseded`
- commit: `0b4dceff` (tag object `63321a72`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.23.0...v0.23.1`
- notes: `docs/releases/v0.23.1.md`
- upgrade_action: Upgrade Windows `v0.23.0` desktop in place with `reformed-desktop-windows-x86_64.msi`.
- fixed:
  - Windows desktop app and bundled engine link the Visual C++ runtime statically, resolving missing `VCRUNTIME140.dll` startup failures.

## v0.23.0 (2026-12-13)

- status: `superseded`
- commit: `eadd9f10` (tag object `d7ff3b5b`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.22.0...v0.23.0`
- notes: `https://github.com/yungSNAT/reformed-agent/releases/tag/v0.23.0`
- upgrade_action: If upgrading from `v0.22.0`, stop any legacy `hermes-ultra` gateway, set `HERMES_HOME` to keep the existing profile and review `README.md#upgrading-an-existing-install`. Rust callers: `CronJob`, `TaskResult` and `AggregateMetrics` gained new fields (`README.md#upgrading-an-existing-install`).
- added:
  - First desktop installers (Windows `x86_64` MSI, Apple silicon DMG, Linux `x86_64` AppImage).
  - Duplicate scheduled run prevention and evaluation, context and gateway behaviour fixes (`#1114`).

## v0.22.0 (2026-11-24)

- status: `legacy`
- commit: `3e3e09d4` (tag object `dfea4f58`)
- notes: `https://github.com/yungSNAT/reformed-agent/releases/tag/v0.22.0` (no release text; facts verified from git history and `README.md`)
- details:
  - Checksummed, cosign-signed release archives for Linux `x86_64`/`aarch64`/musl, macOS `x86_64`/`aarch64` and Windows `x86_64` (published under earlier `hermes-agent-ultra` / `hermes-ultra` naming with default home `~/.hermes-agent-ultra`, prior to `.deb`/`.rpm` packages and cosign 3 signing).
