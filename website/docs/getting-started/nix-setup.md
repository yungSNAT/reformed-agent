---
sidebar_position: 3
title: "Nix Setup"
description: "Build, install and develop Reformed Agent with its Nix flake"
---

# Nix Setup

Reformed Agent has a Nix flake that builds the `reformed` program from source and gives you a development shell. It works on Linux and macOS.

The flake has no NixOS module, container mode, overlay or checks. On NixOS, install the package below and run the agent as your own user.

## Prerequisites

- Nix with flakes turned on
- an API key or a local model server for the agent to use

## Run Without Installing

Nix downloads the source and builds it the first time, which can take a while:

```bash
nix run github:yungSNAT/reformed-agent -- setup
nix run github:yungSNAT/reformed-agent -- chat
```

## Install

```bash
nix profile install github:yungSNAT/reformed-agent
reformed setup
reformed chat
```

The package has only the `reformed` program. From here, follow the [standard installation](./installation.md) guide. Your settings are in `~/.reformed-agent`, as with every other install.

## Build From a Checkout

```bash
git clone https://github.com/yungSNAT/reformed-agent.git
cd reformed-agent
nix build
./result/bin/reformed --version
```

## Development Shell

```bash
nix develop
```

The shell has the stable Rust toolchain, `rust-analyzer` and the libraries that the build needs. Run the checks in [Contributing](/developer-guide/contributing) from there.

## Run the Gateway

`reformed gateway install` sets up a user service, and `reformed gateway start` starts it. Nix does not manage the service or `config.yaml`, so `reformed config set` works as usual. After an update, run `reformed gateway install` again if the program's path changed.

## Update

```bash
nix profile upgrade --all
```
