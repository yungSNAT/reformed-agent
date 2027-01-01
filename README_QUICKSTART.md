# Reformed Agent quickstart

[Reformed Agent v1.0.0](https://github.com/yungSNAT/reformed-agent/releases/tag/v1.0.0)
installs the `reformed` command. You can check the version and the selected
profile before signing in.

**Upgrading from v0.22.0?** Read [Upgrading an existing install](./README.md#upgrading-an-existing-install)
first, especially if you run a gateway. Keep your existing profile in place.
You do not need to migrate it to use the new command.

## Install the CLI

Choose one method. Start in an empty working folder. Stop if any step fails.
The first 2 examples check
the downloaded installer, install the CLI without starting setup and put it on
the current shell’s path. For later shells, use the installed folder shown by
the installer. See [Install](./README.md#install) for package managers, manual
downloads, signature checks and desktop installers.

### Linux or macOS

Run in Bash on Linux (`x86_64`, `aarch64`, `armv7` hard float, `i686` or
`riscv64`) or macOS (`x86_64` or `aarch64`).

```bash
curl -fsSL https://github.com/yungSNAT/reformed-agent/releases/download/v1.0.0/install.sh -o install.sh &&
  printf '%s  install.sh\n' 0c7a06ad2e0bdcde262c2472ebb96b6e67d7304124248aebd4f5f9733153ef5d |
  if command -v sha256sum >/dev/null; then sha256sum -c -; else shasum -a 256 -c -; fi &&
  bash install.sh v1.0.0 --skip-setup --dir "$HOME/.local/bin" &&
  export PATH="$HOME/.local/bin:$PATH"
```

### Windows

Run in PowerShell 7 on `x86_64`, `aarch64` or `i686`.

```powershell
& {
    $ErrorActionPreference = 'Stop'
    Invoke-WebRequest 'https://github.com/yungSNAT/reformed-agent/releases/download/v1.0.0/install.ps1' -OutFile install.ps1
    if ((Get-FileHash .\install.ps1 -Algorithm SHA256).Hash -ne 'c3ccde656df3c9d7965e4d90515d1f30c0cbe5a6fb651eb5e88d0ba348391f74') {
        throw 'Installer checksum mismatch'
    }
    $bin = Join-Path $env:LOCALAPPDATA 'Programs\ReformedAgent'
    .\install.ps1 -Version v1.0.0 -InstallDir $bin -SkipSetup -NoModifyPath
    if (-not $?) { throw 'Installation failed' }
    $env:Path = "$bin;$env:Path"
}
```

### Other installation methods

See [Homebrew and other packages](./README.md#prebuilt-binaries) or
[build from source](./README.md#from-source). These instructions follow the
current release or source tree. Use the installers above for v1.0.0.

## Check the version and profile

Run both commands in the same shell. Neither needs a provider key.

```bash
reformed --version
reformed config path
```

Stop if the first result is not `Reformed Agent 1.0.0`.
Check the folder in the second result before
you run setup or start a session. With no home override, the CLI uses
`~/.reformed-agent` for a fresh install. If only `~/.hermes-agent-ultra`
contains a profile, the CLI keeps using it. If both contain profiles, it
selects `~/.reformed-agent`. The check leaves the earlier profile in place.

If the folder is unexpected, stop here. Follow the
[profile selection instructions](./README.md#upgrading-an-existing-install)
and run `reformed config path` again. Set `HERMES_HOME` to the existing folder
before installation and leave it set when running the CLI to use that profile.

## Set up a provider

Skip this step if the selected profile already has the settings you need.

```bash
reformed setup
```

Choose quick or full setup, select a provider, sign in and select a model.
Save the configuration when prompted.

## Start a session

```bash
reformed
```

Use `/help` for commands, `/model` to switch models, `/personality list` for
personalities, `/tools` for available tools and `/about` for build information.

## Check runtime health

```bash
reformed doctor --deep --snapshot
```

Add `--bundle` to create a support bundle. Review it before sharing.

## Run the gateway (optional)

`reformed gateway setup` configures chat platforms and marks those that can only
send messages for now, such as Discord and Slack. To run the gateway in the
foreground, use the following command.

```bash
reformed gateway run
```

To connect an API client, configure
[gateway API access](website/docs/reference/cli-commands.md#gateway-api-access).
Setting `API_SERVER_KEY` alone has no effect. The profile must reference it.

## Migrate from Hermes Agent

This is for an upstream Hermes Agent profile under `~/.hermes`. To preview
the proposed migration, run the following command.

```bash
reformed migrate
```

Review the preview and [what moves](./README.md#migrating-from-hermes).
Run `reformed migrate --apply` only if you want to proceed.
