//! ARM7TDMI (ARMv4T) processor ported from melonDS (`ARM.cpp`).

use super::{ArmBus, ArmCore, ArmState, decode};

/// ARM7TDMI processor state.
#[derive(Clone, Debug)]
pub struct Arm7 {
    /// Core ARM registers and pipeline state.
    pub state: ArmState,
    /// Cached bus timing row `[N16, S16, N32, S32]` for `state.code_cycles`.
    pub code_timings: [u8; 4],
    /// Whether a JIT backend is currently active (enables burst-write dirty tracking).
    pub jit_active: bool,
}

impl Arm7 {
    /// Creates a new ARM7TDMI processor.
    #[must_use]
    pub fn new() -> Self {
        Self { state: ArmState::new(1), code_timings: [1; 4], jit_active: false }
    }

    /// Resets registers and jumps to the reset exception vector (`0x0000_0000`).
    pub fn reset<B: ArmBus>(&mut self, bus: &mut B) {
        self.state.reset_regs();
        let vec = self.state.exception_base;
        self.jump_to(bus, vec, false);
    }

    /// Processes pending ARM7 halt/IRQ/target events (returns `true` if halted for the slice).
    #[cold]
    #[inline(never)]
    pub fn handle_events<B: ArmBus>(
        &mut self,
        bus: &mut B,
        ts: &mut u64,
        target: &mut u64,
    ) -> bool {
        let hreq = bus.take_halt_req(1);
        if (hreq | self.state.halted) != 0 {
            if hreq != 0 {
                self.state.halt(hreq);
            }
            if self.state.halted != 0 {
                *target = bus.cpu_target(1);
                if self.state.halted == 1 && *ts < *target {
                    *ts = *target;
                    bus.set_cpu_timestamp(1, *ts);
                }
                return true;
            }
        }
        if bus.irq_pending(1) {
            self.trigger_irq(bus);
        }
        bus.clear_target_event(1);
        *target = bus.cpu_target(1);
        *ts = ts.wrapping_add(self.state.cycles as i64 as u64);
        bus.set_cpu_timestamp(1, *ts);
        self.state.cycles = 0;
        false
    }

    /// Executes ARM7 instructions until `bus.cpu_timestamp(1) >= bus.cpu_target(1)` or halted.
    pub fn execute<B: ArmBus>(&mut self, bus: &mut B) {
        let pending_halt = bus.take_halt_req(1);
        if pending_halt != 0 {
            self.state.halt(pending_halt);
        }

        if self.state.halted != 0 {
            if self.state.halted == 2 {
                self.state.halted = 0;
            } else if bus.halt_interrupted(1) {
                self.state.halted = 0;
                if bus.ime_enabled(1) {
                    self.trigger_irq(bus);
                }
            } else {
                let target = bus.cpu_target(1);
                bus.set_cpu_timestamp(1, target);
                return;
            }
        }

        self.code_timings = bus.arm7_bus_timings(self.state.code_cycles as usize);

        let mut ts = bus.cpu_timestamp(1);
        let mut target = bus.cpu_target(1);

        while ts < target {
            if self.state.thumb {
                // THUMB (lazy pipeline: fetch current instruction directly)
                let cur_pc = self.state.r[15].wrapping_sub(2);
                let pf = cur_pc.wrapping_add(4);
                self.state.r[15] = pf;
                let instr = u32::from(bus.arm7_code_read16(cur_pc));
                self.state.cur_instr = instr;
                let top5 = instr >> 11;
                if top5 == 28 {
                    let offset = (((instr & 0x7FF) << 21) as i32) >> 20;
                    self.jump_to(bus, pf.wrapping_add(offset as u32).wrapping_add(1), false);
                } else if (top5 & 0x1E) == 26 && ((instr >> 8) & 0xF) < 14 {
                    if self.state.check_condition((instr >> 8) & 0xF) {
                        let offset = ((instr << 24) as i32) >> 23;
                        self.jump_to(bus, pf.wrapping_add(offset as u32).wrapping_add(1), false);
                    } else {
                        self.state.cycles += i32::from(self.code_timings[1]);
                    }
                } else {
                    decode::exec_thumb(self, bus, (instr >> 6) & 0x3FF);
                }
            } else {
                // ARM (lazy pipeline: fetch current instruction directly)
                let cur_pc = self.state.r[15].wrapping_sub(4);
                let pf = cur_pc.wrapping_add(8);
                self.state.r[15] = pf;
                let instr = bus.arm7_code_read32(cur_pc);
                self.state.cur_instr = instr;

                if (instr & 0xF000_0000) == 0xE000_0000 || self.state.check_condition(instr >> 28) {
                    match (instr >> 25) & 7 {
                        5 => {
                            if (instr & 0x0100_0000) != 0 {
                                self.state.r[14] = pf.wrapping_sub(4);
                            }
                            let offset = ((instr << 8) as i32) >> 6;
                            self.jump_to(bus, pf.wrapping_add(offset as u32), false);
                        }
                        2 if (instr & 0x01E0_0000) == 0x0180_0000
                            && ((instr >> 12) & 0xF) != 15 =>
                        {
                            let rd = ((instr >> 12) & 0xF) as usize;
                            let rn = ((instr >> 16) & 0xF) as usize;
                            let addr = self.state.r[rn].wrapping_add(instr & 0xFFF);
                            if (instr & (1 << 20)) != 0 {
                                let raw = self.data_read32(bus, addr);
                                self.add_cycles_cdi(bus);
                                self.state.r[rd] = raw.rotate_right((addr & 3) << 3);
                            } else {
                                let val = self.state.r[rd];
                                self.data_write32(bus, addr, val);
                                self.add_cycles_cd(bus);
                            }
                        }
                        1 => {
                            let op5 = (instr >> 20) & 0x1F;
                            let rd = ((instr >> 12) & 0xF) as usize;
                            let rot = (instr >> 7) & 0x1E;
                            let imm = (instr & 0xFF).rotate_right(rot);
                            match op5 {
                                0x1A if rd != 15 => {
                                    self.state.r[rd] = imm;
                                    self.state.cycles += i32::from(self.code_timings[3]);
                                }
                                0x08 if rd != 15 => {
                                    let rn = ((instr >> 16) & 0xF) as usize;
                                    self.state.r[rd] = self.state.r[rn].wrapping_add(imm);
                                    self.state.cycles += i32::from(self.code_timings[3]);
                                }
                                0x04 if rd != 15 => {
                                    let rn = ((instr >> 16) & 0xF) as usize;
                                    self.state.r[rd] = self.state.r[rn].wrapping_sub(imm);
                                    self.state.cycles += i32::from(self.code_timings[3]);
                                }
                                0x05 if rd != 15 => {
                                    let rn = ((instr >> 16) & 0xF) as usize;
                                    let a = self.state.r[rn];
                                    let r = a.wrapping_sub(imm);
                                    let ov = ((a ^ imm) & (a ^ r) & 0x8000_0000) != 0;
                                    self.state.set_nzcv(
                                        (r & 0x8000_0000) != 0,
                                        r == 0,
                                        a >= imm,
                                        ov,
                                    );
                                    self.state.r[rd] = r;
                                    self.state.cycles += i32::from(self.code_timings[3]);
                                }
                                0x15 => {
                                    let rn = ((instr >> 16) & 0xF) as usize;
                                    let a = self.state.r[rn];
                                    let r = a.wrapping_sub(imm);
                                    let ov = ((a ^ imm) & (a ^ r) & 0x8000_0000) != 0;
                                    self.state.set_nzcv(
                                        (r & 0x8000_0000) != 0,
                                        r == 0,
                                        a >= imm,
                                        ov,
                                    );
                                    self.state.cycles += i32::from(self.code_timings[3]);
                                }
                                0x01 if rd != 15 => {
                                    let rn = ((instr >> 16) & 0xF) as usize;
                                    let r = self.state.r[rn] & imm;
                                    if rot != 0 {
                                        self.state.set_c((imm & 0x8000_0000) != 0);
                                    }
                                    self.state.set_nz((r & 0x8000_0000) != 0, r == 0);
                                    self.state.r[rd] = r;
                                    self.state.cycles += i32::from(self.code_timings[3]);
                                }
                                0x11 => {
                                    let rn = ((instr >> 16) & 0xF) as usize;
                                    let r = self.state.r[rn] & imm;
                                    if rot != 0 {
                                        self.state.set_c((imm & 0x8000_0000) != 0);
                                    }
                                    self.state.set_nz((r & 0x8000_0000) != 0, r == 0);
                                    self.state.cycles += i32::from(self.code_timings[3]);
                                }
                                _ => {
                                    let icode = ((instr >> 4) & 0xF) | ((instr >> 16) & 0xFF0);
                                    decode::exec_arm(self, bus, icode);
                                }
                            }
                        }
                        _ => {
                            let icode = ((instr >> 4) & 0xF) | ((instr >> 16) & 0xFF0);
                            decode::exec_arm(self, bus, icode);
                        }
                    }
                } else {
                    self.state.cycles += i32::from(self.code_timings[3]);
                }
            }

            if (bus.cpu_event_mask(1) | self.state.halted) != 0 {
                if self.handle_events(bus, &mut ts, &mut target) {
                    break;
                }
                continue;
            }

            ts = ts.wrapping_add(self.state.cycles as i64 as u64);
            bus.set_cpu_timestamp(1, ts);
            self.state.cycles = 0;
        }

        if self.state.halted == 2 {
            self.state.halted = 0;
        }
    }

    /// Re-populates the instruction pipeline from `R[15]` after state restore.
    pub fn fill_pipeline<B: ArmBus>(&mut self, bus: &mut B) {
        self.code_timings = bus.arm7_bus_timings(self.state.code_cycles as usize);
        let pc = self.state.r[15];
        if (self.state.cpsr & 0x20) != 0 {
            self.state.next_instr[0] = u32::from(bus.arm7_read16(pc.wrapping_sub(2), pc));
            self.state.next_instr[1] = u32::from(bus.arm7_read16(pc, pc));
        } else {
            self.state.next_instr[0] = bus.arm7_read32(pc.wrapping_sub(4), pc);
            self.state.next_instr[1] = bus.arm7_read32(pc, pc);
        }
    }
}

impl Default for Arm7 {
    fn default() -> Self {
        Self::new()
    }
}

impl ArmCore for Arm7 {
    #[inline]
    fn state(&self) -> &ArmState {
        &self.state
    }

    #[inline]
    fn state_mut(&mut self) -> &mut ArmState {
        &mut self.state
    }

    #[inline]
    fn is_arm9(&self) -> bool {
        false
    }

    fn update_mode(&mut self, old_mode: u32, new_mode: u32, _phony: bool) {
        self.state.swap_banks(old_mode, new_mode);
    }

    #[inline(always)]
    fn jump_to<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, restore_cpsr: bool) {
        if restore_cpsr {
            self.restore_cpsr();
            if (self.state.cpsr & 0x20) != 0 {
                addr |= 1;
            } else {
                addr &= !1;
            }
        }

        let rgn = addr >> 24;
        self.state.code_region = rgn;
        self.state.code_cycles = (addr >> 15) as i32;
        let timings = if rgn == 0x03 || addr < 0x0001_0000 {
            [1, 1, 1, 1]
        } else if rgn == 0x02 {
            [8, 1, 9, 2]
        } else {
            bus.arm7_bus_timings((addr >> 15) as usize)
        };
        self.code_timings = timings;

        if (addr & 1) != 0 {
            addr &= !1;
            self.state.r[15] = addr.wrapping_add(2);
            self.state.cycles += i32::from(timings[0]) + i32::from(timings[1]);
            self.state.cpsr |= 0x20;
            self.state.thumb = true;
        } else {
            addr &= !3;
            self.state.r[15] = addr.wrapping_add(4);
            self.state.cycles += i32::from(timings[2]) + i32::from(timings[3]);
            self.state.cpsr &= !0x20;
            self.state.thumb = false;
        }
    }

    #[inline(always)]
    fn data_read8<B: ArmBus>(&mut self, bus: &mut B, addr: u32) -> u32 {
        let val = u32::from(bus.arm7_read8(addr, self.state.r[15]));
        self.state.data_region = addr;
        let rgn = addr >> 24;
        self.state.data_cycles = if rgn == 0x03 {
            1
        } else if rgn == 0x02 {
            8
        } else {
            i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[0])
        };
        val
    }

    #[inline(always)]
    fn data_read16<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32) -> u32 {
        addr &= !1;
        let val = u32::from(bus.arm7_read16(addr, self.state.r[15]));
        self.state.data_region = addr;
        let rgn = addr >> 24;
        self.state.data_cycles = if rgn == 0x03 {
            1
        } else if rgn == 0x02 {
            8
        } else {
            i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[0])
        };
        val
    }

    #[inline(always)]
    fn data_read32<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32) -> u32 {
        addr &= !3;
        let val = bus.arm7_read32(addr, self.state.r[15]);
        self.state.data_region = addr;
        let rgn = addr >> 24;
        self.state.data_cycles = if rgn == 0x03 {
            1
        } else if rgn == 0x02 {
            9
        } else {
            i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[2])
        };
        val
    }

    #[inline(always)]
    fn data_read32_s<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32) -> u32 {
        addr &= !3;
        let val = bus.arm7_read32(addr, self.state.r[15]);
        let rgn = addr >> 24;
        self.state.data_cycles += if rgn == 0x03 {
            1
        } else if rgn == 0x02 {
            2
        } else {
            i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[3])
        };
        val
    }

    #[inline(always)]
    fn data_write8<B: ArmBus>(&mut self, bus: &mut B, addr: u32, val: u8) {
        bus.arm7_write8(addr, val, self.state.r[15]);
        self.state.data_region = addr;
        let rgn = addr >> 24;
        self.state.data_cycles = if rgn == 0x03 {
            1
        } else if rgn == 0x02 {
            8
        } else {
            i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[0])
        };
    }

    #[inline(always)]
    fn data_write16<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, val: u16) {
        addr &= !1;
        bus.arm7_write16(addr, val, self.state.r[15]);
        self.state.data_region = addr;
        let rgn = addr >> 24;
        self.state.data_cycles = if rgn == 0x03 {
            1
        } else if rgn == 0x02 {
            8
        } else {
            i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[0])
        };
    }

    #[inline(always)]
    fn data_write32<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, val: u32) {
        addr &= !3;
        bus.arm7_write32(addr, val, self.state.r[15]);
        self.state.data_region = addr;
        let rgn = addr >> 24;
        self.state.data_cycles = if rgn == 0x03 {
            1
        } else if rgn == 0x02 {
            9
        } else {
            i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[2])
        };
    }

    #[inline(always)]
    fn data_write32_s<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, val: u32) {
        addr &= !3;
        bus.arm7_write32(addr, val, self.state.r[15]);
        let rgn = addr >> 24;
        self.state.data_cycles += if rgn == 0x03 {
            1
        } else if rgn == 0x02 {
            2
        } else {
            i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[3])
        };
    }

    #[inline(always)]
    fn add_cycles_c<B: ArmBus>(&mut self, _bus: &B) {
        let idx = if self.state.thumb { 1 } else { 3 };
        self.state.cycles += i32::from(self.code_timings[idx]);
    }

    #[inline(always)]
    fn add_cycles_ci<B: ArmBus>(&mut self, _bus: &B, num_i: i32) {
        let idx = if self.state.thumb { 0 } else { 2 };
        self.state.cycles += i32::from(self.code_timings[idx]) + num_i;
    }

    #[inline(always)]
    fn add_cycles_cdi<B: ArmBus>(&mut self, _bus: &B) {
        let idx = if self.state.thumb { 0 } else { 2 };
        let mut num_c = i32::from(self.code_timings[idx]);
        let mut num_d = self.state.data_cycles;

        if (self.state.data_region >> 24) == 0x02 {
            if self.state.code_region == 0x02 {
                self.state.cycles += num_c + num_d;
            } else {
                num_c += 1;
                self.state.cycles += (num_c + num_d - 3).max(num_c.max(num_d));
            }
        } else if self.state.code_region == 0x02 {
            num_d += 1;
            self.state.cycles += (num_c + num_d - 3).max(num_c.max(num_d));
        } else {
            self.state.cycles += num_c + num_d + 1;
        }
    }

    #[inline(always)]
    fn add_cycles_cd<B: ArmBus>(&mut self, _bus: &B) {
        let idx = if self.state.thumb { 0 } else { 2 };
        let num_c = i32::from(self.code_timings[idx]);
        let num_d = self.state.data_cycles;

        if (self.state.data_region >> 24) == 0x02 {
            if self.state.code_region == 0x02 {
                self.state.cycles += num_c + num_d;
            } else {
                self.state.cycles += (num_c + num_d - 3).max(num_c.max(num_d));
            }
        } else if self.state.code_region == 0x02 {
            self.state.cycles += (num_c + num_d - 3).max(num_c.max(num_d));
        } else {
            self.state.cycles += num_c + num_d;
        }
    }

    #[inline(always)]
    fn try_burst_read32<B: ArmBus>(&mut self, bus: &mut B, addr: u32, mut mask: u32) -> bool {
        let count = mask.count_ones();
        let start = addr & !3;
        let end = start.wrapping_add((count - 1) << 2);
        if (start ^ end) >= 0x1000 {
            return false;
        }
        if (start & 0xFF80_0000) == 0x0380_0000 {
            let Some(wram) = bus.arm7_wram() else {
                return false;
            };
            self.state.data_region = addr;
            self.state.data_cycles = count as i32;
            let mut cur = start;
            while mask != 0 {
                let reg = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let off = (cur as usize) & 0xFFFC;
                self.state.r[reg] =
                    u32::from_le_bytes([wram[off], wram[off + 1], wram[off + 2], wram[off + 3]]);
                cur = cur.wrapping_add(4);
            }
            return true;
        }
        if (start & 0xFF00_0000) == 0x0200_0000 {
            let Some(mram) = bus.main_ram() else {
                return false;
            };
            self.state.data_region = addr;
            self.state.data_cycles = 9 + (count as i32 - 1) * 2;
            let mut cur = start;
            while mask != 0 {
                let reg = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let off = (cur as usize) & 0x003F_FFFC;
                self.state.r[reg] =
                    u32::from_le_bytes([mram[off], mram[off + 1], mram[off + 2], mram[off + 3]]);
                cur = cur.wrapping_add(4);
            }
            return true;
        }
        false
    }

    #[inline(always)]
    fn try_burst_write32<B: ArmBus>(&mut self, bus: &mut B, addr: u32, mut mask: u32) -> bool {
        let count = mask.count_ones();
        let start = addr & !3;
        let end = start.wrapping_add((count - 1) << 2);
        if (start ^ end) >= 0x1000 {
            return false;
        }
        if (start & 0xFF80_0000) == 0x0380_0000 {
            let Some(wram) = bus.arm7_wram_mut() else {
                return false;
            };
            self.state.data_region = addr;
            self.state.data_cycles = count as i32;
            let mut cur = start;
            while mask != 0 {
                let reg = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let off = (cur as usize) & 0xFFFC;
                wram[off..off + 4].copy_from_slice(&self.state.r[reg].to_le_bytes());
                cur = cur.wrapping_add(4);
            }
            if self.jit_active {
                bus.mark_wram7_dirty(start);
                bus.mark_wram7_dirty(end);
            }
            return true;
        }
        if (start & 0xFF00_0000) == 0x0200_0000 {
            let Some(mram) = bus.main_ram_mut() else {
                return false;
            };
            self.state.data_region = addr;
            self.state.data_cycles = 9 + (count as i32 - 1) * 2;
            let mut cur = start;
            while mask != 0 {
                let reg = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let off = (cur as usize) & 0x003F_FFFC;
                mram[off..off + 4].copy_from_slice(&self.state.r[reg].to_le_bytes());
                cur = cur.wrapping_add(4);
            }
            if self.jit_active {
                bus.mark_main_ram_dirty(start);
                bus.mark_main_ram_dirty(end);
            }
            return true;
        }
        false
    }
}
