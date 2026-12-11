//! Developer CLI for `dsemu` (lockstep verification, frame/state hashes, benchmarking).

#![forbid(unsafe_code)]

use std::fs;
use std::io::{self, Read};
use std::time::Instant;

use dsemu_core::Nds;
use dsemu_core::gpu::{SCREEN_HEIGHT, SCREEN_WIDTH, ScreenLayout};
use dsemu_vulkan::{TextureFilter, VulkanConfig, VulkanRenderer};

fn fnv1a_bytes(data: &[u8]) -> u64 {
    let mut h: u64 = 14_695_981_039_346_656_037;
    for &b in data {
        h ^= u64::from(b);
        h = h.wrapping_mul(1_099_511_628_211);
    }
    h
}

fn fnv1a_fb_rgba(fb: &[u32]) -> u64 {
    let mut h: u64 = 14_695_981_039_346_656_037;
    for &p in fb {
        for b in p.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(1_099_511_628_211);
        }
    }
    h
}

fn write_ppm(path: &str, fb: &[u32]) -> io::Result<()> {
    let mut out = Vec::with_capacity(32 + SCREEN_WIDTH * SCREEN_HEIGHT * 3);
    out.extend_from_slice(format!("P6\n{SCREEN_WIDTH} {SCREEN_HEIGHT}\n255\n").as_bytes());
    for &p in fb {
        let [r, g, b, _] = p.to_le_bytes();
        out.push(r);
        out.push(g);
        out.push(b);
    }
    fs::write(path, out)
}

fn write_ppm_rgba8(path: &str, w: u32, h: u32, rgba: &[u8]) -> io::Result<()> {
    let mut out = Vec::with_capacity(32 + (w as usize) * (h as usize) * 3);
    out.extend_from_slice(format!("P6\n{w} {h}\n255\n").as_bytes());
    for chunk in rgba.as_chunks::<4>().0 {
        out.push(chunk[0]);
        out.push(chunk[1]);
        out.push(chunk[2]);
    }
    fs::write(path, out)
}

fn parse_layout(s: &str) -> ScreenLayout {
    match s {
        "horizontal" => ScreenLayout::Horizontal,
        "hybrid-top" => ScreenLayout::HybridTop,
        "hybrid-bottom" => ScreenLayout::HybridBottom,
        "top" => ScreenLayout::TopOnly,
        "bottom" => ScreenLayout::BottomOnly,
        _ => ScreenLayout::Vertical,
    }
}

fn parse_filter(s: &str) -> TextureFilter {
    match s {
        "bilinear" => TextureFilter::Bilinear,
        "aniso4" => TextureFilter::Anisotropic4x,
        "aniso16" => TextureFilter::Anisotropic16x,
        _ => TextureFilter::Nearest,
    }
}

fn read_rom(path: &str) -> io::Result<Vec<u8>> {
    if path == "-" {
        let mut buf = Vec::new();
        io::stdin().read_to_end(&mut buf)?;
        Ok(buf)
    } else {
        fs::read(path)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!(
            "Usage:\n  {} run <rom.nds|-> <frames> [dump_regs_frame] [ppm_prefix]\n  {} bench <rom.nds|-> <frames>",
            args[0], args[0]
        );
        std::process::exit(1);
    }

    let cmd = args[1].as_str();
    let path = args[2].as_str();
    let frames: usize = args[3].parse().expect("valid frame count");
    let dump_frame: isize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(-1);
    let ppm_prefix = args.get(5).map(String::as_str);

    let rom = read_rom(path).expect("read ROM");
    let mut nds = Nds::new();
    nds.load_rom(&rom, None).expect("load NDS ROM");

    match cmd {
        "run" => {
            if dump_frame == 0 {
                println!(
                    "F=0 A9PC={:08X} A7PC={:08X} MRAM={:016X}",
                    nds.arm9.state.r[15],
                    nds.arm7.state.r[15],
                    fnv1a_bytes(&nds.bus.main_ram[..])
                );
            }
            for f in 1..=frames {
                nds.run_frame();
                let aud = nds.audio_samples().len() / 2;
                let mram_h = fnv1a_bytes(&nds.bus.main_ram[..]);
                let top_h = fnv1a_fb_rgba(&nds.framebuffer_top()[..]);
                let bot_h = fnv1a_fb_rgba(&nds.framebuffer_bottom()[..]);

                println!(
                    "F={f} A9PC={:08X} A7PC={:08X} A9TS={} A7TS={} MRAM={mram_h:016X} TOP={top_h:016X} BOT={bot_h:016X} AUD={aud}",
                    nds.arm9.state.r[15],
                    nds.arm7.state.r[15],
                    nds.bus.cpu_timestamp[0],
                    nds.bus.cpu_timestamp[1],
                );

                if f as isize == dump_frame {
                    let a9 = &nds.arm9.state;
                    let a7 = &nds.arm7.state;
                    println!(
                        "  A9 R0-7: {:08X} {:08X} {:08X} {:08X} {:08X} {:08X} {:08X} {:08X}",
                        a9.r[0], a9.r[1], a9.r[2], a9.r[3], a9.r[4], a9.r[5], a9.r[6], a9.r[7]
                    );
                    println!(
                        "  A9 R8-15: {:08X} {:08X} {:08X} {:08X} {:08X} {:08X} {:08X} {:08X} CPSR={:08X}",
                        a9.r[8],
                        a9.r[9],
                        a9.r[10],
                        a9.r[11],
                        a9.r[12],
                        a9.r[13],
                        a9.r[14],
                        a9.r[15],
                        a9.cpsr
                    );
                    println!(
                        "  A7 R0-7: {:08X} {:08X} {:08X} {:08X} {:08X} {:08X} {:08X} {:08X}",
                        a7.r[0], a7.r[1], a7.r[2], a7.r[3], a7.r[4], a7.r[5], a7.r[6], a7.r[7]
                    );
                    println!(
                        "  A7 R8-15: {:08X} {:08X} {:08X} {:08X} {:08X} {:08X} {:08X} {:08X} CPSR={:08X}",
                        a7.r[8],
                        a7.r[9],
                        a7.r[10],
                        a7.r[11],
                        a7.r[12],
                        a7.r[13],
                        a7.r[14],
                        a7.r[15],
                        a7.cpsr
                    );
                    println!(
                        "  IRQ9 IME={} IE={:08X} IF={:08X} | IRQ7 IME={} IE={:08X} IF={:08X} | DISPCNT A={:08X} B={:08X}",
                        nds.bus.ime[0],
                        nds.bus.ie[0],
                        nds.bus.if_reg[0],
                        nds.bus.ime[1],
                        nds.bus.ie[1],
                        nds.bus.if_reg[1],
                        nds.bus.gpu.gpu2d_a.disp_cnt,
                        nds.bus.gpu.gpu2d_b.disp_cnt,
                    );
                }

                if let Some(prefix) = ppm_prefix
                    && f == frames
                {
                    let _ = write_ppm(&format!("{prefix}_top.ppm"), nds.framebuffer_top());
                    let _ = write_ppm(&format!("{prefix}_bot.ppm"), nds.framebuffer_bottom());
                }
            }
        }
        "bench" => {
            let start = Instant::now();
            for _ in 0..frames {
                nds.run_frame();
            }
            let elapsed = start.elapsed().as_secs_f64();
            let fps = frames as f64 / elapsed;
            println!("{frames} frames in {elapsed:.3}s ({fps:.1} fps)");
        }
        "vk-bench" => {
            let scale: u32 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(2);
            let layout = args.get(5).map(|s| parse_layout(s)).unwrap_or(ScreenLayout::Vertical);
            let filter = args.get(6).map(|s| parse_filter(s)).unwrap_or(TextureFilter::Nearest);
            let fxaa = args.get(7).is_some_and(|s| s == "fxaa");
            let ppm_out = args.get(8).map(String::as_str);

            let devices = dsemu_vulkan::enumerate_devices().expect("enumerate Vulkan devices");
            let best = dsemu_vulkan::best_hardware_device(&devices).map(|d| d.name.as_str());
            let mut vk = VulkanRenderer::new(
                best,
                VulkanConfig { render_scale: scale, tex_filter: filter, fxaa },
            )
            .expect("open VulkanRenderer");
            let dev_name = vk.device_info().name.clone();
            let (out_w, out_h) = vk.output_dimensions(layout, 0);
            let mut pixels = vec![0u8; (out_w * out_h * 4) as usize];

            let start = Instant::now();
            for _ in 0..frames {
                nds.run_frame_with_hw(&mut vk);
                vk.present_pixels(layout, 0, &mut pixels).expect("present_pixels");
            }
            let elapsed = start.elapsed().as_secs_f64();
            let fps = frames as f64 / elapsed;
            println!(
                "Vulkan ({dev_name}, {scale}x, {out_w}x{out_h}, {filter:?}, fxaa={fxaa}): {frames} frames in {elapsed:.3}s ({fps:.1} fps)"
            );
            if let Some(p) = ppm_out {
                write_ppm_rgba8(p, out_w, out_h, &pixels).expect("write Vulkan PPM");
            }
        }
        "vk-compare" => {
            let scale: u32 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(1);
            let ppm_prefix = args.get(5).map(String::as_str);

            let devices = dsemu_vulkan::enumerate_devices().expect("enumerate Vulkan devices");
            let best = dsemu_vulkan::best_hardware_device(&devices).map(|d| d.name.as_str());
            let mut vk = VulkanRenderer::new(
                best,
                VulkanConfig {
                    render_scale: scale,
                    tex_filter: TextureFilter::Nearest,
                    fxaa: false,
                },
            )
            .expect("open VulkanRenderer");

            let mut nds_soft = Nds::new();
            nds_soft.load_rom(&rom, None).expect("load NDS ROM (soft)");

            for _ in 0..frames {
                nds_soft.run_frame();
                nds.run_frame_with_hw(&mut vk);
            }
            assert!(vk.take_error().is_none(), "Vulkan runtime error during vk-compare");

            let (w, h) = vk.output_dimensions(ScreenLayout::Vertical, 0);
            let mut vk_rgba = vec![0u8; (w * h * 4) as usize];
            vk.present_pixels(ScreenLayout::Vertical, 0, &mut vk_rgba).expect("present_pixels");

            let (sw, sh) = ScreenLayout::Vertical.dimensions(0);
            let mut soft_rgba = vec![0u8; (sw * sh * 4) as usize];
            nds_soft.composite_rgba(ScreenLayout::Vertical, 0, &mut soft_rgba);

            if scale == 1 {
                let mut exact = 0usize;
                let mut sum_abs = 0u64;
                let mut max_diff = 0u8;
                let total_px = (sw * sh) as usize;
                for (a, b) in
                    soft_rgba.as_chunks::<4>().0.iter().zip(vk_rgba.as_chunks::<4>().0.iter())
                {
                    let dr = a[0].abs_diff(b[0]);
                    let dg = a[1].abs_diff(b[1]);
                    let db = a[2].abs_diff(b[2]);
                    let m = dr.max(dg).max(db);
                    if m == 0 {
                        exact += 1;
                    }
                    if m > max_diff {
                        max_diff = m;
                    }
                    sum_abs += u64::from(dr) + u64::from(dg) + u64::from(db);
                }
                let mean = sum_abs as f64 / (total_px as f64 * 3.0);
                println!(
                    "1x parity @ frame {frames}: exact={exact}/{total_px} ({:.2}%), mean_channel_diff={mean:.3}, max_diff={max_diff}",
                    100.0 * exact as f64 / total_px as f64
                );
            } else {
                println!("Rendered {frames} frames at {scale}x ({w}x{h})");
            }

            if let Some(prefix) = ppm_prefix {
                write_ppm_rgba8(&format!("{prefix}_soft.ppm"), sw, sh, &soft_rgba)
                    .expect("write soft PPM");
                write_ppm_rgba8(&format!("{prefix}_vk.ppm"), w, h, &vk_rgba).expect("write vk PPM");
            }
        }
        _ => {
            eprintln!("Unknown subcommand: {cmd}");
            std::process::exit(1);
        }
    }
}
