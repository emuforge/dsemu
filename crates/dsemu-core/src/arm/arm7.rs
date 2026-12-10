//! ARM7TDMI (ARMv4T) processor ported from melonDS (`ARM.cpp`).

use super::{ArmBus, ArmCore, ArmState, decode};

/// ARM7TDMI processor state.
#[derive(Clone, Debug)]
pub struct Arm7 {
    /// Core ARM registers and pipeline state.
    pub state: ArmState,
    /// Cached bus timing row `[N16, S16, N32, S32]` for `state.code_cycles`.
    code_timings: [u8; 4],
}

impl Arm7 {
    /// Creates a new ARM7TDMI processor.
    #[must_use]
    pub fn new() -> Self {
        Self { state: ArmState::new(1), code_timings: [1; 4] }
    }

    /// Resets registers and jumps to the reset exception vector (`0x0000_0000`).
    pub fn reset<B: ArmBus>(&mut self, bus: &mut B) {
        self.state.reset_regs();
        let vec = self.state.exception_base;
        self.jump_to(bus, vec, false);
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

        while bus.cpu_timestamp(1) < bus.cpu_target(1) {
            if (self.state.cpsr & 0x20) != 0 {
                // THUMB
                self.state.r[15] = self.state.r[15].wrapping_add(2);
                self.state.cur_instr = self.state.next_instr[0];
                self.state.next_instr[0] = self.state.next_instr[1];
                let pc = self.state.r[15];
                self.state.next_instr[1] = u32::from(bus.arm7_read16(pc, pc));

                let icode = (self.state.cur_instr >> 6) & 0x3FF;
                decode::exec_thumb(self, bus, icode);
            } else {
                // ARM
                self.state.r[15] = self.state.r[15].wrapping_add(4);
                self.state.cur_instr = self.state.next_instr[0];
                self.state.next_instr[0] = self.state.next_instr[1];
                let pc = self.state.r[15];
                self.state.next_instr[1] = bus.arm7_read32(pc, pc);

                let instr = self.state.cur_instr;
                if self.state.check_condition(instr >> 28) {
                    let icode = ((instr >> 4) & 0xF) | ((instr >> 16) & 0xFF0);
                    decode::exec_arm(self, bus, icode);
                } else {
                    self.add_cycles_c(bus);
                }
            }

            let hreq = bus.take_halt_req(1);
            if (hreq | self.state.halted) != 0 {
                if hreq != 0 {
                    self.state.halt(hreq);
                }
                if self.state.halted != 0 {
                    if self.state.halted == 1 && bus.cpu_timestamp(1) < bus.cpu_target(1) {
                        let target = bus.cpu_target(1);
                        bus.set_cpu_timestamp(1, target);
                    }
                    break;
                }
            }
            if bus.irq_pending(1) {
                self.trigger_irq(bus);
            }

            let ts = bus.cpu_timestamp(1).wrapping_add(self.state.cycles as i64 as u64);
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

    fn jump_to<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, restore_cpsr: bool) {
        if restore_cpsr {
            self.restore_cpsr();
            if (self.state.cpsr & 0x20) != 0 {
                addr |= 1;
            } else {
                addr &= !1;
            }
        }

        self.state.code_region = addr >> 24;
        self.state.code_cycles = (addr >> 15) as i32;
        let timings = bus.arm7_bus_timings((addr >> 15) as usize);
        self.code_timings = timings;

        if (addr & 1) != 0 {
            addr &= !1;
            self.state.r[15] = addr.wrapping_add(2);
            let pc = self.state.r[15];
            self.state.next_instr[0] = u32::from(bus.arm7_read16(addr, pc));
            self.state.next_instr[1] = u32::from(bus.arm7_read16(addr.wrapping_add(2), pc));
            self.state.cycles += i32::from(timings[0]) + i32::from(timings[1]);
            self.state.cpsr |= 0x20;
        } else {
            addr &= !3;
            self.state.r[15] = addr.wrapping_add(4);
            let pc = self.state.r[15];
            self.state.next_instr[0] = bus.arm7_read32(addr, pc);
            self.state.next_instr[1] = bus.arm7_read32(addr.wrapping_add(4), pc);
            self.state.cycles += i32::from(timings[2]) + i32::from(timings[3]);
            self.state.cpsr &= !0x20;
        }
    }

    #[inline]
    fn data_read8<B: ArmBus>(&mut self, bus: &mut B, addr: u32) -> u32 {
        let val = u32::from(bus.arm7_read8(addr, self.state.r[15]));
        self.state.data_region = addr;
        self.state.data_cycles = i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[0]);
        val
    }

    #[inline]
    fn data_read16<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32) -> u32 {
        addr &= !1;
        let val = u32::from(bus.arm7_read16(addr, self.state.r[15]));
        self.state.data_region = addr;
        self.state.data_cycles = i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[0]);
        val
    }

    #[inline]
    fn data_read32<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32) -> u32 {
        addr &= !3;
        let val = bus.arm7_read32(addr, self.state.r[15]);
        self.state.data_region = addr;
        self.state.data_cycles = i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[2]);
        val
    }

    #[inline]
    fn data_read32_s<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32) -> u32 {
        addr &= !3;
        let val = bus.arm7_read32(addr, self.state.r[15]);
        self.state.data_cycles += i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[3]);
        val
    }

    #[inline]
    fn data_write8<B: ArmBus>(&mut self, bus: &mut B, addr: u32, val: u8) {
        bus.arm7_write8(addr, val, self.state.r[15]);
        self.state.data_region = addr;
        self.state.data_cycles = i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[0]);
    }

    #[inline]
    fn data_write16<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, val: u16) {
        addr &= !1;
        bus.arm7_write16(addr, val, self.state.r[15]);
        self.state.data_region = addr;
        self.state.data_cycles = i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[0]);
    }

    #[inline]
    fn data_write32<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, val: u32) {
        addr &= !3;
        bus.arm7_write32(addr, val, self.state.r[15]);
        self.state.data_region = addr;
        self.state.data_cycles = i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[2]);
    }

    #[inline]
    fn data_write32_s<B: ArmBus>(&mut self, bus: &mut B, mut addr: u32, val: u32) {
        addr &= !3;
        bus.arm7_write32(addr, val, self.state.r[15]);
        self.state.data_cycles += i32::from(bus.arm7_bus_timings((addr >> 15) as usize)[3]);
    }

    #[inline(always)]
    fn add_cycles_c<B: ArmBus>(&mut self, _bus: &B) {
        let idx = if (self.state.cpsr & 0x20) != 0 { 1 } else { 3 };
        self.state.cycles += i32::from(self.code_timings[idx]);
    }

    #[inline(always)]
    fn add_cycles_ci<B: ArmBus>(&mut self, _bus: &B, num_i: i32) {
        let idx = if (self.state.cpsr & 0x20) != 0 { 0 } else { 2 };
        self.state.cycles += i32::from(self.code_timings[idx]) + num_i;
    }

    #[inline(always)]
    fn add_cycles_cdi<B: ArmBus>(&mut self, _bus: &B) {
        let idx = if (self.state.cpsr & 0x20) != 0 { 0 } else { 2 };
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
        let idx = if (self.state.cpsr & 0x20) != 0 { 0 } else { 2 };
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
}
