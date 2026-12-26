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

ProPresenter and NDI are trademarks of their owners. This project is independent and contains no code from either.

Licence: [Apache-2.0](LICENSE).
