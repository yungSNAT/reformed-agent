---
title: Vision and pictures
description: Ask Hermes to look at a picture from the terminal, Telegram or Weixin.
sidebar_label: Vision and pictures
sidebar_position: 7
---

# Vision and pictures

Hermes can look at a picture, such as a screenshot or a diagram, and answer questions about it. Give it the picture as a file or as a web address.

## In the `hermes` chat

Type `/image` and the full path of the file, without quotation marks, and press Enter:

```text
/image /home/you/Pictures/error.png
```

Then type your question as a new message and press Enter. Hermes puts the path in front of your question, and the agent can open the file with its [`vision_analyze` tool](#the-vision_analyze-tool).

Hermes holds 1 path at a time. Another `/image <path>` replaces it, `/image` on its own shows it and `/image clear` removes it. The [slash commands reference](/reference/slash-commands) lists the other commands.

You can also write a question that includes the file's path or a web address, such as `What does /home/you/error.png show?`. Do not start the message with `/`, because the chat reads that as a command.

The desktop app cannot attach pictures yet, and its agent has no tool that can look at one.

## In the TUI

The TUI is a newer interface that you [run from a checkout of the repository](https://github.com/yungSNAT/reformed-agent/blob/main/ui-tui/README.md). To attach a picture, paste the full path of the file into the message box, or type `/image` and the full path. You can also drop the file on the window if your terminal turns a dropped file into its path. All of this needs the gateway that the TUI starts itself.

The TUI takes PNG, JPEG, GIF, WebP and BMP files of up to 25 MB each.

Whether your chat model sees the picture depends on the model:

- It sees the picture, with that 1 message only, if you use the `anthropic`, `openrouter`, `nous`, `qwen-oauth` or `xiaomi` provider and the model can read pictures. The same goes for models on a short built-in list, such as `gpt-4o`, `gpt-4.1`, `o3` and `gemini-2.5-pro`. GPT-5 models are not on that list.
- Do not attach a picture on the `openai-codex` provider, or on GitHub Copilot with GPT-5 or later, except `gpt-5-mini`. The model gets the file's raw data as text, which it cannot see as a picture and which can use a very large number of tokens.
- Most other models get only the path of the file and cannot open it, because the TUI does not offer `vision_analyze` yet. If your model can read pictures, set `image_input_mode: native` under `agent:` in `~/.reformed-agent/config.yaml`.

If your model cannot see pictures in the TUI, use `/image` in the `hermes` chat.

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

To use another provider, set `AUXILIARY_VISION_PROVIDER` in `~/.reformed-agent/.env` to `openrouter`, `nous`, `gemini`, `xai`, `zai`, `gmi`, `huggingface` or `ollama`, and set that provider's API key there too. `ollama` needs no key. To use another model, set `AUXILIARY_VISION_MODEL`, which `huggingface` always needs.

The `hermes` chat leaves this tool out if your chat model is one that Hermes lists as text only, such as `deepseek-chat` or `o3-mini`. To add it, run `reformed tools enable vision_analyze` and start a new chat.

It opens PNG, JPEG, GIF and WebP files of up to 20 MB. It also takes an `http` or `https` address. The vision provider fetches that address, so it must be public.

If your terminal backend is not `local`, for example `docker` or `ssh`, the tool does not open files by path. Give it a web address instead.
