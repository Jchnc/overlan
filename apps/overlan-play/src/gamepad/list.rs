//! `--list-pads`: the connected controllers, for Lichii's settings.
//!
//! Lichii reads controllers with SDL too, and knows each one by the id SDL
//! gives it. That id depends on which of SDL's drivers reads the controller,
//! so the drivers are chosen here as Lichii chooses them (`SDLDriver` in its
//! source). Each line is `pad ` and the controller's SDL mapping, with the
//! player's own changes; the last one is `pads-end`.

use std::collections::BTreeMap;
use std::ffi::{CStr, c_char};
use std::io::{self, Write as _};
use std::time::{Duration, Instant};

use sdl3_sys::hints::{
    SDL_HINT_JOYSTICK_ENHANCED_REPORTS, SDL_HINT_JOYSTICK_HIDAPI_JOY_CONS, SDL_HINT_JOYSTICK_HIDAPI_SWITCH,
    SDL_HINT_JOYSTICK_HIDAPI_XBOX, SDL_HINT_JOYSTICK_RAWINPUT, SDL_SetHint,
};

use super::Gamepads;

/// Some drivers find their controllers a moment after they start.
const SETTLE: Duration = Duration::from_millis(400);
const LOOK_EVERY: Duration = Duration::from_millis(20);

/// Prints the list; `custom` are the player's own mappings.
pub(crate) fn print(custom: &BTreeMap<String, String>) -> Result<(), String> {
    let hints: [(*const c_char, &CStr); 5] = [
        (SDL_HINT_JOYSTICK_RAWINPUT, c"0"),
        (SDL_HINT_JOYSTICK_ENHANCED_REPORTS, c"1"),
        // Lichii has a driver of its own for these.
        (SDL_HINT_JOYSTICK_HIDAPI_JOY_CONS, c"0"),
        (SDL_HINT_JOYSTICK_HIDAPI_SWITCH, c"1"),
        (SDL_HINT_JOYSTICK_HIDAPI_XBOX, c"0"),
    ];
    for (name, value) in hints {
        // SAFETY: a plain call with valid NUL-terminated strings, which SDL
        // copies.
        unsafe { SDL_SetHint(name, value.as_ptr()) };
    }
    let mut gamepads = Gamepads::new(custom)?;
    let start = Instant::now();
    let mut readings = Vec::new();
    while start.elapsed() < SETTLE {
        gamepads.update(&mut readings);
        std::thread::sleep(LOOK_EVERY);
    }
    let mut out = io::stdout().lock();
    let mut write = || -> io::Result<()> {
        for pad in gamepads.setup_pads() {
            writeln!(out, "pad {}", pad.mapping)?;
        }
        writeln!(out, "pads-end")?;
        out.flush()
    };
    write().map_err(|error| error.to_string())
}
