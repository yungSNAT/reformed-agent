# Trajectory Format

A trajectory is one conversation saved as a JSON file, for use as a debugging
artefact or as raw training data.

Source file: `crates/hermes-agent/src/session_persistence/session_io.rs`
(`SessionPersistence::save_trajectory`)

`save_trajectory` is a library function. The CLI, the gateway and cron jobs do
not call it, so no trajectory files appear during normal use. Call it from your
own Rust code when you need them.


## File Naming Convention

Each call writes one file in the `trajectories` folder of the Hermes home
folder (`~/.reformed-agent/trajectories/` by default):

```
<YYYY-MM-DD_HHMMSS>-<session id>.json
```

The time in the name is UTC.


## File Format

Each file holds one JSON object:

```json
{
  "session_id": "abc123",
  "user_query": "Build a website",
  "completed": true,
  "timestamp": "2026-03-30T14:22:31.456789Z",
  "messages": [ ... ],
  "turn_count": 4
}
```

| Field | Meaning |
|-------|---------|
| `session_id` | The session that the caller named |
| `user_query` | The request that the caller passed |
| `completed` | Whether the caller marked the conversation as finished |
| `timestamp` | When the file was written |
| `messages` | The conversation, in order |
| `turn_count` | The number of messages with the `assistant` role |

Completed and failed conversations go to the same folder. Use `completed` to
tell them apart.


## Messages

`messages` holds the agent's own message records (`Message` in
`crates/hermes-core`), not ShareGPT turns. If your training tool needs ShareGPT
turns, convert the messages after you load the file.


## Loading Trajectories

```python
import json
from pathlib import Path

folder = Path.home() / ".reformed-agent" / "trajectories"
trajectories = [json.loads(p.read_text(encoding="utf-8")) for p in sorted(folder.glob("*.json"))]

completed = [t for t in trajectories if t["completed"]]
```
