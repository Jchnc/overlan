//! The consoles Overlan Play supports and the emulator of each.
//!
//! Emulators are downloaded on demand from Overlan's own releases. Their
//! sizes and SHA-256 hashes are pinned here, inside the (signed, updated)
//! app, so a download is trusted because of the bytes it has, not where it
//! came from. Changing an emulator means a new app release.
//!
//! Most consoles use a libretro core that Overlan Play loads. The Switch
//! uses Ryubing (a Ryujinx fork), a program of its own, shipped as the
//! archive its authors publish and unpacked once (see [`Packaging`]). The
//! Switch 2 uses Lichii, another program, downloaded from its project's own
//! release (see [`Pinned::source`]) and pinned the same way.

/// Where the cores are published.
const RELEASE_URL: &str = "https://github.com/Jchnc/overlan/releases/download/components-1";

/// How a console's games are played together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Together {
    /// Every PC runs the game and only buttons travel: consoles with several
    /// controller ports, and the GBAs linked inside Overlan Play.
    Rollback,
    /// Only the host's PC runs the game; friends play on its shared screen
    /// (consoles whose emulator cannot rewind exactly: N64, PS2).
    Share,
    /// Every player runs the game on their own PC and the game finds the
    /// others by itself, as on a real local network (the Switch's local
    /// wireless play).
    Lan,
    /// Every player runs the game on their own PC and the game's own
    /// wireless play goes over a room one of them hosts (the PSP's ad hoc
    /// mode, through an ad hoc server the host runs).
    Adhoc,
    /// Not yet: one player at a time.
    Alone,
}

/// A consoles Overlan Play supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Console {
    Nes,
    Snes,
    Genesis,
    GameBoy,
    Gba,
    Ds,
    Ps1,
    N64,
    GameCube,
    Ps2,
    Switch,
    Psp,
    Wii,
    /// Only on Windows: see [`Console::ALL`].
    Switch2,
}

/// One downloadable file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pinned {
    /// File name on disk, and on Overlan's release unless `source` says
    /// where the file is.
    pub(crate) file: &'static str,
    /// The whole address of a file that is not on Overlan's release: its
    /// project's own, whose name need not tell one build from another.
    pub(crate) source: Option<&'static str>,
    pub(crate) size: u64,
    /// SHA-256, lowercase hex.
    pub(crate) sha256: &'static str,
}

impl Pinned {
    pub(crate) fn url(&self) -> String {
        match self.source {
            Some(source) => source.to_owned(),
            None => format!("{RELEASE_URL}/{}", self.file),
        }
    }

    /// The SHA-256 as bytes.
    pub(crate) fn digest(&self) -> Option<[u8; 32]> {
        let mut digest = [0u8; 32];
        let hex = self.sha256.as_bytes();
        if hex.len() != 64 {
            return None;
        }
        for (byte, pair) in digest.iter_mut().zip(hex.as_chunks::<2>().0) {
            *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some(digest)
    }
}

/// How an emulator's download is installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Packaging {
    /// A libretro core: the file itself, loaded by Overlan Play.
    Core,
    /// An archive (`.zip` on Windows, `.tar.gz` on Linux) unpacked into a
    /// folder of its own; the emulator is a program inside it.
    Program {
        /// The program, relative to the unpacked folder.
        windows: &'static str,
        linux: &'static str,
        /// Folders of earlier builds this one replaces: an install found
        /// there is updated on its own, and the old folder removed.
        replaces: &'static [&'static str],
    },
}

/// An emulator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Core {
    /// The emulator's name, for the credits.
    pub(crate) name: &'static str,
    /// Its license, for the credits.
    pub(crate) license: &'static str,
    pub(crate) packaging: Packaging,
    windows: Pinned,
    linux: Pinned,
    /// A `.zip` of files the core needs in its system folder (the same for
    /// every platform), unpacked into `<data>/system`.
    pub(crate) system: Option<Pinned>,
    /// Core options it always runs with.
    pub(crate) options: &'static [(&'static str, &'static str)],
}

/// Dolphin: the GameCube and the Wii are one emulator (the game decides
/// which console it starts), so both consoles share one install.
const DOLPHIN: Core = Core {
    name: "Dolphin",
    license: "GPL-2.0-or-later",
    packaging: Packaging::Core,
    windows: Pinned {
        file: "dolphin_libretro.dll",
        source: None,
        size: 18_736_060,
        sha256: "7b25a5417a2a33e6e2feea373a601af0295b409433b0998719d6d18f07701710",
    },
    linux: Pinned {
        file: "dolphin_libretro.so",
        source: None,
        size: 15_615_208,
        sha256: "5b57b03eaefd1d69ca28fa35e3cf3971d96bfb67cc25f207e5ccc206e4531a34",
    },
    // Dolphin's `Sys` folder (fonts, game settings, shaders).
    system: Some(Pinned {
        file: "dolphin-sys.zip",
        source: None,
        size: 3_199_886,
        sha256: "8e6a2b1f8aa41eb050fc57e4c675714f54a52930fbd478f9035e8784a5ee1fcb",
    }),
    // Shaders compiled while playing stall the game for a moment whenever
    // something new appears (Dolphin's background compiling needs contexts
    // Overlan Play does not share); ubershaders never stall.
    options: &[("dolphin_shader_compilation_mode", "1")],
};

/// PPSSPP, with the files it reads from `system/PPSSPP` (fonts, its
/// on-screen display's atlas, compatibility settings).
const PPSSPP: Core = Core {
    name: "PPSSPP",
    license: "GPL-2.0-or-later",
    packaging: Packaging::Core,
    windows: Pinned {
        file: "ppsspp_libretro.dll",
        source: None,
        size: 16_026_624,
        sha256: "d328db8d85472dda3be78623868bf71e7839d7968d4ee43c588f7083a44c4313",
    },
    linux: Pinned {
        file: "ppsspp_libretro.so",
        source: None,
        size: 22_729_400,
        sha256: "ca307eea64462838216562bbae2cae105a49fbc7b47aaa42242e9bb605bc6e1e",
    },
    system: Some(Pinned {
        file: "ppsspp-system.zip",
        source: None,
        size: 10_019_721,
        sha256: "dd4953a9ae4639ab3fca98e4cb13c5d69e5798d5a13e1b0465378c52398d9c9f",
    }),
    options: &[
        // The graphics API Overlan Play offers its cores (OpenGL), at twice
        // the PSP's resolution, every frame drawn.
        ("ppsspp_backend", "opengl"),
        ("ppsspp_internal_resolution", "960x544"),
        ("ppsspp_frameskip", "disabled"),
        ("ppsspp_auto_frameskip", "disabled"),
        // Runs the emulation in step with real time instead of a frame at
        // a time: less sound, button and network delay.
        ("ppsspp_force_lag_sync", "enabled"),
        // Never open a port on the router.
        ("ppsspp_enable_upnp", "disabled"),
    ],
};

/// Lichii, for the Switch 2 (and the Switch games the user wants in it).
/// Windows only. Its project warns that every other site that offers it is
/// fake, so it comes from the project's release and nowhere else.
const LICHII: Core = Core {
    name: "Lichii",
    license: "GPL-3.0-or-later",
    packaging: Packaging::Program {
        windows: "lichii.exe",
        linux: "",
        replaces: &[],
    },
    windows: LICHII_BUILD,
    linux: LICHII_BUILD,
    system: None,
    options: &[],
};

const LICHII_BUILD: Pinned = Pinned {
    file: "lichii-build-731-win_x64.zip",
    source: Some(
        "https://github.com/zortos293/Lichii/releases/download/build-731/lichii-windows-x86_64-pgo.zip",
    ),
    size: 103_320_890,
    sha256: "7c0c113930cdead0d21fdd58b9696529919a27735348eb7ba0d69721c7d5ae8f",
};

impl Core {
    /// The build for this operating system.
    pub(crate) const fn file(&self) -> Pinned {
        if cfg!(windows) { self.windows } else { self.linux }
    }

    /// The program inside the unpacked folder, for emulators that are one.
    pub(crate) const fn program(&self) -> Option<&'static str> {
        match self.packaging {
            Packaging::Core => None,
            Packaging::Program { windows, linux, .. } => Some(if cfg!(windows) { windows } else { linux }),
        }
    }
}

impl Console {
    /// The consoles this Overlan plays, in the order they are listed. The
    /// Switch 2 is one only on Windows: its emulator is only offered there.
    #[cfg(windows)]
    pub(crate) const ALL: [Self; 14] = [
        Self::Nes,
        Self::Snes,
        Self::Genesis,
        Self::GameBoy,
        Self::Gba,
        Self::Ds,
        Self::Ps1,
        Self::N64,
        Self::GameCube,
        Self::Ps2,
        Self::Switch,
        Self::Switch2,
        Self::Psp,
        Self::Wii,
    ];
    #[cfg(not(windows))]
    pub(crate) const ALL: [Self; 13] = [
        Self::Nes,
        Self::Snes,
        Self::Genesis,
        Self::GameBoy,
        Self::Gba,
        Self::Ds,
        Self::Ps1,
        Self::N64,
        Self::GameCube,
        Self::Ps2,
        Self::Switch,
        Self::Psp,
        Self::Wii,
    ];

    /// Short id used in game rooms and settings files.
    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::Nes => "nes",
            Self::Snes => "snes",
            Self::Genesis => "genesis",
            Self::GameBoy => "gb",
            Self::Gba => "gba",
            Self::Ds => "nds",
            Self::Ps1 => "ps1",
            Self::N64 => "n64",
            Self::GameCube => "gc",
            Self::Ps2 => "ps2",
            Self::Switch => "switch",
            Self::Psp => "psp",
            Self::Wii => "wii",
            Self::Switch2 => "nsw2",
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.id() == id)
    }

    /// The console's name (the same in every language).
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Nes => "NES",
            Self::Snes => "Super Nintendo",
            Self::Genesis => "Genesis / Mega Drive",
            Self::GameBoy => "Game Boy / Color",
            Self::Gba => "Game Boy Advance",
            Self::Ds => "Nintendo DS",
            Self::Ps1 => "PlayStation",
            Self::N64 => "Nintendo 64",
            Self::GameCube => "GameCube",
            Self::Ps2 => "PlayStation 2",
            Self::Switch => "Nintendo Switch",
            Self::Psp => "PlayStation Portable",
            Self::Wii => "Wii",
            Self::Switch2 => "Nintendo Switch 2",
        }
    }

    /// The folder its games are copied into, inside the games folder.
    pub(crate) const fn folder(self) -> &'static str {
        match self {
            Self::Nes => "NES",
            Self::Snes => "SNES",
            Self::Genesis => "Genesis",
            Self::GameBoy => "Game Boy",
            Self::Gba => "GBA",
            Self::Ds => "Nintendo DS",
            Self::Ps1 => "PlayStation",
            Self::N64 => "Nintendo 64",
            Self::GameCube => "GameCube",
            Self::Ps2 => "PlayStation 2",
            Self::Switch => "Switch",
            Self::Psp => "PSP",
            Self::Wii => "Wii",
            Self::Switch2 => "Switch 2",
        }
    }

    /// A two-to-four letter badge.
    pub(crate) const fn badge(self) -> &'static str {
        match self {
            Self::Nes => "NES",
            Self::Snes => "SNES",
            Self::Genesis => "MD",
            Self::GameBoy => "GB",
            Self::Gba => "GBA",
            Self::Ds => "NDS",
            Self::Ps1 => "PS1",
            Self::N64 => "N64",
            Self::GameCube => "GC",
            Self::Ps2 => "PS2",
            Self::Switch => "NSW",
            Self::Psp => "PSP",
            Self::Wii => "WII",
            Self::Switch2 => "NS2",
        }
    }

    /// File extensions of its games (lowercase). PS2 and GameCube discs
    /// also come as `.iso` (PS2: `.cue` and `.chd` too): those are listed
    /// under PS1 and the library looks inside them (see [`super::disc`]).
    pub(crate) const fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Nes => &["nes"],
            Self::Snes => &["sfc", "smc"],
            Self::Genesis => &["md", "gen", "smd"],
            Self::GameBoy => &["gb", "gbc"],
            Self::Gba => &["gba"],
            Self::Ds => &["nds"],
            // Disc images; a `.bin` track is reached through its `.cue`.
            Self::Ps1 => &["cue", "chd", "pbp", "iso"],
            Self::N64 => &["n64", "z64", "v64"],
            Self::GameCube => &["rvz", "gcz", "ciso", "gcm"],
            // Wii discs also come as `.iso`, `.rvz` and `.gcz` (the library
            // looks inside, see [`super::disc`]).
            Self::Wii => &["wbfs", "wia"],
            Self::Ps2 => &["cso", "zso"],
            Self::Switch => &["nsp", "xci"],
            // A Switch 2 game also comes as `.nsp` and `.xci`: the library
            // looks inside (see [`super::switch::content`]). `.nup` is
            // Lichii's own container.
            Self::Switch2 => &["nup"],
            // Only homebrew has an extension of its own; discs and `.cso`
            // files are listed under PS1 and PS2, `.pbp` under PS1.
            Self::Psp => &[],
        }
    }

    /// The console a file extension belongs to.
    pub(crate) fn for_extension(ext: &str) -> Option<Self> {
        let ext = ext.to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|c| c.extensions().contains(&ext.as_str()))
    }

    pub(crate) const fn together(self) -> Together {
        match self {
            // GBA: the linked GBAs built into Overlan Play, each player with
            // their own save. DS: each player runs their own console and the
            // core's wireless goes over the game room (link mode).
            Self::Nes | Self::Snes | Self::Gba | Self::Ds => Together::Rollback,
            // Every PSP runs its own game; PPSSPP's ad hoc server (run by the
            // host) lets them find each other over the room's network.
            Self::Psp => Together::Adhoc,
            // Their emulators do not replay a frame exactly (Mupen64Plus-Next
            // loads a state a frame late; Genesis Plus GX and PCSX ReARMed
            // keep timing out of their states), so rollback would desync;
            // PCSX2 is far too heavy to rewind.
            // Dolphin: far too heavy to rewind.
            // Lichii: its own local wireless play is not set up by Overlan.
            Self::Genesis
            | Self::Ps1
            | Self::N64
            | Self::GameCube
            | Self::Wii
            | Self::Ps2
            | Self::Switch2 => Together::Share,
            // Ryubing takes the games' own local wireless play over the
            // Overlan network (its "ldn_mitm" LAN mode).
            Self::Switch => Together::Lan,
            Self::GameBoy => Together::Alone,
        }
    }

    /// Whether friends may join the screen: only consoles that had several
    /// controllers on one screen (a handheld is one player's screen). The
    /// Switch's screen is Ryubing's window, which only Windows can capture.
    pub(crate) const fn can_share(self) -> bool {
        let handheld = matches!(self, Self::GameBoy | Self::Gba | Self::Ds | Self::Psp);
        !handheld && (cfg!(windows) || !matches!(self, Self::Switch))
    }

    /// The most players on one shared screen, the host included (Switch
    /// games split one screen four ways at most).
    pub(crate) const fn share_players(self) -> u8 {
        match self {
            Self::Switch => 4,
            _ => self.max_players(),
        }
    }

    /// The most players a game takes, with the console's multiplayer
    /// adapter (Four Score, Multitap, Team Player, link cable…).
    pub(crate) const fn max_players(self) -> u8 {
        match self {
            // Eight consoles in one local wireless game.
            Self::Switch | Self::Psp => 8,
            Self::Snes => 5,
            // Four controllers, or four consoles linked (the DS plays four in
            // one local wireless game, each running on every PC).
            Self::Nes
            | Self::Genesis
            | Self::Ps1
            | Self::N64
            | Self::GameCube
            | Self::Wii
            | Self::Ps2
            | Self::Switch2
            | Self::Gba
            | Self::Ds => 4,
            Self::GameBoy => 1,
        }
    }

    /// The Switch and the Switch 2: their games come in the same files, need
    /// the user's keys and system software, and take updates and DLCs.
    pub(crate) const fn is_switch(self) -> bool {
        matches!(self, Self::Switch | Self::Switch2)
    }

    /// Frames of input delay for rollback: heavier consoles rewind less
    /// with a little more delay.
    pub(crate) const fn input_delay(self) -> usize {
        match self {
            Self::N64 => 3,
            _ => 2,
        }
    }

    /// The folder (inside the cores' system folder) where the console's
    /// BIOS goes, for consoles that need the user's own.
    pub(crate) const fn bios_dir(self) -> Option<&'static str> {
        match self {
            Self::Ps2 => Some("pcsx2/bios"),
            _ => None,
        }
    }

    #[allow(clippy::too_many_lines)] // one pinned pair per console
    pub(crate) const fn core(self) -> Core {
        match self {
            Self::Nes => Core {
                name: "FCEUmm",
                license: "GPL-2.0",
                packaging: Packaging::Core,
                windows: Pinned {
                    file: "fceumm_libretro.dll",
                    source: None,
                    size: 4_179_456,
                    sha256: "f5207aa4ba0e9ab5dfb1d2efe42ee7498a328fb3aff0999d30e8ad0d756f2623",
                },
                linux: Pinned {
                    file: "fceumm_libretro.so",
                    source: None,
                    size: 4_482_968,
                    sha256: "e70c02642f77ad62063da90dbe5767027ee0948a0d9a59e6348c6ec46cc51168",
                },
                system: None,
                options: &[],
            },
            Self::Snes => Core {
                name: "Snes9x",
                license: "Snes9x (non-commercial)",
                packaging: Packaging::Core,
                windows: Pinned {
                    file: "snes9x_libretro.dll",
                    source: None,
                    size: 3_955_712,
                    sha256: "c238a89674e7a0f19a66108c296da283100bf40f55404e9ea967eaeb3429acf0",
                },
                linux: Pinned {
                    file: "snes9x_libretro.so",
                    source: None,
                    size: 2_952_800,
                    sha256: "8bb52159e8f0b4b2c5ab78c4d0ceeb3b308be4763b1277616d3218bd0f5c21ee",
                },
                system: None,
                options: &[],
            },
            Self::Genesis => Core {
                name: "Genesis Plus GX",
                license: "Genesis Plus GX (non-commercial)",
                packaging: Packaging::Core,
                windows: Pinned {
                    file: "genesis_plus_gx_libretro.dll",
                    source: None,
                    size: 8_942_011,
                    sha256: "9c632ea099e9092897a245d3b74fa4f149ffb8ba2def0b458b3157cc883243b2",
                },
                linux: Pinned {
                    file: "genesis_plus_gx_libretro.so",
                    source: None,
                    size: 12_845_240,
                    sha256: "9e33e2056fad1896444bf9c6ade6ed9d5615d2d5e2e21ee9c332e053e992d654",
                },
                system: None,
                options: &[],
            },
            Self::GameBoy => Core {
                name: "Gambatte",
                license: "GPL-2.0",
                packaging: Packaging::Core,
                windows: Pinned {
                    file: "gambatte_libretro.dll",
                    source: None,
                    size: 4_137_001,
                    sha256: "2a2061aed39f17c5701ffde35371e60e8ab779b8cb853d15d9066cc33185a2cd",
                },
                linux: Pinned {
                    file: "gambatte_libretro.so",
                    source: None,
                    size: 4_802_872,
                    sha256: "b4b6cc98a89fffd8eeab6608bdc77b6024256bb15c5b1e1e368e908590dde99f",
                },
                system: None,
                options: &[],
            },
            Self::Ps1 => Core {
                name: "PCSX ReARMed",
                license: "GPL-2.0",
                packaging: Packaging::Core,
                windows: Pinned {
                    file: "pcsx_rearmed_libretro.dll",
                    source: None,
                    size: 7_056_384,
                    sha256: "d05e7dc68493be1d893a64d6ead149ef61921093239230094cc294bf19b47f38",
                },
                linux: Pinned {
                    file: "pcsx_rearmed_libretro.so",
                    source: None,
                    size: 2_254_376,
                    sha256: "7f1ec5cf78f7ed77c2a989a10ae14cf685c0e7de0ee187f8fb53240f3db3cd2a",
                },
                system: None,
                options: &[],
            },
            Self::N64 => Core {
                name: "Mupen64Plus-Next",
                license: "GPL-2.0",
                packaging: Packaging::Core,
                windows: Pinned {
                    file: "mupen64plus_next_libretro.dll",
                    source: None,
                    size: 8_383_093,
                    sha256: "c3266d11c820f13978c95bba58bf05312d382a73cb2d921f2260f238c163ea2e",
                },
                linux: Pinned {
                    file: "mupen64plus_next_libretro.so",
                    source: None,
                    size: 7_554_344,
                    sha256: "f8cd37ebb40a614bb0a787dd9ab6e402ebe6966b44b45c936b71bbabbbdc7f41",
                },
                system: None,
                options: &[],
            },
            Self::Ps2 => Core {
                name: "LRPS2 (PCSX2)",
                license: "GPL-3.0",
                packaging: Packaging::Core,
                windows: Pinned {
                    file: "pcsx2_libretro.dll",
                    source: None,
                    size: 9_929_728,
                    sha256: "599f6dedbd749ac243f5471741de8240f973868471f667697d975a0dce947e23",
                },
                linux: Pinned {
                    file: "pcsx2_libretro.so",
                    source: None,
                    size: 10_788_352,
                    sha256: "9e10e198dc3da73cfaa97dabbbda387a338a77c281986ebdd9d131955415c41b",
                },
                system: None,
                options: &[],
            },
            Self::Gba => Core {
                name: "gpSP",
                license: "GPL-2.0",
                packaging: Packaging::Core,
                windows: Pinned {
                    file: "gpsp_libretro.dll",
                    source: None,
                    size: 848_384,
                    sha256: "26aa9d491ba402c734d243261f276e6d0e3f911cee1f8769a7eb9ce22f2a2a1c",
                },
                linux: Pinned {
                    file: "gpsp_libretro.so",
                    source: None,
                    size: 864_952,
                    sha256: "a00f440870471afffbe72a78536aaef1163816d6e16d6f740121296a262a7d13",
                },
                system: None,
                options: &[],
            },
            Self::Ds => Core {
                name: "melonDS DS",
                license: "GPL-3.0",
                packaging: Packaging::Core,
                windows: Pinned {
                    file: "melondsds_libretro.dll",
                    source: None,
                    size: 5_300_907,
                    sha256: "45960a6afff917ed80dd2270b418fbd6552e1c6e61c4926908fb231d4d0d66fe",
                },
                linux: Pinned {
                    file: "melondsds_libretro.so",
                    source: None,
                    size: 5_381_936,
                    sha256: "3a2533677b458e1f2199748a001465a95c7a2e5f8b725ba054e1db93ebe39b77",
                },
                system: None,
                options: &[
                    // Every player's console needs its own wireless address:
                    // derived from their name instead of the shared firmware.
                    ("melonds_mac_address_mode", "from-username"),
                    // Only homebrew reads a virtual SD card; with it on, some
                    // freeze on a white screen and flood the log.
                    ("melonds_homebrew_sdcard", "disabled"),
                ],
            },
            Self::GameCube | Self::Wii => DOLPHIN,
            Self::Psp => PPSSPP,
            Self::Switch2 => LICHII,
            // Ryubing 1.4.0 with Overlan's patch (`third_party/ryubing`):
            // remote controls and frames for screen sharing, and speed figures
            // for the session summary. Linux keeps the archive
            // Ryubing publishes (no screen sharing there).
            Self::Switch => Core {
                name: "Ryubing",
                license: "MIT",
                packaging: Packaging::Program {
                    windows: "publish/Ryujinx.exe",
                    linux: "publish/Ryujinx",
                    replaces: &[
                        "ryujinx-1.4.0-win_x64",
                        "ryujinx-1.4.0-overlan1-win_x64",
                        "ryujinx-1.4.0-overlan2-win_x64",
                        "ryujinx-1.4.0-overlan3-win_x64",
                    ],
                },
                windows: Pinned {
                    file: "ryujinx-1.4.0-overlan4-win_x64.zip",
                    source: None,
                    size: 37_866_733,
                    sha256: "9ad0ebbb14279e3da68dd907b0f1d3a8a4b7ef753d0907f960e8d645ec9e91b3",
                },
                linux: Pinned {
                    file: "ryujinx-1.4.0-linux_x64.tar.gz",
                    source: None,
                    size: 36_609_688,
                    sha256: "a1fba9f2036af5bb8550b92b8aeaf3e5aba3ff5cdab9438bc64236a19307eeb9",
                },
                system: None,
                options: &[],
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pin_is_a_valid_sha256() {
        for console in Console::ALL {
            let core = console.core();
            for pin in [core.windows, core.linux].into_iter().chain(core.system) {
                assert!(pin.digest().is_some(), "{}", pin.file);
                assert!(pin.size > 0);
                assert!(pin.url().starts_with("https://github.com/"));
                assert!(pin.source.is_some() || pin.url().ends_with(pin.file));
            }
        }
    }

    #[test]
    fn extensions_map_to_one_console_each() {
        assert_eq!(Console::for_extension("SFC"), Some(Console::Snes));
        assert_eq!(Console::for_extension("gbc"), Some(Console::GameBoy));
        assert_eq!(Console::for_extension("gba"), Some(Console::Gba));
        assert_eq!(Console::for_extension("cue"), Some(Console::Ps1));
        assert_eq!(Console::for_extension("XCI"), Some(Console::Switch));
        assert_eq!(Console::for_extension("zip"), None);
        let mut seen = std::collections::HashSet::new();
        for console in Console::ALL {
            for ext in console.extensions() {
                assert!(seen.insert(*ext), "{ext} twice");
            }
        }
    }

    #[test]
    fn handhelds_never_share_their_screen() {
        assert!(!Console::Gba.can_share());
        assert!(!Console::GameBoy.can_share());
        assert!(Console::Snes.can_share() && Console::N64.can_share());
        assert_eq!(Console::Gba.together(), Together::Rollback);
        assert_eq!(Console::N64.together(), Together::Share);
        assert_eq!(Console::Snes.max_players(), 5);
        assert_eq!(Console::Switch.can_share(), cfg!(windows));
        assert_eq!(Console::Switch.share_players(), 4);
        assert_eq!(Console::Snes.share_players(), 5);
        assert_eq!(Console::Switch.together(), Together::Lan);
        assert!(!Console::Ds.can_share());
        assert_eq!(Console::Ds.max_players(), 4);
        assert_eq!(Console::for_extension("NDS"), Some(Console::Ds));
        for console in Console::ALL {
            let together = console.together() != Together::Alone;
            assert_eq!(together, console.max_players() > 1, "{console:?}");
        }
    }

    #[test]
    fn the_psp_plays_ad_hoc_and_the_wii_on_a_shared_screen() {
        assert_eq!(Console::Psp.together(), Together::Adhoc);
        assert!(!Console::Psp.can_share());
        assert_eq!(Console::Psp.max_players(), 8);
        assert_eq!(Console::Wii.together(), Together::Share);
        assert!(Console::Wii.can_share());
        assert_eq!(Console::Wii.share_players(), 4);
        assert_eq!(Console::for_extension("WBFS"), Some(Console::Wii));
        // The Wii and the GameCube are one emulator: one download.
        assert_eq!(Console::Wii.core().file(), Console::GameCube.core().file());
        assert_eq!(Console::Wii.core().system, Console::GameCube.core().system);
    }

    #[cfg(windows)]
    #[test]
    fn lichii_comes_from_its_own_release_and_names_its_build() {
        let core = Console::Switch2.core();
        assert_eq!((core.name, core.program()), ("Lichii", Some("lichii.exe")));
        let pin = core.file();
        assert_eq!(
            pin.url(),
            "https://github.com/zortos293/Lichii/releases/download/build-731/lichii-windows-x86_64-pgo.zip"
        );
        // The project's file is called the same in every build; the folder it
        // is unpacked into must not be, or an update would not be seen.
        assert!(pin.file.contains("731"));
        assert_eq!(Console::Switch2.together(), Together::Share);
        assert!(Console::Switch2.can_share());
        assert_eq!(Console::Switch2.share_players(), 4);
        assert_eq!(Console::for_extension("NUP"), Some(Console::Switch2));
    }

    #[test]
    fn ids_round_trip() {
        for console in Console::ALL {
            assert_eq!(Console::from_id(console.id()), Some(console));
        }
    }
}
