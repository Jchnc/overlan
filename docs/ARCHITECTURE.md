# Overlan — Architecture

Overlan is a self-hosted virtual LAN for playing games with friends over the
internet. Every member gets an address on a private overlay network, LAN game
discovery works as if everyone were in the same room, and nobody has to open
ports on their router.

This document describes the system as a whole. The wire format lives in
[PROTOCOL.md](PROTOCOL.md) and the threat model in [SECURITY.md](SECURITY.md).

## Goals

1. **It always connects.** No port forwarding, no ISP calls, works behind
   CGNAT and strict firewalls. Direct peer-to-peer when possible, relayed
   through the coordination server otherwise, TCP/443 as a last resort.
2. **One app, nothing else to install.** A single installer per platform. No
   third-party VPN clients, drivers or accounts. No third-party services at
   runtime (no DDNS, no STUN providers, no cloud APIs).
3. **Effortless.** Join with an invite code. Connect with one button. The admin
   installs or moves the server from the app.
4. **Network-efficient.** UDP transport, minimal per-packet overhead, no
   TCP-over-TCP, direct paths preferred.
5. **Secure by default.** Modern, well-known primitives (Noise, X25519,
   ChaCha20-Poly1305, BLAKE2s, Ed25519). No custom cryptography. End-to-end
   encryption between peers, even when relayed. Least privilege.
6. **Fast and light.** Native Rust everywhere, including the UI (iced).

## Non-goals (v1)

- Layer-2 (Ethernet) emulation. Overlan is a layer-3 (IP) overlay; it carries
  IPv4 unicast, broadcast and multicast, which covers modern LAN games.
  Non-IP protocols such as IPX are out of scope.
- Multiple networks per device, mesh federation, or exit-node/VPN routing of
  general internet traffic.
- Mobile platforms.

## Platforms

| Platform | Priority | TUN backend | Background service |
|---|---|---|---|
| Windows 10/11 x64 | Primary | Wintun (bundled, signed DLL) | Windows Service (LocalSystem) |
| Linux x64 | Secondary | Kernel TUN (`/dev/net/tun`) | systemd unit (root, `CAP_NET_ADMIN`) |
| macOS | Low | `utun` (built in) | launchd daemon |
| Server | — | none | Linux static binary (musl), systemd |

## Components

```
┌──────────────── user's PC ─────────────────┐          ┌───────── VPS ─────────┐
│                                            │          │                       │
│  overlan (GUI, iced)   ◄──local IPC──►     │          │   overlan-server      │
│  unprivileged                              │   UDP    │   coordination +      │
│                       overlan-service      │ ◄──────► │   relay               │
│                       privileged:          │  TCP 443 │                       │
│                       TUN + engine         │ fallback └───────────────────────┘
│                            ▲               │                  ▲
└────────────────────────────┼───────────────┘                  │ coordination
                             │ direct (hole-punched) UDP        │
                             ▼                                  │
                      friend's overlan-service  ────────────────┘
```

- **GUI (`apps/overlan`)** — iced application. Never needs elevation. Talks to
  the local service over IPC. Shows the group, ping, hosting, chat, admin tools.
- **Service (`apps/overlan-service`)** — long-running privileged process that
  owns the virtual adapter and runs the network engine. Installed once by the
  installer. Keeps the device online even when the GUI is closed.
- **Server (`apps/overlan-server`)** — single static binary on the admin's VPS.
  Authenticates members, assigns virtual addresses, exchanges endpoints for
  hole punching, relays traffic when a direct path is impossible, and carries
  group features (presence, hosting announcements, chat).

### Workspace layout

```
crates/
  overlan-proto      wire types, framing, encoding. No I/O, no crypto state.
  overlan-crypto     Noise sessions, transport keys, replay window, identities,
                     invite and signature helpers.
  overlan-core       client engine: sessions, path selection, NAT traversal,
                     packet routing, broadcast fan-out, stats. Runtime-agnostic
                     traits for the TUN device and sockets so it is testable.
  overlan-tun        platform TUN implementations (Wintun, Linux, utun).
  overlan-sys        platform network configuration: addresses, routes,
                     interface metric, firewall rules, network profile.
  overlan-ipc        GUI <-> service protocol and transports
                     (named pipe on Windows, Unix socket elsewhere).
  overlan-ui         reusable iced widgets, theme and design tokens.
  overlan-update     update manifests and their signature check, version and
                     apply rules, and the restricted HTTPS downloader.
  overlan-lobby      Overlan Play game rooms: offer, query and join a game
                     (MIT/Apache, shared by the app and the player).
apps/
  overlan            GUI
  overlan-service    background service
  overlan-server     coordination + relay server
  overlan-setup      Windows installer
  overlan-play       game player: libretro frontend with rollback netplay and
                     link-cable play (GPL, a separate program; see PLAY.md)
tools/
  overlan-sign       release tool: signs the update manifest
  overlan-icon       renders the app icon (assets/icon) into .ico/.png/RGBA
```

Dependency direction is strictly downward: `apps` → `core`/`ipc`/`ui`/`sys`/
`tun` → `crypto` → `proto`. `proto` and `crypto` never depend on Tokio or on
platform code.

## Identities and membership

- **Device key**: an X25519 static key pair generated by the service on first
  run. It never leaves the device.
  The public key is the device's identity.
- **Server key**: an X25519 static key pair generated when the server is
  installed. Its public key is part of every invite, so clients authenticate
  the server from the first packet.
- **Owner key**: an Ed25519 key pair held by the owner's device. It signs
  server-move notices so clients only follow moves the owner approved.
- **Members**: the server keeps a registry `device public key → member`
  (display name, virtual address, role, created date). Removing a member
  deletes the entry and closes its sessions immediately.

### Invites

An invite is a short-lived, single-use token. The owner asks the server to
create one; the server stores only `BLAKE2s(token)` with an expiry (7 days).
The invite code given to the friend encodes:

```
version | server public key | server endpoints (IP:port list) | token | network name
```

encoded as `OVL1-` + base32 (Crockford, no padding), so it survives being
pasted through chat apps. Joining performs a Noise handshake with the server
using the new device key and presents the token inside the encrypted
handshake payload. The server consumes the token and registers the device key.
A leaked code is useless once used, and useless to anyone who cannot also
reach the server.

## Addressing

- A new network must use private addresses: the server refuses to create one on
  public ones, and a PC refuses to join it (existing networks keep working).
- Default overlay subnet: `10.88.0.0/16`, chosen to avoid the common home
  ranges (`192.168.x.x`, `10.0.x.x`) and CGNAT (`100.64.0.0/10`). Configurable
  per network at install time.
- The server assigns each member a stable address (`.1` is reserved for the
  server's virtual presence). Addresses persist across reconnects so games and
  friends can remember them.
- Broadcast (`255.255.255.255`, `10.88.255.255`) and multicast
  (`224.0.0.0/4`) packets written to the TUN device are fanned out to every
  online peer. This is what makes LAN game discovery work.

## Data path

1. A game sends an IPv4 packet to `10.88.0.23`. The OS routes it to the
   Overlan adapter.
2. The service reads it from the TUN device, looks up the peer owning that
   address, and picks the best **path** to it:
   - **Direct**: an established peer session over a hole-punched UDP path.
   - **Relay**: the same peer session, but the encrypted datagram is wrapped
     and sent to the server, which forwards it without being able to read it.
3. The packet is encrypted with the peer session keys (ChaCha20-Poly1305) and
   sent. The receiver decrypts, checks the replay window, verifies the source
   address belongs to the sending peer (anti-spoofing) and writes it to its
   TUN device.

Peer sessions are always end-to-end; the relay never holds peer keys.

## Connectivity

Connection establishment, in order of preference:

1. **Direct UDP via hole punching.** Each client keeps a session with the
   server. The server sees each client's public (reflexive) endpoint and also
   learns its local endpoints. When peer A wants to reach peer B, the server
   sends each side the other's candidate endpoints. Both sides send Noise
   handshake initiations to every candidate at the same time; the first path
   that answers is used, and the fastest of those that answer within the next
   second is kept. When a peer answers at several addresses (another VPN
   both run, a LAN next to a public address), the others stay measured and a
   faster one takes over by the rules of *Fastest path* below. NAT mappings are kept alive with
   keepalives every 20 s.
2. **Relayed UDP through the server.** Used immediately while hole punching is
   in progress and permanently when it fails (symmetric NAT on both sides,
   some CGNATs, restrictive networks). Traffic starts flowing on the relay
   right away, so users never wait for punching to finish.
3. **TCP on port 443.** When UDP to the server is blocked entirely, the client
   tunnels the same datagrams over a TCP stream to the server on 443. The
   fallback is not permanent: while on TCP the client tries a UDP handshake
   in the background (15 s after connecting, then every 30 s doubling up to
   5 min, and right away after a network change or a wake from sleep). The
   first answer moves the link to UDP with the new session while the TCP
   session stays valid for its grace period, so nothing drops. A probe the
   server heard but could not answer is followed by a handshake over TCP,
   which moves the server back to the TCP connection. Once UDP worked in a
   run, the client tries it longer (5 handshakes per endpoint) before
   falling back, since a failure then is most likely the network waking up.

The user can override both choices in Settings > Network (client side only;
the protocol and the server are unchanged): the server transport
(automatic, UDP, TCP) and the path to members (automatic, direct, shortcut,
relay). A choice that cannot be honoured falls back to the automatic one so
the connection keeps working, and the app says why.

The service upgrades from relay to direct transparently and falls back if a
direct path goes silent.

### Strict NATs ("many doors")

Hole punching fails when one side's NAT gives every destination its own
public port (common with mobile and CGNAT providers): the other side cannot
know which port to answer. Each client checks its NAT when it connects: it
sends one probe from its main socket to the server's second UDP port (main
port + 1), and the server reports, over the encrypted session, which public
address it saw. A different port than the main one means a "hard" NAT. The
server passes each member's result to the other when it introduces two peers.

Between a hard and an easy NAT, the hard side opens 256 extra sockets and
sends an authenticated ping from each to the easy side, opening 256 mappings
on its NAT. The easy side knocks with authenticated pings on random ports of
the hard side's address (half of them near the ports the server saw, where
such NATs usually allocate), about 1,300 in 10 s. A knock that lands on an
open mapping gets through both NATs; the answer proves the path, and the
unused sockets close. Both sides aim only at the address the server itself
saw the other at, never at self-reported addresses. One attempt succeeds about 99 % of the time; attempts
repeat after 30 s, then every 5 minutes. Two hard NATs stay on the relay or
a shortcut.

### Fastest path, shortcuts and racing

Internet routes follow business agreements, not distance, so the direct path
is not always the fastest. Every client measures, every 2 s and per peer,
each usable path: direct, the server relay, and a shortcut through another
member that has direct paths to both ends (members report their direct round
trips to each other every 5 s, and a shortcut is tried when the numbers say
it beats the current best by 15 ms). Each path's score is its median round
trip over the last five probes, plus 4 ms per percent of loss and half its
jitter, so a steady path beats a jumpy one with the same median.

Traffic follows the fastest path and stays put unless another one is clearly
and steadily faster:

| Rule | Value |
|---|---|
| A path takes over when it is faster by | 10 ms **and** 15 % of the current score |
| ...in evaluations in a row (one every 2 s) | 5 (10 s) |
| After a switch the new path is kept at least | 30 s |
| Each further switch within 5 minutes | doubles that hold, up to 5 minutes |
| After a switch the old path carries copies for | 10 s (the move costs nothing) |
| A path whose last three probes went unanswered | is left at once, hold or not |
| A path left because it stopped working | is taken back after one evaluation once it works (unless the route keeps switching) |

A new direct path replaces the relay at once only while the relay has no
numbers yet; afterwards it has to win like any other path. The app shows,
per member, every measured path, the reason for the current one (fastest,
only path, confirming a faster one, holding) and the state of the direct
connection, with loss, jitter, scores, router types and switch counts under
*Technical details* in the member's page, and *Settings → Diagnostics* copies all of it as a
text report.

When the second-best path is within 30 ms of the best (or within 150 ms while
the best loses packets), each game packet also travels the second path. The
receiver keeps whichever copy arrives first and drops the other as a replay,
so latency spikes and loss on one path are hidden. While a probe of the path in use goes unanswered, each packet also travels
the next best path. Copies are limited to 64 KB/s per peer (bursts up to
64 KB), so bulk transfers are not doubled. A member forwards
shortcut traffic only between authenticated members, one hop, end-to-end
encrypted, and at most 2 MB/s per member.

## Server moves without a domain

Invites carry IP endpoints, not hostnames, so Overlan depends on no DNS
service. To move to a new VPS:

1. The owner installs the server on the new VPS from the app, restoring the
   same server state (server key, members, addresses).
2. The old server sends every connected client a **move notice** signed with
   the owner key, containing the new endpoints. Clients verify the signature,
   persist the new endpoints and reconnect.
3. Clients that were offline learn the new endpoints from any online peer
   that already knows them (peers share the latest signed notice).

Because the server key is preserved, existing members keep working without
new invites.

## Group features

Presence, hosting announcements, chat and ping statistics are control
messages carried over the client–server session (not raw broadcasts), so the
server knows who is online, offline members can be listed, and late joiners
receive recent chat. Ping is measured on the actual path in use (direct or
relayed).

## Administration

The owner's device is flagged with the `owner` role. Admin operations
(create invite, list and remove members, server stats, move notice) are
authenticated control messages on the existing encrypted session. SSH is used
only to install, repair or move the server binary; day-to-day administration
never needs it.

Admin backup (planned, not available yet): an export file containing the owner
key and server state, encrypted with a user password (Argon2id + XChaCha20-Poly1305), so the owner
can administer from another PC.

## Diagnostic reports

So the owner can find bugs on their friends' PCs, every member's computer
sends diagnostics to the network's own server (never to a third party):

- **Game summary**, written by Overlan Play once, when a game ends: title,
  console, how it was played, length, frame rate (median and the slowest 1%),
  ping, jitter, loss and route per player, rollback depth, sound underruns,
  the encoder or decoder used and the ones that failed, rollback desyncs (the
  frame and both fingerprints; nothing smaller is known). Playing adds
  one counter in a fixed table per frame and a look at the session's own
  numbers every 5 seconds; nothing is measured twice, nothing touches the disk
  or the network while the game runs.
- **Switch game summary**, written by the app when a Switch or Switch 2 game
  played alone ends (it runs in its emulator, without Overlan Play): title,
  length, ping, jitter, loss and route per member online (sampled from the
  service once a second), and from Ryubing's log the graphics card, the frame
  rate (Overlan's build writes it every ten seconds with `--overlan-stats`),
  the times the game waited for the graphics card, and its warnings (from
  Lichii's log only the graphics card and its errors).
- **Connection during a game**: while a game is open the service logs the
  round trip, jitter, loss and path to every member online once a minute, so
  the end of its log (which reports carry) shows the connection the game had.
- **Crash report**: when Overlan Play (or the app) dies, a helper thread that
  was started beforehand writes a small Windows minidump (threads, the
  pointers of their stacks, modules by name without their folders; no game
  memory) and a report with the exception, where it
  happened, the end of the log and the video encoder that was being opened
  (the `encoder-probe/*.trying` notes). A panic does the same with its message
  and backtrace, because release builds abort and skip the exception filter.
  The crashed thread does nothing but hand over and wait.
- **Problem report**: the member's one-line description with the last game
  summary (only if it is less than six hours old; during a Switch game, its
  summary so far) and the end of that game's log, from the app (Settings, Help and
  diagnostics) so the owner can ask a friend to send it.
- **Facts about the computer**: Overlan versions, Windows build, graphics cards
  and drivers, the OpenGL renderer (asked once when the window opens, never
  per frame), controller names, encoders that crashed before, NAT type.

Personal data is scrubbed before anything is written: profile folders become
`~`, game files never leave (only the title), the login and computer names
become `<user>`. A one-time notice after the update tells the member, and a
switch in the settings (on by default) turns it all off, and what was waiting
for the server is thrown away; a report of a
problem the member sends by hand always goes.

**Where reports wait.** Overlan Play and the app write them into a queue
folder of the user's (`<data>/reports/outbox`, at most 24 reports, 12 MiB,
30 days; crashes are the last to go). The app hands them one at a time to the
service over IPC, only when the server announced that it takes reports and no
game is running, and the service sends them in small chunks over the
authenticated session, resuming where it stopped; a report leaves the queue only
when the server has stored it, and reports are idempotent by
id. The service never reads the user's folder itself (it runs as the system),
and adds only what it knows (its version, the NAT type, the end of its own log
for crashes and problems). An older server never announces reports, so the
queue just waits; an older client never sends any.

**On the server** (`overlan-server run --reports-dir`, default
`<data-dir>/reports`; `--no-reports`, `--report-quota-mib`, `--report-total-mib`,
`--report-retention-days`): one folder per member, files named by UTC time and
kind, 20 MiB per member and 1 GiB in all (the oldest go first), 30 days, pruned
hourly. A repeated upload of the same report (its id is kept beside the file)
stores nothing new, a summary that is not gzip is refused, and a full disk
leaves nothing half-written (the member's report simply stays queued). The
server announces reports only when its folder can be written. The disk work runs on the
blocking pool, never on the relay path. Only the owner can list and read:
`overlan-service ctl reports [list|get <id> [--out DIR]]`, and the
*Reports* view of *Manage* in the app (by member and date, a readable page
for each report, a button to save the file and its dump).

Report formats and limits: `docs/PROTOCOL.md`. The code is in
`crates/overlan-diag` (format, scrubbing, queue, crash handler),
`apps/overlan-play/src/diag.rs`, `apps/overlan/src/app/reporting.rs`,
`apps/overlan-service/src/reports.rs` and `apps/overlan-server/src/reports.rs`.

## Persistence

| Where | What | Protection |
|---|---|---|
| Service data dir (`%ProgramData%\Overlan`, `/var/lib/overlan`) | device key, network config, cached peers, latest move notice | OS permissions (SYSTEM/root only); device key additionally sealed with DPAPI (machine scope) on Windows |
| GUI config dir | language, notification and UI preferences | none needed (no secrets) |
| Server data dir (`/var/lib/overlan-server`) | server key, members, invites (hashed), owner public key | `0600`, dedicated system user |

All writes are atomic (write to temporary file, fsync, rename).

## Updates and distribution

- Installers built in CI (Windows `Overlan-Setup.exe`, written in Rust: `apps/overlan-setup`; Linux `.deb`/AppImage, macOS later).
- Releases are published in this repository, `Jchnc/overlan`, which is public:
  the installer, the Linux tarballs and `latest.json`, the signed manifest.
  `scripts/publish-release.ps1` makes a release end to end. Until 0.21 they
  were published in `Jchnc/overlan-releases`, back when the code was private;
  apps of those versions still read it, so the first 0.22 release is also
  published there (`scripts/publish-bridge.ps1`) and moves them over. The
  emulators stay published as the `components-1` release here as well.
- The Windows service updates itself (`apps/overlan-service/src/updater`).
  One task owns everything slow: it reads `latest.json` about two minutes
  after the service starts, then every six hours and on `CheckForUpdates`;
  verifies the Ed25519 signature against the key compiled into the app
  (`overlan-update`); and for a newer release downloads the installer into
  `%ProgramData%\Overlan\updates` (SYSTEM and administrators only), checking
  the signed size and SHA-256. Hosts are limited to GitHub's. While a game is
  open, a release found by the timer is offered but not downloaded; the service
  looks again every 15 minutes. A check the member asked for downloads at once.
- The service actor decides *when* to install, with a pure rule
  (`overlan_update::policy`): when the GUI sends `ApplyUpdate`; at once when
  the service starts with a verified installer already on disk; or after the
  virtual adapter has carried no real traffic for 30 minutes. Never during a
  join, and never more than three launches of the same release.
- Installing = re-hash the file, then start `Overlan-Setup.exe --quiet`
  detached. The installer closes the app and replaces the service (which ends
  the old process); if an app was open, a marker file asks the new service to
  reopen it in the console user's session. A service that still runs five
  minutes later takes the installer for failed: it opens the app again, accepts
  update requests, and tries by itself only after another 30 quiet minutes.
- The server binary is versioned with the app; the release also carries a
  tarball of the server files, so the VPS is updated from a public URL (see
  the operations guide).

## Observability

Structured logging with `tracing`. The service writes rotating log files to
its data directory; the GUI can open them for troubleshooting. No telemetry.

## Engineering standards

- Rust stable, edition 2024. `#![forbid(unsafe_code)]` everywhere except the
  narrow platform modules that require FFI, where every `unsafe` block carries
  a `SAFETY:` comment.
- Libraries return typed errors (`thiserror`); binaries use `anyhow` at the
  edges.
- `cargo fmt`, `cargo clippy -D warnings` and tests run in CI on Windows and
  Linux.
- Protocol and crypto code is covered by unit tests; the engine has
  in-process integration tests (server + several clients over loopback with
  in-memory TUN devices).
- Conventional Commits.
