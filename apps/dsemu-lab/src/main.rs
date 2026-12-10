//! The dsemu compatibility lab: forge's lab of stepped consoles wired to `dsemu-core`.
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;

use dsemu_core::Nds;
use dsemu_core::gpu::{SCREEN_HEIGHT, SCREEN_WIDTH, ScreenLayout};
use forge_app::files;
use forge_sweep::serde_json::json;
use forge_sweep::{Buttons, Lab, Machine, NotStarted, Notes, Picture, StartButton};

const GAMES: &[&str] = &["nds"];

static LAB: Lab = Lab {
    emulator: "dsemu",
    system: "nds",
    commit: env!("LAB_COMMIT"),
    games: include_str!("../games.tsv"),
    kinds: GAMES,
    identify,
    start,
};

fn identify(path: &Path) -> Result<String, String> {
    Ok(files::game_id(&files::read_game(path, GAMES)?))
}

fn start(path: &Path) -> Result<Box<dyn Machine>, NotStarted> {
    let game = files::read_game(path, GAMES).map_err(|_| NotStarted::File)?;
    if game.len() < 0x200 {
        return Err(NotStarted::Game("too small to be a Nintendo DS cartridge".into()));
    }
    let mut nds = Nds::new();
    nds.load_rom(&game, None).map_err(NotStarted::Game)?;
    let code = nds.game_code().unwrap_or_default();
    let title = nds.game_title().unwrap_or_default();
    let maker = String::from_utf8_lossy(&game[0x10..0x12]).into_owned();
    let save = nds.save_label();
    Ok(Box::new(Console { nds, code, title, maker, save }))
}

struct Console {
    nds: Nds,
    code: String,
    title: String,
    maker: String,
    save: String,
}

/// Converts `forge-sweep` buttons into DS active-low key mask (`0` = pressed, `1` = released).
fn held_mask(held: Buttons) -> u32 {
    let Buttons { start, yes, no, right, left, up, down } = held;
    let mut mask = 0x0FFF_u32;
    let map = [
        (yes, 1 << 0),   // A
        (no, 1 << 1),    // B
        (start, 1 << 3), // Start
        (right, 1 << 4), // Right
        (left, 1 << 5),  // Left
        (up, 1 << 6),    // Up
        (down, 1 << 7),  // Down
    ];
    for (on, bit) in map {
        if on {
            mask &= !bit;
        }
    }
    mask
}

impl Machine for Console {
    fn rate(&self) -> f64 {
        Nds::frame_rate()
    }

    fn run_frame(&mut self, buttons: Buttons) -> Result<(), String> {
        self.nds.set_keys(held_mask(buttons));
        self.nds.run_frame();
        Ok(())
    }

    fn picture(&self) -> Picture {
        let (w, h) = ScreenLayout::Vertical.dimensions(0);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        self.nds.composite_rgba(ScreenLayout::Vertical, 0, &mut rgba);
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for &[r, g, b, _] in rgba.as_chunks::<4>().0 {
            rgb.push(r);
            rgb.push(g);
            rgb.push(b);
        }
        Picture { width: SCREEN_WIDTH, height: SCREEN_HEIGHT * 2, rgb }
    }

    fn save_state(&mut self) -> Vec<u8> {
        self.nds.save_state()
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        self.nds.load_state(state)
    }

    fn notes(&self) -> Option<Notes> {
        let what = json!({
            "code": self.code,
            "title": self.title,
            "maker": self.maker,
            "save": self.save,
        });
        Some(Notes { look: false, what })
    }

    fn start_button(&self) -> StartButton {
        StartButton::Start
    }
}

fn main() -> ExitCode {
    forge_sweep::main(&LAB)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_list_is_valid() {
        forge_sweep::games::check(LAB.games).unwrap();
    }

    #[test]
    fn each_button_clears_a_distinct_active_low_bit() {
        let press = |change: fn(&mut Buttons)| {
            let mut b = Buttons::default();
            change(&mut b);
            0x0FFF ^ held_mask(b)
        };
        let all = [
            press(|b| b.start = true),
            press(|b| b.yes = true),
            press(|b| b.no = true),
            press(|b| b.right = true),
            press(|b| b.left = true),
            press(|b| b.up = true),
            press(|b| b.down = true),
        ];
        assert_eq!(all.map(u32::count_ones), [1; 7]);
        assert_eq!(all.into_iter().fold(0, |a, b| a | b).count_ones(), 7);
        assert_eq!(held_mask(Buttons::default()), 0x0FFF);
    }
}
