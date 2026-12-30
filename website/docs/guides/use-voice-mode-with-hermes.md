---
sidebar_position: 8
title: "Use Voice Mode with Hermes"
description: "Set up Telegram so that the agent can transcribe your voice messages and send speech back"
---

# Use Voice Mode with Hermes

Reformed Agent has no live voice conversation in this version. This guide sets up the nearest thing: you send a voice message in Telegram, the agent transcribes it, and it sends speech back when you ask. See [Voice Mode](../user-guide/features/voice-mode.md) for every setting and for the other platforms.

## 1. Set Up Telegram

Follow [Telegram Setup](../user-guide/messaging/telegram.md) and check that the agent answers a text message.

## 2. Add the Keys

Add to `~/.reformed-agent/.env` one key for transcription and one for speech:

```bash
# Transcription
GROQ_API_KEY=your-key
# Speech
ELEVENLABS_API_KEY=your-key
```

[API Keys](../user-guide/features/voice-mode.md#api-keys) lists the other services.

## 3. Turn On Transcription

```bash
reformed tools enable transcription
reformed gateway restart
```

Chat platforms already have the speech tool.

## 4. Try It

Send the bot a voice message. The agent is told where the file is saved and can pass it to the transcription tool. If it does not, write 'Transcribe that and answer it'.

For a spoken reply, ask:

```text
Read your answer into an audio file, then reply with MEDIA: followed by its full path.
```

The reply arrives as an audio file. To get a Telegram voice message instead, see [Send Speech to a Chat](../user-guide/features/voice-mode.md#send-speech-to-a-chat).

## If It Does Not Work

- **The agent says that it cannot transcribe.** Run `reformed tools list --platform telegram` and check that `transcription` is enabled. Also check that `terminal.backend` is `local`, because the list does not show that.
- **The agent says that no provider is configured.** Check the key in `~/.reformed-agent/.env`, then restart the gateway.
- **You get a file path instead of audio.** The reply must contain `MEDIA:` and the full path of a file on the computer that runs the gateway.
