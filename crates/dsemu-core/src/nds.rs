//! Top-level Nintendo DS (NTR) console combining ARM946E-S, ARM7TDMI, and the NTR Bus.
//!
//! Ported from melonDS `NDS.cpp` (`Reset`, `SetupDirectBoot`, `RunFrame`) (GPL-3.0-or-later).

use crate::Settings;
use crate::arm::{Arm7, Arm9, ArmBus, ArmCore, CpuJitBackend};
use crate::bus::{
    Bus, CPU_STOP_DMA7, CPU_STOP_DMA9, CPU_STOP_GX_STALL, CPU_STOP_SLEEP, CPU_STOP_WAKEUP,
};
use crate::cart::Cartridge;
use crate::gpu::hw::HwGraphicsBackend;
use crate::gpu::{FRAME_CYCLES, SCREEN_PIXELS, ScreenLayout, ScreenRotation};
use crate::spi::FirmwareProfile;

/// Complete Nintendo DS (NTR) console instance.
#[derive(Clone)]
pub struct Nds {
    /// ARM946E-S main processor (67.027964 MHz).
    pub arm9: Arm9,
    /// ARM7TDMI coprocessor (33.513982 MHz).
    pub arm7: Arm7,
    /// System bus, memory regions, scheduler, GPU, SPU, SPI, RTC, and Slot-1 cart.
    pub bus: Bus,
    /// Emulator configuration settings.
    pub settings: Settings,
}

impl Default for Nds {
    fn default() -> Self {
        Self::new()
    }
}

impl Nds {
    /// Allocates and resets a new Nintendo DS (NTR) console.
    #[must_use]
    pub fn new() -> Self {
        let mut nds = Self {
            arm9: Arm9::new(),
            arm7: Arm7::new(),
            bus: Bus::new(),
            settings: Settings::default(),
        };
        nds.reset();
        nds
    }

    /// Synchronizes any pending ARM9 bus timing updates into `Arm9::mem_timings`.
    #[inline]
    fn sync_arm9_timings(&mut self) {
        if let Some((start, end)) = self.bus.arm9_timings_dirty.take() {
            self.arm9.update_region_timings(&self.bus, start, end);
        }
    }

    /// Resets the console to initial hardware state (does not eject an inserted cartridge).
    pub fn reset(&mut self) {
        self.arm9.cp15_reset(&self.bus);
        self.bus.reset();
        self.bus.rtc.set_date_time(2000, 1, 1, 0, 0, 0);
        self.sync_arm9_timings();
        self.arm9.reset(&mut self.bus);
        self.arm7.reset(&mut self.bus);
    }

    /// Loads an `.nds` ROM (with optional initial save bytes), resets, and performs NTR direct boot.
    pub fn load_rom(&mut self, rom: &[u8], initial_save: Option<&[u8]>) -> Result<(), String> {
        let cart = Cartridge::from_rom(rom, initial_save)
            .ok_or_else(|| "invalid or unsupported Nintendo DS ROM image".to_string())?;
        self.bus.insert_cart(cart);
        self.reset();
        self.setup_direct_boot()?;
        Ok(())
    }

    /// Performs melonDS-compatible NTR direct boot into the currently inserted cartridge.
    pub fn setup_direct_boot(&mut self) -> Result<(), String> {
        let (
            header,
            cart_id,
            arm9_rom_offset,
            arm9_ram_address,
            arm9_size,
            arm9_entry,
            arm7_rom_offset,
            arm7_ram_address,
            arm7_size,
            arm7_entry,
        ) = {
            let cart = self
                .bus
                .cart_slot
                .cart
                .as_ref()
                .ok_or_else(|| "no cartridge inserted for direct boot".to_string())?;
            let h = cart.header.clone();
            (
                h.clone(),
                cart.chip_id,
                h.arm9_rom_offset,
                h.arm9_ram_address,
                h.arm9_size,
                h.arm9_entry_address,
                h.arm7_rom_offset,
                h.arm7_ram_address,
                h.arm7_size,
                h.arm7_entry_address,
            )
        };

        self.bus.map_shared_wram(3);

        // Copy Nintendo logo (ROM 0xC0..0x15C) into ARM9 FreeBIOS at 0x20..0xBC,
        // and copy 0x170-byte ROM header into Main RAM at 0x027FFE00.
        let header_copy: Vec<u8> = {
            let rom = &self.bus.cart_slot.cart.as_ref().unwrap().rom;
            rom[..0x170].to_vec()
        };
        self.bus.arm9_bios[0x20..0xBC].copy_from_slice(&header_copy[0xC0..0x15C]);
        for i in (0..0x170).step_by(4) {
            let word = u32::from_le_bytes([
                header_copy[i],
                header_copy[i + 1],
                header_copy[i + 2],
                header_copy[i + 3],
            ]);
            self.bus.arm9_write32(0x027F_FE00 + i as u32, word);
        }

        // Write cart IDs, header/secure-area CRCs, and firmware boot markers.
        self.bus.arm9_write32(0x027F_F800, cart_id);
        self.bus.arm9_write32(0x027F_F804, cart_id);
        self.bus.arm9_write16(0x027F_F808, header.header_crc);
        self.bus.arm9_write16(0x027F_F80A, header.secure_area_crc);
        self.bus.arm9_write16(0x027F_F850, 0x5835);

        self.bus.arm9_write32(0x027F_FC00, cart_id);
        self.bus.arm9_write32(0x027F_FC04, cart_id);
        self.bus.arm9_write16(0x027F_FC08, header.header_crc);
        self.bus.arm9_write16(0x027F_FC0A, header.secure_area_crc);
        self.bus.arm9_write16(0x027F_FC10, 0x5835);
        self.bus.arm9_write16(0x027F_FC30, 0xFFFF);
        self.bus.arm9_write16(0x027F_FC40, 0x0001);

        // Decrypt and load ARM9 secure area (0x800 bytes) if ARM9 binary starts in 0x4000..0x8000.
        let mut arm9_start = 0u32;
        if (0x4000..0x8000).contains(&arm9_rom_offset) {
            let mut secure = [0u8; 0x800];
            self.bus.cart_slot.decrypt_secure_area(&mut secure);
            for i in (0..0x800usize).step_by(4) {
                let w =
                    u32::from_le_bytes([secure[i], secure[i + 1], secure[i + 2], secure[i + 3]]);
                self.bus.arm9_write32(arm9_ram_address.wrapping_add(i as u32), w);
                arm9_start += 4;
            }
        }

        // Load remaining ARM9 binary and full ARM7 binary.
        let (arm9_tail, arm7_bin) = {
            let rom = &self.bus.cart_slot.cart.as_ref().unwrap().rom;
            let a9_off = (arm9_rom_offset + arm9_start) as usize;
            let a9_end = (arm9_rom_offset + arm9_size) as usize;
            let a7_off = arm7_rom_offset as usize;
            let a7_end = (arm7_rom_offset + arm7_size) as usize;
            (
                rom[a9_off..a9_end.min(rom.len())].to_vec(),
                rom[a7_off..a7_end.min(rom.len())].to_vec(),
            )
        };
        for i in (0..arm9_tail.len()).step_by(4) {
            let mut b = [0u8; 4];
            let rem = (arm9_tail.len() - i).min(4);
            b[..rem].copy_from_slice(&arm9_tail[i..i + rem]);
            self.bus.arm9_write32(
                arm9_ram_address.wrapping_add(arm9_start).wrapping_add(i as u32),
                u32::from_le_bytes(b),
            );
        }
        for i in (0..arm7_bin.len()).step_by(4) {
            let mut b = [0u8; 4];
            let rem = (arm7_bin.len() - i).min(4);
            b[..rem].copy_from_slice(&arm7_bin[i..i + rem]);
            self.bus.arm7_write32(
                arm7_ram_address.wrapping_add(i as u32),
                u32::from_le_bytes(b),
                0,
            );
        }

        self.bus.arm7_bios_prot = 0x1204;

        // Write SPI firmware direct-boot structures into Main RAM.
        let (user_off, data_gfx_crc, gui_wifi_crc) =
            self.bus.spi.firmware_mem.firmware.direct_boot_header_fields();
        let mut user_data = [0u8; 0x70];
        user_data
            .copy_from_slice(&self.bus.spi.firmware_mem.firmware.effective_user_data()[..0x70]);

        self.bus.arm9_write32(0x027F_F864, 0);
        self.bus.arm9_write32(0x027F_F868, user_off);
        self.bus.arm9_write16(0x027F_F874, data_gfx_crc);
        self.bus.arm9_write16(0x027F_F876, gui_wifi_crc);
        for i in (0..0x70).step_by(4) {
            let w = u32::from_le_bytes([
                user_data[i],
                user_data[i + 1],
                user_data[i + 2],
                user_data[i + 3],
            ]);
            self.bus.arm9_write32(0x027F_FC80 + i as u32, w);
        }

        // Configure ARM9 CP15 / Protection Unit / ITCM / DTCM identically to firmware boot.
        const CP15_INIT: [(u32, u32); 24] = [
            (0x100, 0x0005_2078),
            (0x200, 0x0000_0042),
            (0x201, 0x0000_0042),
            (0x300, 0x0000_0002),
            (0x502, 0x1511_1011),
            (0x503, 0x0510_0011),
            (0x600, 0x0400_0033),
            (0x601, 0x0400_0033),
            (0x610, 0x0200_002B),
            (0x611, 0x0200_002B),
            (0x620, 0x0000_0000),
            (0x621, 0x0000_0000),
            (0x630, 0x0800_0035),
            (0x631, 0x0800_0035),
            (0x640, 0x0300_001B),
            (0x641, 0x0300_001B),
            (0x650, 0x0000_0000),
            (0x651, 0x0000_0000),
            (0x660, 0xFFFF_001D),
            (0x661, 0xFFFF_001D),
            (0x670, 0x027F_F017),
            (0x671, 0x027F_F017),
            (0x910, 0x0300_000A),
            (0x911, 0x0000_0020),
        ];
        for (id, val) in CP15_INIT {
            self.arm9.cp15_write(&self.bus, id, val);
        }

        self.bus.cart_slot.setup_direct_boot();

        self.arm9.state.r[12] = arm9_entry;
        self.arm9.state.r[13] = 0x0300_2F7C;
        self.arm9.state.r[14] = arm9_entry;
        self.arm9.state.r_irq[0] = 0x0300_3F80;
        self.arm9.state.r_svc[0] = 0x0300_3FC0;

        self.arm7.state.r[12] = arm7_entry;
        self.arm7.state.r[13] = 0x0380_FD80;
        self.arm7.state.r[14] = arm7_entry;
        self.arm7.state.r_irq[0] = 0x0380_FF80;
        self.arm7.state.r_svc[0] = 0x0380_FFC0;

        self.arm9.jump_to(&mut self.bus, arm9_entry, false);
        self.arm7.jump_to(&mut self.bus, arm7_entry, false);

        self.bus.set_ex_mem_cnt(0, 0xE880, 0xFFFF);
        self.bus.set_ex_mem_cnt(1, 0x0080, 0x00FF);
        self.sync_arm9_timings();

        self.bus.post_flag9 = 0x01;
        self.bus.post_flag7 = 0x01;

        self.bus.power_control9 = 0x820F;
        self.bus.gpu.set_power_cnt(u32::from(self.bus.power_control9));

        self.bus.power_control7 = 0x0001;
        self.bus.spu.set_power_cnt(1);
        let _ = self.bus.wifi.set_power_cnt(0, &mut self.bus.scheduler, 0);

        self.bus.rcnt = 0x8000;

        self.bus.cart_slot.write_spi_cnt(0, 0x8000, 0xFFFF);
        self.bus.cart_slot.write_spi_cnt(1, 0x8000, 0xFFFF);

        self.bus.spu.set_bias(0x200);
        self.bus.set_wifi_wait_cnt(0x0030);
        self.bus.code_epoch = self.bus.code_epoch.wrapping_add(1);

        Ok(())
    }

    /// Executes one complete video frame (typically 263 scanlines / 560,190 33 MHz cycles)
    /// using the built-in software 2D/3D renderer and interpreter. Returns the number of scanlines rendered.
    pub fn run_frame(&mut self) -> u32 {
        self.run_frame_inner(None, None)
    }

    /// Executes one complete video frame using a pluggable hardware graphics backend
    /// (such as `dsemu-vulkan`). Returns the number of scanlines rendered.
    pub fn run_frame_with_hw(&mut self, hw: &mut dyn HwGraphicsBackend) -> u32 {
        self.run_frame_inner(Some(hw), None)
    }

    /// Executes one complete video frame with optional pluggable hardware graphics and JIT CPU backends.
    pub fn run_frame_with_backends<'a, 'b>(
        &mut self,
        hw: Option<&mut (dyn HwGraphicsBackend + 'a)>,
        jit: Option<&mut (dyn CpuJitBackend + 'b)>,
    ) -> u32 {
        self.run_frame_inner(hw, jit)
    }

    fn run_frame_inner<'a, 'b>(
        &mut self,
        mut hw: Option<&mut (dyn HwGraphicsBackend + 'a)>,
        mut jit: Option<&mut (dyn CpuJitBackend + 'b)>,
    ) -> u32 {
        let jit_on = jit.is_some();
        self.bus.jit_active = jit_on;
        self.arm9.jit_active = jit_on;
        self.arm7.jit_active = jit_on;
        self.bus.spu.clear_output();
        self.bus.frame_start_timestamp = self.bus.scheduler.sys_timestamp;
        self.bus.gpu.total_scanlines = 0;
        self.bus.lag_frame_flag = true;

        while self.bus.running {
            let frame_target = self.bus.scheduler.sys_timestamp + FRAME_CYCLES as u64;

            if (self.bus.cpu_stop & CPU_STOP_SLEEP) != 0 {
                while self.bus.running && self.bus.scheduler.sys_timestamp < frame_target {
                    let target = self.bus.scheduler.next_target_sleep().min(frame_target);
                    self.bus.cpu_timestamp[0] = target << 1;
                    self.bus.cpu_timestamp[1] = target;
                    self.bus.timers.timestamp[0] = target;
                    self.bus.timers.timestamp[1] = target;
                    self.bus.gpu.gpu3d.timestamp = target;
                    self.bus.run_system_sleep(target);
                    if (self.bus.cpu_stop & CPU_STOP_SLEEP) == 0 {
                        break;
                    }
                }
                if self.bus.scheduler.sys_timestamp >= frame_target {
                    self.bus.gpu.total_scanlines = 263;
                }
            } else {
                if (self.bus.cpu_stop & CPU_STOP_WAKEUP) == 0 {
                    let has_fifo_dma = self.bus.dmas_in_mode(0, 0x04);
                    let act = self.bus.gpu.start_frame_with_hw(
                        self.bus.power_control9,
                        has_fifo_dma,
                        hw.as_deref_mut(),
                    );
                    self.bus.apply_gpu_action(act);
                }
                self.bus.cpu_stop &= !CPU_STOP_WAKEUP;

                while self.bus.running && self.bus.gpu.total_scanlines == 0 {
                    let mut target = self.bus.scheduler.next_target();
                    self.bus.cpu_target[0] = target << 1;
                    self.bus.cur_cpu = 0;

                    if (self.bus.cpu_stop & CPU_STOP_GX_STALL) != 0 {
                        let cyc = self.bus.gpu.gpu3d.cycles_to_run_for() as u64;
                        self.bus.cpu_timestamp[0] = self.bus.cpu_target[0]
                            .min(self.bus.cpu_timestamp[0].wrapping_add(cyc << 1));
                    } else if (self.bus.cpu_stop & CPU_STOP_DMA9) != 0 {
                        self.bus.run_dma9(0);
                        if (self.bus.cpu_stop & CPU_STOP_GX_STALL) == 0 {
                            self.bus.run_dma9(1);
                        }
                        if (self.bus.cpu_stop & CPU_STOP_GX_STALL) == 0 {
                            self.bus.run_dma9(2);
                        }
                        if (self.bus.cpu_stop & CPU_STOP_GX_STALL) == 0 {
                            self.bus.run_dma9(3);
                        }
                    } else if let Some(jit_ref) = jit.as_deref_mut() {
                        jit_ref.execute_arm9(&mut self.arm9, &mut self.bus);
                    } else {
                        self.arm9.execute(&mut self.bus);
                    }

                    self.sync_arm9_timings();
                    self.bus.run_timers(0);
                    self.bus.run_gpu3d();

                    target = self.bus.cpu_timestamp[0] >> 1;
                    self.bus.cur_cpu = 1;

                    while self.bus.cpu_timestamp[1] < target {
                        self.bus.cpu_target[1] = target;
                        if (self.bus.cpu_stop & CPU_STOP_DMA7) != 0 {
                            self.bus.run_dma7(4);
                            self.bus.run_dma7(5);
                            self.bus.run_dma7(6);
                            self.bus.run_dma7(7);
                        } else if let Some(jit_ref) = jit.as_deref_mut() {
                            jit_ref.execute_arm7(&mut self.arm7, &mut self.bus);
                        } else {
                            self.arm7.execute(&mut self.bus);
                        }
                        self.bus.run_timers(1);
                    }

                    self.sync_arm9_timings();
                    self.bus.run_system_with_hw(target, hw.as_deref_mut());

                    if (self.bus.cpu_stop & CPU_STOP_SLEEP) != 0 {
                        break;
                    }
                }
            }

            if self.bus.gpu.total_scanlines == 0 {
                continue;
            }
            break;
        }

        self.bus.jit_active = false;
        self.arm9.jit_active = false;
        self.arm7.jit_active = false;

        self.bus.num_frames = self.bus.num_frames.wrapping_add(1);
        if self.bus.lag_frame_flag {
            self.bus.num_lag_frames = self.bus.num_lag_frames.wrapping_add(1);
        }

        if self.bus.running { self.bus.gpu.total_scanlines } else { 263 }
    }

    // ---- Frontend I/O helpers ----

    /// Updates button state using active-low Nintendo DS button mask
    /// (bits 0..9 = A, B, Select, Start, Right, Left, Up, Down, R, L; bits 10..11 = X, Y).
    pub fn set_keys(&mut self, active_low_mask: u32) {
        self.bus.set_key_mask(active_low_mask);
    }

    /// Touches the bottom screen at `(x, y)` (`0..=255`, `0..=191`).
    pub fn touch_screen(&mut self, x: u16, y: u16) {
        self.bus.touch_screen(x, y);
    }

    /// Releases the touchscreen stylus.
    pub fn release_screen(&mut self) {
        self.bus.release_screen();
    }

    /// Opens or closes the Nintendo DS lid.
    pub fn set_lid_closed(&mut self, closed: bool) {
        self.bus.set_lid_closed(closed);
    }

    /// Enables or disables deterministic Blow Mic noise on the microphone ADC.
    pub fn set_mic_blow(&mut self, blowing: bool) {
        self.bus.set_mic_blow(blowing);
    }

    /// Sets the Real-Time Clock date and time (clamped to `2000..=2099`).
    pub fn set_rtc_date_time(
        &mut self,
        year: i32,
        month: i32,
        day: i32,
        hour: i32,
        minute: i32,
        second: i32,
    ) {
        self.bus.rtc.set_date_time(year, month, day, hour, minute, second);
    }

    /// Seeds the Real-Time Clock from local seconds since `1970-01-01 00:00:00`
    /// (clamped to `2000-01-01 00:00:00`..=`2099-12-31 23:59:59`).
    pub fn set_rtc_unix_time(&mut self, seconds: u64) {
        self.bus.rtc.set_unix_time(seconds);
    }

    /// Applies user profile fields (language, favorite color, birthday, nickname) to the
    /// generated SPI firmware's user settings blocks. Call before [`Self::load_rom`] or
    /// [`Self::setup_direct_boot`] so direct-boot Main RAM mirrors pick up the settings.
    pub fn set_firmware_profile(&mut self, profile: &FirmwareProfile) {
        self.bus.spi.firmware_mem.firmware.apply_profile(profile);
    }

    /// Returns the front top-screen 256x192 framebuffer (`RGBA8` packed as `r | g<<8 | b<<16 | 0xFF<<24`).
    #[must_use]
    pub fn framebuffer_top(&self) -> &[u32; SCREEN_PIXELS] {
        self.bus.gpu.framebuffer_top()
    }

    /// Returns the front bottom-screen 256x192 framebuffer (`RGBA8` packed as `r | g<<8 | b<<16 | 0xFF<<24`).
    #[must_use]
    pub fn framebuffer_bottom(&self) -> &[u32; SCREEN_PIXELS] {
        self.bus.gpu.framebuffer_bottom()
    }

    /// Composites top and bottom screens into an `RGBA8` byte buffer.
    pub fn composite_rgba(&self, layout: ScreenLayout, gap: u32, out: &mut [u8]) {
        self.bus.gpu.composite_rgba(layout, gap, out);
    }

    /// Composites top and bottom screens into an `RGBA8` byte buffer with rotation and screen swap.
    pub fn composite_rgba_transformed(
        &self,
        layout: ScreenLayout,
        gap: u32,
        rotation: ScreenRotation,
        swap_screens: bool,
        out: &mut [u8],
    ) {
        self.bus.gpu.composite_rgba_transformed(layout, gap, rotation, swap_screens, out);
    }

    /// Returns interleaved stereo 48 kHz `i16` audio samples produced during the most recent frame.
    #[must_use]
    pub fn audio_samples(&self) -> &[i16] {
        &self.bus.spu.output_samples
    }

    /// Nominal Nintendo DS NTR frame rate in Hz (`33,513,982 / 560,190` ~= `59.8261 Hz`).
    #[must_use]
    pub const fn frame_rate() -> f64 {
        33_513_982.0 / 560_190.0
    }

    /// Returns whether the inserted cartridge's save memory has been written since the last clear.
    #[must_use]
    pub fn save_dirty(&self) -> bool {
        self.bus.cart_slot.cart.as_ref().is_some_and(|c| c.save.dirty)
    }

    /// Clears the cartridge save dirty flag after flushing to disk.
    pub fn clear_save_dirty(&mut self) {
        if let Some(cart) = self.bus.cart_slot.cart.as_mut() {
            cart.save.dirty = false;
        }
    }

    /// Returns a human-readable label describing the inserted cartridge's save memory.
    #[must_use]
    pub fn save_label(&self) -> String {
        let Some(cart) = self.bus.cart_slot.cart.as_ref() else {
            return "None".into();
        };
        let len = cart.save.data.len();
        if len == 0 {
            return "None".into();
        }
        let kind = match cart.save.kind {
            crate::cart::save::SaveChipKind::None => return "None".into(),
            crate::cart::save::SaveChipKind::EepromTiny
            | crate::cart::save::SaveChipKind::Eeprom => "EEPROM",
            crate::cart::save::SaveChipKind::Flash => "Flash",
        };
        if len >= 1024 { format!("{kind} {} KB", len / 1024) } else { format!("{kind} {len} B") }
    }

    /// Returns the currently loaded cartridge's 4-byte ASCII game code, if any.
    #[must_use]
    pub fn game_code(&self) -> Option<String> {
        self.bus
            .cart_slot
            .cart
            .as_ref()
            .map(|c| String::from_utf8_lossy(&c.header.game_code).into_owned())
    }

    /// Returns the currently loaded cartridge's trimmed 12-byte header title, if any.
    #[must_use]
    pub fn game_title(&self) -> Option<String> {
        self.bus.cart_slot.cart.as_ref().and_then(|c| {
            let end = c.header.game_title.iter().position(|&b| b == 0).unwrap_or(12);
            let s = String::from_utf8_lossy(&c.header.game_title[..end]).trim().to_owned();
            (!s.is_empty()).then_some(s)
        })
    }

    /// Returns the currently loaded cartridge's battery-backed save memory, if any.
    #[must_use]
    pub fn save_data(&self) -> Option<&[u8]> {
        self.bus
            .cart_slot
            .cart
            .as_ref()
            .and_then(|c| if c.save.data.is_empty() { None } else { Some(c.save.data.as_slice()) })
    }

    /// Replaces the currently loaded cartridge's save memory.
    pub fn load_save_data(&mut self, data: &[u8]) {
        if let Some(cart) = self.bus.cart_slot.cart.as_mut() {
            let len = cart.save.data.len().min(data.len());
            cart.save.data[..len].copy_from_slice(&data[..len]);
            cart.save.dirty = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal valid homebrew `.nds` ROM whose ARM9 sets Engine A backdrop
    /// to pure green and whose ARM7 signals ARM9 via IPCSYNC.
    fn make_bootable_test_nds() -> Vec<u8> {
        let mut rom = vec![0u8; 0x10000];
        rom[0x00..0x0C].copy_from_slice(b"DSEMU TEST  ");
        rom[0x0C..0x10].copy_from_slice(b"####"); // homebrew game code
        // ARM9 binary at ROM 0x4000 -> RAM 0x02000000, entry 0x02000000, size 0x1000
        rom[0x20..0x24].copy_from_slice(&0x4000u32.to_le_bytes());
        rom[0x24..0x28].copy_from_slice(&0x0200_0000u32.to_le_bytes());
        rom[0x28..0x2C].copy_from_slice(&0x0200_0000u32.to_le_bytes());
        rom[0x2C..0x30].copy_from_slice(&0x1000u32.to_le_bytes());
        // ARM7 binary at ROM 0x6000 -> RAM 0x02380000, entry 0x02380000, size 0x800
        rom[0x30..0x34].copy_from_slice(&0x6000u32.to_le_bytes());
        rom[0x34..0x38].copy_from_slice(&0x0238_0000u32.to_le_bytes());
        rom[0x38..0x3C].copy_from_slice(&0x0238_0000u32.to_le_bytes());
        rom[0x3C..0x40].copy_from_slice(&0x0800u32.to_le_bytes());

        // ARM9 program at 0x4000 (after 0x800 secure area? Note: homebrew with arm9_rom_offset == 0x4000
        // gets decrypted during direct boot! Place ARM9 binary at 0x8000 so it's unencrypted.)
        rom[0x20..0x24].copy_from_slice(&0x8000u32.to_le_bytes());

        // ARM9 code at 0x8000:
        //   MOV R0, #0x04000000        (E3A00404)
        //   MOV R1, #0x00010000        (E3A01801) ; DISPCNT = regular display (mode 0)
        //   STR R1, [R0]               (E5801000)
        //   MOV R2, #0x05000000        (E3A02405) ; Palette RAM
        //   MOV R3, #0x03E0            (E3A03E3E) ; pure green (31 << 5)
        //   STRH R3, [R2]              (E1C230B0)
        //   B .                        (EAFFFFFE)
        let arm9_code: [u32; 7] = [
            0xE3A0_0404,
            0xE3A0_1801,
            0xE580_1000,
            0xE3A0_2405,
            0xE3A0_3E3E,
            0xE1C2_30B0,
            0xEAFF_FFFE,
        ];
        for (i, w) in arm9_code.iter().enumerate() {
            rom[0x8000 + i * 4..0x8000 + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }

        // ARM7 code at 0x6000:
        //   MOV R0, #0x04000000        (E3A00404)
        //   MOV R1, #0x0500            (E3A01C05) ; IPCSYNC send = 5
        //   STRH R1, [R0, #0x180]      (E1C018B0) ; wait: imm8=0x180 doesn't fit in STRH, use ADD
        //   ADD R0, R0, #0x180         (E2800F60)
        //   STRH R1, [R0]              (E1C010B0)
        //   B .                        (EAFFFFFE)
        let arm7_code: [u32; 5] = [0xE3A0_0404, 0xE3A0_1C05, 0xE280_0F60, 0xE1C0_10B0, 0xEAFF_FFFE];
        for (i, w) in arm7_code.iter().enumerate() {
            rom[0x6000 + i * 4..0x6000 + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }

        rom
    }

    #[test]
    fn direct_boot_runs_dual_cpus_renders_frame_and_produces_audio() {
        let rom = make_bootable_test_nds();
        let mut nds = Nds::new();
        nds.load_rom(&rom, None).expect("load test nds");

        // Run 2 frames (frame 1 sets DISPCNT & palette + latches, frame 2 renders cleanly).
        let lines1 = nds.run_frame();
        assert_eq!(lines1, 263);
        let lines2 = nds.run_frame();
        assert_eq!(lines2, 263);

        // ARM7 wrote 5 to IPCSYNC -> ARM9 IPCSYNC low nibble should be 5.
        assert_eq!(nds.bus.ipc.sync9 & 0xF, 5);

        // Engine A is on top screen (POWCNT1 = 0x820F has screen_swap = true).
        // Palette[0] = 0x03E0 -> g6 = 0x3E -> g8 = (0x3E << 2) | (0x3E >> 4) = 0xFB.
        let top_px = nds.framebuffer_top()[100 * 256 + 100];
        assert_eq!(top_px & 0xFF, 0);
        assert_eq!((top_px >> 8) & 0xFF, 0xFB);
        assert_eq!((top_px >> 16) & 0xFF, 0);
        assert_eq!(top_px >> 24, 0xFF);

        // SPU should produce ~800 stereo frames (1600 i16 samples) per frame at 48 kHz / 59.826 Hz.
        let samples = nds.audio_samples();
        assert!(
            samples.len() >= 1500 && samples.len() <= 1700,
            "unexpected audio sample count: {}",
            samples.len()
        );
    }

    #[test]
    fn direct_boot_copies_configured_firmware_profile_to_main_ram() {
        let rom = make_bootable_test_nds();
        let mut nds = Nds::new();
        nds.set_firmware_profile(&FirmwareProfile {
            language: crate::spi::FirmwareLanguage::Japanese,
            favorite_color: 4,
            ..FirmwareProfile::default()
        });
        nds.load_rom(&rom, None).expect("load test nds");
        // Direct boot mirrors effective user settings at Main RAM 0x027F_FC80.
        assert_eq!(nds.bus.arm9_read8(0x027F_FC80 + 0x02), 4);
        assert_eq!(nds.bus.arm9_read16(0x027F_FC80 + 0x64) & 0x07, 0);
    }
}
