---
sidebar_position: 9
title: "Voice & TTS"
description: "Set up text-to-speech providers, use your own speech command and control the speech tools"
---

# Voice & TTS

This page is the reference for text-to-speech: each provider, its settings, custom commands and the tools. To make your first audio file or send speech to a chat, start with [Voice Mode](voice-mode.md).

## Text-to-Speech

The agent makes speech with the `text_to_speech` tool. 4 providers are built in, and you can add your own command:

| Provider | Default voice | Model | File | Time limit |
|----------|---------------|-------|------|------------|
| [`elevenlabs`](#elevenlabs) | `21m00Tcm4TlvDq8ikWAM` | `eleven_multilingual_v2` | MP3 | None |
| [`minimax`](#minimax) | `English_Graceful_Lady` | `speech-2.8-hd` | MP3 | 60 seconds |
| [`piper`](#piper) | The model in `PIPER_MODEL` | The voice is the model | WAV | None |
| [`openai`](#openai-compatible-server) | `alloy` | `tts-1` | Set by the server, saved as `.mp3` | None |
| [Your own command](#custom-command-providers) | None | From your settings | MP3, WAV, OGG or FLAC | 60 seconds, or your own |

`openai` means the Tool Gateway or a compatible server, not OpenAI's own speech service. That service, Edge TTS, NeuTTS, KittenTTS, Gemini, Mistral and xAI speech are not available in this version.

### Choose a Provider

Set the provider in `~/.reformed-agent/config.yaml`:

```yaml
tts:
  provider: minimax
```

`text_to_speech` uses the first of these that applies:

1. The [Tool Gateway](#tool-gateway), if `tts.use_gateway` is `true`.
2. The provider that the agent names for that request, such as when you ask for Piper.
3. `tts.provider`.
4. `elevenlabs`, if `ELEVENLABS_API_KEY` is set.
5. `openai`.

If none of these is set up, the tool makes no file and returns an error that tells the agent what to change.

The agent is shown only the 4 built-in names, so choose your own command with `tts.provider`.

After you change a setting or key, start a new `reformed` session, or run `reformed gateway restart` for chats and scheduled jobs.

### What the Agent Can Set

Ask in your own words for any of these:

| Argument | Meaning |
|----------|---------|
| `text` | The text to speak. Required. |
| `voice` | A voice name or ID, or the path of a Piper model |
| `provider` | `elevenlabs`, `openai`, `minimax` or `piper` |
| `output_path` | Where to save the file. See [Where Files Go](#where-files-go). |
| `speed` | The speed, where `1` is normal. For `openai` and for commands that contain `{speed}`. |

`PIPER_MODEL` sets the default voice for Piper. The other providers have no such setting, so tell the agent if you always want the same voice.

### Settings

These settings go under `tts` in `config.yaml`:

| Setting | Meaning |
|---------|---------|
| `provider` | The provider to use |
| `use_gateway` | `true` sends all `text_to_speech` requests through the Tool Gateway |
| `speed` | The speed when the agent sets none, from 0.25 to 4. For `openai` and for commands that contain `{speed}`. |
| `openai.speed` | The same for `openai` only. Used before `speed`. |
| `<provider>.max_text_length` | The [longest text](#input-length-limits), such as `minimax.max_text_length` |
| `providers.<name>` | [Your own command](#custom-command-providers) |

Keys, models and addresses for the built-in providers go in `~/.reformed-agent/.env`, as shown below.

If the environment has `HERMES_TTS_CONFIG_JSON`, its value replaces the whole `tts` section. It must be the same settings written as JSON.

With `safety.cloud_escalation: never` in `config.yaml`, `elevenlabs` does not work, and `minimax` and `openai` work only with a service on the same computer.

### ElevenLabs

```bash
ELEVENLABS_API_KEY=your-key
```

To change the voice, give the agent the ID of an ElevenLabs voice, not its name.

To use another model, set `tts.elevenlabs.model_id` in `config.yaml` to an ID from ElevenLabs' [list of models](https://elevenlabs.io/docs/overview/models). The model also sets the text limit: 40,000 characters for `eleven_flash_v2_5`, 30,000 for `eleven_flash_v2`, 5,000 for `eleven_v3` and 10,000 for any other.

### MiniMax

```bash
MINIMAX_API_KEY=your-key
# Optional. These are the defaults.
MINIMAX_MODEL=speech-2.8-hd
MINIMAX_BASE_URL=https://api.minimax.io/v1/t2a_v2
```

`MINIMAX_BASE_URL` must be the full address of the speech service. It must start with `https://`, unless the service is on the same computer. The `minimax` provider for chat models reads the same variable and needs a different address, so leave it out if you use both.

To change the voice, give the agent a MiniMax voice ID.

### Piper

Piper makes speech on your own computer and needs no key. Install the program and download a voice:

```bash
pip install piper-tts
python3 -m piper_tts.download_voices en_US-lessac-medium
```

The voice is saved in the current folder. Piper has [a list of voices](https://github.com/OHF-Voice/piper1-gpl/blob/main/docs/VOICES.md) and [samples](https://rhasspy.github.io/piper-samples/).

Then set the full path of the voice file:

```bash
PIPER_MODEL=/home/me/voices/en_US-lessac-medium.onnx
```

These are optional:

| Variable | Meaning |
|----------|---------|
| `PIPER_BINARY` | The path of the `piper` program, if it is not on your `PATH` |
| `PIPER_CONFIG` | The path of the voice's `.json` file, if it is not beside the voice |
| `PIPER_SPEAKER` | The number of the speaker, for a voice that has several |
| `PIPER_LENGTH_SCALE` | How long each sound lasts. A higher number gives slower speech. |
| `PIPER_NOISE_SCALE` | How much the sound varies |
| `PIPER_NOISE_W` | How much the length of sounds varies |

To use another voice for 1 request, give the agent the path of its file.

### OpenAI-Compatible Server

To use a speech server that accepts OpenAI's `/audio/speech` requests, set its address and key:

```bash
OPENAI_BASE_URL=http://localhost:8880/v1
VOICE_TOOLS_OPENAI_KEY=your-key
```

- Do not end the address with a slash.
- Set a key even if your server does not check it.
- The server must accept the model name `tts-1`. The voice is `alloy` unless the agent names another.
- `OPENAI_BASE_URL` also changes other OpenAI features. See [Turn Text into Speech](voice-mode.md#turn-text-into-speech).

Then set `tts.provider: openai`.

### Tool Gateway

With a paid Nous Portal subscription, `openai` can use the [Tool Gateway](tool-gateway.md) instead of a server of your own. Once you turn the gateway on and sign in, `openai` always uses it, even if `OPENAI_BASE_URL` is set. The voice and model are the same as above.

To send every `text_to_speech` request there, whatever the provider:

```yaml
tts:
  use_gateway: true
```

### Input length limits

`text_to_speech` cuts off text that is over the limit for the provider. For a long text, ask the agent to make several files.

| Provider | Longest text, in characters |
|----------|-----------------------------|
| `elevenlabs` | 10,000 |
| `minimax` | 10,000 |
| `piper` | 5,000 |
| `openai` | 4,096 |
| Your own command | 15,000 |

To change a limit, set `max_text_length` for that provider:

```yaml
tts:
  minimax:
    max_text_length: 5000
  providers:
    my-voice:
      command: "my-tts --in {input_path} --out {output_path}"
      max_text_length: 20000
```

Use a whole number above 0, without quotation marks. Any other value leaves the default in place. The service may still refuse text that is over its own limit.

### Custom command providers

Any program that reads a text file and writes an audio file can be a provider. Reformed Agent saves the text in a temporary UTF-8 file, runs your command and checks that it wrote the audio file.

This example uses [eSpeak NG](https://github.com/espeak-ng/espeak-ng), which is free and runs on your own computer:

```yaml
tts:
  provider: espeak
  providers:
    espeak:
      command: "espeak-ng -f {input_path} -w {output_path}"
      output_format: wav
```

On Linux and macOS, the command runs in `sh`, so pipes and redirection work. This one makes a file that Telegram can play as a voice message:

```yaml
tts:
  provider: espeak-ogg
  providers:
    espeak-ogg:
      command: "espeak-ng -f {input_path} --stdout | ffmpeg -loglevel error -i pipe:0 -c:a libopus {output_path}"
      output_format: ogg
```

The command runs with your user's permissions. Keep the key for your speech service in `~/.reformed-agent/.env`. The command gets it as an environment variable.

#### Placeholders

| Placeholder | Meaning |
|-------------|---------|
| `{input_path}` | The path of the text file. `{text_path}` means the same. |
| `{output_path}` | The path where your command must write the audio |
| `{format}` | `mp3`, `wav`, `ogg` or `flac` |
| `{voice}` | The voice that the agent asked for, or an empty value if it named none |
| `{model}` | The `model` key of this provider, or an empty value |
| `{speed}` | The speed that the agent asked for, or the `speed` key of this provider, or `tts.speed`, or `1` |

Write the names in lower case, as shown. Anything else in braces stays as it is. For a literal `{` or `}`, write `{{` or `}}`.

On Linux and macOS, each value is quoted for the shell, with or without quotation marks around the placeholder. On Windows, each value stays 1 argument, even if it contains spaces.

`${NAME}` in capitals is filled in from the environment before the command runs, on every system.

#### Optional keys

Only `command` is required.

| Key | Default | Meaning |
|-----|---------|---------|
| `output_format` | `mp3` | `mp3`, `wav`, `ogg` or `flac`. `format` means the same. |
| `timeout_seconds` | `60` | How long the command may run. `timeout` means the same. |
| `max_text_length` | `15000` | Longer text is cut off |
| `model` | None | The value of `{model}` |
| `speed` | `tts.speed` | The value of `{speed}` when the agent sets none, from 0.25 to 4 |
| `type` | `command` | You can leave it out. With any other value, the entry is not used. |

`output_format` does not convert anything. It sets `{format}` and the ending of the file name, and your command must write that format. If the agent chooses a path that ends in `.mp3`, `.wav`, `.ogg` or `.flac`, that ending is used instead.

#### Windows

On Windows, the command runs without a shell:

- The first word must be an `.exe` program. `piper` means `piper.exe`. Scripts such as `.bat`, `.cmd` and `.ps1` files do not work, and neither does `cmd.exe`.
- If the name has a dot in it, write the ending too, such as `python3.14.exe`.
- Pipes and redirection do not work. Put them in a script and run it with its interpreter.
- Use forward slashes in paths. If a path contains spaces, put it in single quotation marks too.
- `~` and `%NAME%` are not filled in. Use `${NAME}` inside single quotation marks.
- A word that starts with `#` begins a comment, unless you quote it.
- The first word cannot contain a placeholder.

```yaml
tts:
  provider: my-voice
  providers:
    my-voice:
      command: "python '${USERPROFILE}/tts/speak.py' {input_path} {output_path}"
```

#### Names

Use any name except those of the built-in providers and of the services that are not available: `elevenlabs`, `openai`, `minimax`, `piper`, `edge`, `edge-tts`, `edge_tts`, `neutts`, `kittentts`, `mistral`, `gemini` and `xai`. A command under one of these names is not used. Capital letters make no difference.

#### If the Command Fails

The agent gets an error if the command:

- cannot start
- ends with an exit code other than 0, in which case the error includes what the command wrote to standard error
- writes no file, or an empty one
- runs past its time limit

Reformed Agent ignores what the command writes to standard output.

### The `tts_premium` Tool

`tts_premium` is a second speech tool that uses ElevenLabs only. It is offered in the same places as `text_to_speech`, even if you have not set `ELEVENLABS_API_KEY`, but it needs that key to work.

It makes the same MP3 file as `text_to_speech` does with `elevenlabs`, with these differences:

- It takes only `text` and `voice`.
- It ignores the `tts` section in `config.yaml`.
- It does not cut off long text.
- It always saves to the temporary folder.

If you want all speech to go through another provider, turn `tts_premium` off.

### Turn the Tools On or Off

Both tools are in the `tts` toolset:

| Where | On by default |
|-------|---------------|
| Chat platforms and scheduled jobs | Yes |
| [Editors](acp.md) | Yes, unless you set `platform_toolsets.cli`, which editors then follow |
| Clients of `reformed mcp serve` | Yes |
| Command line, terminal interface and API server | No |
| Desktop app | Not available |

```bash
reformed tools enable text_to_speech
reformed tools disable tts_premium
```

Each command applies to 1 tool, on every platform in the table except `reformed mcp serve` and the desktop app. Restart or start a new session, as above. If you created a scheduled job whilst a tool was off, create the job again after you turn the tool on.

To choose the tools for 1 platform, see [Toolsets Reference](../../reference/toolsets-reference.md#per-platform-configyaml).

### Where Files Go

Files go to the system's temporary folder under a new name, such as `hermes_tts_<id>.mp3`. Reformed Agent does not delete them.

To keep a file, ask the agent to save it somewhere else. The path must:

- be in a folder that exists
- not be the path of an existing file
- not contain `..`
- not be a network path, such as `\\server\share`
- be inside `HERMES_WRITE_SAFE_ROOT`, if you set that variable

Ask for a name that ends in `.mp3`, or in `.wav` for Piper, because the built-in providers write the same format whatever the name. If `terminal.backend` is anything but `local`, the agent cannot choose the path.

To send the file to a chat, see [Send Speech to a Chat](voice-mode.md#send-speech-to-a-chat).

## Voice Message Transcription (STT)

Reformed Agent does not transcribe voice messages by itself, but the agent can turn an audio file into text with its `transcription` tool. See [Transcribe an Audio File](voice-mode.md#transcribe-an-audio-file).
