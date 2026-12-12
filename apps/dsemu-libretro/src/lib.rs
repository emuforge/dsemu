//! dsemu as a libretro and emuforge core: exports both the libretro API and the zero-overhead
//! `emuforge_*` C ABI with embedded Nintendo DS controller assets and ROM identification.

use std::path::Path;

use forge_c::forge_app::files;

fn clean(bytes: &[u8]) -> Option<String> {
    let text: String = bytes
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| if (0x20..0x7f).contains(&b) { char::from(b) } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then_some(text)
}

fn identify(path: &Path) -> Result<forge_c::Identity, String> {
    let bytes = files::read_game(path, dsemu::emulator().files)?;
    let id = files::game_id(&bytes);
    let label = bytes.get(0x00..0x0c).and_then(clean);
    let serial = bytes.get(0x0c..0x10).and_then(clean);
    let region = bytes.get(0x0f).and_then(|&code| match code {
        b'J' => Some("JP".into()),
        b'E' => Some("NA".into()),
        b'P' | b'D' | b'F' | b'I' | b'S' | b'V' => Some("EU".into()),
        b'K' => Some("KR".into()),
        _ => None,
    });
    let version = bytes.get(0x1e).map(|v| format!("1.{v}"));
    Ok(forge_c::Identity { id, label, serial, region, version, header_skip: 0 })
}

const ASSETS: forge_c::Assets = forge_c::Assets {
    system_id: "nds",
    system_name: "Nintendo DS",
    controller_svg: Some(include_str!("../../../assets/controller/dsemu-controller.svg")),
    controller_layout: Some(include_str!("../../../assets/controller/dsemu-layout.toml")),
    icon_png: Some(include_bytes!("../../../packaging/linux/dsemu.png")),
    license: "GPL-3.0-or-later",
    repository: "emuforge/dsemu",
    identify: Some(identify),
};

forge_libretro::export!(dsemu::core());
forge_c::export!(dsemu::core(), ASSETS);
