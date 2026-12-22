# How Riffle works

One program, two roles. `riffle host` runs in the background on the gaming PC, `riffle` is the window on the computer you sit at. They share these crates:

| Crate | |
| --- | --- |
| `riffle-proto` | Pairing, encryption, discovery, loss recovery. No OS or codec code. |
| `riffle-media` | Capture, encoding, decoding and sound, on top of FFmpeg. |
| `riffle-host` | Sessions, input, starting with the computer. |
| `riffle-client` | Receiving, decoding, sending input. No window. |
| `riffle` | The app and the command line. |

## The way of a picture

1. **Capture.** On Windows, desktop duplication hands over a Direct3D texture. On Wayland, PipeWire delivers the screen the user picked, on X11 it is read through shared memory.
2. **Encode.** One frame in, one frame out: no B-frames, no lookahead, and a rate control buffer of 1.5 frames, so that no single frame takes much longer to send than the others. There are no regular keyframes. They are large, and only needed when a client asks for one.
3. **Send.** The frame is cut into packets of up to 1344 bytes, plus Reed-Solomon parity: at least one packet and 2%, up to 40% while packets get lost. Bursts are spaced out to stay below gigabit speed, because a keyframe sent at once overflows the buffers of switches and access points.
4. **Receive.** A frame is complete as soon as as many packets as it has data packets are there, whichever they are.
5. **Decode and show.** The newest picture replaces one that wasn't shown yet. Nothing waits in a queue.

If a frame can't be repaired, the pictures after it can't be decoded either. The client names the lost frame and asks for a keyframe, and keeps asking until one arrives. The host answers each loss once.

When more than 5% of the packets get lost, the network is full, and the host lowers the data rate by a quarter per second at most. It climbs back when things are calm.

## The way of a key press

Input travels over UDP. Each packet repeats everything the host hasn't confirmed yet, every 8 ms at the latest, and numbers make sure that each event is applied exactly once and in order. A lost packet costs a few milliseconds, where TCP would stall for 200.

Keys are sent as USB HID codes, meaning physical keys. The layout set on the gaming PC decides what they type. When the client leaves, loses focus or disappears, the host lets go of everything that is held.

## Sound

Opus, 10 ms per packet, and each packet repeats the one before. The sound cards of two computers never run at exactly the same speed, so the client plays up to half a percent slower or faster to keep its buffer at about 30 ms. The buffer grows when that turns out to be too little.

## Security

**Pairing.** The six-digit code goes through SPAKE2, so somebody who listens in or pretends to be the host can't try codes offline. They get one guess per attempt. The resulting secret authenticates a Noise `XXpsk3` handshake in which both computers learn each other's public key. The code changes after each use and after three wrong tries. After ten wrong tries in a row, pairing pauses until somebody at the host asks for a new code.

**Sessions.** Noise `IK` with the keys from pairing, then ChaCha20-Poly1305 for the control channel. Video, sound and input use AES-128-GCM with new keys for every session and direction, and packets that arrive twice are dropped.

**What a paired computer can do:** see the screen, hear the sound, use mouse and keyboard, put the PC to sleep and start the entries in the host's list. That is as much as sitting in front of it, so only pair computers you trust.

**What anybody on the network can see:** that a computer runs Riffle, its name, and whether it is in use.

## Network

TCP and UDP on one port, 48710.

| | |
| --- | --- |
| UDP `RIFFLE?` broadcast | "Who is here?" Hosts answer with name, id and port. The answer is never larger than the question. |
| TCP | Pairing, or the control channel of a session |
| UDP `0xF1 …` | `kind`, `session`, `counter`, then encrypted data |

The client always speaks first, so it needs no open port of its own.

## Where the delay goes

<kbd>Ctrl</kbd> <kbd>Alt</kbd> <kbd>Shift</kbd> <kbd>S</kbd> shows it live: encode (from the captured picture to the finished frame), network, receive and decode. Not included are the time the game needs to react and the two screens.

In CI, without any graphics card, a 1920 x 1080 desktop at 60 fps takes about 7 ms from capture to decoded picture, both ends on the same machine. `cargo test -p riffle-client --test real_screen -- --ignored --nocapture` measures your own.
