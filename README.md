# ntj-remote-audio

Sends the sound of one PC (for example the one running ProPresenter) straight to another PC on the same network, such as the sound PC.
Audio only, peer to peer, with little delay and very low bandwidth. Windows first; macOS and Linux are planned. Written in Rust.

**State: test version for Windows, not yet proven on real sound devices. Do not use it live yet.** It has a text menu; the window is still missing.

1. Unpack the program on both PCs.
2. On the sound PC: start it, type 1, choose the output that goes to the mixer. It shows the address of this PC.
3. On the ProPresenter PC: start it, type 2, choose the output that ProPresenter plays to, and type that address.

If Windows asks, allow access to the network. Messages, also about every dropout, are saved in `ntj-remote-audio-log.txt` next to the program.
See the [design](docs/design.md) and the [plan](docs/handover.md).

ProPresenter and NDI are trademarks of their owners. This project is independent and contains no code from either.

Licence: [Apache-2.0](LICENSE).
