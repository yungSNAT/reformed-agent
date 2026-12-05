# Reformed Agent Quickstart

This guide is the fastest path from install to a working interactive session.

## 1) Install

Prebuilt binaries (Linux and macOS, `x86_64` / `aarch64`):

```bash
curl -fsSL https://github.com/yungSNAT/reformed-agent/releases/latest/download/install.sh -o install.sh
bash install.sh
```

Windows (`x86_64`, PowerShell):

```powershell
irm https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/scripts/install.ps1 -OutFile install.ps1
.\install.ps1
```

Homebrew (macOS and Linux):

```bash
test -d "$(brew --repository local/reformed)/Formula" || brew tap-new --no-git local/reformed
curl -fsSL https://github.com/yungSNAT/reformed-agent/releases/latest/download/reformed-agent.rb -o "$(brew --repository local/reformed)/Formula/reformed-agent.rb" ||
  curl -fsSL https://raw.githubusercontent.com/yungSNAT/reformed-agent/main/packaging/homebrew/reformed-agent.rb -o "$(brew --repository local/reformed)/Formula/reformed-agent.rb"
brew install local/reformed/reformed-agent
```

From source:

```bash
cargo install --git https://github.com/yungSNAT/reformed-agent hermes-cli --locked --bin reformed-agent
hash -r
```

Add `--bin hermes` only if you also want the `hermes` command; it replaces one
installed by upstream Hermes.

## 2) Run Setup Wizard

```bash
reformed-agent setup
```

Recommended wizard flow:

1. Choose `Quick setup` (or `Full setup` if you want platform/tool tuning immediately).
2. Select provider first.
3. Complete OAuth/API-key auth for that provider.
4. Pick model from the provider model list.
5. Save config when prompted.

Setup writes to the selected profile. With the renamed release's default profile the paths are:

- `~/.reformed-agent/config.yaml`
- `~/.reformed-agent/auth/`

## 3) Start Interactive Session

```bash
reformed-agent
```

Useful in-session commands:

- `/help` — command catalog
- `/model` — interactive provider/model switcher
- `/personality list` — built-in personalities with usage guidance
- `/tools` — tool registry view
- `/about` — build + parity + upstream sync snapshot

## 4) Verify Runtime Health

```bash
reformed-agent doctor --deep --snapshot
```

Optional support bundle:

```bash
reformed-agent doctor --deep --snapshot --bundle
```

## 5) Gateway Mode (Optional)

Run the gateway in the foreground. Without chat platforms it serves only cron
jobs and HTTP webhooks; `reformed-agent gateway setup` enables platforms.

```bash
reformed-agent gateway run
```

## 6) Coming from Hermes Agent

Preview what `reformed-agent migrate` would move from `~/.hermes`, then apply it:

```bash
reformed-agent migrate
reformed-agent migrate --apply
```

See [Migrating from Hermes](./README.md#migrating-from-hermes) for what moves
and what does not.
