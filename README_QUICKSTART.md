# Reformed Agent Quickstart

This guide is the fastest path from install to a working interactive session.

## 1) Install

These commands install v0.22.0, the published release, by its tag; its command
is `hermes-ultra` and its home is `~/.hermes-agent-ultra`, and this guide uses
those names. From the next release they become `reformed` and `~/.reformed-agent`
(see the [README](./README.md)).

Prebuilt binaries (Linux and macOS, `x86_64` / `aarch64`):

```bash
curl -fsSL https://github.com/yungSNAT/reformed-agent/releases/download/v0.22.0/install.sh -o install.sh
bash install.sh v0.22.0
```

Windows (`x86_64`, PowerShell):

```powershell
irm https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/scripts/install.ps1 -OutFile install.ps1
.\install.ps1 -Version v0.22.0
```

This installs the v0.22.0 binary as `reformed.exe`: on Windows, type `reformed`
wherever this guide says `hermes-ultra`.

Homebrew (macOS and Linux):

```bash
test -d "$(brew --repository local/reformed)/Formula" || brew tap-new --no-git local/reformed
curl -fsSL https://github.com/yungSNAT/reformed-agent/releases/download/v0.22.0/hermes-agent-ultra.rb -o "$(brew --repository local/reformed)/Formula/hermes-agent-ultra.rb"
brew install local/reformed/hermes-agent-ultra
```

From source:

```bash
cargo install --git https://github.com/yungSNAT/reformed-agent --tag v0.22.0 hermes-cli --locked --bin hermes-agent-ultra --bin hermes-ultra
hash -r
```

Add `--bin hermes` only if you also want the `hermes` command; it replaces one
installed by upstream Hermes.

## 2) Run Setup Wizard

```bash
hermes-ultra setup
```

Recommended wizard flow:

1. Choose `Quick setup` (or `Full setup` if you want platform/tool tuning immediately).
2. Select provider first.
3. Complete OAuth/API-key auth for that provider.
4. Pick model from the provider model list.
5. Save config when prompted.

Setup writes config under:

- `~/.hermes-agent-ultra/config.yaml`
- `~/.hermes-agent-ultra/auth/`

## 3) Start Interactive Session

```bash
hermes-ultra
```

Useful in-session commands:

- `/help` — command catalog
- `/model` — interactive provider/model switcher
- `/personality list` — built-in personalities with usage guidance
- `/tools` — tool registry view
- `/about` — build + parity + upstream sync snapshot

## 4) Verify Runtime Health

```bash
hermes-ultra doctor --deep --snapshot
```

Optional support bundle:

```bash
hermes-ultra doctor --deep --snapshot --bundle
```

## 5) Gateway Mode (Optional)

Run the gateway in the foreground. Without chat platforms it serves only cron
jobs and HTTP webhooks; `hermes-ultra gateway setup` enables platforms.

```bash
hermes-ultra gateway run
```

## 6) Coming from Hermes Agent

Preview what `hermes-ultra migrate` would move from `~/.hermes`, then apply it:

```bash
hermes-ultra migrate
hermes-ultra migrate --apply
```

See [Migrating from Hermes](./README.md#migrating-from-hermes) for what moves
and what does not.
