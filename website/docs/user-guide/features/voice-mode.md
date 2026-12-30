---
sidebar_position: 10
title: "Voice Mode"
description: "Turn text into speech, transcribe audio files and handle voice messages with Reformed Agent"
---

# Voice Mode

Reformed Agent has no live voice conversation in this version. It does not record from a microphone, play replies aloud or join voice channels, and it does not transcribe incoming voice messages by itself. The desktop app has no speech features. `/voice` does not turn anything on.

The agent can do 2 things with audio, each through a tool:

| Tool | What it does | Where it is on by default |
|------|--------------|---------------------------|
| `text_to_speech` | Turns text into an audio file | Chat platforms, scheduled jobs, editors and clients of `reformed mcp serve` |
| `transcription` | Turns an audio file into text | Nowhere, except to clients of `reformed mcp serve` |

`tts_premium` also makes speech, with ElevenLabs only. Turn it off separately.

Turn on either tool by name for the command line and chat platforms:

```bash
reformed tools enable text_to_speech
reformed tools enable transcription
```

Then start a new `reformed` session, or run `reformed gateway restart` for chats. For `transcription` in scheduled jobs, put this in `~/.reformed-agent/config.yaml`, restart the gateway and create the job again:

```yaml
platform_toolsets:
  cron: [hermes-cron, voice]
```

The `voice` toolset also contains a tool named `voice_mode`. It does not start voice mode in this version, so turn on `transcription` by its own name instead.

## Requirements

### Runtime Support

Both tools are part of `reformed`. There are no Python packages to install.

`transcription` works on files on the computer that runs `reformed`, so it is off when `terminal.backend` is anything but `local`. `text_to_speech` still works then, but the agent cannot choose where it saves the file.

### System Dependencies

You need extra software only for these:

| Program | When you need it |
|---------|------------------|
| `piper` and a voice model | To make speech on your own computer |
| `ffmpeg` | To have the agent convert audio with a terminal command, such as from MP3 to OGG Opus |

### API Keys

Add to `~/.reformed-agent/.env` the key for each service you use:

```bash
# Text to speech
ELEVENLABS_API_KEY=your-key
MINIMAX_API_KEY=your-key

# Transcription
# For OpenAI. HERMES_OPENAI_API_KEY and OPENAI_API_KEY work too.
VOICE_TOOLS_OPENAI_KEY=your-key
GROQ_API_KEY=your-key
MISTRAL_API_KEY=your-key
```

With a paid Nous Portal subscription, you can use the [Tool Gateway](tool-gateway.md) instead of an OpenAI key.

## Turn Text into Speech

Ask for it in your own words, such as 'Read this summary into an audio file'. The agent replies with the path of the file.

Choose the service in `~/.reformed-agent/config.yaml`:

```yaml
tts:
  provider: elevenlabs   # elevenlabs, minimax, piper, openai or the name of your own command
```

If you leave out `tts.provider`, the agent uses ElevenLabs when `ELEVENLABS_API_KEY` is set and `openai` when it is not. The agent can also pick a service for a single request.

| Provider | What it needs | File | Longest text, in characters |
|----------|---------------|------|-----------------------------|
| `elevenlabs` | `ELEVENLABS_API_KEY` | MP3 | 10,000 |
| `minimax` | `MINIMAX_API_KEY` | MP3 | 10,000 |
| `piper` | The `piper` program, and `PIPER_MODEL` set to a voice model | WAV | 5,000 |
| `openai` | The Tool Gateway, or `OPENAI_BASE_URL` set to a compatible speech server and its key in `VOICE_TOOLS_OPENAI_KEY` | Set by the server, saved as `.mp3` | 4,096 |
| Your own command | An entry under `tts.providers` | MP3, WAV, OGG or FLAC | 15,000 |

- OpenAI's own speech service is not available. Edge TTS, NeuTTS, KittenTTS, Gemini, Mistral and xAI speech are not available either.
- `OPENAI_BASE_URL` also sets the address for chat models from the `openai` provider, and for OpenAI transcription unless you set `STT_OPENAI_BASE_URL`.
- Text over the limit is cut off. Change the limit with `tts.<provider>.max_text_length`.
- Files go to the system's temporary folder unless you ask for another path. The agent does not overwrite an existing file.
- To use a different voice, tell the agent its name or ID: an ElevenLabs voice ID, a MiniMax voice ID or the path of a Piper model. A voice set in `config.yaml` is not used.
- `tts.speed` applies to `openai`, and to your own command if it contains `{speed}`. Your command gets the voice through `{voice}`.

### Use Your Own Command

Any program that reads a text file and writes an audio file can make the speech:

```yaml
tts:
  provider: my-voice
  providers:
    my-voice:
      command: "my-tts --in {input_path} --out {output_path}"
      output_format: ogg      # mp3 (default), wav, ogg or flac
      timeout_seconds: 60
```

The command must write the format that you name, because Reformed Agent does not convert it. On Windows, the command must be an `.exe` program with arguments. Scripts, pipes and redirection do not work.

## Transcribe an Audio File

With `transcription` on, give the agent the path of a file, such as 'Transcribe `/home/me/interview.mp3`'. The file goes to OpenAI, Groq or Mistral. The agent uses the first of these that has a key, in that order.

The tool recognises WAV, MP3, M4A, WebM, OGG and FLAC. Convert other formats first. Each service sets its own limit on file size.

To choose the service or model, add these to `~/.reformed-agent/.env`:

```bash
# openai, groq or mistral
STT_PROVIDER=groq
# These models are the defaults.
STT_OPENAI_MODEL=whisper-1
STT_GROQ_MODEL=whisper-large-v3-turbo
STT_MISTRAL_MODEL=voxtral-mini-latest
```

To use your own compatible server, set `STT_OPENAI_BASE_URL`, `STT_GROQ_BASE_URL` or `STT_MISTRAL_BASE_URL`, and set the matching key too. See [Speech-to-Text](../configuration.md#speech-to-text-stt).

Reformed Agent does not use a `voice` or `stt` section in `config.yaml`.

## Incoming Voice Messages

Reformed Agent does not transcribe a voice message for you on any platform. What the agent gets depends on the platform:

| Platform | What happens to a voice message |
|----------|---------------------------------|
| Telegram | Saved in `~/.reformed-agent/cache/audio`, up to 20 MB. The agent is told where the file is. |
| Weixin | Type the message instead. Some voice messages reach the agent as a `.silk` file in `~/.reformed-agent/cache/weixin`. |
| DingTalk and WeCom Callback | Ignored |
| ntfy and IRC | The agent receives text only |
| Home Assistant | The agent receives device changes only |

With `transcription` on, the agent can transcribe a Telegram voice message from the saved file. If it does not do so by itself, ask it to. A `.silk` file needs converting first.

Most other platforms only send in this version. See [Which Platforms Can Receive](../messaging/index.md#which-platforms-can-receive).

## Send Speech to a Chat

The gateway sends a file when the agent's reply contains `MEDIA:` and the full path of the file. The agent may not know this, so say it when you ask:

```text
Read today's summary into an audio file, then reply with MEDIA: followed by its full path.
```

This works for scheduled jobs that deliver to a chat too. The file must be on the computer that runs the gateway.

| Platform | How the audio arrives |
|----------|-----------------------|
| Telegram | `.ogg` and `.oga` as a voice message, `.mp3`, `.m4a` and `.aac` in the music player, and other formats as a file |
| Feishu, Matrix, WeCom, WeCom Callback and WhatsApp | As a voice or audio message, if the platform accepts the format |
| BlueBubbles, Discord, Email, Mattermost, Signal, Slack and Weixin | As a file |
| Others | Not sent as audio |

For a Telegram voice message, the file must be OGG with Opus audio. The built-in providers do not make one, so use your own command with `output_format: ogg`, or ask the agent to convert the file with `ffmpeg`.

## Related Pages

- [Telegram Setup](../messaging/telegram.md)
- [Scheduled Tasks (Cron)](cron.md)
