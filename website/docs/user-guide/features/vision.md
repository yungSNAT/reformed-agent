---
title: Vision and pictures
description: Ask Hermes to look at a picture from the terminal, Telegram or Weixin.
sidebar_label: Vision and pictures
sidebar_position: 7
---

# Vision and pictures

Hermes can look at a picture, such as a screenshot or a diagram, and answer questions about it. Give it the picture as a file or as a web address.

## In the `hermes` chat

Type `/image`, the full path of the file and your question, and press Enter:

```text
/image /home/you/Pictures/error.png What does this error mean?
```

You can also leave the question out, press Enter and type it as your next message. Hermes puts the path in front of your question, and the agent can open the file with its [`vision_analyze` tool](#the-vision_analyze-tool).

Hermes holds 1 path at a time. Another `/image <path>` replaces it, `/image` on its own shows it and `/image clear` removes it. The [slash commands reference](/reference/slash-commands) lists the other commands.

You can also write a question that includes the file's path or a web address, such as `What does /home/you/error.png show?`. A message may start with a path such as `/home/you/error.png`, but the chat reads a first word with only 1 `/`, such as `/error.png`, as a command.

The desktop app cannot attach pictures yet.

## In the TUI

The TUI is a newer interface that you [run from a checkout of the repository](https://github.com/yungSNAT/reformed-agent/blob/main/ui-tui/README.md). To attach a picture, paste the full path of the file into the message box, or type `/image` and the full path. You can also drop the file on the window if your terminal turns a dropped file into its path. All of this needs the gateway that the TUI starts itself.

The TUI takes PNG, JPEG, GIF, WebP and BMP files of up to 25 MB each.

Whether your chat model sees the picture depends on the provider:

- On `anthropic`, `openrouter`, `nous`, `qwen-oauth` and `xiaomi`, a model that can read pictures sees it, with that 1 message only. So do the models on a short built-in list, such as `gpt-4o`, `gpt-4.1`, `o3` and `gemini-2.5-pro`.
- For another model that can read pictures, set `image_input_mode: native` under `agent:` in `~/.reformed-agent/config.yaml`.
- On `openai-codex`, and on GitHub Copilot with GPT-5 or later except `gpt-5-mini`, use `/image` in the `hermes` chat instead.

`/terminal-setup` is a TUI command that sets up key bindings in VS Code, Cursor and Windsurf, and it does not affect pictures.

## In messaging apps

Send the picture to your bot on Telegram or Weixin. Hermes saves it on the computer that runs the gateway and adds the path of the file to your message. The agent can then open it with `vision_analyze`. A Telegram bot can download files of up to 20 MB.

Hermes does not save pictures that you send on other platforms yet.

## If the picture is on your clipboard

You cannot paste a picture from the clipboard into the terminal yet. `/paste` in the `hermes` chat reads only text. Save the picture to a file, then use `/image <path>`.

Over SSH, Hermes looks for the file on the remote computer, so copy it there first. Run this on your own computer:

```bash
scp error.png you@server:/home/you/error.png
```

Then type this in the chat:

```text
/image /home/you/error.png
```

## The `vision_analyze` tool

`vision_analyze` sends the picture to a vision model of its own, not to your chat model. By default it uses OpenAI, with the key in `OPENAI_API_KEY`.

To use another provider, set `AUXILIARY_VISION_PROVIDER` in `~/.reformed-agent/.env` to `openrouter`, `trustedrouter`, `nous`, `gemini`, `xai`, `zai`, `gmi`, `huggingface` or `ollama`, and set that provider's API key there too. `ollama` needs no key. To use another model, set `AUXILIARY_VISION_MODEL`, which `huggingface` always needs.

The `hermes` chat leaves this tool out if your chat model is one that Hermes lists as text only, such as `deepseek-chat` or `o3-mini`. To add it, run `reformed tools enable vision_analyze` and start a new chat.

It opens PNG, JPEG, GIF and WebP files of up to 20 MB. It also takes an `http` or `https` address. The vision provider fetches that address, so it must be public.

If your terminal backend is not `local`, for example `docker` or `ssh`, the tool does not open files by path. Give it a web address instead.
