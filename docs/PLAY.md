# Overlan Play

Overlan Play is the built-in game player: a small libretro frontend
(`apps/overlan-play`) that runs emulator cores and connects players over the
Overlan network. Overlan starts it as a separate program; the network,
service, server and protocol do not change for it.

## Ways of playing

| Mode | Who runs the game | What travels | Used for |
| --- | --- | --- | --- |
| Rollback | Every player | Button presses (a few bytes a frame) | NES (4 players), SNES (5). Friends without the game can play by watching the host's screen (a helper on the host's PC plays their seat) |
| Linked GBAs | Every player runs every GBA of the game | Button presses (rollback) | GBA multiplayer for up to 4: Kirby, Mario Kart, Four Swords, Pokémon trades… each player with their own save |
| Linked DSs | Every player runs every DS of the game | Buttons and touches (lockstep) | DS wireless play for up to 4: Skyjo, Mario Kart DS… each PC shows its own console |
| Screen share | The host only | Video and sound out, buttons in | Genesis, PS1, N64, GameCube, Wii, PS2 and Switch 2 together (4 players), and Switch games set to run in Lichii; also offered for NES and SNES. Never for handhelds |
| Link cable | Every player, each with their own save | The emulated cable's data | Legacy (gpSP): no longer offered by the app |
| Local network | Every player, in Ryubing | The game's own local wireless traffic, over the Overlan network | Switch games with local wireless play (up to 8 consoles). On Windows the host's Ryubing is also shared: friends without the game play on its screen, the rest with their own Ryubing |
| Ad hoc | Every player, in PPSSPP | The PSP's own ad hoc wireless traffic, through the host's built-in ad hoc server, over the Overlan network | PSP games with ad hoc multiplayer (up to 8 consoles) |

A handheld (Game Boy, GBA) is one player's screen, so it is never shared;
its multiplayer is the link cable. Consoles whose emulator cannot replay a
frame exactly play together on a shared screen instead of rollback:
Mupen64Plus-Next (N64) loads a state in the middle of the next frame, and
Genesis Plus GX (and PicoDrive) and PCSX ReARMed keep timing out of their
states, so the self-check fails within seconds (Gauntlet IV, Crash Team
Racing); PCSX2 is far too heavy to rewind.

### Waiting room

A rollback game starts from a waiting room: the host's room takes up to the
game's number of players (`--players`, see "Players per game" below), every guest keeps its seat
connection open, and the host's game shows who is in. The host presses
Start (Enter) to begin, or the game begins by itself once the room is full.
Nobody has run a frame until then, so every PC starts the same. A guest who
leaves frees the seat; a host who leaves closes the room (guests are told, with
`End`). In a game that can go on from a state, a guest whose connection only
drops takes a seat again by itself, as during the game, and sends its save again.

Seat connections carry `overlan_lobby::Notice`s as JSON lines: `alive`
(both ways, every 2 s; 10 s of silence means gone), `roster`, `save` (a
guest's game save, which also marks it ready), `start` (everyone's seat,
UDP address, and for linked GBAs every save and the cartridge clock) and
`left`. The start renumbers players by seat order.

Every pair of players talks directly (GGRS with every remote player), so a
four-player game needs no relay through the host. Once playing, a seat that
closes (the player quit or crashed) drops that player at once, and the host
tells the others; a player whose packets stop is shown as unstable after
1 s and dropped after 8 s. The others play on: a dropped player's character
stands still. Players never reached within 25 s are dropped so the rest can
start.

### Rollback

[GGRS](https://github.com/gschup/ggrs) runs a peer-to-peer session over UDP
between the players' Overlan addresses. Each frame the local buttons go into
the session; when a remote player's buttons arrive late, GGRS asks the
frontend to load an older save state, replay the frames with the real
buttons and continue, all within one frame. Replayed frames are silent and
only the newest picture is shown.

The input delay chosen in the room is a floor: every 300 frames the delay
follows the measured ping and jitter (half the round trip plus the jitter, in
frames, minus the one or two frames a rollback can hide at the cost this PC
pays for a replayed frame), up to 6 frames. It rises at once and falls after
three calm checks. When one player runs ahead of the other (GGRS's
smoothed frame advantage beyond 0.3 frames), the one ahead slows down by up
to 12% instead of stopping for whole frames, and the sound is resampled to
the same pace so it neither starves nor piles up.

Sound output keeps the shortest queue that plays cleanly: the device pulls a
few milliseconds at a time (on Windows through a shared `IAudioClient3` stream
with the shortest period the driver offers, 10 ms on many sound cards, 3 ms on
others; cpal with a small fixed buffer elsewhere), the game pushes a frame at a
time into a lock-free queue, and the queue is held a margin above what the
device pulls by bending the resampling rate by at most 0.5% (2.5% for a second
after a pile-up). For a game on this PC the margin starts at 5 ms, grows by how
late the sound was after every break and gives back 10% for every 8 s of clean
sound. The sound follows the system's default output: when that becomes another
device (a headset connects), or the device fails, or there was none when the game
started, the output is opened again, with a new try every 2 s until one works.
A shared game's sound (a viewer) is sized from the jitter of its stream
instead (`audio/jitter.rs`): each block is compared with the clock (`late =
arrival - first arrival - sound before it`), the least lateness of the last 6 s
is the on-time reference, and the queue is built on the 99.9th percentile of
the lateness above it (decayed with an 8 s half life, so a calm link gives the
queue back slowly; stalls over 60 ms and a stream's first 3 s are not counted)
plus 3 ms; a growing jitter bends the rate up to 1.5% to get there before the
next late block, and a break adds at most 5 ms (10 in all) on top. It needs
nothing from the sender and works for Opus and ADPCM alike. When the queue does
run dry the sound fades out and back in instead of clicking. The reference follows a
step in the stream: if not one block of 300 ms comes within 20 ms of it (the
host had a gap right after its first block, a game hitched for good), it starts
over from those blocks. Without that a viewer joining a game that is starting
up measured every block as ~120 ms late for 6 s, steered a queue of "queue +
lateness" it did not have and drained it (breaks for the first 5-12 s).
The viewer logs `play_ms` (host stamp to heard, per sound burst) next to the
picture's display latency: their difference is the sound's offset from the
picture (the sound is a little behind, never ahead, on a loaded link). Test
knobs: `OVERLAN_PLAY_AUDIO_WAV=<path>` (records what the device is given, before
the volume, and what was queued for it to `<path>.in.wav`),
`OVERLAN_PLAY_AUDIO_LEGACY=1` (the old network queue), `OVERLAN_PLAY_RATE_WATCH=off`,
`OVERLAN_PLAY_CPAL_AUDIO=1` (always use cpal), `OVERLAN_PLAY_AUDIO_PERIOD=<frames>`,
`OVERLAN_PLAY_AUDIO_FILL=<tenths of a period>`, `OVERLAN_PLAY_SHARE_ADPCM=1`
(behave like v0.14.x in a shared game), `OVERLAN_PLAY_OPUS_MS=<ms>`.

The sound is also the core's clock: Dolphin reports 119.88 fps but mixes a whole
59.94 Hz frame of sound (800 frames) on every run, so pacing by the report ran the
game at double speed and made twice the sound the device can play (a queue of 80 ms
with a 150 ms cut every few frames). After 180 runs above 90 fps, a core that made
1.8 to 2.2 times the sound its frame rate says (`RateWatch` in `app.rs`) has its
reported rate halved, for good (also when it reports again).

Every game must start identical: same core build, same game file, same
core options and no cartridge save (rollback sessions neither load nor
write saves, except the linked GBAs, which carry every player's save).
Multiplayer adapters are plugged the same way on every PC before the first
frame: the SNES Multitap in port 2, the NES Four Score (ports 3 and 4 as
pads), the Genesis Team Player in port 2 and PCSX ReARMed's multitap in
port 1 (`pcsx_rearmed_multitap`), found by name in the core's
`SET_CONTROLLER_INFO` list. A 128-bit fingerprint of the console's main memory
(`RETRO_MEMORY_SYSTEM_RAM`, or the whole save state when a core does not
expose it) is compared every second; a mismatch stops the session and says
so. Save states are not compared directly: several cores (Gambatte, gpSP,
PCSX ReARMed) write bookkeeping into them that differs between otherwise
identical runs.

`--synctest` checks a core for this: every frame is rewound and replayed
seven frames later with random buttons, and the replay must match. Cores
that pass play rollback without desyncs.

#### Dropped players and late arrivals

When a peer stops answering, GGRS is given a long disconnect timeout (150 s)
instead of dropping it, so every PC stalls inside its prediction window and
the overlay says "Waiting for Akira..." with a countdown. The host decides:
Start (or two minutes without them) goes on without the player; otherwise the
game keeps waiting. With two or more players left the host sends its state and
everyone goes on from it, as when somebody comes back: the last buttons of the
player who left may have reached each PC up to a different frame. With one left
the player's seat gets neutral input. The game does not wait for a helper that
ended (see "Friends who watch the host's screen"). A room in a game that can go on from a state keeps the leaver's seat
for five minutes for the same player (see "A viewer's connection drops" for how players are told apart) and accepts joiners while it runs.

When somebody comes back (the app joins again, or their own window retries
every 2 s for 150 s after losing the game, and then says the host left; it
says so earlier when the host sent `End`, when the room refuses the connection
three times in a row, or when another game's room or a waiting room answers in
its place) the host saves a state, zlib
(fastest level) packs it on a thread of its own, and it travels in the seats'
TCP connections as hex `state` notices of at most 128 KB of packed data after
a `resume` notice (epoch, roster, controller of each player, frame, sizes).
TCP gives the reliability and order; the other seats get the pieces in the
same connection the game is paused on, so nothing stalls longer than the
transfer. Every PC (host included) loads the same bytes and starts a fresh
GGRS session at frame 0 on the same UDP socket, with the new roster. A
newcomer fills a free seat, so this also lets a friend arrive late. A newcomer
whose game never answered twice in a row (the room is reached over TCP, the game
over UDP) is turned away, so the others are not stopped again. Rollback
games only; not in lockstep or linked-GBA games.

Old versions would read a notice they do not know as a broken connection, so
`resume`, `state` and `seats` are only sent to peers that announced
`CAP_REJOIN` (bit 1 of `Join.caps`), and a game only goes on this way when
every guest announced it (`StartData.rejoin`).

A PSP room (`Mode::Lan`) is unknown to v0.16.0 and older, which could not read
its answers and would leave a guest with a seat it cannot use. Every query and
join therefore announces `CAP_LAN` (bit 2; `Query` has a `caps` field since
then), and a room of that mode refuses whoever does not as a different
version: an older Overlan says so and offers to update (the player exits with
code 13, the app's "check for updates" message), and the host keeps no seat for
them.

#### Who plays where

The host's menu has a page that moves each player to another controller or
to watching. In rollback the change is a `seats` notice with the frame it
takes effect at (twice the slowest ping, plus 30 frames, ahead); every PC
keeps the history of controller assignments (`Ports`), maps the inputs through
it, and rewinds it with the game on a rollback. Nothing moves while a player is
still taking in a state. In screen share the host maps
each viewer's pad to the port it was given (a viewer is only told, with
`seats` at frame 0, if it announced `CAP_REJOIN`). A viewer that leaves has
its seat and controller kept for five minutes for that player. When it said
goodbye (its window was closed), a friend who finds no other free seat may take
that one, with the seat's own controller; a dropped connection keeps its seat
from everybody else.

Measured on one PC (release build, zlib fast level, state half random bytes):
1 MB packs in 5 ms (to 312 KB), 4 MB in 18 ms, 16 MB in 73 ms, 64 MB in 280 ms;
unpacking takes about half that. A real SNES state is 823 KB raw and a piece
or two.

#### Friends who watch the host's screen

A rollback room (`Offer::screens`) also takes friends with no copy of the
game: they join with `--screen` (`JoinWay::Screen`) and the room keeps a seat
for a *helper*. The host starts it on its own PC: the same program, hidden
(`--hidden`: no window, no sound, no controls of its own, nothing written or
reported), with the host's command line minus what is the host's (see
`Args::helper_arguments`) plus `--join <host's Overlan address>:<room>
--proxy-token <what the room handed out> --serve-room <port> --share-port
<port> --name <the friend>`. The helper joins through the host's Overlan
address, not 127.0.0.1, because the host tells every guest where each player
is as it sees them. It takes the kept seat as an ordinary guest (rejoin
works as for any other, and the lobby marks the seat `screen` so the player
lists read "Name (screen)") and runs the game with the others.

Next to it the helper opens a shared screen of its own (`Session::Helper`: a
`ShareHost` that does not run the core). Its one viewer is the friend, who
joins that room as any shared screen's viewer. After every frame the
helper's picture and sound go to the friend; the friend's buttons, polled
before every frame, are the helper's local input (neutral while they are
away). The friend's overlay lists the real game's players: the helper tells
the viewer the roster renumbered into the screen's seats (the host, the
viewer, the rest) and each player's controller (`share/relay.rs`). The
helper ends with the game (the host left, the games stopped matching), or
when its friend has been gone for three minutes (a friend who comes back
sooner finds the game going on); the host also ends every helper when it
quits. A DS pair works the same way, but a game that cannot resume from a
state takes no new screen seats after it started.

In the lobby a screen join is a `Join` with `screen: true` and no game; the
answer is an ordinary `Seat` whose `screen.room_port` says where the
helper's screen will be, and the host hears of it on a channel of its own
(`Room::screen_guest`). The helper joins with `proxy` set to the token the
room handed out, and only that token takes the kept seat. Every new field
has a default and the friend announces `CAP_SCREEN` (bit 4), so older players
read these rooms and rosters unchanged; an older host ignores `screen` and
refuses the join as a different game. On Windows the host keeps its helpers
in a job object that ends them with the host, even when the host crashes.

### Screen share

Only the host runs the game (`--host --mode share`); up to the console's
players minus one join without a copy of the game or an emulator
(`--join <ip>` alone). Each
frame the host encodes the picture with OpenH264 (BSD, built from source:
baseline profile, no frame skipping, key frames every 1800 frames and on
request; a bit rate change keeps the encoder) and the sound with Opus (libopus, BSD, built
from source: 48 kHz stereo, restricted low-delay mode, 5 ms frames at 112 kbit/s, each datagram
repeating the frame before it, Opus loss concealment for longer bursts), and sends both over UDP to every
seated viewer. A viewer announces Opus in the byte after its hello; the host sends IMA ADPCM, as v0.14.x
did, to every viewer that did not (and v0.14.x hosts and viewers ignore what they do not know). Video frames are cut into datagrams of at most 1100 bytes
(under the tunnel MTU) and put back together by the viewer. Each frame
carries XOR parity: fragment *i* belongs to group *i mod g* and every group
has one parity datagram, so one loss per group is rebuilt without a round
trip (*g* goes from 10 at no loss to 2 at heavy loss, following the worst
viewer's reported loss). A piece still missing is asked for again (NACK,
up to 4 times, from the host's last 120 frames) until roughly two and a half
round trips have passed; only then does the viewer skip to a key frame
(at once after more than 30 frames missing in a row, a dropped connection,
whose old pictures are not worth showing). A key or recovery frame that the
viewer waits for is asked for piece by piece too, and another key frame only if
the copies do not come within a round trip. The last frame before the screen
stands still has nothing after it to show a loss: its pieces are asked for once
none came for 40 ms.
A viewer whose decoder stays more than 15 pictures behind for a second skips
to the newest key frame it has, or asks for a recovery or key frame, at most
every 5 s.
Pictures are decoded on a receiving thread and handed to the window as they
come, and the sound goes straight from that thread into the sound queue; a lost
Opus datagram is made up by the next one, longer bursts by Opus itself, and a lost ADPCM block by repeating
the last one quietly, then silence, so the sound queue never drains on loss. Viewers send
their buttons every frame, and at once (looked at every 4 ms) when one is
pressed or let go in between; the host feeds them into the game as players 2,
3 and 4, so no virtual controller driver is involved. Bit rate follows the
picture size (1.2 Mbit/s up to ~256x240, 2.5 Mbit/s up to 640x480, 4.5
Mbit/s above) times the host's quality: High 1.8x, Medium 1x, Low 0.5x and
30 pictures a second, or Automatic, which backs off 25% when a viewer
loses a picture (repairs not counted), when its smoothed packet loss
passes 8% or when its packets queue up more than 40 ms twice in a row, and
climbs 15% after 10 s of calm (0.4x to 1.8x; smoothed loss under 2% and a
single late report are calm, a queue of 15 ms in two reports within 750 ms is
not). Viewers report loss (the frames they gave up on included) and queueing
(from the host's send stamps) every 500 ms.
**Repairing a loss without a key frame.** Hosts and viewers that announce the
recover capability (hello caps bit 2; v0.14.x ones ignore it, and a host
that does not announce it is answered with key requests as before) repair
a picture that never came with a *recovery frame*: a small predicted
frame that refers to a long-term reference every viewer already holds instead of
to the missing pictures, so no key frame is needed and the picture is whole again about one round
trip after the loss. How big the recovery frame is depends on how much
changed since the reference (on synthetic video it is a third of a key
frame; on busy game scenes it is of the same order, and a key frame under a
constant bit rate comes out blurrier). The encoder marks a
long-term reference every 30 frames (OpenH264: `iLTRRefNum`/marking; Media
Foundation: `CODECAPI_AVEncVideoLTRBufferControl`, `MarkLTRFrame`,
`UseLTRFrame` on two slots, one holding the confirmed reference while the
other takes the next mark; the sequence set is patched to allow `frame_num`
gaps). Each viewer’s decoder reports which picture it marked and the viewer
tells the host (`LtrMark`, three copies); the host only refers to a mark that
every recover-capable viewer of the stream confirmed (an unconfirmed one is
given up after 1.5 s, or, with a hardware encoder, after 120 pictures when no viewer reported it at all). A viewer that gave up a frame (after 1.8 round trips, at most 0.3 s) asks `Recover` once and, when none arrived within a round trip and 30 ms, asks for a key frame (waiting longer would only lengthen the freeze); a gap of more than 30 pictures is a key frame at once; decoder errors and drivers without long-term
references (a hardware encoder that refuses the control, or
`OVERLAN_PLAY_HW_LTR=0`) still use key frames. `OVERLAN_PLAY_SHARE_KEYS_ONLY=1` turns the
whole thing off (for A/B tests).

Hardware LTR was measured on this PC's AMD encoder (CBR, N64): 2.99 Mbit/s against 3.15 for 0.14.1 on the same encoder, so it stays on for AMD, NVIDIA and Intel (a driver that refuses the control falls back to key frames).

**Viewer decoding.** The kind of each picture packet says which decoder takes it, and each decoder starts at a key picture. HEVC pictures are decoded by the graphics card through Direct3D 11 (no Store add-on is needed); there is no CPU decoder for them. A viewer whose card decodes HEVC announces it (hello caps bit 64) once its decoders are up, and takes it back for the rest of the session, going on in H.264, when two pictures fail within 5 s with no lost picture to explain it, or when they take more than 10 ms each on average over 60 of them. The HEVC decoder is never given a picture that does not follow the last one it decoded (AMD numbers them with four bits, so it could not always tell): only a key or a recovery picture may come after a gap. For H.264, on Windows a viewer can decode with the graphics card (NVIDIA, AMD or Intel alike) instead of OpenH264: Media Foundation's H.264 decoder in low-latency mode (`MF_LOW_LATENCY`, Direct3D 11 with a shared device, one picture out for each picture in, no wait to reorder: the streams have no B-frames, and recovery frames with long-term references and `frame_num` gaps decode like any other). Pictures stay in the card's memory: a video processor converts the NV12 texture to BGRA (BT.601, limited range, as the CPU path does) and the window, now OpenGL, shows it through `WGL_NV_DX_interop2` without a copy through memory. If the driver refuses the interop the picture is read back and uploaded (still decoded by the card), and any error of the card's decoder (a failed call, no picture for 5 in a row, a size change it cannot follow) hands the stream to OpenH264 at once; the viewer asks for a key picture and shows the stream again within a round trip. The long-term reference marks the host needs are read from the picture's own slice header (`dec_ref_pic_marking`), which a test checks against OpenH264's on a real stream with losses and repairs. `OVERLAN_PLAY_DECODER=cpu|hardware|auto` (default `auto`) picks the decoder: `auto` decodes the first 36 pictures with both, shows the CPU's, and keeps the card's decoder only if it made a picture for every picture, at the same size and the same colours (mean difference of a channel under 6 of 255), faster than the CPU did (a modest CPU or a big picture; at 640x480 on a fast CPU OpenH264 takes 0.6 ms against 1.7 ms for the card, which has to wake up for each picture). `cpu` keeps the plain window of before, and turns HEVC off. `compare` is a test knob that shows the CPU's pictures while checking the card's against them all run long. The advanced panel shows the codec and which decoder is at work (`Decodificador`, e.g. `HEVC, GPU (D3D11VA)`), and the viewer's log line `share viewer figures` has `decoder=`.

**HEVC or H.264.** The main stream is HEVC while it has a viewer and every viewer on it announced that it decodes HEVC, on a host whose encoder makes it; else it is H.264, as for every older version. A viewer that takes HEVC back is followed with the next picture. One that has just sat down has a second to say what it can do before a running HEVC stream changes for it. A viewer without HEVC moves to the lighter stream (below) when that lets the others have HEVC: not when another viewer without it has to stay (it chose Maximum, or is too old to change streams), not while the main stream has exact RGB pictures (within the last 10 s), and not once 300 pictures in a row came out in H.264 although HEVC was asked for (a host that cannot make it). HEVC pictures travel in a packet kind of their own, which older versions ignore, and say in a flag when they are marked as a long-term reference; the viewer confirms the mark by the picture's number.

**Video encoders.** Whatever makes the H.264, the stream is the same: H.264 Constrained Baseline, one slice, no B-pictures, constant bit rate with a video buffer of about 1.5 pictures, key pictures on request and every 1800 pictures, so 0.14.x viewers decode it as before. The host tries, in order, the maker's own runtime for each graphics card it finds (biggest card first): NVIDIA NVENC (`nvEncodeAPI64.dll`, P3 preset with the ultra low latency tuning), AMD AMF (`amfrt64.dll`, ultra low latency usage), Intel oneVPL / Quick Sync (`libvpl.dll`, or the driver's `libmfxhw64.dll`; fastest target usage, `AsyncDepth` 1, low power when the hardware has it), then Media Foundation's hardware encoder, then OpenH264 on the CPU. All of those runtimes come with the graphics driver and are loaded when needed: nothing of theirs is shipped or linked. NVIDIA and AMD take the picture as an NV12 Direct3D 11 texture converted on the GPU (BT.601 limited range, byte for byte what the CPU conversion gives, a test checks it), so the picture is uploaded once and never read back; Intel gets NV12 in system memory from the CPU conversion. Every encoder has to pass two test pictures (a key picture, Baseline, which OpenH264 decodes) and a long-term reference check (marks, a loss, a repair that must be as clean as the picture before the loss) before it is believed to keep references; one that fails the second goes on without them (key pictures repair). Then the usual 2 s trial (budget 12 ms a picture, never slower than the CPU by the old rule) and the watch afterwards apply to the first choice; any failure, at the start or in the middle of a share, hands over to the next encoder in the list and finally the CPU, with a key picture, without stopping the share, and a failed encoder is not tried again in that run, unless the reason was a passing one (no memory just now, the encoder busy): then the CPU encodes and the hardware is tried again after 30 s. A driver that takes the whole program down is skipped until its next version, after two runs in a row ended while the encoder was being set up (one may be just a window closed at that moment). Emulator windows are shared above 720p only while a hardware encoder keeps up with that size. `OVERLAN_PLAY_ENCODER=cpu|hardware|auto|nvenc|amf|vpl|mf` forces one (`hardware` skips the CPU comparison, a named one uses only that encoder and the CPU if it fails). The host log and the nerd panel show the encoder in use (`encoder=`, e.g. `AMD AMF (AMD Radeon RX 7800 XT)`) and the encode time. Setting an encoder up (a few hundred milliseconds with the tests) never holds the game up: it is built on a worker thread, one at a time, while OpenH264, which starts in milliseconds, sends the first pictures; the hardware encoder takes over from a key picture once it is ready (a viewer's first picture comes sooner, not later). The same goes for a new picture size, a refused bitrate (the old encoder keeps going until the new one is ready) and the next encoder after a failure. `OVERLAN_PLAY_HW_LTR=0` still turns off the long-term references of every hardware encoder.

**Fast games.** Screens show 60 pictures a second, so a game running faster than ~75 fps sends one picture out of every 2 (`thin_by`; a core says its speed, a shared program's pictures are counted every second): the host encodes and sends half, the sound is untouched, and the key request logic is unchanged (picture numbers count the pictures sent).

**A slow upload** (`share/quality.rs`). Every friend gets the stream from the
host, so its upload is what runs out first. A full connection (pictures that
queue and are lost, or a quarter of a report's pieces lost) lowers the bit rate
whatever quality the host chose: High, Medium and Low say where it starts and
the most it may be. The step follows what got through, that is remembered for
three minutes, and the way back up is quick to there and slow beyond. Down to
0.2x of the usual bit rate: under 0.4x the pictures are made to fit 960x540 and
the sound goes from 112 to 64 kbit/s, under 0.28x every other picture is sent.
Lost pictures without a queue only lower Automatic, and to 0.4x at most.
Measured with `a_friend_watches_over_a_poor_connection` (720p60, 40 ms, one
friend; pictures a second once settled, before and after): High over 3 Mbit/s 0
and 60, High over 1.5 Mbit/s 0 and 30, Automatic over 1.5 Mbit/s 1 and 30;
over 20 Mbit/s nothing changes. The sixth number of `OVERLAN_PLAY_TEST_NET` is
the upload in kbit/s.

**Bigger pictures.** A game that fills a 1440p or 4K screen goes out in 1080p
when a graphics card encodes (720p otherwise). It begins with the bits of a 720p
picture and climbs to its own; when the connection carries under 1.05 times a
720p picture's base rate it is sent in 720p, and whole again from 1.3 times.

**A link that just loses some.** Wi-Fi drops pictures whatever is sent. When the
loss stays, without a queue, although under 70% of what got through in the last
40 s is sent, the picture gets its bits back and loss alone does not lower it for
a minute (twice as long each time). When the viewer that held the main stream down
leaves it, its bits start over instead of climbing back slowly.

**The lighter stream.** The host normally encodes once for everybody and
its bit rate follows the worst viewer. When one viewer keeps losing
pictures (pictures queuing up on the way, alone or with smoothed loss over 8% or repeated troubles: a link that is full; random loss with a flat delay does not count, a lighter stream would not lose fewer pictures and parity and repairs are for it) while another is fine, and the PC has headroom (both encoders together must fit in 55% of a
frame; until 30 pictures measured it, a guess only rules out what cannot fit in a whole frame), the host starts a second, lighter
OpenH264 stream (every picture, 720p at most, at most 0.5x the bit rate, with a rate of its
own that follows only the viewers on it) for the struggling viewer and the
others keep their quality. The viewer follows without being told (both
streams share the picture numbers), returns to
the main stream after 20 s without trouble (the hold doubles after each
return, up to 4 minutes) and the lighter stream stops 5 s after nobody uses
it. A PC that cannot keep up (both encoders over that limit for a second) is never asked to: the lower stream is banned
for 60 s, twice as long after each failed try (8 minutes at most), and
meanwhile the main stream follows the struggling viewer down. Viewers that did not announce the capability (v0.14.x) never move.

Two more reasons put a viewer there, for as long as they hold and even when it is the only one: its PC is too slow, or it does not decode the HEVC the others get. With nobody there for its connection (or to save data) the lighter stream has up to 1x the usual bit rate of its size. Pictures above 1280x720 are scaled to fit it in their own shape, every source pixel counting by the area it covers (1080p takes about 1.7 ms of one thread), and that time counts as encoding time. A main stream that nobody follows is not encoded. The lighter one then takes its place: it is encoded like a main stream (by the graphics card when there is one) and the 55% limit, which is about two encoders, does not apply. A viewer that chose Maximum is only moved for its connection, while others on the main stream do fine.

**Debug mode.** Settings, Support. Overlan Play then logs more and keeps a few
pictures in `<data>/debug` (`debug.rs`): what the host sends, and what a
viewer's window really shows, four pictures in a row every half minute. *Save
debug file* packs them with the logs of the last three games, the settings and what
is installed into one `.zip` on the desktop; nothing is sent by itself. A viewer
that allows diagnostics also tells the host every 5 s how its pictures do
(`Note`, text only: card, decoder, window, pictures a second, losses), so the
host's log tells both ends.

**A slow PC.** A viewer tells the host (`PcSlow`, three copies, and every second while it lasts) when its PC cannot keep up: decoding takes more than 11 ms a picture on average over 2 s, or pictures pile up in front of the decoder (the 15 pictures for a second above), while they arrive on time. With HEVC it goes back to H.264 first and looks again. It takes it back after 60 s of decoding under 5 ms a picture, twice as long after each time it was wrong (8 minutes at most). The viewer's quality menu and the advanced panel say why it is on the lighter stream: slow connection, slow PC or no HEVC.

Controller ports follow the highest seat taken (multitaps plug in when a
third player joins). Viewers leave as soon as their seat connection
closes.

#### A viewer's connection drops

A dropped connection is not the end of the game. The host drops a viewer
that sent nothing for 10 s (and closes its seat connection), but keeps the
seat and the controller for five minutes, and its buttons read as released
after 2 s of silence. The seat is kept for the player, not for an address:
`Join` carries a random token that a player's Overlan Play makes up when it
starts (older versions send none), and the room gives a returning player the
seat kept for their token, else the one kept for their address and name, so
friends who reach the host from one address (a shared connection, two copies
on one PC) never take each other's seats. A viewer or a rollback player whose
old connection the host has not noticed losing yet is handed their own seat again
by token. When the host gave the kept controller to somebody else meanwhile, the
returning viewer gets the first free one; after the five minutes the seat's next
player starts with the seat's own controller. The seat of a helper that ended goes
back to the friend it played for, with a new helper.

A viewer shows "Unstable connection" after 2 s without a packet, or without a
picture while it waits for one to start from; a shared screen that merely stands
still is not unstable. A viewer that is not heard from for 10 s, or whose seat connection closes,
shows "Reconnecting..." instead of "the host left" and tries to take its
seat again every half second for 150 s (a room that refuses the connection
three times in a row has no host any more, which ends it, and so does another
game's room, by refusing the viewer's game or by sharing another game's screen). When the host is
heard again after 2 s or more of silence, the viewer drops what it was
assembling and asks for a key picture at once, follows the sound's numbers
afresh (a host started again counts from the beginning), and its sound queue
starts over by itself (a push after a pause of 250 ms does). A host that ends the
game sends `End` over every seat before closing it, which a viewer reads as
the real end; a viewer that closes its window says `Bye` and closes its
seat, which the host takes as leaving at once. Older viewers read `End` as
the connection closing, as they always did, and older hosts end with no `End`
(a viewer then finds the room refusing connections for about 6 s).

The test hook `OVERLAN_PLAY_TEST_NET=delay_ms[,jitter_ms[,loss_percent[,outage_from_s,outage_for_s[,upload_kbps]]]]`
covers the shared screen's sockets as well as the rollback game's. The outage
cuts everything the PC sends or receives over UDP, and its seat reconnection
attempts, from that second (counting from the first use of the hook) for that
long.

Packets (version 3): `"OS" | version | kind`, then per kind: video (H.264, exact RGB and HEVC each have a kind; frame,
index, count, parity group, flags: key, resent, recovery, lower stream and, in HEVC, marked as a long-term reference, width, height, aspect
x1000, send stamp, frame size, data; indexes past `count` are parity),
audio (seq, sample rate, ADPCM block), Opus audio (seq, send stamp, the newest
Opus frame and the one before it), input (seq, buttons, send stamp),
key request, recover (the newest frame seen), long-term reference mark (frame, key period, frame_num), hello (every second; capabilities, one byte: Opus 1, recover 2, lower stream 4, quality 16, Wii remote 32, HEVC 64), whether the viewer's PC is too slow (yes or no, number), the viewer's choice of how its Wii remote is held and the host's answer (style byte, number), bye, ping and pong (a stamp echoed back:
both sides show their ping), NACK (frame, missing indexes) and report
(loss per mille, queueing in ms). The
host only listens to the addresses that took a seat in its room.

### Link cable

Cores that emulate a link cable implement libretro's netpacket interface
(`RETRO_ENVIRONMENT_SET_NETPACKET_INTERFACE`). Each PC runs its own game with
its own save; the core hands the frontend the bytes that cross the cable and
the frontend delivers them to the other player's core. Packets travel over
the room's TCP connection (reliable and ordered, as the interface requires), framed
as `u32 length | u16 sender id | payload`. The host is player 0 and the one
who joins is player 1. A quiet cable sends an empty packet from sender
65535 every second, so a connection that stops carrying anything shows as
unstable after 3 s.

gpSP's `gpsp_serial` option picks the cable protocol: `mul_poke` (Pokémon
generation 3 cable), `rfu` (wireless adapter), `mul_aw1`/`mul_aw2` (Advance
Wars), or `auto`.

### Cartridge saves

A session can never cost anyone their save (`save.rs`):

- The first time a save file is used, a copy is kept next to it
  (`<save>.overlan-backup`). Files are written under a temporary name, down to
  the disk, then renamed.
- While playing, the save memory is looked at every 5 s. Once it changed and
  two looks agree (the game finished saving; or 30 s after the change, for a
  memory that never holds still) it is written, on a thread of its own. A
  crash loses seconds, not the session.
- It is written once more when the game ends, before anything else is taken
  down: the window closed, "Quit", or on Linux SIGTERM or Ctrl+C (`quit.rs`).
- A save that is there but could not be loaded is never written over: the
  session saves to `<save>.overlan-<n>` next to it, and a notice says so.
- A save that cannot be written shows a notice and is tried again. At the end
  it goes to `rescued-saves` beside the player's settings, and the player ends
  with exit code 1.
- The file is `<game name>.srm`. Versions up to 0.21 cut that name at its last
  dot (`Game v2.0.gba` used `Game v2.srm`): such a save is read when the full
  name has none yet, and left as it is.
- A cartridge clock the core keeps apart from the save (Game Boy, Pokémon
  Gold) goes to `<save>.rtc`.

## In the app

The **Play** tab (`apps/overlan/src/screen/play.rs`, `src/play/`, `src/app/playing.rs`):

- **Games folder.** Chosen once with the system folder dialog; scanned
  (four levels deep) for known extensions and grouped by console. Titles drop
  the usual dump tags.
- **Consoles (components).** One emulator core per console, downloaded on
  demand from the `components-1` release of the releases repository (Lichii
  from its own project's release, see "Nintendo Switch 2") into the
  user's data folder (`%LOCALAPPDATA%\Overlan\Overlan\data\play\components`,
  `~/.local/share/overlan/play/components`). Sizes and SHA-256 hashes are
  pinned in `src/play/catalog.rs`, so a core is trusted for its bytes; it is
  written under a temporary name and renamed, so a broken download never
  counts as installed. The first visit with games shows a picker with the
  consoles that have games preselected; Settings lists every console with
  Install/Remove, the games folder and the credits.
- **Archives.** `.zip` and `.7z` files are looked into (their index only)
  and listed with the game they hold; the first time one is played it is
  unpacked into `<data>/games/<name>-<id>/`, and the game starts from there
  and keeps its saves there. A `.sav` beside the archive with its name (`Zelda.sav`
  for `Zelda.zip`) is copied in then, unless the archive brings a save. A marker file says the unpacking finished and
  names the folder that holds the game: the id comes from the archive's path,
  size and date, so an archive that was moved, renamed or copied gets a new
  one, and the folder that already holds the same game (same size and CRC-32)
  is used again, saves included. With several, the archive's own folder wins
  when it has saves, else the one saved last. Starting an archived game takes
  the game's files out of the other folders that hold it, to free the space:
  only from a copy without a save, only files with the archive's
  size and CRC-32, and never the folder or anything else in it (that archive
  uses the shared folder next time). A folder whose archive is gone and that
  is the only copy stays as it is. Files named to leave the folder (`..`, a drive) are not unpacked. A
  friend's copy is matched by the size of the game inside, then unpacked and
  fingerprinted.
- **Create game** starts the player with `--host` and announces the room as
  this member "hosting" the game on port 7312 (the existing presence; no
  protocol change). The announcement is withdrawn when the player closes. A
  room announced while the app runs no game (the app was closed and opened
  again, or the service was away when the game ended) is asked every second
  whether it still answers: while it does, it stays announced and no second
  game starts; after three silences it is withdrawn. With no app open, the
  service looks at port 7312 every 30 s and withdraws after three misses.
- **Close game** asks first, because the player saves as it closes: `WM_CLOSE`
  to its windows on Windows, `SIGTERM` elsewhere. The process is ended only
  if it is still there after 5 s. A player that shares Ryubing's screen has no
  window: the app writes `close` to its input, and it closes Ryubing's window,
  waits up to 4 s and ends with it. Whatever else ends that player takes
  Ryubing along (a job object), so Ryubing is never left running alone.
- **Join** (Play tab, or the member's details) looks into the room, finds the
  local copy by size and fingerprint, installs the console if needed and
  starts the player with `--join`. A room that does not answer is asked again
  for 8 s while the member still announces it: the announcement comes a little
  before the room opens. Problems become plain messages: no copy of
  that game, room full, game already started, game gone, different version.
  The player's exit code says why it stopped (10 full, 11 different game,
  12 different core, 13 different version, 14 started, 15 unreachable).
- The player gets the user's network name (`--name`), the console's number
  of players (`--players`) and its settings file (`--settings`).

| Console | Core | Together |
| --- | --- | --- |
| Console | Core | Together | Players |
| --- | --- | --- | --- |
| NES | FCEUmm | Rollback; screen share | 4 (Four Score) |
| Super Nintendo | Snes9x | Rollback; screen share | 5 (Multitap) |
| Genesis / Mega Drive | Genesis Plus GX | Screen share | 4 (Team Player) |
| Game Boy / Color | Gambatte | Alone (link play later) | 1 |
| Game Boy Advance | mGBA, built in (together); gpSP (alone) | Linked GBAs | 4 |
| Nintendo DS | melonDS, built in | Linked DSs; alone | 4 |
| PlayStation | PCSX ReARMed | Screen share (`.cue`, `.chd`, `.pbp`, `.iso`) | 4 (multitap) |
| Nintendo 64 | Mupen64Plus-Next (OpenGL) | Screen share | 4 |
| GameCube | Dolphin (`.rvz`, `.gcz`, `.ciso`, `.gcm`, `.iso`) | Screen share | 4 |
| PlayStation 2 | LRPS2 (PCSX2, OpenGL 4.3+) | Screen share | 4 (multitap) |
| Wii | Dolphin (`.wbfs`, `.rvz`, `.wia`, `.gcz`, `.iso`) | Screen share | 4 (Wii remotes) |
| PlayStation Portable | PPSSPP (OpenGL) | Ad hoc over the Overlan network (`.iso`, `.cso`, `.chd`, `.pbp`) | 8 |
| Nintendo Switch | Ryubing 1.4.0 (its own program, `.nsp`, `.xci`), or Lichii by choice | Local network; in Lichii, screen share | 8 consoles; in Lichii, 4 |
| Nintendo Switch 2 (Windows, experimental) | Lichii build 731 (its own program, `.nsp`, `.xci`, `.nup`, unpacked folder) | Screen share | 4 |

The Players column is the console's top. The library shows each game's own
number when it knows it: the app compiles in libretro-database's max-users
lists for the NES, SNES, Genesis, Game Boy, GBA and N64
(`third_party/libretro_maxusers`, regenerated with `tools/overlan-players`) and
a short hand-made list (`apps/overlan/src/play/players/curated.txt`) for the
PlayStation, GameCube, PS2 and popular Switch games, looked up by the name
without tags (and a Switch title id in the file name). Games in neither show
"up to" the console's top. The user can set a number for any game (game page,
kept as `game_players` in `play-settings.json`). `--players` is that number
(at least 2: a room always has a seat for a friend), so a two player game's
room takes nobody else; on a shared Switch screen it is also capped by what
the game shows on one screen and by Ryubing's four remote controllers.

Every console can also be played alone.

PS1 and PS2 discs share extensions (`.iso`, `.cue`, `.chd`), so the library
looks inside: a disc whose `SYSTEM.CNF` names a `BOOT2` program is a PS2
game; a `.chd` says whether it holds a CD or a DVD. `.cso`/`.zso` are PS2
only, `.pbp` PS1 only. A GameCube `.iso` has the magic `C2339F3D` at byte
0x1C of its header.

GameCube: the Dolphin core comes with Dolphin's `Sys` folder (a pinned
`dolphin-sys.zip` unpacked into `<data>/system/dolphin-emu`), and runs with
ubershaders (`dolphin_shader_compilation_mode=1`): Dolphin compiles shaders
in the background only with contexts shared by the frontend, which Overlan
Play does not create, so specialized shaders would stall the game whenever
something new appears. Dolphin keeps a whole `User` folder (memory cards,
its settings, caches) in the saves folder, which for the other consoles is
the game's own folder; GameCube games get `<data>/saves/gc` instead. (Wii games get `<data>/saves/wii`, PSP games `<data>/saves/psp`.)

### PSP and Wii

Both consoles share extensions with others, so the library looks at the
content. A Nintendo disc image (`.iso`, `.gcm`, `.rvz`, `.wia`, `.wbfs`,
`.gcz`, `.ciso`) says whether it is a Wii or a GameCube game in its header:
the Wii magic `5D1C9EA3` at byte 0x18, or the GameCube one at 0x1C (compressed
containers keep a copy of the header, `.gcz` stores it in its first block).
A Wii game's title is the one in the header when the file is named after the
six-character game id. A PSP `.iso`/`.cso` has a `PSP_GAME` folder (or a
`UMD_DATA.BIN`) in its ISO 9660 tree and takes its title from the
`PARAM.SFO` inside; a `.pbp` is PSP unless its data starts with the PS1
signature. Limits: a PSP `.chd` cannot be told from a PS2 one without
unpacking it, so it is only found when the library already places it with
PSP; `.zso` stays PS2; images inside `.zip`/`.7z` are not looked into.
Covers come from libretro-thumbnails ("Nintendo - Wii", "Sony - PlayStation
Portable").

**Wii** uses the same Dolphin core (and `Sys` folder) as GameCube, so one
install serves both, and plays on a shared screen. The Wii's own NAND is
made by Dolphin in the saves folder on first start; nothing but the shipped
`Sys` is needed. Each player's gamepad is one of the four Wii remotes. The
menu has one "Wii remote" row per player to hold it another way: pointer
(upright, the right stick aims), sideways (for D-pad games), with a Nunchuk
(left stick walks) or as a Classic Controller. The choice is applied with
`retro_set_controller_port_device`, and the local player's is remembered
(`wiimote_style` in the settings file). The core's own default mapping does
the rest: the right stick aims, R2 shakes, L3 toggles sideways. On the host's PC the
mouse aims too: the cursor's place over the picture is read in place of the
right stick (whichever moved last aims), left, right and middle buttons are
the core's own default mouse bindings (A, B, shake), and the cursor is hidden
over the game while the mouse aims. Viewers aim with their right stick: the
mouse is never sent. A viewer chooses how its own remote is held from its menu
(a "Wii remote" row, when the host announces `CAP_REMOTE`): it asks the host
until it answers (when it joins too, even for the default, since the port may
still be held as its last player chose), the host plugs that device on the
viewer's port (also after a seat swap) and the host's own menu shows it; the
host can change a viewer's remote too, and the viewer's menu follows. Dolphin
reports 119.88 fps and mixes sound for half of it; the pacing watch that
already follows the sound for GameCube applies unchanged.

**PSP** plays together through PPSSPP's ad hoc mode, which is made for a
local network: its consoles find each other through a "PRO ad hoc server".
Overlan keeps that on the Overlan network only:

- The host's room (mode `lan`, a presence list; the game starts at once and
  friends may join while it runs) runs PPSSPP's built-in ad hoc server, on
  TCP 27312 (the server) and 27313 (its relay). The fixed port is the
  core's own and does not move with the room port.
- Every player's core is set (core options, see `adhoc.rs`) to use that
  server at the host's Overlan address, to have a MAC address of its own
  (`0c:4f:56:4c:00:<player>`) and, as nickname, the player's Overlan name.
  UPnP is always off; the core's default server (`socom.cc`) is never used.
- The player is started with `--address <this PC's Overlan address>` and
  redirects the core's `bind` import (ws2_32 ordinal 2, `libretro/sockets.rs`)
  so that every socket the core would open on all addresses, or on loopback,
  is opened on that address instead: neither the server nor the games'
  sockets are reachable from the LAN or the internet. This is Windows x64 only
  (the other platforms are not confined yet).
- Defaults chosen for low latency: OpenGL, 2x resolution, no frame skip, and
  "Low-Latency CPU Timing" on.

Two PSP players on one PC (tests) need two loopback addresses: the host runs
with `--address 127.0.0.1` and the guest with `--address 127.0.0.2`. PPSSPP
numbers the copies that run on one PC and gives the second a MAC address of
its own making (`00:02:02:02:02:02`) and silences its sound; on two PCs every
copy is the first and takes the MAC address and nickname Overlan sets.
`OVERLAN_PLAY_TEST_NET` (`delay_ms[,jitter_ms[,loss_percent]]`) also holds back, delays and drops the
UDP datagrams of the core's own sockets (its `sendto` import is redirected, like
`bind`), which is how ad hoc play was tried over a slow link.

### BIOS files

Some consoles need the BIOS of the owner's console, which cannot ship with
Overlan. The game detail asks for it (and Settings > Consoles can change
it): the user picks the `.bin`, or a `.zip` holding it. Overlan keeps only
files that really are one (PS2: 4 MiB with a `RESET`/`ROMDIR` module
directory near the start), copies them to `<data>/system/pcsx2/bios` and
shows the region and version from its `ROMVER` module ("PAL v2.00").

## Nintendo Switch

Switch games do not run in Overlan Play: they run in Ryubing (a Ryujinx
fork, MIT), downloaded on demand like a core. It is the archive Ryubing
publishes, mirrored on Overlan's components release with its size and
SHA-256 pinned in the app, unpacked once into
`<data>/components/ryujinx-<version>-<platform>/` (a mark file written
last says the unpacking finished).

**The user's files.** Ryubing needs the console's keys (`prod.keys`, and
`title.keys`) and its system software (the firmware, a `.zip` of NCAs),
both dumped from the user's own Switch. "Set up Switch" (game page,
Settings > Consoles) looks for them in the games folder and asks with a
file dialog only for what it does not find. Of several `prod.keys` there it
takes the one that opens the newest files, and what it finds there never
replaces newer keys or firmware already in place (a file the user picks or
drops always does). Before installing anything it
reads every firmware NCA header (AES-XTS, the `header_key`) and refuses a
firmware that needs a newer key generation than the keys have, saying
which: Ryubing itself would only fail later with "Unable to decrypt NCA
section". The firmware is installed the way Ryubing's own installer does
it (`bis/system/Contents/registered/<id>.nca/00`). Games are checked the
same way before they start.

**Ryubing's folder** is `<data>/switch`, passed with `--root-data-dir`
(the folder must exist, or Ryubing falls back to one in the user's
profile). Before every start Overlan sets in its `Config.json`:

- multiplayer mode `ldn_mitm` (LAN) on the Overlan adapter, named by its
  fixed GUID (Windows) or its name (Linux). The games' local wireless
  play is UDP broadcast and TCP between consoles, which the Overlan network
  already carries to every member: nothing changes in the engine, the
  server or the firewall rules;
- no update prompt, exit confirmation, Discord status or profile picker;
- the system language and volume from Overlan's;
- player 1 takes the keyboard and every connected controller ("dynamic
  input swap": Ryubing maps each controller itself). The controllers' ids
  come from Ryubing (`--no-gui --list-input-ids`, read from its output; it
  does not exit afterwards, so it is stopped once the list is read).

The emulator's profiles take the user's Overlan name (10 characters), which
the games show to the other players.

**Covers.** The cover collection has no Switch games, but each game carries
its own icon: Overlan reads it from the game's control NCA with the user's
keys (the section key from the key area, or the title key of the game's
common ticket or of `title.keys`; AES-CTR; the `icon_AmericanEnglish.dat`
JPEG of its RomFS), in memory only.

**Updates and DLC** (`play/switch/content.rs`). They are `.nsp` files like
the games, and the user only puts them in the games folder. The library
reads each Switch file's NCA headers and tells what it is by title id: a
game's ends in 13 zero bits, its update is the game's plus `0x800`, its
DLCs the game's plus `0x1000` and up. Updates and DLCs are taken out of the
games and joined to theirs; with no keys yet, the title id in the file name
(`[0100152000023001]`) is enough to keep them out. The version comes from
the meta NCA's `.cnmt` and, as the game shows it, from `control.nacp`. What
a file is stays known until its size or time, or the user's keys, change, so
a new scan reads only new files. An update or DLC inside a `.zip`/`.7z` is not
used (Ryubing needs the file); one packed with its game does not hide it.

Ryubing, started with a game, loads what `games/<id>/updates.json` and
`dlc.json` in its folder say (the files its own manager writes); its own
search for them only runs from its library window, which Overlan never
shows. Before every start Overlan writes both: the newest update (when it is
newer than the game file) and every DLC the user did not switch off on the
game's page (`disabled_dlc` in `play-settings.json`). A DLC that needs
newer keys than those in place stays off; an update that does stops the
start with a message, even next to an older one that would open (its version
cannot be read without those keys, so it is known by its key generation).

A shared Switch room tells friends the host's version and DLCs
(`Offer::content`, an optional field older players skip). A friend joining with
their own Ryubing sees, before joining, whether their version or DLCs
differ: the game's local wireless play does not find copies of another
version. The screen is the way suggested in any case: it takes a seat in the
room, while an own Ryubing only meets the host's once both enter the game's
local wireless mode.

## Nintendo Switch 2

Switch 2 support is experimental: it is only as good as its emulator, and
some games do not start yet or run slowly. The emulator is
[Lichii](https://github.com/zortos293/Lichii) (GPL-3.0-or-later, a fork of
Eden and yuzu), on Windows only. Overlan has nothing of the console's: as for
the Switch, the keys, the system software and the games are the user's own.

**Where it comes from.** The project warns that every other site offering
Lichii is fake. Overlan downloads one file, from the project's own GitHub
release, and pins its size and SHA-256 (`LICHII` in `play/catalog.rs`;
`Pinned::source` is the address of a component that is not mirrored). The
project calls that file the same in every build, so the name on disk has the
build in it: that is how an update is noticed. To move to another build, change
the four fields and add the old folder's name to `replaces`.

**Which console a game is for** (`play/switch/npdm.rs`, `content.rs`). Switch 2
games come in the same files as Switch games. A program's metadata
(`main.npdm`) has a signed block whose name, `ACID`, is 0x200 bytes in for the
Switch and 0x300 for the Switch 2, which is also how Lichii tells them apart.
Overlan reads it from the program NCA with the user's keys. Names say nothing,
and what cannot be told apart (no keys yet, a damaged file) is a Switch game. A
`.nup`, Lichii's own container, is not encrypted: it says its console, version
and icon without keys, and only Lichii opens it. An update whose program is
a Switch 2 one makes its Switch game a Switch 2 game.

**Games kept as a folder** (`play/switch/unpacked.rs`). An unpacked Switch 2
game is a folder with `exefs` (the program) and `romfs` (its files), often as
`base` and `updates/<version>`. Lichii opens its `exefs/main`, and it needs no
keys. Overlan lists it as one game, with the newest update that has both
folders. "Add games > Switch 2 folder" takes the game's folder or any folder
inside it and copies nothing, since these have hundreds of thousands of files:
it puts a junction to the folder in the games folder, so the original has to
stay where it is. Such a game says its id but not its name, so the name comes
from a short list or from the folder. Its cover is the `cover.png` or
`cover.jpg` beside its `exefs`, if the user put one there, or else the picture
of the game's Wikipedia page (`play/covers.rs`).

**Its folder.** Lichii keeps everything in `user`, beside its program, when
that folder exists. The program's folder is deleted by every update and
removal, so `user` is only a junction there, to `<data>/lichii`
(`play/switch/link.rs`): deleting it leaves the saves alone. A real
`user` folder with files in it is never deleted. Before every start Overlan
(`play/switch/lichii/`):

- copies the keys in place for the Switch to `keys`, and gives it the system
  software already installed for Ryubing as hard links (`nand/system/Contents/registered`);
- sets in `config/qt-config.ini` only what it owns, and leaves the rest: no
  first start wizard, update check, Discord status, or question on closing;
  the Nextendo online services off and airplane mode on; the language and the
  volume; the folders of the game's update and DLCs; who holds each controller;
- puts the user's name on the profile in use;
- links the game's update and the DLCs left on in a hidden `.overlan-lichii`
  folder beside them, because Lichii reads whole folders and would take every
  update and the DLCs switched off. The links go when the game ends. On a disk
  without hard links it reads the files' own folder, switched off DLCs
  included.

A new configuration starts docked; after that the mode is the user's. The game
opens over the whole screen when Lichii was last closed that way.

**Player 1** is the first controller connected, or the keyboard when there is
none; a mapping the user made in Lichii for a connected controller stays. Lichii
names a controller by SDL's id, which depends on the driver that reads it, so
the app asks `overlan-play --list-pads`, which sets SDL up as Lichii does and
prints each controller's mapping, with the user's own changes.

**`lichii.exe`, not `eden-cli.exe`.** Both open a game from the command line, but
the second does not read updates and DLCs from files of their own, nor
`nx2_switches.txt`, the tuning for Switch 2 games its project ships. Lichii needs
Microsoft's Visual C++ libraries and brings only their installer: when they are
missing Overlan says so and offers to run it.

**Together.** The host shares the screen as with Ryubing (`share/external`):
Overlan Play starts Lichii, captures the part of its window with the game (a
child window titled `Lichii`) and its sound. Lichii is not changed for Overlan,
so it hands no pictures over itself. The friends' controllers reach it through a
protocol it already speaks, DSU (cemuhook), over UDP: `--external-pads <port>`
opens a small server (`share/external/dsu.rs`) whose pads 0 to 2 are players 2 to
4, always connected, still while nobody holds them. The server listens on
127.0.0.1 only, checks the length and CRC of every packet, and answers only a
port held by the process it started. Lichii's own local wireless play is not set up:
each friend playing in their own Lichii is not offered.

**Switch games in Lichii.** A Switch game's page has the choice *Emulator*:
Ryubing (the default) or Lichii, kept in `lichii_games` in
`play-settings.json`. The two keep separate saves. A room of a Switch game in
Lichii does not name its console, so friends are not offered to join with their own
Ryubing, which would not find it.

**Trying it without a commercial game.** The ignored tests `real_install`,
`real_prepare`, `real_start_and_close` (app) and `real_window` (player) work with
a real Lichii in a folder of your choice and any homebrew. Windows does not
capture windows of a hidden desktop, so the shared picture needs a visible one.

## Linked GBAs

Most GBA multiplayer games talk over the link cable many times a frame and
expect an answer within microseconds, so the cable itself cannot cross the
internet. Instead every PC runs all the GBAs of the game, joined by a cable
inside Overlan Play, and only button presses travel, with the same rollback
as the other consoles. Each player sees and hears their own GBA.

The GBAs are [mGBA](https://mgba.io) 0.10 (MPL-2.0, the `third_party/mgba`
submodule, built as a static library by `apps/overlan-play/build.rs`; CMake
and a C compiler are needed, and `CMAKE` may point at one off the PATH). The
cable is `apps/overlan-play/native/ol_link.c`, a deterministic mGBA serial
driver:

- Everything runs on one thread. The first GBA (the one that clocks the
  cable) runs at most 256 cycles ahead; the others then catch up to the
  same cycle. A timing event every 256 cycles hands control back.
- A transfer the first GBA starts at cycle T is latched by every GBA when
  its own clock reaches T and ends for every GBA at T plus the transfer time
  (mGBA's table per baud rate and player count), with the SIO interrupt.
  Multiplayer (16-bit) and normal (8/32-bit) modes are supported.
- Each GBA's clock is the link's own 64-bit count: mGBA's 32-bit one wraps
  and can step back a few cycles inside an event.
- The multiplayer status bits a game reads without writing first (parent
  or child, and SD: every GBA in multiplayer mode) are kept current every
  slice; Mario Kart's Multi-Pak link waits for them.
- A state is the cable, each GBA's mGBA state, its cartridge save memory
  (games write it mid-play and mGBA's states leave it out) and each GBA's
  live SIOCNT and RCNT (the cable changes them behind the CPU's back, and
  mGBA restores them from what the CPU last wrote). The save memory is
  copied back in place after the mGBA state, so the flash chip keeps its
  command state. Cable events are placed again after a state is loaded, at
  the same cycles, so a replay is identical (checked by `--synctest`).
- Idle-loop skipping is off: mGBA guesses idle loops with state it does not
  save, so a replay could take another path.

Two to four GBAs are linked, one per player in the game. Each player's own
save goes into their GBA: guests send it to the host when they take their
seat (that also marks them ready), and the host hands every save out with
the start, so every PC starts the same GBAs. When the game closes, each PC
writes back only its own GBA's save (see "Cartridge saves"; the clock mGBA
adds after a 128 KiB save is left out). Cartridge clocks (Pokémon's RTC) start at the host's time
and then follow emulated time, so they match everywhere.

## Linked DSs

DS wireless play (Skyjo, Mario Kart DS, Pokémon…) works the same way as
linked GBAs: every PC runs every player's melonDS console, each in its own
copy of the core on its own thread, and only buttons and touches travel, in
lockstep. Two to four players; each PC shows its own console.

- **Turns.** Consoles never run at the same time. A fixed rule (the console
  waiting for a wireless packet first, then the idle console that is
  furthest behind) decides who runs next, so every PC makes the same
  choices and the emulated wireless is identical everywhere. The rule is
  part of the protocol: changing it breaks play with older builds.
- **Handover.** Console threads sleep on their own condition variable and
  run at a raised priority. Spinning waiters starved their own hyperthread
  siblings and, under load, a wake-up took hundreds of microseconds; a
  sleeping, high-priority thread is woken in about ten.
- **Compatibility.** A two-player room keeps the identity `:ds-link-1`; three
  or four players use `:ds-link-2`. A build that only knows the first is
  refused by the host of a bigger room, and a new build that is refused with
  the second identity tries the first, so old and new players keep sharing
  two-player rooms.
- **Latency.** The input delay adapts to the slowest peer's ping and jitter,
  like the other lockstep modes.
- **A player who leaves** (three or four players). Each PC runs a frame as
  soon as it has everyone's buttons, so when someone quits the last frames
  of their buttons may have reached some PCs and not others, and a console
  cannot take a frame back. The host decides where they end and every PC
  follows it. The host notices (the seat closed, or five seconds without a
  packet from them, with a banner that says who and for how long) and tells
  the guests; each PC stands still at the frame it is at and answers with
  that frame and the leaver's buttons in the frames it ran last; the host
  takes the furthest frame any PC reached as the end (`DropAt`), and sends
  it with the leaver's buttons from the slowest PC's frame on. From then on
  every PC takes that player's buttons from the agreement (the recorded ones
  up to that frame, neutral from it on), whatever GGRS knows or guesses, so
  their console carries on idle the same way everywhere. A PC that does not
  answer within 3 s is dropped as well. GGRS's own timeout (60 s) is only a
  backstop: it never decides a drop by itself (`never_rewind` in
  `third_party/ggrs`), and one that fires on a guest ends its game. A player
  dropped while their connection was only quiet is told and ends their game
  ("You were disconnected"). The messages are `Dropping`, `Frozen` and
  `DropAt` notices over the seat connections (`session/rollback/drops.rs`).
  In a two-player room the one left plays on without any of this.
- **The host leaves** (three or four players). Nobody is left to decide where
  players end, and the guests have no connection to each other besides the
  game's UDP, so the game ends for the guests with "The host left" instead of
  guessing. (Electing another host over UDP would be one more protocol to get
  right for a case where the room, which lives in the host's process, is gone
  anyway.)
- **Stats for nerds** show a Consoles row: milliseconds each console held
  the turn per frame, and microseconds per handover. It turns yellow when
  the sum no longer fits the frame.

Every console costs about 2 to 3 ms a frame in Skyjo's wireless lobby (a 3D
homebrew, Bunnygarden, 1.2 to 1.5 ms), and the consoles run one after the
other, so four DSs need roughly four times what two do. A fast 6 to 8 core PC
holds 60 fps; slower ones may not.

What was tried to make room, and what came of it:

- **Skipping the drawing of consoles nobody watches: not possible.** The DS
  core (melonDS DS 1.4.0) does not implement `GET_AUDIO_VIDEO_ENABLE`, and
  could not skip safely if it did: display capture writes what the engine
  drew back into VRAM, so drawing can shape the console's state. What is
  skipped is only the frontend's copy of the picture and the sound of the
  consoles this PC does not show (`av_enable` in `libretro/host.rs`); the
  memory fingerprints agree between PCs that watch different consoles. The
  gain is small (2 to 5% of CPU).
- **Core settings.** JIT, fast memory and the block size are already at their
  best; turning the JIT off makes a console about three times slower.
- **The core's drawing thread.** It costs about 20% more CPU in total with four
  consoles, helps only with many cores and is slower on two logical CPUs. It
  does not change what a console computes, so a PC with fewer than six logical
  CPUs turns it off (unless the game's options say otherwise).
- **Running consoles at the same time: not done.** The wireless packets a
  console sees depend on which console ran before it. Overlapping them would
  change that order, so it would break two-player rooms with older builds and,
  unless made exact, the agreement between PCs. Overlapping the frontend with
  the consoles would add a frame of input delay.
- **A slow PC** slows the whole game down evenly: nobody advances without
  everyone's buttons, so the others wait for it (the lockstep stalls and the
  Consoles row in the stats show who).

Test builds can write the memory fingerprint of every Nth frame
(`OVERLAN_PLAY_TEST_DS_HASH=N`, debug level) to compare PCs.

## Graphics and controls

Most cores hand over plain pixels. They are uploaded to a texture and shown
through OpenGL like the rest (so the picture filters below work for every
console and for viewers of a shared screen); only where no OpenGL context can
be made does a software presenter (softbuffer) show them, without filters.
Cores that draw with the GPU (`RETRO_ENVIRONMENT_SET_HW_RENDER`, OpenGL or OpenGL core
profile) get a window with an OpenGL context of the requested kind
(glutin), an offscreen framebuffer (colour texture plus depth/stencil when
asked) whose name they draw into, and a function lookup for their OpenGL
calls. Each frame is copied to the window with `glBlitFramebuffer`, flipped
when the core uses a top-left origin; when the screen is shared it is read
back with `glReadPixels`. The core's `context_reset` runs once the window
exists and `context_destroy` before it closes. Log and performance
interfaces are provided because some cores use them unchecked.

Core-profile contexts are asked for at the newest version first (4.6, 4.5,
4.3, then what the core requested): some drivers give exactly the version
asked for, and PS2's renderer needs 4.3 features its 3.3 request does not
name. The core's framebuffer is bound with a viewport of its size before
the core first draws, because some cores (PS2) take the drawing size from
that state. Showing or reading a frame changes OpenGL state the core shares
(framebuffer bindings, viewport, scissor, clear colour, texture and pixel
store); all of it is put back exactly as the core left it, because cores
track their own state: Dolphin remembers the framebuffer it left bound and
draws into whatever is bound, so a frontend that binds something else in
between gets black frames.

The core's log messages are formatted with their first four integer or
string arguments (the variadic arguments travel like ordinary ones on the
64-bit ABIs Overlan runs on); a message with floating-point arguments is
logged as its format string.

Each player's controls are a `Pad`: the 16 joypad buttons plus both analog
sticks (-127..127 per axis), served to cores as `RETRO_DEVICE_ANALOG`. Keys:
arrows also move the left stick; I/J/K/L move the right stick. A gamepad's
left stick also presses the d-pad on consoles whose controller has no stick
(NES, SNES, Genesis, Game Boy, GBA, DS, the PS1 with the digital controller it
is given, a Wii remote alone), and only there: on the N64, GameCube, PS2, PSP,
Switch and a Wii remote with a Nunchuk or as a Classic Controller the two are
different controls. It always moves around the menu. Each player's PC decides
this for its own gamepads before anything is sent (a viewer asks the room which
console it is), so every PC plays the same buttons. A viewer older than this
still sends both, as the host cannot tell its gamepad from its arrow keys.

## Game rooms

The player who starts a game opens a room (`crates/overlan-lobby`): a TCP
listener on port 7312 of their Overlan address. Friends can ask what it
offers (title, fingerprints of the game and core, mode, protocol version,
players in and at most, whether it started) and take a seat. The host
checks that the game is the same file (SHA-256) and, for rollback, the same
core build, then answers with the player number, its UDP port, the input
delay, its core options (rollback needs identical settings) and its name.
The seat connection then stays open (see "Waiting room"); for the link
cable it carries the cable instead. Rooms refuse players of another
protocol version (3 since the shared screen repairs lost pictures), and new
players once the game started.

The lobby crate is MIT/Apache: the proprietary app uses it to look into
rooms, the GPL player to open and join them.

## Running it by hand

```text
overlan-play --core snes9x_libretro.dll --game game.sfc                 # alone
overlan-play --core … --game … --host --mode rollback --players 4       # open a room for 4
overlan-play --core … --game … --join 10.88.0.2 --name Akira            # join it
overlan-play --core … --game … --host --mode share --players 4          # share the screen
overlan-play --join 10.88.0.2                                           # watch and play
overlan-play --core … --game … --synctest --players 4                   # determinism check
overlan-play --core builtin:gba-link --game kirby.gba --host --mode rollback --players 4
```

The mode defaults to the link cable when the core has one (GBA), otherwise
rollback. `--room-port` and `--udp-port` change the ports (two players on one
PC need different UDP ports). `--option key=value` sets a core option, `--save`
picks a save file, `--system-dir` the BIOS folder, `--settings` the file
for the player's own settings. Keys (the defaults, changeable in
"Configurar mando"): arrows, Z/X/A/S, Q/W, E/R, Enter (Start), Backspace or
right Shift (Select), I/J/K/L (right stick); any gamepad works too (read through SDL3: Xbox,
PlayStation, Switch Pro and Joy-Cons, the Steam Controller and the pads in
SDL's controller database and in the community one built into the program,
`third_party/sdl_gamecontrollerdb`; with Steam running, Steam may keep the
Steam Controller to itself). The menu's controls page names the connected
controllers (and a toast says when one is plugged or unplugged).

A controller nobody has mapped (cheap USB pads, odd adapters) is given a
guessed layout when it appears (face buttons first, then the shoulders, Select
and Start, the first hat as the d-pad, the first axes as the sticks) and
plays like any other.

"Configurar mando" in the menu (also while watching a shared screen) tests
and changes the buttons of a controller or the keys of the keyboard, chosen
in the selector at the top right (the connected controllers, then the
keyboard). It opens showing live input over a drawing of the controller (a
Switch Pro / generic Nintendo, Xbox or PlayStation silhouette, by what SDL
says the pad is): every control that is used lights up and counts as tested
("9 de 13 controles comprobados"), sticks and triggers show how far they are
pushed. To change a control, click its name or its place on the drawing (or
select it with Tab and the arrows on the keyboard, or with the controller
itself after Guide / Select and Start), then press the button, push the
axis or press the key you want; there is no countdown and Esc cancels. A
stick asks for its two axes (pushed right, then down, so an inverted axis is
detected) and the optional click; a d-pad for its four directions, hats and
buttons alike. What another control already used is swapped with it (a short
line says so). Pads nobody mapped are mapped from scratch the same way.
Restablecer goes back to the defaults of that device, Cancelar throws the
changes away and Guardar keeps them: a controller's per model (two alike
change together on the screen) in the player's
settings (`pad_mappings`, SDL mapping strings, applied at every start), the
keyboard's as `key_bindings` (action name to key names, empty while it is the
default layout; the controls page of the menu shows the current keys). Keys go
by their US names until they are pressed once in this run; then by what the
player's own layout prints on them (N with a tilde on a Spanish keyboard),
unless another key already goes by that name. F11,
F3, F4 and Esc, and the Windows key, cannot be given to a control. Only
buttons travel, so nothing of this touches the wire format, and the order of
the players and seats does not change. The pad being set up does not move the
menu or press anything in the game meanwhile (its Guide button, or Select with
Start, still reach the menu); the keyboard or another pad drives the screen.
A button just given to a control does nothing else until it is let go.
The silhouettes are Kenney's Input Prompts (CC0,
`third_party/kenney-input-prompts`), compiled into the program and drawn
anti-aliased with tiny-skia.

Test knobs: `OVERLAN_PLAY_FAKE_PAD=generic|generic12|nohat|blank|xbox` attaches
a virtual controller of that kind (SDL virtual joystick; `none` attaches
nothing), `OVERLAN_PLAY_FAKE_PAD_SCRIPT` makes it press by itself
(`start_ms:b3|h0.1|a2=-30000:hold_ms;…`, `OVERLAN_PLAY_FAKE_PAD_LOOP` repeats it),
and with either set every change of the local buttons and of what the core is
handed, per player, is logged (`local pad changed`, `game input changed`). `OVERLAN_PLAY_TEST_NO_GL=1` acts as if no OpenGL window could be made, to run the software presenter (no filters). F11 toggles full screen; Esc (or
a gamepad's Guide button, or Select and Start together) opens the menu.

### Picture filters

How the picture is scaled to the window is a local choice (nothing is sent
over the network, so every player and every viewer of a shared screen picks
their own): *Original* (nearest-neighbour, sharp pixels), *Smooth*
(sharp-bilinear: whole-pixel steps with a one-pixel soft edge, no blur and
no shimmer at fractional sizes), *CRT* (scanlines that fade in as the
picture is scaled up, a faint aperture-grille mask, a little glow on bright
lines) and *LCD grid* (the dark gaps between a handheld's pixels; GB, GBA,
DS). *Original* is a plain `glBlitFramebuffer`; the others are one shader
pass, drawn straight from the picture's texture to the window in the same
step as the blit (no extra copy), with the viewport set to the picture's
rectangle so the DS's two screens and the window's bars are untouched. The
shader keeps and restores the OpenGL state it touches, like the blit.

The choice is kept per console id in the settings (`filters`, e.g.
`{"nes":"crt"}`; a viewer of a shared screen, who does not know the console,
uses the key `viewer`). Defaults keep the look each console always had:
Smooth for N64, GameCube, PS2 and viewers, Original for the rest. It is
changed from the game menu (Esc, *Picture filter*, left/right, with an
instant preview) or in the app's Games settings. Switch games shared from
the Ryubing window, and games shared from Lichii's, have no Overlan presenter
and so no filter.

### Enhancing a friend's game

A shared Switch game is a 1080p video of a few megabits (720p for a weak PC or connection), shown on a bigger
window. With *Original* or *Smooth*, a viewer's window cleans and redraws it
(`gl/enhance`, compute shaders, OpenGL 4.3; without it the picture is shown as
always):

1. `fine.glsl` averages luma along the direction of edges, never across, and
   colour over pixels of a similar luma: ringing and ragged edges go.
2. `cells`, `spread` and `flat.glsl` even out the steps between flat 4x4 cells
   up to 56 pixels away: blocks and the bands of dark gradients go. Cells with
   texture or an edge inside do not take part, and detail beyond what a coarse
   quantizer gets wrong is put back on top.
3. ArtCNN C4F16 DN, a small neural network, doubles the luma. It comes after
   the cleaning because it takes the edges of blocks for edges of the picture.
4. `show.glsl` scales to the exact rectangle, sharpens without halos and adds
   a fixed half-level pattern that hides the steps of 8-bit gradients.

The graphics card's time is measured (timer queries, never waited for). The
budget is 2.5 ms a picture: a picture is shown when the card is done with it, so
the time is added to its way to the window, and a weak card that also decodes
the video must not get later pictures for a nicer one. The network only comes in
when the rest takes under 0.7 ms; over the budget it goes, then the scaling
along edges, then all of it, each step logged once and never taken back while
the window is open. A card that gives no times (no free query, or only zeros)
cannot be held to the budget, and one that reports an OpenGL error in the first
pictures of each kind cannot be trusted: both get their pictures as they arrive.

Measured from 720p with the picture of a menu: RTX 4070, 2.2 ms with the
network and 0.2 ms without, to 1440p; an AMD iGPU with two compute units,
38 ms with it, 4.6 ms without to 1440p and 3.8 ms to 1080p, 3 ms without the
scaling along edges: over the budget at every level, so its pictures are shown as
they arrive; an RX 7800 XT, 1.2 ms with the network and 0.25 ms without, to
1440p.

On an RTX card none of this runs while its video decoder is in use: the video
processor that turns the decoded picture into a texture also enlarges it to the
window's size, with NVIDIA's RTX Video Super Resolution (`decoder/enhance.rs`),
in about 1 ms from 720p to 1440p on an RTX 4070. NVIDIA's OpenGL driver does not
see what the video processor writes into a shared texture (two old pictures
showed in turn), so there the picture goes through one more copy on the card.

*Enhance picture (AI)* in the game menu turns both off and on; it is only there
when the graphics card can. `OVERLAN_PLAY_ENHANCE=off` turns it off too. The ignored test
`a_picture_to_look_at` writes what a given picture becomes, and
`the_card_finds_its_level` tells what a graphics card settles on.

## In the game

The overlay (`overlay/`) draws flat, opaque panels with Inter (SIL Open
Font License, `assets/fonts`) on the CPU, only when something on it
changes; the presenters copy just those panels over the picture (blits from
an overlay framebuffer with OpenGL), so the cores' graphics state is left
alone. It shows:

- the players, their number and ping (green up to 80 ms, yellow to 150,
  red beyond; unstable, left), which can be hidden;
- the waiting room, connection messages (for a few seconds when everyone
  left) and short notices (who joined or left);
- the menu: resume, volume, sound on or off, shared picture quality (when
  sharing), picture filter, show players, advanced statistics, run-ahead, full screen, the
  keyboard controls and quit.
  Playing alone the menu pauses the game; playing together it cannot (the
  others go on), so it only takes this player's controls while open.

The overlay works with the mouse too. A small "Menú" button appears in the
bottom-right corner while the pointer moves and goes away after 3 s of rest,
together with the cursor itself; hidden, it comes back with the next movement.
Over the picture of a DS or Wii game, which the mouse plays on, it stays away
(the bars beside the picture still show it; Esc and the controller open the
menu as always).
In the menu and its pages a click on a row does what Enter does, the arrows
(‹ ›) of a row change it, the volume slider is dragged, the wheel changes the
row under the cursor (or moves through a list), "‹ Volver" and the X leave a
page, and a click outside the menu closes it. The waiting room and the pause
have Start and Leave buttons. "Configurar mando" and the report of a problem
never close on an outside click, so nothing half done is lost; a report that
could not be saved keeps its page and its text, and says so. A button or key
that acted on the menu reaches the game only once it is let go and pressed
again. With nothing of the overlay under the cursor
the click is the game's (the DS touch screen, a light gun, the Wii pointer).

### Stats for nerds

An advanced panel for the owner and advanced users, hidden by default.
Ctrl+F3 shows or hides it, F4 switches between the full and the compact
view (essentials only), and the menu entry "Estadísticas avanzadas" cycles
no / compact / full. The choice is kept in the settings (`nerd`,
`nerd_compact`); `OVERLAN_PLAY_NERD=1` (or `compact`) turns it on from the
start without saving, for tests.

Everything on it is measured, and shows "—" where it does not apply:

- **Juego**: game, console and core name and version, resolution, frames of
  the game per second against the core's target (0 while it waits for another
  player; a viewer's are the pictures it shows), the time between frame starts
  (average and p99), the work a frame took (step, sound, picture and sharing),
  how late frames start (p50/p99, from the precise clock of `clock.rs`), how
  old the buttons were at the start, run-ahead (frames, or why it is off),
  CPU use of the process (100 % = one core), and a graph of the last ~4 s
  of frame intervals (bars, with the frame budget as a blue line; amber
  above 1.35 frames, red above 2).
- **Red**, by way of playing: GGRS (rollback or lockstep) shows each peer's
  ping and send queue, jitter, input delay, rewinds per second, replayed
  frames, deepest rewind, stalls and desync checks; the cable shows packets
  and heartbeats per second and when the other end was last heard; sharing
  shows the encoder (hardware name or CPU), encode time, bitrate, pictures
  and key frames per second, each viewer's ping, loss and frames per second,
  and the repair counters (resent, NACKs, key requests); watching shows
  pictures shown per second, bitrate, lost/rebuilt/repaired/given-up
  packets, NACKs, key requests, display latency (average and worst; "~" marks
  an estimate that does not depend on the two PCs' clocks agreeing: the delay
  above the quickest picture of the last 10 s plus half the ping, so the fixed
  time to encode and send is left out) and decode time. A second graph shows
  the round trip over 12 s.
- **Sonido**: device rate, queue against its target, underruns and breaks
  since the start, and how much the resampling rate is bent.
- **Overlan**: whether each peer is reached directly, through a relay or
  through another member. Not available yet (see below).

It costs one boolean test per frame while hidden. Shown, each frame adds
four numbers to fixed rings and, four times a second, the text is rebuilt
and the overlay redrawn. Sessions describe themselves with a plain
`nerd::Insight` of cumulative counters (rates are derived from them in
`nerd.rs`, nothing is reset behind the logs), and the sound output fills a
`nerd::AudioStats` (`Audio::stats`), the stable contract for any sound
implementation. Packet loss for rollback is not exposed by GGRS and shows
"—". The Overlan path (direct / relay / via a member) needs the route from
the Overlan service, which Overlan Play does not talk to; the row is a
placeholder (see the TODO in `nerd.rs`) until the app passes the routes in
(an argument or `crates/overlan-ipc`).

### Frame timing and run-ahead

`clock.rs` keeps frames on time: the process asks Windows for 1 ms timer
ticks, turns off power throttling (EcoQoS) and registers the game thread
with MMCSS ("Games"); the loop wakes 2.5 ms before a frame and waits the
rest on a high-resolution waitable timer plus a spin of under a millisecond.
The buttons are read right before the frame, and the picture is presented
before the work of sharing it. `OVERLAN_PLAY_LEGACY_TIMING=1` turns all of
it (and run-ahead) off to compare. The log's `speed` line shows how late
frames started (`late_us` p50/p95/p99) and how old the buttons were
(`input_age_us`).

Run-ahead (`runahead.rs`, `libretro/shadow.rs`) hides the lag frames of the
game itself on NES, SNES, Genesis, Game Boy and GBA: after each real frame a
second copy of the core (a private copy of the core library on its own
thread) is loaded with the game's state and runs one or two frames with the
same buttons; its picture is shown. The real core is never touched, so
sound, saves, rollback and the shared screen are exactly as without it, and
it cannot desync. How many frames to run ahead is measured live (the second
core presses a button from the current state and counts the frames until
the picture changes) and falls back to one. While it runs it compares each
real frame with the second core's prediction when the buttons did not
change; a core that cannot be copied exactly turns it off. It also stands
aside when the real frame plus the extra work take more than 80% of a
frame (back after 5 s, then 10, 20…). Never for N64, PlayStation,
GameCube, PS2, DS, Switch, OpenGL cores or the link cable. The menu entry
turns it off (`run_ahead` in the settings); `OVERLAN_PLAY_RUNAHEAD=<0-2>`
forces the frames. `--lag-test <script>` (hidden) measures the input lag in
frames of a game with and without it, headless.

Settings are kept in the `--settings` file (written through a temporary
file; a damaged one falls back to the defaults).

### Guided start (test builds)

Dropping a game on `overlan-play.exe` (only argument: an existing file)
starts a short console conversation instead: create a room or join one at
the friend's Overlan IP (remembered in `ultimo-amigo.txt`). SNES games use rollback
with `cores/snes9x_libretro.dll`, GBA games the link cable with
`cores/gpsp_libretro.dll` and the `.sav` next to the game. The log goes to
`registro.txt` next to the program. Build it with the console kept:

```text
cargo build --release -p overlan-play --features console
```

Overlan itself will start the player with full arguments.

## Code

| Module | Role |
| --- | --- |
| `libretro` | The only `unsafe` code: core loading, the C callbacks (thread-local state), the netpacket calls |
| `session` | Solo, waiting room, rollback (GGRS), link cable and the self-check |
| `share` | Screen share: host, viewer, wire format, H.264 and HEVC, Opus and ADPCM, quality |
| `overlay` | The panels drawn over the game, and its text |
| `settings` | The player's own settings file |
| `gba` + `native/ol_link.c` | The linked GBAs (mGBA) |
| `video` | Software scaling into the window (softbuffer), aspect-correct, sharp pixels |
| `audio` | Sound output: lock-free queue, cubic resampling with dynamic rate control, a queue length that adapts to glitches, WASAPI `IAudioClient3` on Windows (cpal elsewhere) |
| `input` | Keyboard and gamepads as a libretro joypad mask |
| `gamepad` | SDL3 gamepads (statically linked, joystick subsystems only): hot-plug, names, readings, guessed mappings for unknown pads (`mapping`), the compiled-in controller database (`database`), "Configurar mando": the capture of a pressed control (`capture`) |
| `remap` | The logic of "Configurar mando" (testing, asking, swapping, saving), without SDL or a window |
| `keymap` | The keyboard's layout (what each key does, the defaults, what is saved) |
| `save` | Cartridge saves: loading, writing during play, the one-time backup |
| `quit` | The signals that ask the player to end (Linux) |
| `guide` | The guided console start for testers |

## License

Overlan Play loads GPL emulator cores into its own process, so it is licensed
under the GPL version 3 or later (`apps/overlan-play/LICENSE`); its source is
published with it. The rest of Overlan is proprietary and only starts Overlan
Play as a separate program. Each bundled core keeps its own license, listed in
the app's About section. The controller silhouettes of "Configurar mando" are
Kenney's Input Prompts, in the public domain (CC0 1.0,
`third_party/kenney-input-prompts`). A friend's game is enhanced with
[ArtCNN](https://github.com/Artoriuz/ArtCNN) (MIT, Joao Chrisostomo and Kacper
Michajłow) and with the edge-directed scaling of AMD FidelityFX Super
Resolution 1.0 (MIT, Advanced Micro Devices); both notices are in the shaders
(`apps/overlan-play/src/gl/enhance`).
