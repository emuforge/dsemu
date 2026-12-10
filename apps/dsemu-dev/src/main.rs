//! Developer CLI for `dsemu` (lockstep verification, frame/state hashes, benchmarking).

#![forbid(unsafe_code)]

use std::fs;
use std::io::{self, Read};
use std::time::Instant;

use dsemu_core::Nds;
use dsemu_core::gpu::{SCREEN_HEIGHT, SCREEN_WIDTH};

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
        _ => {
            eprintln!("Unknown subcommand: {cmd}");
            std::process::exit(1);
        }
    }
}
