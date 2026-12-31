# Reformed Agent: Agent-Readable Release Changelog

- Package: `reformed-agent` (`hermes-cli` binary `reformed`, desktop binary `reformed-desktop`)
- Latest stable release: `https://github.com/yungSNAT/reformed-agent/releases/latest`
- Licence: MIT
- Releases: `https://github.com/yungSNAT/reformed-agent/releases`
- Verification: file assets (`.tar.gz`, `.zip`, `.deb`, `.rpm`, `.msi`, `.dmg`, `.AppImage` and `.mcpb`) carry `SHA256SUMS`, cosign 3 `.sigstore.json` bundles and `gh attestation verify` SLSA provenance, with CycloneDX SBOM attestations on CLI archives, `.deb`/`.rpm` packages and desktop installers. Container images (from `v0.24.0`) are signed by OCI digest with cosign and attested with SLSA build provenance and CycloneDX SBOM attestations (no `SHA256SUMS` or `.sigstore.json` blob bundles).
- Supported versions for security fixes: latest release and `main` (`SECURITY.md`).

> **Critical upgrade action:** Upgrade to the [latest release](https://github.com/yungSNAT/reformed-agent/releases/latest). Because `v1.0.0` is a new major version, `reformed update --apply` on `v0.25.x` refuses the jump by design; upgrade once with `install.sh`, `install.ps1`, Homebrew, Scoop, `.deb`/`.rpm`, the desktop installer or GHCR container, then restart any running gateway. Every release from `v0.25.3` through `v0.25.11` carries security or data-loss fixes, and `v0.25.3`, `v0.25.4`, `v0.25.7`, `v0.25.10` and `v0.25.11` change defaults, so read the upgrade actions for each release after yours first. On any version before `v0.25.2`, upgrade before running `sessions prune`.

## Release Index

Dates are the UTC dates on which the releases were published on GitHub.

| Tag | Date | Commit | Key change | Upgrade action | Release notes |
| --- | --- | --- | --- | --- | --- |
| `v1.0.0` | `<RELEASE_DATE>` | `<COMMIT_SHORT>` | First major release (Isaiah 53): Tauri v2 desktop app (MSI with progress and install-folder selection, Apple silicon and Intel DMG, AppImage) with Stop/unsent-text/rejoin/rename and installed-package qualification, TUI to-do/sub-agent/table/`/stop` upgrades, OpenAI retirement replacements, unified model selection across CLI/one-off/scheduled jobs, scheduled script redaction and JSON-safe masking, API catalogue and input validation alignment, ElevenLabs/Firecrawl v2 updates | Upgrade once via `install.sh`, `install.ps1`, Homebrew, Scoop, `.deb`/`.rpm`, desktop installer or GHCR (`reformed update --apply` on `v0.25.x` refuses major jumps); install WebKitGTK 4.1 on Linux desktop or WebView2 on Windows 10; restart any running gateway | [`v1.0.0.md`](./v1.0.0.md) |
| `v0.25.11` | 2026-12-30 | `481a72a1` | Atomic chat saves, pipe-command limits, queued-event approval, new desktop icon | Switch off retiring direct OpenAI TTS endpoint; run mutating slash commands interactively; back up profile before importing or renaming chats | [Release page](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.11) |
| `v0.25.10` | 2026-12-28 | `ab656363` | Security, data-loss and messaging fixes: skill bootstrap prompts, cron/attachment/URL hardening, live SQLite backups, Telegram Markdown | Review skill bootstrap prompts, cron management in chat/editor sessions, attachment blocks, `HERMES_REPO`/`HERMES_VERSION` installer vars and retake pre-`v0.25.10` backups | [Release page](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.10) |
| `v0.25.9` | 2026-12-25 | `820ffcc7` | Hardened shell-input approval/policy checks and background-output truncation redaction | Upgrade from `v0.25.8` or earlier and restart any running gateway | [Release page](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.9) |
| `v0.25.8` | 2026-12-24 | `ed0d0c8d` | Approval checks on shell/interpreter stdin input, multi-danger approval prompts, background output redaction, IPv6 SMTP fix | Upgrade all installs; expect approval prompts for background shells and each distinct danger in a command; rotate any secrets previously shared from background output | [Release page](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.8) |
| `v0.25.7` | 2026-12-24 | `f1831a31` | Settings-file layering fix, `safety.cloud_escalation: never` on all routes, loopback `NO_PROXY`, encrypted SMTP, offline `debug`, masked `config show` | Audit every existing settings file before upgrading (older files now layer without silent resets); rotate mailbox password if SMTP ran unencrypted and delete any old `paste.rs` debug links | [`v0.25.7.md`](./v0.25.7.md) |
| `v0.25.6` | 2026-12-23 | `a8905d26` | Telegram forwarded-command and WhatsApp `qr` setup security fixes | Upgrade if you use Telegram or WhatsApp; remove any third-party package installed from earlier `whatsapp qr` hints | [Release page](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.6) |
| `v0.25.5` | 2026-12-23 | `9482f334` | Security fixes for the messaging gateway; current DeepSeek model name | Upgrade if you run the gateway or use a DeepSeek API key; check DeepSeek reasoning and cost settings | [Release page](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.5) |
| `v0.25.4` | 2026-12-23 | `7284d384` | Security and data loss fixes: project `.env` files, group chats, credentials in commands, stored chats | Move project `.env` keys, set group allowlists and list the credentials that commands need | [Release page](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.4) |
| `v0.25.3` | 2026-12-22 | `42d2474f` | Security and data loss fixes: local API, imports, profile exports, snapshot restore | Set an API token for other users and containers; check the import and image limits; take a new snapshot | [`v0.25.3.md`](./v0.25.3.md) |
| `v0.25.2` | 2026-12-17 | `1ebbb27a` | Safe `sessions prune`, backup size limits, media context budgets | Upgrade before pruning sessions | [`v0.25.2.md`](./v0.25.2.md) |
| `v0.25.1` | 2026-12-16 | `cc84674b` | Linux AppImage built on Ubuntu 24.04 (`glibc` 2.39 baseline) | Replace `v0.25.0` AppImage if `GLIBC_2.43` missing | [`v0.25.1.md`](./v0.25.1.md) |
| `v0.25.0` | 2026-12-16 | `a2d7351c` | In-process PDF/Office/ODF extraction, extra architectures, MCP resources & `.mcpb` | Check API server token, TLS key permissions, cron commands and skill/tool policy | [`v0.25.0.md`](./v0.25.0.md) |
| `v0.24.0` | 2026-12-14 | `6d95853e` | First container image (`ghcr.io`), Windows `--attach-gateway`, bounded subagent results | Review provider key/endpoint bindings, TTS gateway mode and Photon Node.js version | [`v0.24.0.md`](./v0.24.0.md) |
| `v0.23.1` | 2026-12-13 | `0b4dceff` | Static Visual C++ runtime on Windows desktop MSI | Upgrade `v0.23.0` Windows desktop in place | [`v0.23.1.md`](./v0.23.1.md) |
| `v0.23.0` | 2026-12-13 | `eadd9f10` | First desktop installers (MSI, DMG, AppImage); prevents duplicate scheduled runs | Stop all schedulers that share a job store and upgrade them together; remove a separate Compose dashboard service; from `v0.22.0`, read the upgrade guide | [Release page](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.23.0) |
| `v0.22.0` | 2026-11-24 | `3e3e09d4` | Earlier baseline release with checksummed, cosign-signed archives (`hermes-ultra` naming) | Stop legacy gateway and set `HERMES_HOME` before moving to `v0.23.0+` | [Release page](https://github.com/yungSNAT/reformed-agent/releases/tag/v0.22.0) |

## v1.0.0: Isaiah 53 (<RELEASE_DATE>)

- status: `stable`
- commit: `<COMMIT_SHORT>` (tag object `<TAG_OBJ_SHORT>`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.25.11...v1.0.0`
- notes: `docs/releases/v1.0.0.md`
- parity_waiver: `55/502` (`0.1096`); 447 deferred upstream parity tests waived for `v1.0.0`, zero critical gaps, zero overdue intentional divergences.
- merged_prs_base: 1,668 merged pull requests at `f721063da983` (503 since `v0.25.0`, 36 since `v0.25.11`, including `#1934`, `#1941`, `#1942`, `#1954` and `#1957`; 643 commits in `v0.25.11..f721063da983` as `v0.25.11` branched from a release line), plus this release-bump PR.
- upgrade_action:
  - `reformed update --apply` on `v0.25.x` refuses the major-version jump by design. Upgrade once via `install.sh`, `install.ps1`, Homebrew, Scoop, `.deb`/`.rpm`, the `v1.0.0` desktop installer or GHCR container, restart any running gateway and verify `reformed --version` prints `Reformed Agent 1.0.0`.
  - On Linux desktop, install WebKitGTK 4.1 (`libwebkit2gtk-4.1-0` on Debian or Ubuntu); the earlier `libxkbcommon-x11-0` requirement no longer applies. On Windows 10 desktop, install the Microsoft Edge WebView2 Runtime if absent.
  - Review earlier upgrade notes (`v0.25.4`, `v0.25.7`, `v0.25.10`) if jumping from an earlier `v0.25.x` build.
- added:
  - Tauri v2 desktop app (`desktop/`) across Windows MSI (showing setup progress and letting you choose the install folder for the desktop and its engine whilst keeping chats and settings in your profile), macOS Apple silicon and Intel DMG and Linux AppImage, with shared-gateway vs private-engine choice, saved session paging, chat renaming, Stop control, unsent-text preservation, cross-chat queueing, first-word streaming on reopen, unsaved-reply notices, Markdown rendering, theme persistence, model and effort selectors, provider key checks, tool call inspector, confirmed external links and native installed-package qualification across Windows x64 MSI, Apple silicon DMG and Intel Mac DMG.
  - Terminal UI to-do panel, folder and Git branch border, terminal tab status marks (`HERMES_TUI_TAB_STATUS=0`), 256-colour fallback (`HERMES_TUI_TRUECOLOR`), active-chat `/agents` list, reliable live `/timestamps`, `reformed resume` exit hint, provider setup notice, aligned Markdown tables and `/stop`.
  - Built-in blocklist of 350 malicious skill repositories from the December 2026 campaign.
- changed:
  - Replaced OpenAI models retiring on 14 January 2027, unified model-name provider resolution across CLI commands and aligned model selection across scheduled jobs and one-off queries.
  - Updated ElevenLabs to send the configured speech model (defaulting to multilingual v2) and moved direct Firecrawl search and scrape requests to the Firecrawl v2 API.
  - Removed `skills.sh` and ClawHub as skill sources and removed legacy `crates/reformed-desktop` (banning its 3 unmaintained D-Bus crates in `deny.toml`).
  - Updated `glob`, `js-yaml` and `ws` dependencies across `ui-tui`, `hermes-ink`, `website` and bundled scripts to patched releases.
  - Extended daily advisory and licence audits to `desktop/Cargo.lock`, documented chat-platform receive support and aligned user guides and native Windows CI documentation with the code.
- fixed:
  - Redacted scheduled-job script output before delivery whilst keeping masked script reports valid JSON, reading wake flags alongside numeric job IDs and preserving linked job records during cleanup.
  - Applied saved quorum settings to voter selection, followed configured Weixin group settings, accepted both DingTalk HTTPS reply hosts, respected the selected terminal for image inputs, kept typed image paths in requests, excluded staged image paths from reply checks, preserved Unicode beside staged image markers, recognised files already named in chat and refreshed saved instructions when a chat changes.
  - Aligned API server catalogue listings (`/v1/toolsets`, `/v1/skills`, `/v1/capabilities`) with alias canonicalisation, wildcard root expansion, `tools_config.disabled` and core-tool retention on disabled platform bundles, tightened group session inference boundaries, validated nested `computer_use` step lists and `SOUL.md` or personality inputs (stripping a single leading UTF-8 BOM whilst rejecting hidden invisible characters), blocked project `.env` `USERPROFILE` overrides and validated Kanban video setup script inputs before writing files.
  - Accepted supported short answers from requested files without repeating retries or saving internal retries as user messages, distinguishing version numbers from filenames.
  - Preserved pinned system prompts, named and inline desktop personalities and existing SQLite message row IDs when resuming pre-upgrade desktop chats with unchanged model and personality settings, whilst refreshing the system prompt when those settings are changed or cleared (messages remain; row IDs and timestamps can update).
  - Preserved completed tool results across Stop and failed-turn recovery with cooperative per-call cancellation, an in-flight tool fence, internal call-ID pairing and verified Windows profile ancestor sync.
  - Booked scheduled jobs with commands the program accepts, accepted direct addresses or files passed to `skills tap` and `skills snapshot`, kept narrow TUI layouts readable, stayed in the current chat when another cannot open, refreshed the in-tree Homebrew formula, stopped opening a stray console window beside the Windows desktop app and saved pending desktop draft or queue edits before closing the window (keeping the window open on a save error until you choose).

## v0.25.11 (2026-12-30)

- status: `superseded`
- commit: `481a72a1` (tag object `4df6ed94`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.25.10...v0.25.11`
- notes: `https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.11`
- upgrade_action:
  - Switch away from direct OpenAI TTS (`tts.use_gateway: false` with `tts.provider` set to `elevenlabs`, `minimax` or `piper`); Reformed Agent stops before calling the retiring endpoint.
  - Run slash commands that change settings or files interactively in the terminal app; piped or file queries remain read-only.
  - Back up your profile before importing data or renaming chats; restart any running gateway after upgrading.
- fixed:
  - Saving a chat replaces the file atomically so a full disk leaves other chats intact; loading preserves the original and repeated branches keep earlier checkpoints.
  - Queued events require approval before starting an agent job, stopping a background job targets its spawned process and `/config` masks saved keys.
  - Cron tool reminders state that schedules run in UTC.
- changed:
  - Desktop installers ship the new hammer-and-anvil icon.

## v0.25.10 (2026-12-28)

- status: `superseded`
- commit: `ab656363` (tag object `daadae35`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.25.9...v0.25.10`
- notes: `https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.10`
- upgrade_action:
  - Skill setup commands now prompt for confirmation (`HERMES_SKILL_BOOTSTRAP_ASSUME_YES=1` for unattended runs); run `reformed skills install` in a terminal for interactive confirmation.
  - Manage scheduled jobs from `reformed cron` or a terminal session rather than chat apps or editors; move any Windows cron job folder off network shares or mapped drives to a local disk.
  - Restart the agent after changing `security.tool_guard` (now loaded once at first guarded call).
  - Use `HERMES_REPO` and `HERMES_VERSION` instead of `REPO` and `VERSION` in install scripts.
  - Make a fresh backup if you relied on a backup taken with `v0.25.9` or earlier whilst the agent was running.
- fixed:
  - File tools cannot edit scheduled jobs, webhook subscriptions or `security.tool_guard`; chat platforms refuse to send credential files (including `.ssh`, `.gnupg`, `.aws`, `.kube` and key extensions); URL resource reads enforce loopback/private-network checks, 4 MiB and 30 s limits; provider errors hide keys and MCP child servers receive minimal default environment variables.
  - Safe live SQLite backups, symlink exclusion and self-inclusion guard in `reformed backup`, open-database/running-gateway guard in backup restore, full session-history deletion on `sessions delete`, safe `claw cleanup` backups and UTF-16/UTF-8 BOM `.env` preservation.
  - Telegram Markdown formatting and safe long-reply splitting (`#1661`), WhatsApp token storage alignment, Weixin upload/poll error checks and numeric chat/user ID support.
  - Updated Linux desktop `zbus` to `5.19.1` (RUSTSEC-2026-0724), fixed Windows AltGr/CR paste handling, `reformed config check` / `set` / `env-path`, `gateway install` exit status on Linux/Windows and OpenAI Responses empty-reply retries.

## v0.25.9 (2026-12-25)

- status: `superseded`
- commit: `820ffcc7` (tag object `386fc25d`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.25.8...v0.25.9`
- notes: `https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.9`
- upgrade_action:
  - Upgrade from `v0.25.8` or earlier and restart any running gateway.
- fixed:
  - Tightened shell-input approval classification across code-loading env vars (`+=`), wrapper flags (`env`, `git`, `npm`, `sort`), launcher/file-writer targets, `php://` stdin, Python module writes, Windows `conin$` variants, history-replay hidden `eval`/`$'` forms and password-reader flags.
  - Included `stdin_data` in sandbox command inspection, bound one-shot approvals to exact tool call parameters (`authorise_tool_exact`), propagated `poll_process` errors and rejected control characters/history replay on interactive PTY sessions requiring approval.
  - Background output truncation drops cut trailing words and treats tabs as word boundaries so clipped secrets cannot bypass redaction.

## v0.25.8 (2026-12-24)

- status: `superseded`
- commit: `ed0d0c8d` (tag object `78136a27`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.25.7...v0.25.8`
- notes: `https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.8`
- upgrade_action:
  - Upgrade all installs and restart any running gateway; expect approval prompts when starting background shells, sending commands to running interpreters or combining multiple distinct dangers in one command.
  - Rotate any secrets previously shared from background command output.
- fixed:
  - Extended command approval checks to text sent to running shells and interpreters, required approval for starting background shells, refused password-like stdin and refused unapproved input in unattended modes (cron, API server, one-shot).
  - Checked every distinct danger in a command instead of stopping at the first approved category.
  - Redacted secrets from background process output.
  - Restored bracketed IPv6 SMTP host support broken in `v0.25.7`.

## v0.25.7 (2026-12-24)

- status: `superseded`
- commit: `f1831a31` (tag object `f933a094`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.25.6...v0.25.7`
- notes: `docs/releases/v0.25.7.md`
- upgrade_action:
  - Inspect every settings file (`gateway.json`, `config.yaml`, `cli-config.yaml`) before upgrading and remove unwanted old keys, as higher files no longer silently reset unset lower keys.
  - If you relied on Docker/SSH `terminal.backend` or `safety.cloud_escalation: never` in a settings file on `v0.25.6` or earlier, verify `hostname` after upgrading and treat prior runs accordingly.
  - If email connected to a remote mail server before upgrading, change that mailbox's password and ensure TLS (port 465 or STARTTLS) is available.
  - Delete any old `paste.rs` links recorded in `debug-reports/pending-pastes.json` and rotate any keys previously shared from `reformed config show`.
- fixed:
  - Preserved lower-file settings across layered config files whilst replacing grouped allowlists and auxiliary endpoint/key pairs together.
  - Enforced `safety.cloud_escalation: never` across CLI, desktop, HTTP, chat platforms, scheduled jobs, Ollama `-cloud` models and model-calling tools, failing closed on unreadable settings files.
  - Added loopback addresses to `NO_PROXY` automatically (including child processes) and honoured `NO_PROXY=*` for numeric addresses.
  - Required encrypted SMTP with certificate validation for non-loopback mail servers.
  - Made `reformed debug` local-only, required explicit confirmation (`--yes` in scripts) for `reformed debug share`, masked secrets in `reformed config` / `config show` by default and excluded chat-platform/API sessions from the desktop/web chat list.

## v0.25.6 (2026-12-23)

- status: `superseded`
- commit: `a8905d26` (tag object `4aa2812f`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.25.5...v0.25.6`
- notes: `https://github.com/yungSNAT/reformed-agent/releases/tag/v0.25.6`
- upgrade_action:
  - Upgrade if you use Telegram or WhatsApp; if you installed any package or container suggested by earlier `reformed whatsapp qr` output, remove it.
- fixed:
  - Prevented forwarded Telegram messages (and inline-bot messages) starting with `/` from running as slash commands.
  - Removed unverified npm/container package suggestions from `reformed whatsapp qr`, clarified self-hosted bridge setup and aligned WhatsApp docs with the Cloud API gateway adapter.

## v0.25.5 (2026-12-23)

- status: `superseded`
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
  - Move keys from a project folder's `.env` to the `.env` in the Reformed Agent home; the folder's file is no longer loaded or rewritten. `HERMES_ENABLE_PROJECT_ENV=1`, set in the starting environment, loads it for one run; use it only in a folder you trust. This also affects services that start in a folder with their own `.env`. `reformed setup` no longer offers to import `hermes-agent/.env` from the folder above; name the file in `HERMES_SETUP_IMPORT_ENV_PATH`.
  - On Telegram, DingTalk and WeCom callback, a bot with no allowed users or chats now ignores group messages. List user IDs in `allow_from`, or set `group_policy: open` to keep the old behaviour. Once a list exists, strangers who send a direct message get a pairing code only if `unauthorized_dm_behavior: pair` is set.
  - Put those keys in the `config.yaml` block that already holds the platform's settings, then restart the gateway. A `platforms.<name>` entry replaces a root-level `<name>:` block, and lists under `gateway.platforms.<name>.extra` are not read. Telegram needs numeric user IDs; a forum's chat ID in `group_allowed_chats` covers only its General topic. DingTalk lists are compared with `senderId`. For WeCom callback, `WECOM_CALLBACK_ALLOWED_USERS` and `WECOM_CALLBACK_ALLOW_ALL_USERS` have no effect, and chat IDs take the form `<corp_id>:<chat_id>`.
  - Local terminal commands, gateway hooks and gateway quick commands no longer receive variables whose names look like credentials. List the ones a command or skill needs in `terminal.env_passthrough`, in the same case as the variable, and restart. Never list the agent's own provider or gateway keys. The Docker backend still takes names from `terminal.docker_forward_env`.
  - `execute_code` and `ultra-feature-13` are withheld, and no setting restores them. Add `terminal` to any platform whose only toolset is `code_execution`.
  - Without a token, the local API answers `403` to requests addressed to any name other than `localhost` or a loopback IP address, and to web pages not served from the same computer. Set `platforms.api_server.auth_token` for clients that can send a Bearer token. Web pages on other origins cannot connect even with a token.
  - If you use the Photon helper, run `npm install` again in `plugins/platforms/photon/sidecar`.
- fixed:
  - The first turn after `/new`, an automatic reset, the idle sweep or a gateway restart no longer replaces the chat's stored conversation. Conversations that earlier versions already replaced cannot be recovered.
  - `/background` runs are saved as their own sessions and `/btw` side questions are not saved; both used to replace the chat's stored history.
  - Several chats that start at once in a new home are each saved.
  - In chats, the agent asks its questions in the reply instead of holding the chat with the `clarify` tool.
  - `es-toolkit`, `domutils` and `parse5` are updated to versions without known security advisories.
- known_limits:
  - `/new` does not erase a conversation, and session search can find it from any other chat on the same gateway. Delete it with `reformed sessions delete <id>`, using the full ID that session search gives. If it was compressed, search again after each deletion and delete its older turns too. Full copies of large tool results stay in `cache/pruned` in the home folder under the chat's own name, so delete those files yourself. That folder also holds the only full copies for other sessions: leave files with other names alone.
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
  - The gateway refuses to start if the API token it uses refers to a variable that is not set. Under `platforms.api_server`, it uses `token`, or `auth_token` if `token` is blank.
  - Take a new snapshot after upgrading, because earlier snapshots have no checksums and a swapped file of the same size is not detected.
  - On Linux and macOS, run `chmod 600` on `mcp_auth.json` in the Reformed Agent home and in each folder under `profiles/`.
  - Check a profile export before sharing it; credentials are replaced with `[REDACTED]`, but some secrets are not detected. An export is no longer a full backup of a profile that holds keys.
  - Back up linked skills separately; skill snapshot export leaves them out. Import accepts only regular files under `skills/`. Import and export stop at 2,000 entries, 10 MiB for each file and 64 MiB in total, and refuse a linked `skills/` folder and file names that Windows cannot hold.
  - Give the vision tool only PNG, JPEG, GIF or WebP local files of up to 20 MB. It refuses paths that contain `..`, network shares (including mapped drives) and file names that contain `secret`, `credential` or `private_key`.
  - Check the skipped files that a backup import lists. It restores files outside the Reformed Agent home only to folders that an installed memory provider declares, and does not restore a file inside the home that is a link or sits behind a link that leads elsewhere.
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
- upgrade_action:
  - Upgrade from any earlier version before running `sessions prune`, then check `reformed --version`. Every listed release from `v0.22.0` to `v0.25.1` has the faults fixed here: `sessions prune 365` uses 90 days, or no age limit if `--source` is given. Upgrading cannot restore files already deleted.
  - Close interactive sessions before pruning, and leave out `--yes` to see the match count and the oldest and newest modification times before you confirm.
  - `--source` alone still removes the default 90-day cutoff, so `reformed sessions prune --source cron` can select snapshots created today. Add `--older-than 90` to keep the last 90 days.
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

- status: `superseded` (`sessions prune` fixed in `v0.25.2`)
- commit: `a2d7351c` (tag object `567c74a0`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.24.0...v0.25.0`
- notes: `docs/releases/v0.25.0.md`
- upgrade_action:
  - Non-loopback API server requires `platforms.api_server.token` (or `auth_token`) between 32 and 512 bytes with no embedded ASCII whitespace or control characters (`#1254`). Explicit loopback tokens are also capped at 512 bytes.
  - TLS private key must be a regular PEM file of at most 64 KiB (owner-only on Unix, e.g. `0600`, `#1254`).
  - Check saved scheduled jobs and remove commands that stop or restart their own gateway; the scheduler checks new and updated jobs, but does not recheck saved ones at startup (`#1138`).
  - Verify configured skill guard and tool policy before startup; CLI now honours them at startup (`#1203`, `#1223`).
- known_limits:
  - On Linux, an active Docker network namespace can stop `reformed uninstall` during its mount checks; fixed in `v0.25.1` (`#1313`).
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

- status: `superseded` (`sessions prune` fixed in `v0.25.2`)
- commit: `6d95853e` (tag object `3b068ec9`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.23.1...v0.24.0`
- notes: `docs/releases/v0.24.0.md`
- upgrade_action:
  - Saved provider keys no longer follow changed endpoints, commands, arguments or provider names (`reformed config set` requires removing or replacing the old credential first).
  - `tts` with `use_gateway: true` no longer falls back to direct OpenAI or ElevenLabs keys. The call fails if you are not signed in to Nous or not entitled to its audio route; run `reformed tools` to choose another provider.
  - Photon sidecar requires Node.js `20.19+` (20.x) or `22.12+` (Node.js 18 and 21 dropped).
  - Windows `--attach-gateway` requires matching `reformed.exe` and `reformed-desktop.exe` from `v0.24.0` or later.
  - Verify the container image by digest before you run it (`README.md#container-image`).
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

- status: `superseded` (`sessions prune` fixed in `v0.25.2`)
- commit: `0b4dceff` (tag object `63321a72`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.23.0...v0.23.1`
- notes: `docs/releases/v0.23.1.md`
- upgrade_action: Close the Windows `v0.23.0` desktop app, check `reformed-desktop-windows-x86_64.msi` against `SHA256SUMS`, then run it to upgrade in place. From `v0.22.0`, read the `v0.23.0` upgrade actions first.
- fixed:
  - Windows desktop app and bundled engine link the Visual C++ runtime statically, resolving missing `VCRUNTIME140.dll` startup failures.

## v0.23.0 (2026-12-13)

- status: `superseded` (`sessions prune` fixed in `v0.25.2`)
- commit: `eadd9f10` (tag object `d7ff3b5b`)
- compare: `https://github.com/yungSNAT/reformed-agent/compare/v0.22.0...v0.23.0`
- notes: `https://github.com/yungSNAT/reformed-agent/releases/tag/v0.23.0`
- upgrade_action:
  - Before installing, stop the existing gateway and remove its launchd service on macOS. Stop a gateway started with `hermes-ultra gateway run` with Ctrl+C in its terminal. Read `README.md#upgrading-an-existing-install` before starting the new gateway.
  - The CLI is now `reformed` and the default home is `~/.reformed-agent`. If only `~/.hermes-agent-ultra` has a profile, the CLI keeps using it. Set `HERMES_HOME` to select a particular profile.
  - Stop all schedulers that share a job store and upgrade them together; earlier versions cannot see run reservations. If a run was interrupted, check whether its work finished before retrying it. If a change was saved locally but could not sync, check the reported job ID before retrying.
  - Remove the separate dashboard service from older Compose overrides; the gateway now serves the dashboard.
  - Rust callers that build `CronJob`, `TaskResult` or `AggregateMetrics` with struct literals must set the new fields listed in the upgrade guide.
  - Rust callers that register the cron tool must call `ScheduledCronjobBackend::new(scheduler).with_creator(owner)`; a backend with no creator refuses to create jobs.
  - On minimal Debian or Ubuntu installations with X11, install `libxkbcommon-x11-0` if the desktop app reports it missing.
- added:
  - First desktop installers (Windows `x86_64` MSI, Apple silicon DMG, Linux `x86_64` AppImage).
  - Duplicate scheduled run prevention and evaluation, context and gateway behaviour fixes (`#1114`).

## v0.22.0 (2026-11-24)

- status: `legacy` (`sessions prune` fixed in `v0.25.2`)
- commit: `3e3e09d4` (tag object `dfea4f58`)
- notes: `https://github.com/yungSNAT/reformed-agent/releases/tag/v0.22.0` (no release text; facts verified from git history and `README.md`)
- details:
  - Checksummed, cosign-signed release archives for Linux `x86_64`/`aarch64`/musl, macOS `x86_64`/`aarch64` and Windows `x86_64` (published under earlier `hermes-agent-ultra` / `hermes-ultra` naming with default home `~/.hermes-agent-ultra`, prior to `.deb`/`.rpm` packages and cosign 3 signing).
