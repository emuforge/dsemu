//! Developer CLI for `dsemu` (lockstep verification, frame/state hashes, benchmarking).

#![forbid(unsafe_code)]

use std::fs;
use std::io::{self, Read};
use std::time::Instant;

use dsemu_core::Nds;
use dsemu_core::gpu::{SCREEN_HEIGHT, SCREEN_WIDTH, ScreenLayout};
use dsemu_jit::DsemuJit;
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

fn unwrap_state(file: &[u8]) -> Result<&[u8], String> {
    if let Some(rest) = file.strip_prefix(b"EMUFORG\x01") {
        if rest.len() < 16 || &rest[..4] != b"FILE" {
            return Err("invalid EMUFORG state header".into());
        }
        let body_len = u64::from_le_bytes(rest[8..16].try_into().unwrap()) as usize;
        let start = 16usize.checked_add(body_len).ok_or("state header overflow")?;
        if start > rest.len() {
            return Err("state header runs past EOF".into());
        }
        Ok(&rest[start..])
    } else {
        Ok(file)
    }
}

fn usage(prog: &str) -> String {
    format!(
        "Usage:\n  {prog} run <rom.nds|-> <frames> [dump_regs_frame] [ppm_prefix]\n  {prog} bench <rom.nds|-> <frames>\n  {prog} vk-bench <rom.nds|-> <frames> [scale] [layout] [filter] [fxaa] [ppm_out]\n  {prog} vk-compare <rom.nds|-> <frames> [scale] [ppm_prefix]\n  {prog} jit-compare <rom.nds|-> <frames> [ppm_prefix]\n  {prog} jit-bench <rom.nds|-> <frames> [vk|soft] [scale] [layout] [filter] [fxaa]\n  {prog} state-bench <rom.nds|-> <frames> <state_file> [vk|soft] [jit|interp] [hold-a|none] [ppm_out]"
    )
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let prog = args.first().map(String::as_str).unwrap_or("dsemu-dev");
    if matches!(args.get(1).map(String::as_str), Some("-h" | "--help" | "help")) {
        println!("{}", usage(prog));
        return;
    }
    if args.len() < 4 {
        eprintln!("{}", usage(prog));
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
        "jit-compare" => {
            let ppm_prefix = args.get(4).map(String::as_str);
            let mut jit = DsemuJit::new().expect("create DsemuJit");
            let mut nds_interp = Nds::new();
            nds_interp.load_rom(&rom, None).expect("load NDS ROM (interp)");

            let t0 = Instant::now();
            for _ in 0..frames {
                nds_interp.run_frame();
            }
            let interp_s = t0.elapsed().as_secs_f64();

            let t1 = Instant::now();
            for _ in 0..frames {
                nds.run_frame_with_backends(None, Some(&mut jit));
            }
            let jit_s = t1.elapsed().as_secs_f64();

            let (sw, sh) = ScreenLayout::Vertical.dimensions(0);
            let mut interp_rgba = vec![0u8; (sw * sh * 4) as usize];
            let mut jit_rgba = vec![0u8; (sw * sh * 4) as usize];
            nds_interp.composite_rgba(ScreenLayout::Vertical, 0, &mut interp_rgba);
            nds.composite_rgba(ScreenLayout::Vertical, 0, &mut jit_rgba);

            let mut exact = 0usize;
            let mut sum_abs = 0u64;
            let mut max_diff = 0u8;
            let total_px = (sw * sh) as usize;
            for (a, b) in
                interp_rgba.as_chunks::<4>().0.iter().zip(jit_rgba.as_chunks::<4>().0.iter())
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
            let st = jit.stats();
            println!(
                "JIT parity @ frame {frames}: exact={exact}/{total_px} ({:.2}%), mean_diff={mean:.3}, max_diff={max_diff}",
                100.0 * exact as f64 / total_px as f64
            );
            println!(
                "  Speed: Interp {:.1} fps ({interp_s:.3}s) vs JIT {:.1} fps ({jit_s:.3}s) -> {:.2}x",
                frames as f64 / interp_s,
                frames as f64 / jit_s,
                interp_s / jit_s
            );
            println!(
                "  JIT stats: arm9_blocks={} arm7_blocks={} arm9_runs={} arm7_runs={} code_kb={}",
                st.arm9_blocks_compiled,
                st.arm7_blocks_compiled,
                st.arm9_block_runs,
                st.arm7_block_runs,
                st.code_bytes / 1024
            );
            println!(
                "  End PCs: Interp A9={:08X} A7={:08X} | JIT A9={:08X} A7={:08X}",
                nds_interp.arm9.state.r[15],
                nds_interp.arm7.state.r[15],
                nds.arm9.state.r[15],
                nds.arm7.state.r[15],
            );
            if let Some(prefix) = ppm_prefix {
                write_ppm_rgba8(&format!("{prefix}_interp.ppm"), sw, sh, &interp_rgba)
                    .expect("write interp PPM");
                write_ppm_rgba8(&format!("{prefix}_jit.ppm"), sw, sh, &jit_rgba)
                    .expect("write jit PPM");
            }
        }
        "jit-bench" => {
            let mode = args.get(4).map(String::as_str).unwrap_or("vk");
            let scale: u32 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(2);
            let layout = args.get(6).map(|s| parse_layout(s)).unwrap_or(ScreenLayout::Vertical);
            let filter = args.get(7).map(|s| parse_filter(s)).unwrap_or(TextureFilter::Nearest);
            let fxaa = args.get(8).is_some_and(|s| s == "fxaa");

            let mut jit = DsemuJit::new().expect("create DsemuJit");
            if mode == "vk" {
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
                let mut steady_start = None;
                let warmup = if frames > 300 { 300 } else { 0 };
                for f in 0..frames {
                    if f == warmup && warmup > 0 {
                        steady_start = Some(Instant::now());
                    }
                    nds.run_frame_with_backends(Some(&mut vk), Some(&mut jit));
                    vk.present_pixels(layout, 0, &mut pixels).expect("present_pixels");
                }
                let elapsed = start.elapsed().as_secs_f64();
                let st = jit.stats();
                let steady_msg = if let Some(ss) = steady_start {
                    let se = ss.elapsed().as_secs_f64();
                    format!(", steady={:.1} fps", (frames - warmup) as f64 / se)
                } else {
                    String::new()
                };
                println!(
                    "JIT+Vulkan ({dev_name}, {scale}x, {out_w}x{out_h}, {filter:?}, fxaa={fxaa}): {frames} frames in {elapsed:.3}s ({:.1} fps{steady_msg}) [a9_blk={}, a7_blk={}, code={} KB]",
                    frames as f64 / elapsed,
                    st.arm9_blocks_compiled,
                    st.arm7_blocks_compiled,
                    st.code_bytes / 1024
                );
            } else {
                let start = Instant::now();
                let mut steady_start = None;
                let warmup = if frames > 300 { 300 } else { 0 };
                for f in 0..frames {
                    if f == warmup && warmup > 0 {
                        steady_start = Some(Instant::now());
                    }
                    nds.run_frame_with_backends(None, Some(&mut jit));
                }
                let elapsed = start.elapsed().as_secs_f64();
                let st = jit.stats();
                let steady_msg = if let Some(ss) = steady_start {
                    let se = ss.elapsed().as_secs_f64();
                    format!(", steady={:.1} fps", (frames - warmup) as f64 / se)
                } else {
                    String::new()
                };
                println!(
                    "JIT+Soft: {frames} frames in {elapsed:.3}s ({:.1} fps{steady_msg}) [a9_blk={}, a7_blk={}, code={} KB]",
                    frames as f64 / elapsed,
                    st.arm9_blocks_compiled,
                    st.arm7_blocks_compiled,
                    st.code_bytes / 1024
                );
            }
        }
        "state-bench" => {
            let state_path = args.get(4).expect("state path");
            let gpu_mode = args.get(5).map(String::as_str).unwrap_or("vk");
            let cpu_mode = args.get(6).map(String::as_str).unwrap_or("jit");
            let input_mode = args.get(7).map(String::as_str).unwrap_or("hold-a");
            let ppm_out = args.get(8).map(String::as_str);

            let raw_state = fs::read(state_path).expect("read savestate");
            let state = unwrap_state(&raw_state).expect("unwrap savestate");
            nds.load_state(state).expect("load savestate");
            let key_mask: u32 = if input_mode == "hold-a" { 0x0FFE } else { 0x0FFF };
            nds.set_keys(key_mask);

            let mut vk = if gpu_mode == "vk" {
                let devices = dsemu_vulkan::enumerate_devices().expect("enumerate Vulkan devices");
                let best = dsemu_vulkan::best_hardware_device(&devices).map(|d| d.name.as_str());
                Some(
                    VulkanRenderer::new(
                        best,
                        VulkanConfig {
                            render_scale: 2,
                            tex_filter: TextureFilter::Nearest,
                            fxaa: false,
                        },
                    )
                    .expect("open VulkanRenderer"),
                )
            } else {
                None
            };
            let mut jit = if cpu_mode == "jit" {
                Some(DsemuJit::new().expect("create DsemuJit"))
            } else {
                None
            };

            let warmup = if frames >= 600 {
                frames / 2
            } else if frames > 120 {
                120
            } else {
                0
            };
            let start = Instant::now();
            let mut steady_start = None;
            let mut steady_start_blks = 0u64;
            for f in 0..frames {
                if f == warmup && warmup > 0 {
                    steady_start = Some(Instant::now());
                    if let Some(ref j) = jit {
                        let st = j.stats();
                        steady_start_blks = st.arm9_blocks_compiled + st.arm7_blocks_compiled;
                    }
                }
                nds.set_keys(key_mask);
                let hw = vk.as_mut().map(|v| v as &mut dyn dsemu_core::gpu::hw::HwGraphicsBackend);
                let jb = jit.as_mut().map(|j| j as &mut dyn dsemu_core::arm::CpuJitBackend);
                nds.run_frame_with_backends(hw, jb);
            }
            let elapsed = start.elapsed().as_secs_f64();
            let steady_fps =
                steady_start.map(|ss| (frames - warmup) as f64 / ss.elapsed().as_secs_f64());
            let total_fps = frames as f64 / elapsed;
            let est_cpu_pct = 60.0 / steady_fps.unwrap_or(total_fps) * 100.0;
            let jit_info = if let Some(ref j) = jit {
                let st = j.stats();
                let steady_blks =
                    (st.arm9_blocks_compiled + st.arm7_blocks_compiled) - steady_start_blks;
                format!(
                    " [a9_blk={}, a7_blk={}, steady_new_blk={}, inval={}, code={} KB]",
                    st.arm9_blocks_compiled,
                    st.arm7_blocks_compiled,
                    steady_blks,
                    st.blocks_invalidated,
                    st.code_bytes / 1024
                )
            } else {
                String::new()
            };
            println!(
                "state-bench ({gpu_mode}+{cpu_mode}, {input_mode}): {frames} frames in {elapsed:.3}s ({total_fps:.1} fps, steady={:.1} fps, ~{est_cpu_pct:.1}% of 1 core @ 60fps){jit_info}",
                steady_fps.unwrap_or(total_fps)
            );
            if let Some(p) = ppm_out {
                if let Some(ref mut v) = vk {
                    let (w, h) = v.output_dimensions(ScreenLayout::Vertical, 0);
                    let mut px = vec![0u8; (w * h * 4) as usize];
                    v.present_pixels(ScreenLayout::Vertical, 0, &mut px).expect("present_pixels");
                    write_ppm_rgba8(p, w, h, &px).expect("write PPM");
                } else {
                    let (w, h) = ScreenLayout::Vertical.dimensions(0);
                    let mut px = vec![0u8; (w * h * 4) as usize];
                    nds.composite_rgba(ScreenLayout::Vertical, 0, &mut px);
                    write_ppm_rgba8(p, w, h, &px).expect("write PPM");
                }
            }
        }
        _ => {
            eprintln!("Unknown subcommand: {cmd}");
            std::process::exit(1);
        }
    }
}
