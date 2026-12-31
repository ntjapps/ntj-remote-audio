# ntj-remote-audio

Sends the sound of one PC (for example the one running ProPresenter) straight to another PC on the same network, such as the sound PC.
Audio only, peer to peer, with little delay and very low bandwidth. Windows first; macOS and Linux are planned. Written in Rust.

**State: test version for Windows, not yet proven on real sound devices. Do not use it live yet.** Windows only so far.

1. Unpack the program on both PCs.
2. On the sound PC: start it, choose **Play sound** and the output that goes to the mixer, press **Start**. It shows the address of this PC.
3. On the ProPresenter PC: start it, choose **Send sound** and the output that ProPresenter plays to, type that address, press **Start**.

Green means that sound arrives at the sound PC now. Red means no sound or bad sound, and says why. The program remembers all this: the next
time it starts to work as soon as you open it.

If Windows asks, allow access to the network. Messages, also about every dropout, are saved in `ntj-remote-audio-log.txt` next to the program.
See the [design](docs/design.md) and the [plan](docs/handover.md).

## Debugging with an AI assistant (MCP)

`ntj-remote-audio mcp` is an [MCP](https://modelcontextprotocol.io) server on standard input and output, so that an assistant such as
Claude Code can help to find a fault. It only reads: it opens no sound device and no socket, changes no file and does not touch a running
copy.

| Tool | Answers |
|---|---|
| `status` | Does it look like it runs, last message and problem, saved role, consistency checks |
| `recent_log` | Newest messages, all or only problems, or with a given text |
| `dropout_summary` | Dropouts by cause and hour, other faults, for one day or the last start |
| `last_session` | Report of the last start |
| `saved_settings` | What the window remembers |
| `explain_statistics` | What the numbers, states and causes mean |
| `simulate_network` | Loss, jitter, stalls and clock difference in a simulation: would it be heard? |
| `version_info` | Version, system and default sound settings |

Connect, in this repository: run `cargo build --release`, then start Claude Code here; it asks before it uses `.mcp.json`. On a PC that has
only the program: `claude mcp add ntj-remote-audio -- C:\path\to\ntj-remote-audio.exe mcp`. To read the messages of another PC, add
`--log C:\path\to\that-file.txt` after `mcp`.

Limits:

- It sees only this PC and only the user that runs it. "Running" is a guess from the age of the last message.
- It reads the file of messages next to the program or in the temporary folder, whichever is newer, and at most its last 4 MB. An
  answer says when something was left out.
- Network and e-mail addresses, passwords and user names in paths are masked, and the saved address is only described. Names of sound
  devices are shown.
- The simulation is not a measurement of your network, and the delay leaves out what the sound devices add. It uses one processor core
  for up to 20 s; on Windows the server runs below normal priority. Do not run it on a weak PC during a live event.
- On Windows, stop the assistant before you build again: the running server holds the `.exe`.
- On Windows it was tried only under Wine.

ProPresenter and NDI are trademarks of their owners. This project is independent and contains no code from either.

Licence: [Apache-2.0](LICENSE).
