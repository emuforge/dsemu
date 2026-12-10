//! dsemu's standalone mode. The app is forge's: this says what the Nintendo DS is,
//! and joins `dsemu-core` to it.
#![deny(unsafe_code)]

use dsemu_core::Nds;
use dsemu_core::gpu::ScreenLayout;
use forge_app::screen::Screen;
use forge_app::standalone::{
    Button, Console, Core, Emulator, Input, Opens, PLAYERS, Pointer, Setting, Start, Values,
};

const fn button(name: &'static str, pad: &'static str) -> Button {
    Button { name, pad }
}

/// The Nintendo DS buttons mapped onto a standard gamepad.
static BUTTONS: [Button; 13] = [
    button("a", "east"),
    button("b", "south"),
    button("x", "north"),
    button("y", "west"),
    button("l", "l1"),
    button("r", "r1"),
    button("select", "select"),
    button("start", "start"),
    button("up", "up"),
    button("down", "down"),
    button("left", "left"),
    button("right", "right"),
    button("lid", "l2"),
];

/// Active-low `KEYINPUT` / `EXTKEYIN` bit indices for the first 12 buttons (Lid is index 12).
const KEY_BITS: [u32; 12] = [
    1 << 0,  // A
    1 << 1,  // B
    1 << 10, // X (EXTKEYIN bit 0)
    1 << 11, // Y (EXTKEYIN bit 1)
    1 << 9,  // L
    1 << 8,  // R
    1 << 2,  // Select
    1 << 3,  // Start
    1 << 6,  // Up
    1 << 7,  // Down
    1 << 5,  // Left
    1 << 4,  // Right
];

const LID_BUTTON_INDEX: usize = 12;

const SETTING_LAYOUT: usize = 0;
const SETTING_GAP: usize = 1;

static SETTINGS: [Setting; 2] = [
    Setting {
        name: "screen_layout",
        label: "Screen layout",
        values: Values::Choice(&["Vertical", "Horizontal", "Top only", "Bottom only"]),
        default: 0,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    },
    Setting {
        name: "screen_gap",
        label: "Screen gap",
        values: Values::Choice(&["None", "Small (8 px)", "Medium (24 px)", "Large (48 px)"]),
        default: 0,
        at_reset: false,
        on_controls: false,
        excludes: "",
        per_game: false,
    },
];

/// Host audio sample rate (Hz, stereo).
const SOUND_RATE: u32 = 48_000;

fn layout_from_setting(v: i32) -> ScreenLayout {
    match v {
        1 => ScreenLayout::Horizontal,
        2 => ScreenLayout::TopOnly,
        3 => ScreenLayout::BottomOnly,
        _ => ScreenLayout::Vertical,
    }
}

fn gap_from_setting(v: i32) -> u32 {
    match v {
        1 => 8,
        2 => 24,
        3 => 48,
        _ => 0,
    }
}

/// What `forge-app` runs.
pub static EMULATOR: Emulator = Emulator {
    name: "dsemu",
    version: env!("CARGO_PKG_VERSION"),
    commit: option_env!("EMUFORGE_BUILD_COMMIT"),
    files: &["nds"],
    buttons: &BUTTONS,
    own_screen: true,
    settings: &SETTINGS,
    help: "\
Keys: arrows or W A S D, X (A), Z (B), S/E (X), A/Q (Y), 1 (L), 2 (R), Enter (Start), Backspace (Select)
Touchscreen: click and drag on the bottom screen with the mouse
Gamepad: D-pad or left stick, face buttons (A/B/X/Y), L1/R1 (L/R), L2 (Lid), Start, Select",
    load: |game, start| Ok(Box::new(Game::load(game, start)?)),
};

/// Converts `forge-app` active-high button mask into DS active-low mask (`0` = pressed, `1` = released)
/// plus `lid_closed`.
fn decode_buttons(held: u32) -> (u32, bool) {
    let mut active_low = 0x0FFF_u32;
    for (idx, &bit) in KEY_BITS.iter().enumerate() {
        if (held & (1 << idx)) != 0 {
            active_low &= !bit;
        }
    }
    let lid_closed = (held & (1 << LID_BUTTON_INDEX)) != 0;
    (active_low, lid_closed)
}

struct Game {
    nds: Nds,
    data: Vec<u8>,
    sound: Vec<i16>,
    battery: Option<Vec<u8>>,
    layout: ScreenLayout,
    gap: u32,
}

impl Game {
    fn load(game: &[u8], start: &Start) -> Result<Self, String> {
        let game = forge_app::files::read_game_bytes(game, EMULATOR.files)?;
        if game.len() < 0x200 {
            return Err("file is too small to be a Nintendo DS cartridge".into());
        }
        let mut nds = Nds::new();
        nds.load_rom(&game, None)?;
        let battery = nds.save_data().map(<[u8]>::to_vec);
        let layout = layout_from_setting(start.get(SETTING_LAYOUT).copied().unwrap_or(0));
        let gap = gap_from_setting(start.get(SETTING_GAP).copied().unwrap_or(0));
        Ok(Self { nds, data: game, sound: Vec::new(), battery, layout, gap })
    }
}

impl Console for Game {
    fn data(&self) -> Vec<u8> {
        self.data.clone()
    }

    fn title(&self) -> Option<String> {
        self.nds.game_title()
    }

    fn about(&self) -> (&'static str, String) {
        ("Save", self.nds.save_label())
    }

    fn uses_mouse(&self) -> bool {
        true
    }

    fn set_pointer(&mut self, pointer: Pointer) {
        if pointer.buttons[0]
            && let Some((px, py)) = pointer.dot
            && let Some((tx, ty)) = self.layout.map_touch_pixel(self.gap, px, py)
        {
            self.nds.touch_screen(u16::from(tx), u16::from(ty));
        } else {
            self.nds.release_screen();
        }
    }

    fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        let (key_mask, lid_closed) = decode_buttons(input[0].buttons);
        self.nds.set_keys(key_mask);
        self.nds.set_lid_closed(lid_closed);
        self.nds.run_frame();
        self.sound.clear();
        self.sound.extend_from_slice(self.nds.audio_samples());
        if self.nds.save_dirty() {
            self.nds.clear_save_dirty();
            self.battery = self.nds.save_data().map(<[u8]>::to_vec);
        }
        Ok(())
    }

    fn reset(&mut self) -> bool {
        self.nds.reset();
        self.nds.setup_direct_boot().is_ok()
    }

    fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
        let (w, h) = self.layout.dimensions(self.gap);
        let into = screen.pixels(w, h);
        self.nds.composite_rgba(self.layout, self.gap, into);
        Ok(())
    }

    fn square(&self) -> f64 {
        let (w, h) = self.layout.dimensions(self.gap);
        f64::from(w) / f64::from(h)
    }

    fn sound(&self) -> &[i16] {
        &self.sound
    }

    fn sound_rate(&self) -> f64 {
        f64::from(SOUND_RATE)
    }

    fn frame_rate(&self) -> f64 {
        Nds::frame_rate()
    }

    fn set(&mut self, setting: usize, value: i32) {
        match setting {
            SETTING_LAYOUT => self.layout = layout_from_setting(value),
            SETTING_GAP => self.gap = gap_from_setting(value),
            _ => {}
        }
    }

    fn save_state(&mut self) -> Vec<u8> {
        self.nds.save_state()
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        self.nds.load_state(state)?;
        self.nds.clear_save_dirty();
        self.battery = self.nds.save_data().map(<[u8]>::to_vec);
        Ok(())
    }

    fn battery(&self) -> Option<&[u8]> {
        self.battery.as_deref()
    }

    fn load_battery(&mut self, kept: &[u8]) -> bool {
        if self.nds.save_data().is_none() {
            return false;
        }
        self.nds.load_save_data(kept);
        self.battery = self.nds.save_data().map(<[u8]>::to_vec);
        true
    }
}

/// The core as a front end takes it (libretro, headless test host, etc.).
pub static CORE: Core = Core { emulator: &EMULATOR, opens: Opens::Files };

/// Desktop integration (id, icon, `.desktop` entry).
pub const DESKTOP: forge_app::desktop::App = forge_app::desktop::App {
    id: "dsemu",
    icon: Some(include_bytes!("../../../packaging/linux/dsemu.png")),
    entry: Some(include_str!("../../../packaging/linux/dsemu.desktop")),
};

/// Desktop entry point.
#[cfg(not(target_os = "android"))]
pub fn main() -> std::process::ExitCode {
    forge_app::desktop::set(DESKTOP);
    forge_app::standalone::main(&EMULATOR)
}

/// Android entry point (`NativeActivity`).
#[cfg(all(target_os = "android", feature = "activity"))]
#[allow(unsafe_code, reason = "the activity finds the app by this name")]
#[unsafe(no_mangle)]
fn android_main(app: forge_app::standalone::AndroidApp) {
    forge_app::standalone::android_main(&EMULATOR, app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_button_maps_to_a_distinct_ds_key_or_lid() {
        let mut seen = 0u32;
        for (at, btn) in BUTTONS.iter().enumerate().take(12) {
            let (mask, lid) = decode_buttons(1 << at);
            assert!(!lid);
            let cleared = 0x0FFF ^ mask;
            assert!(cleared.is_power_of_two() && (seen & cleared) == 0, "{}", btn.name);
            seen |= cleared;
        }
        assert_eq!(seen, 0x0FFF);
        let (mask, lid) = decode_buttons(1 << LID_BUTTON_INDEX);
        assert_eq!(mask, 0x0FFF);
        assert!(lid);
    }
}
