//! Nintendo DS emulator core in safe Rust (`#![forbid(unsafe_code)]`),
//! ported from melonDS (`068ef39083b4983819ee4ee25c748ff4be59f049`, GPL-3.0-or-later).
//!
//! Designed with clean internal boundaries (`ArmBus`, `CpuBackend`, and future
//! renderer/JIT traits) so the software NTR core stays bit-exact with melonDS while
//! allowing ground-up performance optimizations, JIT backends, and Vulkan 3D rendering.

#![forbid(unsafe_code)]

pub mod arm;
pub mod bios;
pub mod bus;
pub mod cart;
pub mod dma;
pub mod fifo;
pub mod gpu;
pub mod ipc;
pub mod math;
pub mod nds;
pub mod rtc;
pub mod scheduler;
pub mod spi;
pub mod spu;
pub mod state;
pub mod timers;

pub use nds::Nds;

/// Top-level emulator configuration options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// CPU execution backend (interpreter today; JIT planned).
    pub cpu_backend: arm::CpuBackend,
}

#[cfg(test)]
mod tests {
    use super::*;
    use arm::{Arm7, Arm9, ArmBus, ArmCore};

    /// Minimal flat-RAM bus for standalone ARM9/ARM7 unit tests.
    struct MockBus {
        ram: Vec<u8>,
        ts: [u64; 2],
        target: [u64; 2],
        irq: [bool; 2],
        ime: [bool; 2],
        halt_req: [u8; 2],
        stopped_bad_exc: bool,
    }

    impl MockBus {
        fn new(size: usize) -> Self {
            Self {
                ram: vec![0u8; size],
                ts: [0; 2],
                target: [0; 2],
                irq: [false; 2],
                ime: [false; 2],
                halt_req: [0; 2],
                stopped_bad_exc: false,
            }
        }

        fn write_word(&mut self, addr: u32, word: u32) {
            let a = (addr as usize) & (self.ram.len() - 1);
            self.ram[a..a + 4].copy_from_slice(&word.to_le_bytes());
        }

        fn read_word(&self, addr: u32) -> u32 {
            let a = (addr as usize) & (self.ram.len() - 1);
            u32::from_le_bytes([self.ram[a], self.ram[a + 1], self.ram[a + 2], self.ram[a + 3]])
        }
    }

    impl ArmBus for MockBus {
        fn arm9_read8(&mut self, addr: u32) -> u8 {
            self.ram[(addr as usize) & (self.ram.len() - 1)]
        }
        fn arm9_read16(&mut self, addr: u32) -> u16 {
            let a = ((addr & !1) as usize) & (self.ram.len() - 1);
            u16::from_le_bytes([self.ram[a], self.ram[a + 1]])
        }
        fn arm9_read32(&mut self, addr: u32) -> u32 {
            self.read_word(addr & !3)
        }
        fn arm9_write8(&mut self, addr: u32, val: u8) {
            let a = (addr as usize) & (self.ram.len() - 1);
            self.ram[a] = val;
        }
        fn arm9_write16(&mut self, addr: u32, val: u16) {
            let a = ((addr & !1) as usize) & (self.ram.len() - 1);
            self.ram[a..a + 2].copy_from_slice(&val.to_le_bytes());
        }
        fn arm9_write32(&mut self, addr: u32, val: u32) {
            self.write_word(addr & !3, val);
        }

        fn arm7_read8(&mut self, addr: u32, _pc: u32) -> u8 {
            self.arm9_read8(addr)
        }
        fn arm7_read16(&mut self, addr: u32, _pc: u32) -> u16 {
            self.arm9_read16(addr)
        }
        fn arm7_read32(&mut self, addr: u32, _pc: u32) -> u32 {
            self.arm9_read32(addr)
        }
        fn arm7_write8(&mut self, addr: u32, val: u8, _pc: u32) {
            self.arm9_write8(addr, val);
        }
        fn arm7_write16(&mut self, addr: u32, val: u16, _pc: u32) {
            self.arm9_write16(addr, val);
        }
        fn arm7_write32(&mut self, addr: u32, val: u32, _pc: u32) {
            self.arm9_write32(addr, val);
        }

        fn arm9_bus_timings(&self, _slot14: usize) -> [u8; 4] {
            [1, 1, 1, 1]
        }
        fn arm9_clock_shift(&self) -> u8 {
            1
        }
        fn arm7_bus_timings(&self, _slot15: usize) -> [u8; 4] {
            [1, 1, 1, 1]
        }

        fn halt_interrupted(&self, cpu: usize) -> bool {
            self.irq[cpu]
        }
        fn ime_enabled(&self, cpu: usize) -> bool {
            self.ime[cpu]
        }
        fn irq_pending(&self, cpu: usize) -> bool {
            self.ime[cpu] && self.irq[cpu]
        }
        fn take_halt_req(&mut self, cpu: usize) -> u8 {
            let v = self.halt_req[cpu];
            self.halt_req[cpu] = 0;
            v
        }
        fn cpu_timestamp(&self, cpu: usize) -> u64 {
            self.ts[cpu]
        }
        fn set_cpu_timestamp(&mut self, cpu: usize, ts: u64) {
            self.ts[cpu] = ts;
        }
        fn cpu_target(&self, cpu: usize) -> u64 {
            self.target[cpu]
        }
        fn stop_bad_exception_region(&mut self) {
            self.stopped_bad_exc = true;
        }
    }

    #[test]
    fn arm9_alu_clz_qadd_and_dtcm() {
        let mut bus = MockBus::new(0x10000);
        let mut arm9 = Arm9::new();
        arm9.cp15_reset(&bus);
        // Enable DTCM at 0x0300_0000 (16 KB: size code 5 => 0x200 << 5 = 0x4000, setting 0x0300_000A)
        arm9.cp15_write(&bus, 0x910, 0x0300_000A);
        arm9.cp15_write(&bus, 0x100, 0x0001_2078); // bit 16 = DTCM enable

        // Program at 0x0000:
        // MOV R0, #0x10          (E3A00010)
        // CLZ R1, R0             (E16F1F10) -> R1 = 27
        // MOV R2, #0x7F, ROR #8  (E3A0247F) -> R2 = 0x7F00_0000
        // QADD R3, R2, R2        (E1023052) -> saturated 0x7FFF_FFFF + Q flag
        // MOV R4, #0x03, ROR #8  (E3A04403) -> 0x0300_0000 (DTCM)
        // STR R1, [R4, #4]       (E5841004)
        // LDR R5, [R4, #4]       (E5945004)
        // B .                    (EAFFFFFE)
        bus.write_word(0x00, 0xE3A0_0010);
        bus.write_word(0x04, 0xE16F_1F10);
        bus.write_word(0x08, 0xE3A0_247F);
        bus.write_word(0x0C, 0xE102_3052);
        bus.write_word(0x10, 0xE3A0_4403);
        bus.write_word(0x14, 0xE584_1004);
        bus.write_word(0x18, 0xE594_5004);
        bus.write_word(0x1C, 0xEAFF_FFFE);

        arm9.reset(&mut bus);
        arm9.jump_to(&mut bus, 0x00, false);
        arm9.state.cycles = 0;
        bus.target[0] = 40;
        arm9.execute(&mut bus);

        assert_eq!(arm9.state.r[0], 0x10);
        assert_eq!(arm9.state.r[1], 27);
        assert_eq!(arm9.state.r[3], 0x7FFF_FFFF);
        assert_ne!(arm9.state.cpsr & 0x0800_0000, 0, "Q flag should be set");
        assert_eq!(arm9.state.r[5], 27);
        // Value landed in DTCM, not backing RAM
        assert_eq!(u32::from_le_bytes(arm9.dtcm[4..8].try_into().unwrap()), 27);
        assert_eq!(bus.read_word(0x04), 0xE16F_1F10);
    }

    #[test]
    fn arm7_thumb_loop_and_push_pop() {
        let mut bus = MockBus::new(0x10000);
        let mut arm7 = Arm7::new();
        // Thumb program at 0x0000:
        // MOV R0, #0        (2000)
        // MOV R1, #5        (2105)
        // loop (0x04):
        // ADD R0, R0, R1    (1840)
        // SUB R1, #1        (3901)
        // BNE loop (-6)     (D1FC)
        // PUSH {R0}         (B401)
        // POP  {R2}         (BC04)
        // B .               (E7FE)
        let code: [u16; 8] = [0x2000, 0x2105, 0x1840, 0x3901, 0xD1FC, 0xB401, 0xBC04, 0xE7FE];
        for (i, half) in code.iter().enumerate() {
            bus.arm7_write16((i * 2) as u32, *half, 0);
        }
        arm7.reset(&mut bus);
        arm7.state.r[13] = 0x1000;
        arm7.jump_to(&mut bus, 0x0001, false); // Thumb mode
        arm7.state.cycles = 0;
        bus.target[1] = 100;
        arm7.execute(&mut bus);

        assert_eq!(arm7.state.r[0], 15);
        assert_eq!(arm7.state.r[1], 0);
        assert_eq!(arm7.state.r[2], 15);
        assert_eq!(arm7.state.r[13], 0x1000);
    }

    #[test]
    fn timers_cascade_and_irq() {
        let mut timers = timers::Timers::new();
        let mut irqs = Vec::new();
        // Timer 0: reload 0xFFFE (overflows every 2 ticks), prescaler 1x, enabled, no IRQ
        timers.channels[0].reload = 0xFFFE;
        timers.start(0, 0x0080, 0, |c, i| irqs.push((c, i)));
        // Timer 1: reload 0xFFFD (overflows every 3 overflows of timer 0), cascade + IRQ + enabled
        timers.channels[1].reload = 0xFFFD;
        timers.start(1, 0x00C4, 0, |c, i| irqs.push((c, i)));

        timers.run(0, 6, |c, i| irqs.push((c, i)));
        assert_eq!(irqs, vec![(0, timers::IRQ_TIMER0 + 1)]);
        assert_eq!(timers.get_counter(1, 6, |c, i| irqs.push((c, i))), 0xFFFD);
    }

    #[test]
    fn math_div_and_sqrt_edge_cases() {
        let mut m = math::MathUnit {
            div_cnt: 1,
            div_numerator: [(-100i64) as u32, ((-100i64) >> 32) as u32],
            div_denominator: [7, 0],
            ..Default::default()
        };
        assert_eq!(m.start_div(), 34);
        m.div_done();
        assert_eq!(m.div_quotient[0] as i32, -14);
        assert_eq!(m.div_remainder[0] as i32, -2);
        assert_eq!(m.div_cnt & 0xC000, 0);

        // Divide by zero flag
        m.div_denominator = [0, 0];
        m.div_done();
        assert_ne!(m.div_cnt & 0x4000, 0);

        // 64-bit sqrt(1_000_000_000_000) == 1_000_000
        m.sqrt_cnt = 1;
        let v: u64 = 1_000_000_000_000;
        m.sqrt_val = [v as u32, (v >> 32) as u32];
        assert_eq!(m.start_sqrt(), 13);
        m.sqrt_done();
        assert_eq!(m.sqrt_res, 1_000_000);
    }

    #[test]
    fn ipc_fifo_roundtrip_and_irqs() {
        let mut ipc = ipc::Ipc::default();
        let mut irqs = Vec::new();
        ipc.write_fifo_cnt(0, 0x8404, |c, i| irqs.push((c, i)));
        ipc.write_fifo_cnt(1, 0x8404, |c, i| irqs.push((c, i)));
        assert_eq!(irqs, vec![(0, ipc::IRQ_IPC_SEND_DONE), (1, ipc::IRQ_IPC_SEND_DONE)]);

        let recv_irq = ipc.send(0, 0xDEAD_BEEF);
        assert_eq!(recv_irq, Some((1, ipc::IRQ_IPC_RECV)));
        let (word, empty_irq) = ipc.recv(1);
        assert_eq!(word, 0xDEAD_BEEF);
        assert_eq!(empty_irq, Some((0, ipc::IRQ_IPC_SEND_DONE)));
    }
}
