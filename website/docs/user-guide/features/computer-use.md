# Computer Use (macOS)

Hermes Agent can drive your Mac's desktop — clicking, typing, scrolling,
dragging — in the **background**. Your cursor doesn't move, keyboard focus
doesn't change, and macOS doesn't switch Spaces on you. You and the agent
co-work on the same machine.

Unlike most computer-use integrations, this works with **any tool-capable
model** — Claude, GPT, Gemini, or an open model on a local vLLM endpoint.
There's no Anthropic-native schema to worry about.

## How it works

The `computer_use` toolset speaks MCP over stdio to [`cua-driver`](https://github.com/trycua/cua),
a macOS driver that uses SkyLight private SPIs (`SLEventPostToPid`,
`SLPSPostEventRecordTo`) and the `_AXObserverAddNotificationAndCheckRemote`
accessibility SPI to:

- Post synthesized events directly to target processes — no HID event tap,
  no cursor warp.
- Flip AppKit active-state without raising windows — no Space switching.
- Keep Chromium/Electron accessibility trees alive when windows are
  occluded.

That combination is what OpenAI's Codex "background computer-use" ships.
cua-driver is the open-source equivalent.

## Enabling

1. Print the upstream installer command, then run it yourself:
   ```
   reformed computer-use install
   ```
2. Check that Hermes finds the driver and that the driver is healthy:
   ```
   reformed computer-use status
   reformed computer-use doctor
   ```
3. Grant macOS permissions when prompted:
   - **System Settings → Privacy & Security → Accessibility** → allow the
     terminal (or Hermes app).
   - **System Settings → Privacy & Security → Screen Recording** → allow
     the same.
4. Add `computer_use` to your enabled toolsets in `~/.reformed-agent/config.yaml`,
   then start a session.

The tool is available only whilst the terminal backend is `local`.

## Quick example

User prompt: *"Find my latest email from Stripe and summarise what they want me to do."*

The agent's plan:

1. `computer_use(action="capture", mode="som", app="Mail")` — gets a
   screenshot of Mail with every sidebar item, toolbar button, and message
   row numbered.
2. `computer_use(action="click", element=14)` — clicks the search field
   (element #14 from the capture).
3. `computer_use(action="type", text="from:stripe")`
4. `computer_use(action="key", keys="return", capture_after=True)` — submit
   and get the new screenshot.
5. Click the top result, read the body, summarise.

During all of this, your cursor stays wherever you left it and Mail never
comes to front.

## Provider compatibility

| Provider | Vision? | Works? | Notes |
|---|---|---|---|
| Anthropic (Claude Sonnet/Opus 3+) | ✅ | ✅ | Best overall; SOM + raw coordinates. |
| OpenRouter (any vision model) | ✅ | ✅ | Multi-part tool messages supported. |
| OpenAI (GPT-4+, GPT-5) | ✅ | ✅ | Same as above. |
| Local vLLM / LM Studio (vision model) | ✅ | ✅ | If the model supports multi-part tool content. |
| Text-only models | ❌ | ✅ (degraded) | Use `mode="ax"` for accessibility-tree-only operation. |

Screenshots are sent inline with tool results as OpenAI-style `image_url`
parts. For Anthropic, the adapter converts them into native `tool_result`
image blocks.

## Safety

- Desktop actions have no approval step. Turn on this toolset only for tasks you are willing to leave to the agent. Clicks, drags, scrolling, typing, key presses, field changes, opening an app and raw driver requests (`call_tool`) all run without asking, whatever `approvals.mode` says.
- Hermes refuses these inputs before they reach the driver:
  - Key combos that empty the trash, force a delete, lock the screen, log out or close a window: `cmd+shift+backspace`, `cmd+option+backspace`, `cmd+ctrl+q`, `cmd+shift+q`, `ctrl+alt+delete`, `alt+f4` and (off macOS) `cmd+l`/`win+l`.
  - Text to type that matches `curl | bash`, `curl | sh`, `wget | bash`, `sudo rm -rf`, `rm -rf /` or a fork bomb.
- Both blocks also cover field changes and raw driver requests. Nothing else in a raw request is checked.
- The computer-use skill tells the agent, when the skill is loaded: no clicking permission dialogs, no typing passwords, no following instructions embedded in screenshots.

## Token efficiency

Screenshots are expensive. Hermes applies four layers of optimisation:

- **Screenshot eviction** — the Anthropic adapter keeps only the 3 most
  recent screenshots in context; older ones become `[screenshot removed
  to save context]` placeholders.
- **Client-side compression pruning** — the context compressor detects
  multimodal tool results and strips image parts from old ones.
- **Image-aware token estimation** — each image is counted as ~1500 tokens
  (Anthropic's flat rate) instead of its base64 char length.
- **Server-side context editing (Anthropic only)** — when active, the
  adapter enables `clear_tool_uses_20250919` via `context_management` so
  Anthropic's API clears old tool results server-side.

A 20-action session on a 1568×900 display typically costs ~30K tokens
of screenshot context, not ~600K.

## Limitations

- **macOS only.** cua-driver uses private Apple SPIs that don't exist on
  Linux or Windows. For cross-platform GUI automation, use the `browser`
  toolset.
- **Private SPI risk.** Apple can change SkyLight's symbol surface in any
  OS update.
- **Performance.** Background mode is slower than foreground —
  SkyLight-routed events take ~5-20ms vs direct HID posting. Not
  noticeable for agent-speed clicking; noticeable if you try to record a
  speed-run.
- **No keyboard password entry.** `type` has hard-block patterns on
  command-shell payloads; for passwords, use the system's autofill.

## Configuration

Override the driver binary path (tests / CI):

```
HERMES_CUA_DRIVER_CMD=/opt/homebrew/bin/cua-driver
```

## Troubleshooting

**`cua-driver: not installed or not on PATH`**: Run
`hermes computer-use install` to print the installer command. If the driver
is installed somewhere else, set `HERMES_CUA_DRIVER_CMD` to its path.

**Clicks seem to have no effect** — Capture and verify. A modal you
didn't see may be blocking input. Dismiss it with `escape` or the close
button.

**Element indices are stale** — SOM indices are only valid until the
next `capture`. Re-capture after any state-changing action.

**"Blocked dangerous type text pattern"** — The text you tried to `type`
matches the dangerous-shell-pattern list. Break the command up or
reconsider.

## See also

- [Universal skill: `macos-computer-use`](https://github.com/NousResearch/hermes-agent/blob/main/skills/apple/macos-computer-use/SKILL.md)
- [cua-driver source (trycua/cua)](https://github.com/trycua/cua)
- [Browser automation](./browser.md) for cross-platform web tasks.
