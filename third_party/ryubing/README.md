# Ryubing for Overlan

Overlan ships [Ryubing](https://git.ryujinx.app/ryubing/ryujinx) (MIT), the
Switch emulator, with three small additions. When a Switch game's screen is
shared, Overlan Play streams Ryubing's picture to the friends and hands
their controls to Ryubing as players 2 and up, while the host keeps playing
with their own controller as player 1:

- **remote controllers**: the friends' buttons and sticks;
- **frames**: every finished game picture is handed to Overlan Play directly,
  so it does not capture the emulator's window (which costs about a frame in
  the compositor and needs the window to be on screen);
- **stats**: a performance line in Ryubing's log every 10 seconds, so a
  diagnostic report can tell whether the game ran at full speed.

`overlan.patch` is that addition, against Ryubing's `1.4.0` tag (the version
in `apps/overlan/src/play/catalog.rs`). It only adds code paths that are
taken with its own command-line options; without them the emulator behaves
exactly like upstream, data folder (`--root-data-dir`) included.

## What it changes

| File | Change |
|------|--------|
| `src/Ryujinx.Input/Overlan/*.cs` | New: the remote controllers (driver, gamepad, loopback client). `RemotePads.cs` also carries the frames' setup messages and commands (protocol version 2). |
| `src/Ryujinx.Input/HLE/NpadManager.cs` | 2 lines: the input configuration gets the remote players. |
| `src/Ryujinx/UI/Windows/MainWindow.axaml.cs` | Starts the remote controllers, wraps the gamepad driver. |
| `src/Ryujinx/Utilities/CommandLineState.cs` | The options below. |
| `src/Ryujinx.Common/Overlan/OverlanFrames.cs` | New: the frames' shared-memory block, event and message outbox. |
| `src/Ryujinx.Graphics.Vulkan/OverlanFrameExporter.cs` | New: blits each presented picture into Overlan Play's slot. |
| `src/Ryujinx.Graphics.Vulkan/Window.cs` | 14 lines in `Present`: hand the game's picture to the exporter. |
| `src/Ryujinx.Common/Overlan/OverlanStats.cs` | New: the switch and window length of the stats line. |
| `src/Ryujinx.HLE/PerformanceStatistics.cs` | Per presented frame, only with the option: a compare and a few additions inside the lock the status bar's counter already takes. The line is written from the timer thread that already runs every 750 ms. |
| `src/Ryujinx.HLE/HOS/Services/SurfaceFlinger/SurfaceFlinger.cs` | Tells the statistics which frame rate the game asks for (when its swap interval changes). |
| `src/Ryujinx.Graphics.Vulkan/VulkanInitialization.cs`, `VulkanRenderer.cs` | The Win32 external-memory device extensions, only when frames are asked for. |

Options (all given by Overlan Play, never by a person):

- `--overlan-pads <port>`: the loopback TCP port Overlan Play listens on.
- `--overlan-token <token>`: the secret the emulator proves itself with.
- `--overlan-players <n>`: players 2 to `n` get remote controllers (default 4).
- `--overlan-frames <name>`: hand finished pictures to Overlan Play under this
  secret name (see below). Only the Vulkan backend does it; with OpenGL
  Overlan Play keeps capturing the window.
- `--overlan-stats`: write the performance line described below. No value.

The emulator connects to `127.0.0.1:<port>` (it never listens itself, so no
other program can drive its controllers), sends `"OLRP"`, version 1, the
token's length and the token, then reads 16-byte records: player number,
flags (bit 0: connected), buttons (`u32`, Switch layout), four `i16` stick
axes (up positive) and two reserved bytes. A controller is connected while a
friend holds it, so games see players come and go as on a real console. See
`RemotePads.cs` and `apps/overlan-play/src/share/external/pads.rs`.

### Frames

Window capture goes Ryubing renders, the compositor (DWM) composes, Windows
captures the window, then the encoder: about 12 ms in the measurements in
`docs`, and only while the window is visible. With `--overlan-frames` Ryubing
instead copies each picture the moment it presents it, scaled to at most
1920x1080 (1280x720 up to overlan4) at the game's own aspect ratio (the window
size does not matter; Overlan Play makes it smaller for a weak encoder), to
a place Overlan Play reads:

1. **Shared texture** (preferred, Vulkan only). Overlan Play creates four
   Direct3D 11 textures (`B8G8R8A8`, `MISC_SHARED_NTHANDLE`) on the GPU Ryubing
   runs on (it announces the adapter's LUID), duplicates their NT handles into
   Ryubing's process and sends them as commands. Ryubing imports them
   (`VK_KHR_external_memory_win32`, handle type `D3D11_TEXTURE`, which AMD,
   NVIDIA and Intel can import; few can *export* one) and blits into them. A
   GPU fence waited for on a thread of its own tells when a picture is
   complete, so the emulator never waits.
2. **Pixels**. When the GPU cannot import the textures or Overlan Play cannot
   create them, Ryubing copies the picture to host memory (a buffer the GPU
   writes) and from there into a shared-memory ring.

Games often draw into an sRGB image that is shown through a plain view. A blit
goes by the image's own format, so such a picture is blitted into an sRGB image
first and its bytes are then copied to the slot; blitted straight into the plain
slot it would come out linear, that is too dark. Builds up to overlan2 did that.

Both ways use one shared-memory block `Local\olf-<name>-<generation>` (header,
four slots; layout in `OverlanFrames.cs` and `frames.rs`) and an auto-reset
event `Local\olf-<name>-ev-<generation>` set for every picture. Each slot
header carries the picture's size, a sequence number and two `QueryPerformanceCounter`
times: when Ryubing began `Present` and when the picture was complete, so
Overlan Play logs the latency from the emulator's own present. Overlan Play
marks the slot it reads in the header, Ryubing keeps off it.

Setup goes over the controls connection, which becomes **version 2**:

| direction | what |
|-----------|------|
| emulator to Overlan Play, hello | `"OLRP"`, version **1, or 2 when `--overlan-frames` was given**, token. |
| emulator to Overlan Play, version 2 | messages: type `u8`, reserved `u8`, length `u16`, payload. Type 1 *setup*: mode (1 texture, 2 pixels), reserved, slots, LUID valid, max width/height (`u32`), the emulator's process id, LUID (8 bytes), DXGI format (87), generation (`u32`). Type 2: stopped. |
| Overlan Play to emulator, version 2 | 16-byte records whose player number is 0: command 1 = hand pixels over, 2 = stop, 3 = a texture (slot in byte 2, the NT handle in bytes 8 to 15). |

Compatibility: Overlan Play only passes `--overlan-frames` and only answers
version 2 messages, so

| | old Ryubing build (overlan1) | new build (overlan2 and later) |
|---|---|---|
| **old Overlan Play** | as before (window capture) | as before: no option, so hello version 1, nothing sent |
| **new Overlan Play** | the option is taken as a path the game replaces; no setup arrives, the window is captured | frames |

and in every case the window capture is the fallback: Overlan Play captures
the window until the first picture arrives and again whenever the pictures
stop for 1.5 s (loading screens, a paused game), and for good when the
emulator sends *stopped* or something it cannot read. `OVERLAN_PLAY_FRAMES=off`
(environment of Overlan Play, for comparisons) never asks for the pictures;
`=compare` asks for them but also captures the window to log how much later it
would have been.

### Stats

With `--overlan-stats` Ryubing writes one Info line to its log (`Logs\` beside
the executable) every 10 seconds while it runs, so Overlan can read it after
the game ends:

```
00:00:53.570 |I| .NET TP Worker Application : Overlan stats: fps=60.0 low=60.0 speed=100% frame_ms=16.7 worst_ms=18.1 fifo=5%
```

Look for the text `Overlan stats: ` and read the `key=value` pairs after it,
separated by single spaces; the keys come in this order and new ones, if any,
are appended. Each line covers the 10 seconds since the previous one (the first
covers the time since the emulator started counting, about 10 seconds):

| key | meaning |
|-----|---------|
| `fps` | game frames presented per second over the window, as the status bar counts them. 0.0 while nothing is presented (start-up, loading, paused). |
| `low` | the lowest frame rate of any one-second slice in the window; a stall longer than a second shows up here as a value below 1. |
| `speed` | `fps` against the rate the game asks for (the display rate divided by its swap interval: 60 for most games, 30 for a game limited to 30), as a whole percent. `na` when the game is unlimited. Below 100 % the emulator is too slow. |
| `frame_ms` | average frame time, `1000 / fps`. |
| `worst_ms` | the longest gap between two presented frames in the window, a stall that has lasted to the end of the window included. |
| `fifo` | the GPU FIFO busy percentage of the status bar, whole percent. |

Numbers use `.` as the decimal separator whatever the system language. The
frame gaps reuse the clock reading `PerformanceStatistics` already takes for
each presented frame; nothing is allocated and nothing outside the lock the
status bar's frame counter takes is added to the render path.

## Building the component

Needs the .NET 10 SDK (see Ryubing's `global.json`).

```sh
git clone --depth 1 --branch 1.4.0 https://git.ryujinx.app/ryubing/ryujinx.git ryubing
cd ryubing
git apply /path/to/overlan/third_party/ryubing/overlan.patch

# Into an EMPTY folder: publishing over an older output can leave the
# native libraries out.
dotnet publish -c Release -r win-x64 --self-contained \
  -p:Version=1.4.0 -p:DebugType=embedded \
  -o out/publish src/Ryujinx
```

For Linux use `-r linux-x64`. Then package it like Ryubing's own archives,
with the `publish` folder at the top (Overlan runs `publish/Ryujinx.exe` or
`publish/Ryujinx`):

```sh
cd out
rm publish/libarmeilleure-jitsupport.dylib   # macOS only
7z a ryujinx-1.4.0-overlan4-win_x64.zip publish          # Windows
tar -czf ryujinx-1.4.0-overlan4-linux_x64.tar.gz publish # Linux
```

The Windows archive holds 12 files (about 100 MB unpacked, 37 MB zipped).
Make sure no `Logs` folder from a test run ends up in it.

Overlan Play puts the options before Ryubing's own arguments, so an older
Ryubing, which takes any argument it does not know as the game path, still
opens the game given last (without remote controllers).

Finally pin the archives' sizes and SHA-256 in `catalog.rs` (the Switch's
`Core`), publish them with the other components and release the app.

## Moving to a newer Ryubing

```sh
git checkout -b overlan <new tag>
git apply --3way /path/to/overlan.patch
```

Outside its new files the patch changes a handful of upstream lines. Afterwards
regenerate it with `git diff <new tag> overlan > overlan.patch`, and update
`ryubing-config.json`/`CONFIG_VERSION` in `apps/overlan/src/play/switch/` if
the configuration version changed.
