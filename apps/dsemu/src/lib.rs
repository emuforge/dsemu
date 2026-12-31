//! dsemu's standalone mode. The app is forge's: this says what the Nintendo DS is,
//! and joins `dsemu-core` (and `dsemu-vulkan` when a GPU is available) to it.
#![deny(unsafe_code)]

use std::sync::OnceLock;

use dsemu_core::Nds;
#[cfg(not(target_family = "wasm"))]
use dsemu_core::arm::CpuJitBackend;
use dsemu_core::gpu::hw::HwGraphicsBackend;
use dsemu_core::gpu::{ScreenLayout, ScreenRotation};
use dsemu_core::spi::{FirmwareLanguage, FirmwareProfile};
use dsemu_gpu_packet::{
    DS3D_FORMAT, PacketConfig, PacketGpuBackend, PacketTexFilter, PresentLayout,
};
use forge_app::clock::local_time;
use forge_app::screen::Screen;
#[cfg(all(unix, not(target_family = "wasm")))]
use forge_app::screen::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR, DmabufPicture, SharedBuffer, SharedPicture,
};
use forge_app::standalone::{
    Button, Console, Core, Emulator, Input, Opens, PLAYERS, Pointer, Setting, Start, Values,
};

#[cfg(not(target_family = "wasm"))]
use dsemu_jit::DsemuJit;
#[cfg(not(target_family = "wasm"))]
use dsemu_vulkan::{TextureFilter, VulkanConfig, VulkanRenderer};

const fn button(name: &'static str, pad: &'static str) -> Button {
    Button { name, pad }
}

/// The Nintendo DS buttons mapped onto a standard gamepad.
static BUTTONS: [Button; 15] = [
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
    button("lid", "none"),
    button("blow_mic", "l2"),
    button("swap_screens", "r2"),
];

/// Active-low `KEYINPUT` / `EXTKEYIN` bit indices for the first 12 buttons
/// (Lid is 12, Blow Mic is 13, Swap Screens is 14).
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
const BLOW_MIC_BUTTON_INDEX: usize = 13;
const SWAP_SCREENS_BUTTON_INDEX: usize = 14;

const SETTING_LAYOUT: usize = 0;
const SETTING_ROTATION: usize = 1;
const SETTING_SWAP_SCREENS: usize = 2;
const SETTING_GAP: usize = 3;
const SETTING_SCALE: usize = 4;
const SETTING_AA: usize = 5;
const SETTING_TEX_FILTER: usize = 6;
const SETTING_LANGUAGE: usize = 7;
const SETTING_FAVORITE_COLOR: usize = 8;
const SETTING_GPU: usize = 9;
#[cfg(not(target_family = "wasm"))]
const SETTING_CPU: usize = 10;

const SCALES: [u32; 6] = [1, 2, 3, 4, 6, 8];

/// Detected Vulkan device names (non-CPU first, matching `GPU` setting choices after Automatic/Software).
#[cfg(not(target_family = "wasm"))]
static GPU_DEVICES: OnceLock<Vec<String>> = OnceLock::new();
/// Best non-CPU Vulkan device selected by `Automatic`, if any.
#[cfg(not(target_family = "wasm"))]
static BEST_GPU: OnceLock<Option<String>> = OnceLock::new();

/// Host audio sample rate (Hz, stereo).
const SOUND_RATE: u32 = 48_000;

fn layout_from_setting(v: i32) -> ScreenLayout {
    match v {
        1 => ScreenLayout::Horizontal,
        2 => ScreenLayout::HybridTop,
        3 => ScreenLayout::HybridBottom,
        4 => ScreenLayout::TopOnly,
        5 => ScreenLayout::BottomOnly,
        _ => ScreenLayout::Vertical,
    }
}

fn rotation_from_setting(v: i32) -> ScreenRotation {
    match v {
        1 => ScreenRotation::Deg90,
        2 => ScreenRotation::Deg180,
        3 => ScreenRotation::Deg270,
        _ => ScreenRotation::Deg0,
    }
}

fn language_from_setting(v: i32) -> FirmwareLanguage {
    match v {
        1 => FirmwareLanguage::Japanese,
        2 => FirmwareLanguage::French,
        3 => FirmwareLanguage::German,
        4 => FirmwareLanguage::Italian,
        5 => FirmwareLanguage::Spanish,
        _ => FirmwareLanguage::English,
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

fn scale_from_setting(v: i32) -> u32 {
    SCALES.get(usize::try_from(v).unwrap_or(1)).copied().unwrap_or(2)
}

fn packet_tex_filter_from_setting(v: i32) -> PacketTexFilter {
    match v {
        1 => PacketTexFilter::Bilinear,
        2 => PacketTexFilter::Anisotropic4x,
        3 => PacketTexFilter::Anisotropic16x,
        _ => PacketTexFilter::Nearest,
    }
}

#[cfg(not(target_family = "wasm"))]
fn vk_tex_filter(filter: PacketTexFilter) -> TextureFilter {
    match filter {
        PacketTexFilter::Nearest => TextureFilter::Nearest,
        PacketTexFilter::Bilinear => TextureFilter::Bilinear,
        PacketTexFilter::Anisotropic4x => TextureFilter::Anisotropic4x,
        PacketTexFilter::Anisotropic16x => TextureFilter::Anisotropic16x,
    }
}

fn build_settings(gpu_names: &[String]) -> &'static [Setting] {
    let mut gpu_choices: Vec<&'static str> = vec!["Automatic", "Software (CPU)"];
    for name in gpu_names {
        gpu_choices.push(name.clone().leak());
    }
    let settings = vec![
        Setting {
            name: "screen_layout",
            label: "Screen layout",
            values: Values::Choice(&[
                "Vertical",
                "Horizontal",
                "Hybrid (Top)",
                "Hybrid (Bottom)",
                "Top only",
                "Bottom only",
            ]),
            default: 0,
            at_reset: false,
            on_controls: false,
            excludes: "",
            per_game: false,
        },
        Setting {
            name: "screen_rotation",
            label: "Screen rotation",
            values: Values::Choice(&["0°", "90° CW", "180°", "270° CW"]),
            default: 0,
            at_reset: false,
            on_controls: false,
            excludes: "",
            per_game: true,
        },
        Setting {
            name: "swap_screens",
            label: "Swap screens",
            values: Values::Toggle,
            default: 0,
            at_reset: false,
            on_controls: false,
            excludes: "",
            per_game: true,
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
        Setting {
            name: "render_scale",
            label: "Render scale",
            values: Values::Choice(&[
                "1x (256x192)",
                "2x (512x384)",
                "3x (768x576)",
                "4x (1024x768)",
                "6x (1536x1152)",
                "8x (2048x1536)",
            ]),
            default: 1, // 2x crisp default when GPU active
            at_reset: false,
            on_controls: false,
            excludes: "",
            per_game: false,
        },
        Setting {
            name: "anti_aliasing",
            label: "Anti-aliasing",
            values: Values::Choice(&["Off", "FXAA"]),
            default: 0,
            at_reset: false,
            on_controls: false,
            excludes: "",
            per_game: false,
        },
        Setting {
            name: "tex_filter",
            label: "Texture filtering",
            values: Values::Choice(&["Nearest", "Bilinear", "Anisotropic 4x", "Anisotropic 16x"]),
            default: 0,
            at_reset: false,
            on_controls: false,
            excludes: "",
            per_game: false,
        },
        Setting {
            name: "language",
            label: "System language",
            values: Values::Choice(&[
                "English", "Japanese", "French", "German", "Italian", "Spanish",
            ]),
            default: 0,
            at_reset: true,
            on_controls: false,
            excludes: "",
            per_game: false,
        },
        Setting {
            name: "favorite_color",
            label: "Favorite color",
            values: Values::Choice(&[
                "Gray",
                "Brown",
                "Red",
                "Pink",
                "Orange",
                "Yellow",
                "Lime",
                "Green",
                "Dark Green",
                "Sea Green",
                "Turquoise",
                "Blue",
                "Dark Blue",
                "Dark Purple",
                "Violet",
                "Magenta",
            ]),
            default: 0,
            at_reset: true,
            on_controls: false,
            excludes: "",
            per_game: false,
        },
        Setting {
            name: "gpu",
            label: "GPU",
            values: Values::Choice(gpu_choices.leak()),
            default: 0,
            at_reset: true,
            on_controls: false,
            excludes: "",
            per_game: false,
        },
        Setting {
            name: "cpu",
            label: "CPU",
            #[cfg(not(target_family = "wasm"))]
            values: Values::Choice(&["Automatic", "JIT (Fast)", "Interpreter (Exact)"]),
            #[cfg(target_family = "wasm")]
            values: Values::Choice(&["Automatic", "Interpreter (Exact)"]),
            default: 0,
            at_reset: true,
            on_controls: false,
            excludes: "",
            per_game: false,
        },
    ];
    settings.leak()
}

const HELP: &str = "\
Keys: arrows or W A S D, X (A), Z (B), V (X), C (Y), 1 (L), 2 (R), Q (Blow Mic), E (Swap Screens), Enter (Start), Backspace (Select)
Touchscreen: click and drag on the bottom screen (big or small in Hybrid layouts, rotated automatically)
Gamepad: D-pad or left stick, face buttons (A/B/X/Y), L1/R1 (L/R), L2 (Blow Mic), R2 (Swap Screens), Start, Select (Lid can be bound in Controls)
GPU: Automatic uses a hardware Vulkan GPU when available and falls back to the CPU software renderer.
CPU: Automatic uses the native JIT when available and falls back to the interpreter on unsupported hosts (such as WebAssembly).";

/// Returns the lazily initialized [`Emulator`] metadata with detected Vulkan devices.
pub fn emulator() -> &'static Emulator {
    static EMULATOR: OnceLock<Emulator> = OnceLock::new();
    EMULATOR.get_or_init(|| {
        #[cfg(not(target_family = "wasm"))]
        let device_names = {
            let all = dsemu_vulkan::enumerate_devices().unwrap_or_default();
            let best = dsemu_vulkan::best_hardware_device(&all).map(|d| d.name.clone());
            let _ = BEST_GPU.set(best);
            let names: Vec<String> = all.into_iter().map(|d| d.name).collect();
            let _ = GPU_DEVICES.set(names.clone());
            names
        };
        #[cfg(target_family = "wasm")]
        let device_names: Vec<String> = Vec::new();

        Emulator {
            name: "dsemu",
            version: env!("CARGO_PKG_VERSION"),
            commit: option_env!("EMUFORGE_BUILD_COMMIT"),
            files: &["nds"],
            buttons: &BUTTONS,
            own_screen: true,
            settings: build_settings(&device_names),
            help: HELP,
            load: |game, start| Ok(Box::new(Game::load(game, start)?)),
        }
    })
}

/// The core as a front end takes it (libretro, headless test host, etc.).
pub fn core() -> Core {
    Core { emulator: emulator(), opens: Opens::Files }
}

/// Converts `forge-app` active-high button mask into DS active-low mask (`0` = pressed, `1` = released),
/// `lid_closed`, `blow_mic`, and `swap_screens_pressed`.
fn decode_buttons(held: u32) -> (u32, bool, bool, bool) {
    let mut active_low = 0x0FFF_u32;
    for (idx, &bit) in KEY_BITS.iter().enumerate() {
        if (held & (1 << idx)) != 0 {
            active_low &= !bit;
        }
    }
    let lid_closed = (held & (1 << LID_BUTTON_INDEX)) != 0;
    let blow_mic = (held & (1 << BLOW_MIC_BUTTON_INDEX)) != 0;
    let swap_screens = (held & (1 << SWAP_SCREENS_BUTTON_INDEX)) != 0;
    (active_low, lid_closed, blow_mic, swap_screens)
}

#[cfg(all(unix, not(target_family = "wasm")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SharingState {
    Unknown,
    On,
    Off,
}

struct Game {
    nds: Nds,
    id: String,
    battery: Option<Vec<u8>>,
    layout: ScreenLayout,
    rotation: ScreenRotation,
    swap_screens_setting: bool,
    swap_screens_hotkey: bool,
    prev_swap_button: bool,
    gap: u32,
    render_scale: u32,
    fxaa: bool,
    tex_filter: PacketTexFilter,
    gpu_software_only: bool,
    packet_gpu: Option<PacketGpuBackend>,
    #[cfg(not(target_family = "wasm"))]
    vulkan: Option<VulkanRenderer>,
    #[cfg(not(target_family = "wasm"))]
    jit: Option<DsemuJit>,
    #[cfg(all(unix, not(target_family = "wasm")))]
    sharing: SharingState,
    #[cfg(all(unix, not(target_family = "wasm")))]
    dmabuf: SharingState,
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pictures: forge_app::gpu_picture::GpuPictures,
}

impl Game {
    fn load(game: &[u8], start: &Start) -> Result<Self, String> {
        let raw = forge_app::files::read_game_cow(game, emulator().files)?;
        if raw.len() < 0x200 {
            return Err("file is too small to be a Nintendo DS cartridge".into());
        }
        let id = forge_app::files::game_id(&raw);
        let mut nds = Nds::new();
        let profile = FirmwareProfile {
            language: language_from_setting(start.get(SETTING_LANGUAGE).copied().unwrap_or(0)),
            favorite_color: start.get(SETTING_FAVORITE_COLOR).copied().unwrap_or(0).clamp(0, 15)
                as u8,
            ..FirmwareProfile::default()
        };
        nds.set_firmware_profile(&profile);
        nds.load_rom(&raw, None)?;
        nds.set_rtc_unix_time(local_time());
        let battery = nds.save_data().map(<[u8]>::to_vec);

        let layout = layout_from_setting(start.get(SETTING_LAYOUT).copied().unwrap_or(0));
        let rotation = rotation_from_setting(start.get(SETTING_ROTATION).copied().unwrap_or(0));
        let swap_screens_setting = start.get(SETTING_SWAP_SCREENS).copied().unwrap_or(0) != 0;
        let gap = gap_from_setting(start.get(SETTING_GAP).copied().unwrap_or(0));
        let render_scale = scale_from_setting(start.get(SETTING_SCALE).copied().unwrap_or(1));
        let fxaa = start.get(SETTING_AA).copied().unwrap_or(0) != 0;
        let tex_filter =
            packet_tex_filter_from_setting(start.get(SETTING_TEX_FILTER).copied().unwrap_or(0));
        let gpu_choice = start.get(SETTING_GPU).copied().unwrap_or(0);
        let gpu_software_only = gpu_choice == 1;

        #[cfg(not(target_family = "wasm"))]
        let vulkan = {
            let target_device: Option<Option<String>> = match gpu_choice {
                // Automatic: use best hardware Vulkan GPU if detected, else Software (CPU).
                0 => BEST_GPU.get().and_then(|opt| opt.as_ref().map(|name| Some(name.clone()))),
                // Software (CPU) explicitly selected.
                1 => None,
                // Specific Vulkan device name.
                idx => usize::try_from(idx - 2)
                    .ok()
                    .and_then(|i| GPU_DEVICES.get()?.get(i).cloned())
                    .map(Some),
            };
            if let Some(dev_name) = target_device {
                let cfg =
                    VulkanConfig { render_scale, tex_filter: vk_tex_filter(tex_filter), fxaa };
                match VulkanRenderer::new(dev_name.as_deref(), cfg) {
                    Ok(vk) => Some(vk),
                    Err(err) => {
                        eprintln!("dsemu: Vulkan unavailable ({err}); using CPU software renderer");
                        None
                    }
                }
            } else {
                None
            }
        };

        #[cfg(not(target_family = "wasm"))]
        let jit = {
            let cpu_choice = start.get(SETTING_CPU).copied().unwrap_or(0);
            match cpu_choice {
                // Automatic (0) or JIT (1): use Cranelift JIT when supported, else Interpreter.
                0 | 1 => match DsemuJit::new() {
                    Ok(j) => Some(j),
                    Err(err) => {
                        eprintln!("dsemu: JIT unavailable ({err}); using interpreter");
                        None
                    }
                },
                // Interpreter explicitly selected (2).
                _ => None,
            }
        };

        Ok(Self {
            nds,
            id,
            battery,
            layout,
            rotation,
            swap_screens_setting,
            swap_screens_hotkey: false,
            prev_swap_button: false,
            gap,
            render_scale,
            fxaa,
            tex_filter,
            gpu_software_only,
            packet_gpu: None,
            #[cfg(not(target_family = "wasm"))]
            vulkan,
            #[cfg(not(target_family = "wasm"))]
            jit,
            #[cfg(all(unix, not(target_family = "wasm")))]
            sharing: SharingState::Unknown,
            #[cfg(all(unix, not(target_family = "wasm")))]
            dmabuf: SharingState::Unknown,
            #[cfg(any(target_os = "android", target_os = "macos"))]
            pictures: forge_app::gpu_picture::GpuPictures::default(),
        })
    }

    const fn packet_config(&self) -> PacketConfig {
        PacketConfig {
            render_scale: self.render_scale,
            tex_filter: self.tex_filter,
            fxaa: self.fxaa,
        }
    }

    fn apply_packet_config(&mut self) {
        let cfg = self.packet_config();
        if let Some(pkt) = self.packet_gpu.as_mut() {
            pkt.set_config(cfg);
        }
    }

    const fn effective_swap_screens(&self) -> bool {
        self.swap_screens_setting ^ self.swap_screens_hotkey
    }

    fn active_render_scale(&self) -> u32 {
        #[cfg(not(target_family = "wasm"))]
        if self.vulkan.is_some() {
            return self.render_scale;
        }
        if self.packet_gpu.is_some() {
            return self.render_scale;
        }
        1
    }

    #[cfg(not(target_family = "wasm"))]
    fn apply_vulkan_config(&mut self) {
        if let Some(vk) = self.vulkan.as_mut() {
            let cfg = VulkanConfig {
                render_scale: self.render_scale,
                tex_filter: vk_tex_filter(self.tex_filter),
                fxaa: self.fxaa,
            };
            if let Err(err) = vk.set_config(cfg) {
                eprintln!("dsemu: Vulkan config update failed ({err}); falling back to CPU");
                self.vulkan = None;
            }
        }
    }
}

impl Console for Game {
    fn data(&self) -> Vec<u8> {
        Vec::new()
    }

    fn game_id(&self) -> Option<String> {
        Some(self.id.clone())
    }

    fn title(&self) -> Option<String> {
        self.nds.game_title()
    }

    fn about(&self) -> (&'static str, String) {
        #[cfg(not(target_family = "wasm"))]
        {
            let cpu_label = if self.jit.is_some() { "JIT" } else { "Interpreter" };
            if let Some(vk) = &self.vulkan {
                return (
                    "Backend",
                    format!(
                        "{} (Vulkan {}x, {cpu_label}, {})",
                        vk.device_info().name,
                        self.render_scale,
                        self.nds.save_label()
                    ),
                );
            }
            ("Backend", format!("Software ({cpu_label}, {})", self.nds.save_label()))
        }
        #[cfg(target_family = "wasm")]
        {
            if self.packet_gpu.is_some() {
                (
                    "Backend",
                    format!(
                        "WebGPU/WebGL2 DS3D ({}x, {})",
                        self.render_scale,
                        self.nds.save_label()
                    ),
                )
            } else {
                ("Backend", format!("Software ({})", self.nds.save_label()))
            }
        }
    }

    fn uses_mouse(&self) -> bool {
        true
    }

    fn set_pointer(&mut self, pointer: Pointer) {
        let scale = self.active_render_scale();
        if pointer.buttons[0]
            && let Some((px, py)) = pointer.dot
            && let Some((tx, ty)) = self.layout.map_touch_pixel_transformed(
                self.gap,
                scale,
                self.rotation,
                self.effective_swap_screens(),
                px,
                py,
            )
        {
            self.nds.touch_screen(u16::from(tx), u16::from(ty));
        } else {
            self.nds.release_screen();
        }
    }

    fn step(&mut self, input: &[Input; PLAYERS]) -> Result<(), String> {
        let (key_mask, lid_closed, blow_mic, swap_pressed) = decode_buttons(input[0].buttons);
        if swap_pressed && !self.prev_swap_button {
            self.swap_screens_hotkey = !self.swap_screens_hotkey;
        }
        self.prev_swap_button = swap_pressed;
        self.nds.set_keys(key_mask);
        self.nds.set_lid_closed(lid_closed);
        self.nds.set_mic_blow(blow_mic);

        #[cfg(not(target_family = "wasm"))]
        {
            let hw = if let Some(vk) = self.vulkan.as_mut() {
                Some(vk as &mut dyn HwGraphicsBackend)
            } else {
                self.packet_gpu.as_mut().map(|p| p as &mut dyn HwGraphicsBackend)
            };
            let jit = self.jit.as_mut().map(|j| j as &mut dyn CpuJitBackend);
            self.nds.run_frame_with_backends(hw, jit);
            if let Some(vk) = self.vulkan.as_mut()
                && let Some(err) = vk.take_error()
            {
                eprintln!("dsemu: Vulkan frame error ({err}); falling back to CPU");
                self.vulkan = None;
            }
        }
        #[cfg(target_family = "wasm")]
        {
            if let Some(pkt) = self.packet_gpu.as_mut() {
                self.nds.run_frame_with_hw(pkt);
            } else {
                self.nds.run_frame();
            }
        }

        if self.nds.save_dirty() {
            self.nds.clear_save_dirty();
            self.battery = self.nds.save_data().map(<[u8]>::to_vec);
        }
        Ok(())
    }

    fn reset(&mut self) -> bool {
        self.nds.reset();
        self.nds.set_rtc_unix_time(local_time());
        if let Some(pkt) = self.packet_gpu.as_mut() {
            pkt.reset();
        }
        #[cfg(not(target_family = "wasm"))]
        {
            if let Some(vk) = self.vulkan.as_mut() {
                vk.reset();
            }
            if let Some(jit) = self.jit.as_mut() {
                jit.invalidate_all();
            }
        }
        self.nds.setup_direct_boot().is_ok()
    }

    fn present(&mut self, screen: &mut Screen<'_>) -> Result<(), String> {
        let swap = self.effective_swap_screens();
        #[cfg(not(target_family = "wasm"))]
        if let Some(vk) = self.vulkan.as_mut() {
            #[cfg(any(target_os = "android", target_os = "macos"))]
            if vk.shows_pictures() && self.pictures.wanted(screen) {
                let shown = match vk.present_picture(self.layout, self.gap, self.rotation, swap) {
                    Ok(Some(picture)) => self.pictures.show(screen, picture),
                    Ok(None) => Ok(()),
                    Err(why) => {
                        self.pictures.give_up(screen);
                        Err(why.message)
                    }
                };
                match shown {
                    Ok(()) => return Ok(()),
                    Err(why) => eprintln!("dsemu: pictures are copied from now on: {why}"),
                }
            }

            #[cfg(unix)]
            if screen.accepts_dmabuf() && self.dmabuf != SharingState::Off {
                if self.dmabuf == SharingState::Unknown {
                    let ok = vk.supports_dmabuf();
                    if !ok {
                        eprintln!(
                            "dsemu: Vulkan device '{}' does not support DMA-BUF export; using copy",
                            vk.device_info().name
                        );
                    }
                    self.dmabuf = if ok { SharingState::On } else { SharingState::Off };
                }
                if self.dmabuf == SharingState::On {
                    let use_ring = screen.accepts_dmabuf_ring();
                    match vk.present_dmabuf_ring_transformed(
                        self.layout,
                        self.gap,
                        self.rotation,
                        swap,
                        |id| {
                            if use_ring {
                                screen.dmabuf_wait(id);
                            }
                        },
                    ) {
                        Ok(frame) => {
                            let pic = DmabufPicture {
                                fd: frame.fd,
                                size: frame.size,
                                offset: frame.offset,
                                stride: frame.stride,
                                drm_format: DRM_FORMAT_ABGR8888,
                                modifier: DRM_FORMAT_MOD_LINEAR,
                            };
                            let res = if use_ring {
                                screen.dmabuf_push(frame.id, pic)
                            } else {
                                screen.dmabuf(pic)
                            };
                            if let Err(why) = res {
                                eprintln!("dsemu: zero-copy DMA-BUF rejected ({why}); using copy");
                                if use_ring {
                                    screen.dmabuf_wait(0);
                                }
                                vk.stop_dmabuf();
                                self.dmabuf = SharingState::Off;
                            } else {
                                return Ok(());
                            }
                        }
                        Err(why) => {
                            eprintln!("dsemu: present_dmabuf failed ({why}); using copy");
                            if use_ring {
                                screen.dmabuf_wait(0);
                            }
                            vk.stop_dmabuf();
                            self.dmabuf = SharingState::Off;
                        }
                    }
                }
            }

            #[cfg(unix)]
            if let Some(gl) = screen.sharing() {
                if self.sharing == SharingState::Unknown {
                    let info = vk.device_info();
                    let ok = if !vk.supports_sharing() {
                        eprintln!(
                            "dsemu: Vulkan device '{}' does not support FD sharing",
                            info.name
                        );
                        false
                    } else {
                        let same = gl.accepts(info.device_uuid, info.driver_uuid);
                        if !same {
                            eprintln!(
                                "dsemu: Vulkan device '{}' UUID did not match OpenGL; using copy",
                                info.name
                            );
                        }
                        same
                    };
                    self.sharing = if ok { SharingState::On } else { SharingState::Off };
                }
                if self.sharing == SharingState::On {
                    match vk.present_shared_transformed(self.layout, self.gap, self.rotation, swap)
                    {
                        Ok(shared) => {
                            let import_res = if !shared.new_buffers.is_empty() {
                                let converted: Vec<SharedBuffer> = shared
                                    .new_buffers
                                    .into_iter()
                                    .map(|b| SharedBuffer {
                                        id: b.id,
                                        memory: b.memory,
                                        allocation: b.allocation,
                                        size: b.size,
                                        dedicated: b.dedicated,
                                        ready: b.ready,
                                        released: b.released,
                                    })
                                    .collect();
                                screen.share(converted)
                            } else {
                                Ok(())
                            };
                            match import_res.and_then(|()| {
                                screen.shared(SharedPicture {
                                    id: shared.id,
                                    size: shared.size,
                                    offset: shared.offset,
                                    stride: shared.stride,
                                })
                            }) {
                                Ok(()) => return Ok(()),
                                Err(why) => {
                                    eprintln!(
                                        "dsemu: zero-copy share rejected ({why}); using copy"
                                    );
                                    vk.stop_sharing();
                                    self.sharing = SharingState::Off;
                                }
                            }
                        }
                        Err(why) => {
                            eprintln!("dsemu: present_shared failed ({why}); using copy");
                            vk.stop_sharing();
                            self.sharing = SharingState::Off;
                        }
                    }
                }
            }

            let (w, h) = vk.output_dimensions_transformed(self.layout, self.gap, self.rotation);
            let into = screen.pixels(w, h);
            vk.present_pixels_transformed(self.layout, self.gap, self.rotation, swap, into)
                .map_err(|e| e.message)?;
            return Ok(());
        }

        let wants_packet = !self.gpu_software_only && screen.accepts_gpu_packet(DS3D_FORMAT);
        if wants_packet {
            let cfg = self.packet_config();
            let pkt = self.packet_gpu.get_or_insert_with(|| PacketGpuBackend::new(cfg));
            if pkt.has_frame() {
                let present = PresentLayout {
                    layout: self.layout,
                    gap: self.gap,
                    rotation: self.rotation,
                    swap_screens: swap,
                };
                let (w, h) = pkt.output_dimensions(present);
                if let Some(buf) = screen.gpu_packet(DS3D_FORMAT, (w, h)) {
                    pkt.write_packet(present, buf);
                    return Ok(());
                }
            }
        } else if self.packet_gpu.is_some() {
            self.packet_gpu = None;
        }

        let (w, h) = self.layout.dimensions_rotated(self.gap, self.rotation);
        let into = screen.pixels(w, h);
        self.nds.composite_rgba_transformed(self.layout, self.gap, self.rotation, swap, into);
        Ok(())
    }

    fn square(&self) -> f64 {
        let (w, h) = self.layout.dimensions_rotated(self.gap, self.rotation);
        f64::from(w) / f64::from(h)
    }

    fn sound(&self) -> &[i16] {
        self.nds.audio_samples()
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
            SETTING_ROTATION => self.rotation = rotation_from_setting(value),
            SETTING_SWAP_SCREENS => {
                self.swap_screens_setting = value != 0;
                self.swap_screens_hotkey = false;
            }
            SETTING_GAP => self.gap = gap_from_setting(value),
            SETTING_SCALE => {
                self.render_scale = scale_from_setting(value);
                self.apply_packet_config();
                #[cfg(not(target_family = "wasm"))]
                self.apply_vulkan_config();
            }
            SETTING_AA => {
                self.fxaa = value != 0;
                self.apply_packet_config();
                #[cfg(not(target_family = "wasm"))]
                self.apply_vulkan_config();
            }
            SETTING_TEX_FILTER => {
                self.tex_filter = packet_tex_filter_from_setting(value);
                self.apply_packet_config();
                #[cfg(not(target_family = "wasm"))]
                self.apply_vulkan_config();
            }
            _ => {}
        }
    }

    fn save_state(&mut self) -> Vec<u8> {
        self.nds.save_state()
    }

    fn load_state(&mut self, state: &[u8]) -> Result<(), String> {
        self.nds.load_state(state)?;
        if let Some(pkt) = self.packet_gpu.as_mut() {
            pkt.reset();
        }
        #[cfg(not(target_family = "wasm"))]
        {
            if let Some(vk) = self.vulkan.as_mut() {
                vk.reset();
            }
            if let Some(jit) = self.jit.as_mut() {
                jit.invalidate_all();
            }
        }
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
    forge_app::standalone::main(emulator())
}

/// Android entry point (`NativeActivity`).
#[cfg(all(target_os = "android", feature = "activity"))]
#[allow(unsafe_code, reason = "the activity finds the app by this name")]
#[unsafe(no_mangle)]
fn android_main(app: forge_app::standalone::AndroidApp) {
    forge_app::standalone::android_main(emulator(), app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_button_maps_to_a_distinct_ds_key_or_lid() {
        let mut seen = 0u32;
        for (at, btn) in BUTTONS.iter().enumerate().take(12) {
            let (mask, lid, mic, swap) = decode_buttons(1 << at);
            assert!(!lid && !mic && !swap);
            let cleared = 0x0FFF ^ mask;
            assert!(cleared.is_power_of_two() && (seen & cleared) == 0, "{}", btn.name);
            seen |= cleared;
        }
        assert_eq!(seen, 0x0FFF);
        let (mask, lid, mic, swap) = decode_buttons(1 << LID_BUTTON_INDEX);
        assert_eq!(mask, 0x0FFF);
        assert!(lid && !mic && !swap);
        let (mask, lid, mic, swap) = decode_buttons(1 << BLOW_MIC_BUTTON_INDEX);
        assert_eq!(mask, 0x0FFF);
        assert!(!lid && mic && !swap);
        let (mask, lid, mic, swap) = decode_buttons(1 << SWAP_SCREENS_BUTTON_INDEX);
        assert_eq!(mask, 0x0FFF);
        assert!(!lid && !mic && swap);
    }
}
