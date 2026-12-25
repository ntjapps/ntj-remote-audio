# ntj-remote-audio

Sends the sound of one PC (for example the one running ProPresenter) straight to another PC on the same network, such as the sound PC.
Audio only, peer to peer, with little delay and very low bandwidth. Windows first; macOS and Linux are planned. Written in Rust.

**State: there is nothing to use yet.** The receiving logic works in simulations; sound devices, network and window are still missing.
See the [design](docs/design.md) and the [plan](docs/handover.md).

ProPresenter and NDI are trademarks of their owners. This project is independent and contains no code from either.

Licence: [Apache-2.0](LICENSE).
