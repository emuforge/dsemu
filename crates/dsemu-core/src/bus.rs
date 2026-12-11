//! Nintendo DS (NTR) dual-CPU memory bus, I/O register routing, waitstate tables,
//! DMA execution, IRQ controller, event dispatch, and non-network Wi-Fi stub.
//!
//! Ported from melonDS `NDS.cpp`, `DMA.cpp`, and `Wifi.cpp` (GPL-3.0-or-later).

use crate::arm::ArmBus;
use crate::bios::{free_bios_ntr_arm7, free_bios_ntr_arm9};
use crate::cart::{CartAction, Cartridge, NdsCartSlot};
use crate::dma::{
    DmaChannel, DmaWriteAction, IRQ_DMA0, MEM7_GBA_ROM, MEM7_MAIN_RAM, MEM7_WIFI0, MEM7_WIFI1,
    MEM9_GBA_ROM, MEM9_MAIN_RAM,
};
use crate::gpu::gpu3d::GxAction;
use crate::gpu::gpu3d_soft::Gpu3dRenderer;
use crate::gpu::hw::HwGraphicsBackend;
use crate::gpu::{Gpu, GpuAction, LCD_FINISH_FRAME, LCD_START_HBLANK, LCD_START_SCANLINE};
use crate::ipc::Ipc;
use crate::math::MathUnit;
use crate::rtc::Rtc;
use crate::scheduler::{EventId, Scheduler};
use crate::spi::{Firmware, SpiHost};
use crate::spu::{Spu, SpuBus};
use crate::timers::Timers;

/// Size of NTR Main RAM (4 MB).
pub const MAIN_RAM_SIZE: usize = 4 * 1024 * 1024;
/// Address mask for NTR Main RAM.
pub const MAIN_RAM_MASK: u32 = (MAIN_RAM_SIZE as u32) - 1;
/// Size of Shared WRAM (32 KB).
pub const SHARED_WRAM_SIZE: usize = 32 * 1024;
/// Size of ARM7-private WRAM (64 KB).
pub const ARM7_WRAM_SIZE: usize = 64 * 1024;

// Memory region tags matching melonDS `NDS.h`.
const MEM9_BIOS: u32 = 0x0000_0004;
const MEM9_WRAM: u32 = 0x0000_0010;
const MEM9_IO: u32 = 0x0000_0020;
const MEM9_PAL: u32 = 0x0000_0040;
const MEM9_OAM: u32 = 0x0000_0080;
const MEM9_VRAM: u32 = 0x0000_0100;
const MEM9_GBA_RAM: u32 = 0x0004_0000;

const MEM7_BIOS: u32 = 0x0000_0001;
const MEM7_WRAM: u32 = 0x0000_0004;
const MEM7_IO: u32 = 0x0000_0008;
const MEM7_VRAM: u32 = 0x0000_0040;
const MEM7_GBA_RAM: u32 = 0x0000_0200;

/// IRQ bit: RTC (`7`).
pub const IRQ_RTC: u32 = 7;
/// IRQ bit: keypad match (`12`).
pub const IRQ_KEYPAD: u32 = 12;
/// IRQ bit: Slot-1 cart transfer done (`19`).
pub const IRQ_CART_XFER_DONE: u32 = 19;
/// IRQ bit: GXFIFO (`21`).
pub const IRQ_GXFIFO: u32 = 21;
/// IRQ bit: lid opened (`22`).
pub const IRQ_LID_OPEN: u32 = 22;
/// IRQ bit: ARM7 SPI transfer done (`23`).
pub const IRQ_SPI: u32 = 23;
/// IRQ bit: ARM7 Wi-Fi (`24`).
pub const IRQ_WIFI: u32 = 24;

/// `cpu_stop` mask for any running ARM9 DMA channel.
pub const CPU_STOP_DMA9: u32 = 0x0000_000F;
/// `cpu_stop` mask for any running ARM7 DMA channel.
pub const CPU_STOP_DMA7: u32 = 0x000F_0000;
/// `cpu_stop` bit: waking from sleep mode.
pub const CPU_STOP_WAKEUP: u32 = 1 << 29;
/// `cpu_stop` bit: console in sleep mode.
pub const CPU_STOP_SLEEP: u32 = 1 << 30;
/// `cpu_stop` bit: ARM9 stalled on full GXFIFO.
pub const CPU_STOP_GX_STALL: u32 = 1 << 31;

/// Minimal non-network Wi-Fi I/O and 8 KB RAM stub (`0x04800000..0x04810000`)
/// matching melonDS's non-network register, power-state, and `Event_Wifi` microsecond
/// timer behavior so retail games that initialize the wireless hardware at boot run
/// identically.
#[derive(Clone)]
pub struct WifiStub {
    pub(crate) ram: Box<[u8; 0x2000]>,
    pub(crate) io: Box<[u16; 0x800]>,
    pub(crate) bb_regs: [u8; 0x100],
    pub(crate) bb_regs_ro: [u8; 0x100],
    pub(crate) random: u16,
    pub(crate) enabled: bool,
    pub(crate) power_on: bool,
    pub(crate) timer_error: i32,
    pub(crate) us_timestamp: u64,
    pub(crate) us_counter: u64,
    pub(crate) us_compare: u64,
    pub(crate) block_beacon_irq14: bool,
    pub(crate) cmd_counter: u32,
    pub(crate) us_until_power_on: i32,
}

impl Default for WifiStub {
    fn default() -> Self {
        Self::new()
    }
}

impl WifiStub {
    const TIMER_INTERVAL: u32 = 8;
    const TIME_CHECK_MASK: u32 = !(Self::TIMER_INTERVAL - 1);

    /// Creates and resets a Wi-Fi hardware stub.
    #[must_use]
    pub fn new() -> Self {
        let mut w = Self {
            ram: vec![0u8; 0x2000].into_boxed_slice().try_into().unwrap(),
            io: vec![0u16; 0x800].into_boxed_slice().try_into().unwrap(),
            bb_regs: [0; 0x100],
            bb_regs_ro: [0; 0x100],
            random: 1,
            enabled: false,
            power_on: false,
            timer_error: 0,
            us_timestamp: 0,
            us_counter: 0,
            us_compare: 0,
            block_beacon_irq14: false,
            cmd_counter: 0,
            us_until_power_on: 0,
        };
        w.reset(0x20);
        w
    }

    /// Resets Wi-Fi stub registers and RAM for firmware `console_type` (`0x20`/`0x43` = DS Lite).
    pub fn reset(&mut self, console_type: u8) {
        self.ram.fill(0);
        self.io.fill(0);
        self.bb_regs.fill(0);
        self.bb_regs_ro.fill(0);
        self.random = 1;
        self.enabled = false;
        self.power_on = false;
        self.timer_error = 0;
        self.us_timestamp = 0;
        self.us_counter = 0;
        self.us_compare = 0;
        self.block_beacon_irq14 = false;
        self.cmd_counter = 0;
        self.us_until_power_on = 0;

        self.io[0x000] = match console_type {
            0x20 | 0x43 | 0x57 => 0xC340, // DS Lite / iQue DS Lite / DSi
            _ => 0x1440,                  // DS / iQue DS
        };
        self.io[0x018 >> 1] = 0xFFFF;
        self.io[0x01A >> 1] = 0xFFFF;
        self.io[0x01C >> 1] = 0xFFFF;
        self.io[0x020 >> 1] = 0xFFFF;
        self.io[0x022 >> 1] = 0xFFFF;
        self.io[0x024 >> 1] = 0xFFFF;
        self.io[0x036 >> 1] = 0x0001; // W_PowerUS

        let fixed = [
            (0x00usize, 0x6Du8),
            (0x0D, 0x00),
            (0x0E, 0x00),
            (0x0F, 0x00),
            (0x10, 0x00),
            (0x11, 0x00),
            (0x12, 0x00),
            (0x16, 0x00),
            (0x17, 0x00),
            (0x18, 0x00),
            (0x19, 0x00),
            (0x1A, 0x00),
            (0x27, 0x00),
            (0x4D, 0x00),
            (0x5D, 0x01),
            (0x5E, 0x00),
            (0x5F, 0x00),
            (0x60, 0x00),
            (0x61, 0x00),
            (0x64, 0xFF),
            (0x66, 0x00),
        ];
        for (id, val) in fixed {
            self.bb_regs[id] = val;
            self.bb_regs_ro[id] = 1;
        }
        for i in 0x69..0x100 {
            self.bb_regs[i] = 0;
            self.bb_regs_ro[i] = 1;
        }
    }

    fn schedule_timer(&mut self, first: bool, sched: &mut Scheduler, now: u64) -> Option<u64> {
        if first {
            self.timer_error = 0;
        }
        let mut cycles = 33_513_982_i32 * Self::TIMER_INTERVAL as i32;
        cycles -= self.timer_error;
        let delay = (cycles + 999_999) / 1_000_000;
        self.timer_error = (delay * 1_000_000) - cycles;
        sched.schedule(EventId::Wifi, !first, now, delay, 0, 0)
    }

    fn update_power_on(&mut self, sched: &mut Scheduler, now: u64) -> Option<u64> {
        let on = self.enabled && (self.io[0x036 >> 1] & 1) == 0;
        if on == self.power_on {
            return None;
        }
        self.power_on = on;
        if on {
            self.schedule_timer(true, sched, now)
        } else {
            sched.cancel(EventId::Wifi);
            None
        }
    }

    /// Updates `POWCNT2` bit 1 (Wi-Fi power). Returns scheduled `EventId::Wifi` timestamp if started.
    pub fn set_power_cnt(&mut self, val: u16, sched: &mut Scheduler, now: u64) -> Option<u64> {
        self.enabled = (val & 2) != 0;
        self.update_power_on(sched, now)
    }

    fn set_irq_bit(&mut self, irq: u32) -> bool {
        let old = self.io[0x010 >> 1] & self.io[0x012 >> 1];
        self.io[0x010 >> 1] |= 1 << irq;
        let new = self.io[0x010 >> 1] & self.io[0x012 >> 1];
        old == 0 && new != 0
    }

    fn set_status(&mut self, status: u16) {
        const RFPINS: [u16; 10] = [0x04, 0x84, 0, 0x46, 0, 0x84, 0x87, 0, 0x46, 0x04];
        self.io[0x214 >> 1] = status;
        self.io[0x19C >> 1] = RFPINS[status as usize];
    }

    fn update_power_status(&mut self, mut power: i32) -> bool {
        let mut curflags = 0i32;
        if self.io[0x034 >> 1] == 1 {
            curflags |= 1;
        }
        if (self.io[0x03C >> 1] & (1 << 9)) == 0 {
            curflags |= 2;
        }
        let mut reqflags = curflags;

        if (self.io[0x040 >> 1] & (1 << 15)) != 0 {
            reqflags = if (self.io[0x040 >> 1] & 1) != 0 { 0 } else { 3 };
        } else if (self.io[0x004 >> 1] & 1) == 0 {
            reqflags = 0;
        } else {
            if power == 0 {
                if (self.io[0x03C >> 1] & 0x0202) == 0x0202 {
                    power = 1;
                } else if (self.io[0x03C >> 1] & 0x0201) == 0x0001 {
                    power = -1;
                }
            }
            if power == -1 && (self.io[0x048 >> 1] & 1) != 0 {
                power = 0;
            }
            if power == 1 {
                reqflags = 3;
            } else if power == -1 {
                reqflags = if self.io[0x048 >> 1] != 0 { 3 } else { 0 };
            } else if (self.io[0x048 >> 1] & 2) != 0 {
                reqflags = 3;
            }
        }

        if reqflags == curflags {
            return false;
        }

        if (reqflags & 1) != 0 {
            if (curflags & 1) == 0 {
                self.io[0x034 >> 1] = 1;
                self.set_status(1);
            }
        } else {
            self.io[0x034 >> 1] = 0;
            self.set_status(9);
        }

        let mut raise_irq = false;
        if (reqflags & 2) != 0 {
            self.io[0x03C >> 1] |= 1 << 8;
            if (curflags & 2) == 0 && self.us_until_power_on == 0 {
                self.us_until_power_on = -2048;
                raise_irq |= self.set_irq_bit(11);
            }
        } else {
            self.io[0x03C >> 1] &= !(1 << 0);
            self.io[0x03C >> 1] &= !(1 << 8);
            self.io[0x03C >> 1] |= 1 << 9;
            self.us_until_power_on = 0;
        }
        raise_irq
    }

    fn set_irq14(&mut self, source: i32) -> bool {
        if source != 2 {
            self.io[0x11C >> 1] = self.io[0x08C >> 1];
        }
        if self.block_beacon_irq14 && source == 1 {
            return false;
        }
        if (self.io[0x0EA >> 1] & 1) == 0 {
            return false;
        }
        let raise = self.set_irq_bit(14);
        self.io[0x134 >> 1] = 0xFFFF;
        self.io[0x0B0 >> 1] &= 0xFFF2;
        if self.io[0x088 >> 1] == 0 {
            self.io[0x088 >> 1] = self.io[0x08E >> 1];
        }
        self.io[0x088 >> 1] = self.io[0x088 >> 1].wrapping_sub(1);
        raise
    }

    /// Advances the 8-microsecond `EventId::Wifi` timer. Returns `(raise_arm7_irq, next_event_ts)`.
    pub fn us_timer(&mut self, sched: &mut Scheduler, now: u64) -> (bool, Option<u64>) {
        self.us_timestamp = self.us_timestamp.wrapping_add(u64::from(Self::TIMER_INTERVAL));
        let mut raise_irq = false;

        if self.us_until_power_on < 0 {
            self.us_until_power_on += Self::TIMER_INTERVAL as i32;
            if self.us_until_power_on >= 0 {
                self.us_until_power_on = 0;
                self.io[0x03C >> 1] = 0;
                self.set_status(1);
                raise_irq |= self.update_power_status(0);
            }
        }

        if self.io[0x0E8 >> 1] != 0 {
            self.us_counter = self.us_counter.wrapping_add(u64::from(Self::TIMER_INTERVAL));
            let uspart = (self.us_counter & 0x3FF) as u32;
            if self.io[0x0EA >> 1] != 0 {
                let beaconus = (u32::from(self.io[0x11C >> 1]) << 10) | (0x3FF - uspart);
                if (beaconus & Self::TIME_CHECK_MASK)
                    == (u32::from(self.io[0x110 >> 1]) & Self::TIME_CHECK_MASK)
                {
                    raise_irq |= self.set_irq_bit(15);
                    if (self.io[0x038 >> 1] & 1) != 0 {
                        raise_irq |= self.update_power_status(1);
                    }
                }
            }
            if (uspart & Self::TIME_CHECK_MASK) == 0 {
                // MS timer (every 1024 us)
                if self.io[0x11C >> 1] > 0 {
                    self.io[0x11C >> 1] -= 1;
                    if self.io[0x11C >> 1] == 0 {
                        raise_irq |= self.set_irq14(1);
                    }
                }
                if self.io[0x134 >> 1] > 0 {
                    self.io[0x134 >> 1] -= 1;
                    if self.io[0x134 >> 1] == 0 {
                        raise_irq |= self.set_irq_bit(13);
                        if (self.io[0x006 >> 1] & 7) == 0 && (self.io[0x038 >> 1] & 2) == 0 {
                            raise_irq |= self.update_power_status(-1);
                        }
                    }
                }
            }
        }

        if (self.io[0x0EE >> 1] & 1) != 0 && self.cmd_counter > 0 {
            self.cmd_counter = self.cmd_counter.saturating_sub(Self::TIMER_INTERVAL);
        }
        if self.io[0x10C >> 1] != 0 {
            self.io[0x10C >> 1] = self.io[0x10C >> 1].saturating_sub(Self::TIMER_INTERVAL as u16);
        }

        let next = self.schedule_timer(false, sched, now);
        (raise_irq, next)
    }

    /// Reads a 16-bit Wi-Fi register or Wi-Fi RAM halfword.
    pub fn read16(&mut self, addr: u32) -> u16 {
        if addr >= 0x0481_0000 {
            return 0;
        }
        let off = (addr & 0x7FFE) as usize;
        if (0x4000..0x6000).contains(&off) {
            let a = off & 0x1FFE;
            return u16::from_le_bytes([self.ram[a], self.ram[a + 1]]);
        }
        if (0x2000..0x4000).contains(&off) {
            return 0xFFFF;
        }
        let reg = off & 0xFFE;
        match reg {
            0x044 => {
                self.random =
                    (self.random & 1) ^ (((self.random & 0x3FF) << 1) | (self.random >> 10));
                self.random
            }
            0x0BC => self.io[0x0BC >> 1] & 0x0003,
            0x0F8 => (self.us_counter & 0xFFFF) as u16,
            0x0FA => ((self.us_counter >> 16) & 0xFFFF) as u16,
            0x0FC => ((self.us_counter >> 32) & 0xFFFF) as u16,
            0x0FE => (self.us_counter >> 48) as u16,
            0x0F0 => (self.us_compare & 0xFFFF) as u16,
            0x0F2 => ((self.us_compare >> 16) & 0xFFFF) as u16,
            0x0F4 => ((self.us_compare >> 32) & 0xFFFF) as u16,
            0x0F6 => (self.us_compare >> 48) as u16,
            0x118 => self.cmd_counter.div_ceil(10) as u16,
            0x15C => {
                // W_BBRead
                let cnt = self.io[0x158 >> 1];
                if (cnt & 0xF000) == 0x6000 {
                    u16::from(self.bb_regs[(cnt & 0xFF) as usize])
                } else {
                    0
                }
            }
            0x15E | 0x180 => 0, // W_BBBusy, W_RFBusy
            0x0B6 => self.io[0x0B6 >> 1] & 0x001F,
            0x1D0 | 0x1D2 | 0x1D4 | 0x1D6 | 0x1D8 | 0x1DA | 0x1DC | 0x1DE => {
                let ret = self.io[reg >> 1];
                self.io[reg >> 1] = 0;
                ret
            }
            _ => self.io[reg >> 1],
        }
    }

    /// Writes a 16-bit Wi-Fi register or Wi-Fi RAM halfword.
    /// Returns `(raise_arm7_irq, scheduled_event_ts)`.
    pub fn write16(
        &mut self,
        addr: u32,
        val: u16,
        sched: &mut Scheduler,
        now: u64,
    ) -> (bool, Option<u64>) {
        if addr >= 0x0481_0000 {
            return (false, None);
        }
        let off = (addr & 0x7FFE) as usize;
        if (0x4000..0x6000).contains(&off) {
            let a = off & 0x1FFE;
            self.ram[a..a + 2].copy_from_slice(&val.to_le_bytes());
            return (false, None);
        }
        if (0x2000..0x4000).contains(&off) {
            return (false, None);
        }
        let reg = off & 0xFFE;
        let mut raise_irq = false;
        let mut next_ts = None;
        match reg {
            0x000 | 0x044 | 0x15C | 0x15E | 0x180 => {}
            0x004 => {
                // W_ModeReset
                let oldval = self.io[0x004 >> 1];
                self.io[0x004 >> 1] = val & 0x0001;
                if (oldval & 1) == 0 && (val & 1) != 0 {
                    self.io[0x27C >> 1] = 0x0005;
                    raise_irq |= self.update_power_status(0);
                } else if (oldval & 1) != 0 && (val & 1) == 0 {
                    self.io[0x27C >> 1] = 0x000A;
                    raise_irq |= self.update_power_status(0);
                }
                if (val & 0x2000) != 0 {
                    self.io[0x056 >> 1] = 0;
                    self.io[0x0C0 >> 1] = 0;
                    self.io[0x0C4 >> 1] = 0;
                    self.io[0x1A4 >> 1] = 0;
                    self.io[0x278 >> 1] = 0x000F;
                }
                if (val & 0x4000) != 0 {
                    self.io[0x006 >> 1] = 0;
                    self.io[0x008 >> 1] = 0;
                    self.io[0x00A >> 1] = 0;
                    self.io[0x018 >> 1] = 0;
                    self.io[0x01A >> 1] = 0;
                    self.io[0x01C >> 1] = 0;
                    self.io[0x020 >> 1] = 0;
                    self.io[0x022 >> 1] = 0;
                    self.io[0x024 >> 1] = 0;
                    self.io[0x028 >> 1] = 0;
                    self.io[0x02A >> 1] = 0;
                    self.io[0x02C >> 1] = 0x0707;
                    self.io[0x02E >> 1] = 0;
                    self.io[0x050 >> 1] = 0x4000;
                    self.io[0x052 >> 1] = 0x4800;
                    self.io[0x084 >> 1] = 0;
                    self.io[0x0BC >> 1] = 0x0001;
                    self.io[0x0D0 >> 1] = 0x0401;
                    self.io[0x0D4 >> 1] = 0x0001;
                    self.io[0x0E0 >> 1] = 0x0008;
                    self.io[0x0EC >> 1] = 0x3F03;
                    self.io[0x194 >> 1] = 0;
                    self.io[0x198 >> 1] = 0;
                    self.io[0x1A2 >> 1] = 0x0001;
                    self.io[0x224 >> 1] = 0x0003;
                    self.io[0x230 >> 1] = 0x0047;
                }
            }
            0x006 => {
                let v = val & 0x007F;
                self.io[0x006 >> 1] = v;
                if (self.io[0x038 >> 1] & 2) != 0 {
                    if (v & 7) == 1 {
                        self.io[0x048 >> 1] |= 2;
                    } else if (v & 7) == 2 {
                        self.io[0x048 >> 1] = 3;
                    }
                    if (v & 7) != 3 {
                        self.io[0x03C >> 1] &= 0x0300;
                    }
                    raise_irq |= self.update_power_status(0);
                }
            }
            0x010 => self.io[0x010 >> 1] &= !val,
            0x012 => {
                let old = self.io[0x010 >> 1] & self.io[0x012 >> 1];
                self.io[0x012 >> 1] = val;
                let new = self.io[0x010 >> 1] & self.io[0x012 >> 1];
                raise_irq = old == 0 && new != 0;
            }
            0x21C => {
                let old = self.io[0x010 >> 1] & self.io[0x012 >> 1];
                self.io[0x010 >> 1] |= val & 0xFBFF;
                let new = self.io[0x010 >> 1] & self.io[0x012 >> 1];
                raise_irq = old == 0 && new != 0;
            }
            0x028 => self.io[0x028 >> 1] = val & 0x000F,
            0x02A => self.io[0x02A >> 1] = val & 0x07FF,
            0x036 => {
                self.io[0x036 >> 1] = val & 0x0003;
                next_ts = self.update_power_on(sched, now);
            }
            0x038 => {
                self.io[0x038 >> 1] = val & 0x0003;
                if (val & 2) != 0 {
                    let wep = self.io[0x006 >> 1] & 7;
                    if wep == 1 {
                        self.io[0x048 >> 1] |= 2;
                    } else if wep == 2 {
                        self.io[0x048 >> 1] = 3;
                    }
                    raise_irq |= self.update_power_status(0);
                }
            }
            0x03C => {
                if (self.io[0x006 >> 1] & 7) == 3 {
                    let mut v = (self.io[0x03C >> 1] & 0x0300) | (val & 0x0003);
                    if (v & 0x0300) == 0x0200 {
                        v &= !1;
                    } else {
                        v &= !2;
                    }
                    if (v & (1 << 9)) == 0 {
                        v &= !(1 << 8);
                    }
                    self.io[0x03C >> 1] = v;
                    raise_irq |= self.update_power_status(0);
                }
            }
            0x040 => {
                self.io[0x040 >> 1] = val & 0x8001;
                raise_irq |= self.update_power_status(0);
            }
            0x048 => {
                self.io[0x048 >> 1] = val & 0x0003;
                if (self.io[0x038 >> 1] & 2) != 0 {
                    let wep = self.io[0x006 >> 1] & 7;
                    if wep == 1 {
                        self.io[0x048 >> 1] |= 2;
                    } else if wep == 2 {
                        self.io[0x048 >> 1] = 3;
                    }
                }
                raise_irq |= self.update_power_status(0);
            }
            0x0E8 => self.io[0x0E8 >> 1] = val & 0x0001,
            0x0EA => {
                if (val & 2) != 0 {
                    raise_irq |= self.set_irq14(2);
                }
                self.io[0x0EA >> 1] = val & 0x0001;
            }
            0x0F8 => self.us_counter = (self.us_counter & !0xFFFF) | u64::from(val),
            0x0FA => {
                self.us_counter = (self.us_counter & !0xFFFF_0000) | (u64::from(val) << 16);
            }
            0x0FC => {
                self.us_counter = (self.us_counter & !0xFFFF_0000_0000) | (u64::from(val) << 32);
            }
            0x0FE => {
                self.us_counter =
                    (self.us_counter & !0xFFFF_0000_0000_0000) | (u64::from(val) << 48);
            }
            0x0F0 => {
                self.us_compare = (self.us_compare & !0xFFFF) | u64::from(val & 0xFC00);
                if (val & 1) != 0 {
                    self.block_beacon_irq14 = true;
                }
            }
            0x0F2 => {
                self.us_compare = (self.us_compare & !0xFFFF_0000) | (u64::from(val) << 16);
            }
            0x0F4 => {
                self.us_compare = (self.us_compare & !0xFFFF_0000_0000) | (u64::from(val) << 32);
            }
            0x0F6 => {
                self.us_compare =
                    (self.us_compare & !0xFFFF_0000_0000_0000) | (u64::from(val) << 48);
            }
            0x118 => self.cmd_counter = u32::from(val) * 10,
            0x158 => {
                // W_BBCnt
                self.io[0x158 >> 1] = val;
                if (val & 0xF000) == 0x5000 {
                    let id = (val & 0xFF) as usize;
                    if self.bb_regs_ro[id] == 0 {
                        self.bb_regs[id] = (self.io[0x15A >> 1] & 0xFF) as u8;
                    }
                }
            }
            0x184 => self.io[0x184 >> 1] = val & 0x413F,
            _ => self.io[reg >> 1] = val,
        }
        (raise_irq, next_ts)
    }
}

/// Complete Nintendo DS NTR memory bus and hardware peripherals.
#[derive(Clone)]
pub struct Bus {
    /// 4 MB Main RAM.
    pub main_ram: Box<[u8; MAIN_RAM_SIZE]>,
    /// 32 KB Shared WRAM.
    pub shared_wram: Box<[u8; SHARED_WRAM_SIZE]>,
    /// 64 KB ARM7 private WRAM.
    pub arm7_wram: Box<[u8; ARM7_WRAM_SIZE]>,
    /// 4 KB ARM9 BIOS (FreeBIOS).
    pub arm9_bios: Box<[u8; 4 * 1024]>,
    /// 16 KB ARM7 BIOS (FreeBIOS).
    pub arm7_bios: Box<[u8; 16 * 1024]>,
    /// ARM7 BIOS read protection boundary (`BIOSPROT`).
    pub arm7_bios_prot: u16,

    /// `WRAMCNT` (`0x04000247` on ARM9, `0x04000241` on ARM7).
    pub wram_cnt: u8,
    /// ARM9 Shared WRAM window base offset.
    pub swram9_base: usize,
    /// ARM9 Shared WRAM window address mask (`0` when unmapped).
    pub swram9_mask: usize,
    /// ARM7 Shared WRAM window base offset.
    pub swram7_base: usize,
    /// ARM7 Shared WRAM window address mask (`0` when unmapped).
    pub swram7_mask: usize,

    // Dynamic waitstate rows for GBA slot (0x08..0x0B) and Wi-Fi (0x0480..0x0481).
    gba_rom_region9: u32,
    gba_rom_timings9: [u8; 8],
    gba_ram_region9: u32,
    gba_ram_timings9: [u8; 8],
    gba_rom_region7: u32,
    gba_rom_timings7: [u8; 4],
    gba_ram_region7: u32,
    gba_ram_timings7: [u8; 4],
    wifi0_timings7: [u8; 4],
    wifi1_timings7: [u8; 4],
    /// Pending 4 KB page range requiring `Arm9::update_region_timings`.
    pub(crate) arm9_timings_dirty: Option<(u32, u32)>,

    /// Event scheduler on 33.513982 MHz clock.
    pub scheduler: Scheduler,
    /// Graphics subsystem (VRAM, 2D A/B, 3D geometry + software renderer).
    pub gpu: Gpu,
    /// Sound Processing Unit (16 channels + 2 capture units + 48 kHz output).
    pub spu: Spu,
    /// ARM7 SPI bus (PowerMan, SPI Firmware, Touchscreen).
    pub spi: SpiHost,
    /// Seiko S-35180A Real-Time Clock.
    pub rtc: Rtc,
    /// Slot-1 Nintendo DS cartridge slot.
    pub cart_slot: NdsCartSlot,
    /// Hardware timers (4 ARM9 + 4 ARM7).
    pub timers: Timers,
    /// DMA channels (0..4 ARM9, 4..8 ARM7).
    pub dmas: [DmaChannel; 8],
    /// ARM9 `DMA0..3FILL` registers (`0x040000E0..0x040000EF`).
    pub dma9_fill: [u32; 4],
    /// ARM9 <-> ARM7 IPC sync and FIFOs.
    pub ipc: Ipc,
    /// ARM9 hardware divider and square root unit.
    pub math: MathUnit,
    /// Non-network Wi-Fi stub.
    pub wifi: WifiStub,

    /// Currently executing CPU (`0` = ARM9, `1` = ARM7).
    pub cur_cpu: usize,
    /// CPU timestamps (`[0]` = ARM9 in 67 MHz ticks, `[1]` = ARM7 in 33 MHz ticks).
    pub cpu_timestamp: [u64; 2],
    /// CPU execution slice targets.
    pub cpu_target: [u64; 2],

    /// `IME` registers (`[0]` ARM9, `[1]` ARM7).
    pub ime: [u32; 2],
    /// `IE` registers.
    pub ie: [u32; 2],
    /// `IF` registers.
    pub if_reg: [u32; 2],
    /// Pending halt requests for ARM9 / ARM7 (`0` = none, `1` = halt, `2` = stop).
    pub halt_req: [u8; 2],
    /// Combined event bitmask per CPU: bit 0 = IRQ pending, bit 1 = halt_req, bit 2 = target lowered.
    pub cpu_event_mask: [u8; 2],

    /// Whether a JIT backend is currently active (enables dirty code-page tracking).
    pub jit_active: bool,
    /// Monotonic counter bumped on reset, `WRAMCNT` remap, direct boot, or savestate load.
    pub code_epoch: u64,
    /// Summary dirty region mask: bit 0 = Main RAM, bit 1 = Shared WRAM, bit 2 = ARM7 WRAM.
    pub code_dirty_regions: u8,
    /// Summary mask of non-zero words in `code_dirty_main` (bit `w` => `code_dirty_main[w] != 0`).
    pub code_dirty_main_summary: u64,
    /// 1 KB dirty page bitmask for 4 MB Main RAM (`4096` pages = `64 x 64` bits).
    pub code_dirty_main: Box<[u64; 64]>,
    /// 1 KB dirty page bitmask for 32 KB Shared WRAM (`32` pages).
    pub code_dirty_swram: u32,
    /// 1 KB dirty page bitmask for 64 KB ARM7 WRAM (`64` pages).
    pub code_dirty_wram7: u64,
    /// Active stop/stall bitmask (`CPU_STOP_*`).
    pub cpu_stop: u32,

    /// `EXMEMCNT` / `EXMEMSTAT` registers.
    pub ex_mem_cnt: [u16; 2],
    /// ARM9 `POSTFLG`.
    pub post_flag9: u8,
    /// ARM7 `POSTFLG`.
    pub post_flag7: u8,
    /// ARM9 `POWCNT1` (`0x04000304`).
    pub power_control9: u16,
    /// ARM7 `POWCNT2` (`0x04000304`).
    pub power_control7: u16,
    /// ARM7 `WIFIWAITCNT` (`0x04000206`).
    pub wifi_wait_cnt: u16,
    /// Combined `KEYINPUT` (low 16) + `EXTKEYIN` (high 16).
    pub key_input: u32,
    /// `KEYCNT` registers (`[0]` ARM9, `[1]` ARM7).
    pub key_cnt: [u16; 2],
    /// ARM7 `RCNT` (`0x04000134`).
    pub rcnt: u16,

    /// Empty Slot-2 open-bus decay value matching melonDS `GBACartSlot`.
    pub(crate) gba_open_bus_decay: u16,

    /// Whether the emulated console is running (false after power-off or bad exception).
    pub running: bool,
    /// Total frames run.
    pub num_frames: u32,
    /// Total lag frames (no `KEYINPUT` read by ARM9).
    pub num_lag_frames: u32,
    /// Set true at start of frame, cleared on ARM9 `KEYINPUT` read.
    pub lag_frame_flag: bool,
    /// System timestamp at start of current frame.
    pub frame_start_timestamp: u64,
    pub(crate) last_sys_clock_cycles: u64,
}

impl Default for Bus {
    fn default() -> Self {
        Self::new()
    }
}

impl Bus {
    /// Allocates a new Nintendo DS NTR bus with built-in FreeBIOS and generated SPI firmware.
    #[must_use]
    pub fn new() -> Self {
        let mut bus = Self {
            main_ram: vec![0u8; MAIN_RAM_SIZE].into_boxed_slice().try_into().unwrap(),
            shared_wram: vec![0u8; SHARED_WRAM_SIZE].into_boxed_slice().try_into().unwrap(),
            arm7_wram: vec![0u8; ARM7_WRAM_SIZE].into_boxed_slice().try_into().unwrap(),
            arm9_bios: free_bios_ntr_arm9(),
            arm7_bios: free_bios_ntr_arm7(),
            arm7_bios_prot: 0,
            wram_cnt: 0xFF,
            swram9_base: 0,
            swram9_mask: 0,
            swram7_base: 0,
            swram7_mask: 0,
            gba_rom_region9: 0,
            gba_rom_timings9: [4, 1, 4, 1, 1, 1, 1, 1],
            gba_ram_region9: 0,
            gba_ram_timings9: [4, 1, 4, 1, 1, 1, 1, 1],
            gba_rom_region7: 0,
            gba_rom_timings7: [1, 1, 1, 1],
            gba_ram_region7: 0,
            gba_ram_timings7: [1, 1, 1, 1],
            wifi0_timings7: [1, 1, 1, 1],
            wifi1_timings7: [1, 1, 1, 1],
            arm9_timings_dirty: None,
            scheduler: Scheduler::new(),
            gpu: Gpu::new(),
            spu: Spu::new(),
            spi: SpiHost::new(Firmware::new_ntr()),
            rtc: Rtc::new(),
            cart_slot: NdsCartSlot::new(),
            timers: Timers::new(),
            dmas: [
                DmaChannel::new(0, 0),
                DmaChannel::new(0, 1),
                DmaChannel::new(0, 2),
                DmaChannel::new(0, 3),
                DmaChannel::new(1, 0),
                DmaChannel::new(1, 1),
                DmaChannel::new(1, 2),
                DmaChannel::new(1, 3),
            ],
            dma9_fill: [0; 4],
            ipc: Ipc::default(),
            math: MathUnit::default(),
            wifi: WifiStub::new(),
            cur_cpu: 0,
            cpu_timestamp: [0; 2],
            cpu_target: [0; 2],
            ime: [0; 2],
            ie: [0; 2],
            if_reg: [0; 2],
            halt_req: [0; 2],
            cpu_event_mask: [0; 2],
            jit_active: false,
            code_epoch: 1,
            code_dirty_regions: 0,
            code_dirty_main_summary: 0,
            code_dirty_main: Box::new([0u64; 64]),
            code_dirty_swram: 0,
            code_dirty_wram7: 0,
            cpu_stop: 0,
            ex_mem_cnt: [0x6000; 2],
            post_flag9: 0,
            post_flag7: 0,
            power_control9: 0,
            power_control7: 0,
            wifi_wait_cnt: 0,
            key_input: 0x007F_03FF,
            key_cnt: [0; 2],
            rcnt: 0,
            gba_open_bus_decay: 0xFE08,
            running: true,
            num_frames: 0,
            num_lag_frames: 0,
            lag_frame_flag: false,
            frame_start_timestamp: 0,
            last_sys_clock_cycles: 0,
        };
        bus.reset();
        bus
    }

    /// Resets all bus memories, registers, timings, and subsystems to power-on state.
    pub fn reset(&mut self) {
        self.arm9_bios.copy_from_slice(&free_bios_ntr_arm9()[..]);
        self.arm7_bios.copy_from_slice(&free_bios_ntr_arm7()[..]);

        self.cur_cpu = 0;
        self.cpu_timestamp = [0; 2];
        self.cpu_target = [0; 2];
        self.scheduler.reset();

        self.init_timings();

        self.main_ram.fill(0);
        self.shared_wram.fill(0);
        self.arm7_wram.fill(0);
        self.code_epoch = self.code_epoch.wrapping_add(1);
        self.code_dirty_regions = 0;
        self.code_dirty_main_summary = 0;
        self.code_dirty_main.fill(0);
        self.code_dirty_swram = 0;
        self.code_dirty_wram7 = 0;

        self.wram_cnt = 0xFF;
        self.map_shared_wram(0);

        self.ex_mem_cnt = [0x6000; 2];
        self.set_gba_slot_timings();

        self.ime = [0; 2];
        self.ie = [0; 2];
        self.if_reg = [0; 2];
        self.halt_req = [0; 2];
        self.cpu_event_mask = [0; 2];
        self.cpu_stop = 0;

        self.post_flag9 = 0;
        self.post_flag7 = 0;
        self.power_control9 = 0;
        self.power_control7 = 0;

        self.wifi_wait_cnt = 0xFFFF;
        self.set_wifi_wait_cnt(0);

        self.arm7_bios_prot = 0;
        self.ipc.reset();
        self.math.reset();
        self.timers.reset();
        for dma in &mut self.dmas {
            dma.reset();
        }
        self.dma9_fill = [0; 4];

        self.key_input = 0x007F_03FF;
        self.key_cnt = [0; 2];
        self.rcnt = 0;
        self.running = true;
        self.num_frames = 0;
        self.num_lag_frames = 0;
        self.lag_frame_flag = false;
        self.frame_start_timestamp = 0;
        self.last_sys_clock_cycles = 0;

        self.gpu.reset();
        self.cart_slot.reset();
        let _ = self.spu.reset(&mut self.scheduler, 0);
        self.spi.reset();
        let _ = self.rtc.reset(&mut self.scheduler, 0);
        let console_type = self.spi.firmware_mem.firmware.data[0x1D];
        self.wifi.reset(console_type);
    }

    // ---- Bus timing tables ----

    #[inline(always)]
    const fn make_arm9_row(region: u32, buswidth: u8, nonseq: u8, seq: u8) -> [u8; 8] {
        let (n32, s32) = if buswidth == 16 { (nonseq + seq, seq + seq) } else { (nonseq, seq) };
        let cpu_n = if region == MEM9_MAIN_RAM { 0 } else { 3 };
        [nonseq + cpu_n, seq, n32 + cpu_n, s32, nonseq, seq, n32, s32]
    }

    #[inline(always)]
    const fn make_arm7_row(buswidth: u8, nonseq: u8, seq: u8) -> [u8; 4] {
        let (n32, s32) = if buswidth == 16 { (nonseq + seq, seq + seq) } else { (nonseq, seq) };
        [nonseq, seq, n32, s32]
    }

    #[inline(always)]
    fn mark_arm9_timings_dirty(&mut self, addrstart: u32, addrend: u32) {
        self.arm9_timings_dirty = Some(match self.arm9_timings_dirty {
            Some((ps, pe)) => (ps.min(addrstart), pe.max(addrend)),
            None => (addrstart, addrend),
        });
    }

    #[inline(always)]
    fn arm9_region_and_timings(&self, addr: u32) -> (u32, [u8; 8]) {
        match addr >> 24 {
            0x02 => (MEM9_MAIN_RAM, [8, 1, 9, 2, 8, 1, 9, 2]),
            0x03 => (MEM9_WRAM, [4, 1, 4, 1, 1, 1, 1, 1]),
            0x04 => (MEM9_IO, [4, 1, 4, 1, 1, 1, 1, 1]),
            0x05 => (MEM9_PAL, [4, 1, 5, 2, 1, 1, 2, 2]),
            0x06 => (MEM9_VRAM, [4, 1, 5, 2, 1, 1, 2, 2]),
            0x07 => (MEM9_OAM, [4, 1, 4, 1, 1, 1, 1, 1]),
            0x08 | 0x09 => (self.gba_rom_region9, self.gba_rom_timings9),
            0x0A => (self.gba_ram_region9, self.gba_ram_timings9),
            0xFF if (addr & 0xFFFF_0000) == 0xFFFF_0000 => (MEM9_BIOS, [4, 1, 4, 1, 1, 1, 1, 1]),
            _ => (0, [4, 1, 4, 1, 1, 1, 1, 1]),
        }
    }

    #[inline(always)]
    fn arm7_region_and_timings(&self, addr: u32) -> (u32, [u8; 4]) {
        match addr >> 24 {
            0x03 => (MEM7_WRAM, [1, 1, 1, 1]),
            0x02 => (MEM7_MAIN_RAM, [8, 1, 9, 2]),
            0x04 => {
                if addr < 0x0480_0000 {
                    (MEM7_IO, [1, 1, 1, 1])
                } else if addr < 0x0480_8000 {
                    (MEM7_WIFI0, self.wifi0_timings7)
                } else if addr < 0x0481_0000 {
                    (MEM7_WIFI1, self.wifi1_timings7)
                } else {
                    (0, [1, 1, 1, 1])
                }
            }
            0x06 => (MEM7_VRAM, [1, 1, 2, 2]),
            0x00 if addr < 0x0001_0000 => (MEM7_BIOS, [1, 1, 1, 1]),
            0x08 | 0x09 => (self.gba_rom_region7, self.gba_rom_timings7),
            0x0A => (self.gba_ram_region7, self.gba_ram_timings7),
            _ => (0, [1, 1, 1, 1]),
        }
    }

    fn init_timings(&mut self) {
        self.gba_rom_region9 = 0;
        self.gba_rom_timings9 = Self::make_arm9_row(0, 32, 1, 1);
        self.gba_ram_region9 = 0;
        self.gba_ram_timings9 = Self::make_arm9_row(0, 32, 1, 1);
        self.gba_rom_region7 = 0;
        self.gba_rom_timings7 = Self::make_arm7_row(32, 1, 1);
        self.gba_ram_region7 = 0;
        self.gba_ram_timings7 = Self::make_arm7_row(32, 1, 1);
        self.wifi0_timings7 = Self::make_arm7_row(32, 1, 1);
        self.wifi1_timings7 = Self::make_arm7_row(32, 1, 1);
        self.mark_arm9_timings_dirty(0x00000, 0x10_0000);
    }

    /// Maps Shared WRAM (`WRAMCNT` at `0x04000247`).
    pub fn map_shared_wram(&mut self, val: u8) {
        if val == self.wram_cnt {
            return;
        }
        self.wram_cnt = val;
        self.code_epoch = self.code_epoch.wrapping_add(1);
        match val & 0x3 {
            0 => {
                self.swram9_base = 0;
                self.swram9_mask = 0x7FFF;
                self.swram7_base = 0;
                self.swram7_mask = 0;
            }
            1 => {
                self.swram9_base = 0x4000;
                self.swram9_mask = 0x3FFF;
                self.swram7_base = 0;
                self.swram7_mask = 0x3FFF;
            }
            2 => {
                self.swram9_base = 0;
                self.swram9_mask = 0x3FFF;
                self.swram7_base = 0x4000;
                self.swram7_mask = 0x3FFF;
            }
            _ => {
                self.swram9_base = 0;
                self.swram9_mask = 0;
                self.swram7_base = 0;
                self.swram7_mask = 0x7FFF;
            }
        }
    }

    fn update_wifi_timings(&mut self) {
        if (self.power_control7 & 0x0002) != 0 {
            const NTIMINGS: [u8; 4] = [10, 8, 6, 18];
            let val = self.wifi_wait_cnt;
            self.wifi0_timings7 = Self::make_arm7_row(
                16,
                NTIMINGS[(val & 0x3) as usize],
                if (val & 0x4) != 0 { 4 } else { 6 },
            );
            self.wifi1_timings7 = Self::make_arm7_row(
                16,
                NTIMINGS[((val >> 3) & 0x3) as usize],
                if (val & 0x20) != 0 { 4 } else { 10 },
            );
        } else {
            self.wifi0_timings7 = Self::make_arm7_row(32, 1, 1);
            self.wifi1_timings7 = Self::make_arm7_row(32, 1, 1);
        }
    }

    /// Updates `WIFIWAITCNT` (`0x04000206` on ARM7).
    pub fn set_wifi_wait_cnt(&mut self, val: u16) {
        if self.wifi_wait_cnt == val {
            return;
        }
        self.wifi_wait_cnt = val;
        self.update_wifi_timings();
    }

    /// Rebuilds all derived bus waitstate tables and shared WRAM masks after savestate load.
    pub(crate) fn rebuild_after_load(&mut self) {
        let wram = self.wram_cnt;
        self.wram_cnt = 0xFF;
        self.map_shared_wram(wram);
        self.init_timings();
        self.set_gba_slot_timings();
        self.update_wifi_timings();
        self.gpu.vram.rebuild_after_load();
        self.gpu.rend3d.restart_frame();
        self.cpu_event_mask = [0; 2];
        self.refresh_irq_event(0);
        self.refresh_irq_event(1);
        if self.halt_req[0] != 0 {
            self.cpu_event_mask[0] |= 2;
        }
        if self.halt_req[1] != 0 {
            self.cpu_event_mask[1] |= 2;
        }
        self.code_epoch = self.code_epoch.wrapping_add(1);
        self.code_dirty_regions = 0;
        self.code_dirty_main_summary = 0;
        self.code_dirty_main.fill(0);
        self.code_dirty_swram = 0;
        self.code_dirty_wram7 = 0;
    }

    #[inline(always)]
    fn note_main_ram_write(&mut self, addr: u32) {
        if self.jit_active {
            let page = ((addr & MAIN_RAM_MASK) >> 10) as usize;
            let wi = page >> 6;
            self.code_dirty_main[wi] |= 1u64 << (page & 63);
            self.code_dirty_main_summary |= 1u64 << wi;
            self.code_dirty_regions |= 1;
        }
    }

    #[inline(always)]
    fn note_swram_write(&mut self, off: usize) {
        if self.jit_active {
            self.code_dirty_swram |= 1u32 << ((off >> 10) & 31);
            self.code_dirty_regions |= 2;
        }
    }

    #[inline(always)]
    fn note_wram7_write(&mut self, addr: u32) {
        if self.jit_active {
            let page = ((addr as usize) & (ARM7_WRAM_SIZE - 1)) >> 10;
            self.code_dirty_wram7 |= 1u64 << page;
            self.code_dirty_regions |= 4;
        }
    }

    fn set_gba_slot_timings(&mut self) {
        const NTIMINGS: [u8; 4] = [10, 8, 6, 18];
        const OPENBUS: [u16; 4] = [0xFE08, 0x0000, 0x0000, 0xFFFF];

        let curcpu = ((self.ex_mem_cnt[0] >> 7) & 1) as usize;
        let curcnt = self.ex_mem_cnt[curcpu];
        let ram_n = NTIMINGS[(curcnt & 0x3) as usize];
        let rom_n = NTIMINGS[((curcnt >> 2) & 0x3) as usize];
        let rom_s = if (curcnt & 0x10) != 0 { 4 } else { 6 };

        if curcpu == 0 {
            self.gba_rom_region9 = MEM9_GBA_ROM;
            self.gba_rom_timings9 = Self::make_arm9_row(MEM9_GBA_ROM, 16, rom_n, rom_s);
            self.gba_ram_region9 = MEM9_GBA_RAM;
            self.gba_ram_timings9 = Self::make_arm9_row(MEM9_GBA_RAM, 8, ram_n, ram_n);
            self.gba_rom_region7 = 0;
            self.gba_rom_timings7 = Self::make_arm7_row(32, 1, 1);
            self.gba_ram_region7 = 0;
            self.gba_ram_timings7 = Self::make_arm7_row(32, 1, 1);
        } else {
            self.gba_rom_region9 = 0;
            self.gba_rom_timings9 = Self::make_arm9_row(0, 32, 1, 1);
            self.gba_ram_region9 = 0;
            self.gba_ram_timings9 = Self::make_arm9_row(0, 32, 1, 1);
            self.gba_rom_region7 = MEM7_GBA_ROM;
            self.gba_rom_timings7 = Self::make_arm7_row(16, rom_n, rom_s);
            self.gba_ram_region7 = MEM7_GBA_RAM;
            self.gba_ram_timings7 = Self::make_arm7_row(8, ram_n, ram_n);
        }
        self.mark_arm9_timings_dirty(0x08000, 0x0B000);

        self.gba_open_bus_decay = OPENBUS[((curcnt >> 2) & 0x3) as usize];
    }

    /// Updates `EXMEMCNT` / `EXMEMSTAT` for `cpu` (`0` = ARM9, `1` = ARM7).
    pub fn set_ex_mem_cnt(&mut self, cpu: usize, val: u16, mask: u16) {
        let val = val & mask;
        if cpu == 0 {
            let old = self.ex_mem_cnt[0];
            self.ex_mem_cnt[0] = (self.ex_mem_cnt[0] & (!mask | 0x6000)) | (val & 0x88FF);
            self.ex_mem_cnt[1] = (self.ex_mem_cnt[0] & 0xFF80) | (self.ex_mem_cnt[1] & 0x007F);
            let diff = old ^ self.ex_mem_cnt[0];
            if (diff & 0xFF) != 0 {
                self.set_gba_slot_timings();
            }
            if (diff & (1 << 11)) != 0 {
                self.cart_slot.set_cpu_select(((self.ex_mem_cnt[0] >> 11) & 1) as usize);
            }
        } else {
            if (mask & 0xFF) == 0 {
                return;
            }
            let old = self.ex_mem_cnt[1];
            self.ex_mem_cnt[1] = (self.ex_mem_cnt[1] & 0xFF80) | (val & 0x007F);
            if ((old ^ self.ex_mem_cnt[1]) & 0xFF) != 0 {
                self.set_gba_slot_timings();
            }
        }
    }

    // ---- Timing & scheduling helpers ----

    #[inline]
    pub(crate) fn current_sys_ts(&self) -> u64 {
        if self.cur_cpu == 0 { self.cpu_timestamp[0] >> 1 } else { self.cpu_timestamp[1] }
    }

    #[inline]
    pub(crate) fn reschedule(&mut self, target: u64) {
        if self.cur_cpu == 0 {
            if target < (self.cpu_target[0] >> 1) {
                self.cpu_target[0] = target << 1;
                self.cpu_event_mask[0] |= 4;
            }
        } else if target < self.cpu_target[1] {
            self.cpu_target[1] = target;
            self.cpu_event_mask[1] |= 4;
        }
    }

    fn get_sys_clock_cycles(&mut self, num: i32) -> u64 {
        match num {
            0 => self.current_sys_ts(),
            1 => {
                let ret = self.last_sys_clock_cycles;
                self.last_sys_clock_cycles = self.current_sys_ts();
                ret
            }
            2 => self.current_sys_ts().wrapping_sub(self.frame_start_timestamp),
            _ => 0,
        }
    }

    // ---- IRQs, Halt, Sleep, Keys, Touch ----

    #[inline(always)]
    fn refresh_irq_event(&mut self, cpu: usize) {
        let pending = (self.ime[cpu] & 1) != 0 && (self.ie[cpu] & self.if_reg[cpu]) != 0;
        self.cpu_event_mask[cpu] = (self.cpu_event_mask[cpu] & !1) | u8::from(pending);
    }

    #[inline(always)]
    fn set_halt_req(&mut self, cpu: usize, val: u8) {
        self.halt_req[cpu] = val;
        if val != 0 {
            self.cpu_event_mask[cpu] |= 2;
        }
    }

    /// Raises IRQ `irq` (0..31) on `cpu` (`0` = ARM9, `1` = ARM7), waking sleep if enabled on ARM7.
    pub fn set_irq(&mut self, cpu: usize, irq: u32) {
        self.if_reg[cpu] |= 1 << irq;
        self.refresh_irq_event(cpu);
        if cpu == 1 && (self.cpu_stop & CPU_STOP_SLEEP) != 0 && (self.ie[1] & (1 << irq)) != 0 {
            self.cpu_stop &= !CPU_STOP_SLEEP;
            self.cpu_stop |= CPU_STOP_WAKEUP;
            self.gpu.rend3d.restart_frame();
        }
    }

    /// Clears IRQ bit `irq` on `cpu`.
    pub fn clear_irq(&mut self, cpu: usize, irq: u32) {
        self.if_reg[cpu] &= !(1 << irq);
        self.refresh_irq_event(cpu);
    }

    fn stop_cpu(&mut self, cpu: usize, mask: u32) {
        if cpu != 0 {
            self.cpu_stop |= mask << 16;
            self.set_halt_req(1, 2);
        } else {
            self.cpu_stop |= mask;
            self.set_halt_req(0, 2);
        }
    }

    fn resume_cpu(&mut self, cpu: usize, mask: u32) {
        if cpu != 0 {
            self.cpu_stop &= !(mask << 16);
        } else {
            self.cpu_stop &= !mask;
        }
    }

    fn gx_fifo_stall(&mut self) {
        if (self.cpu_stop & CPU_STOP_GX_STALL) != 0 {
            return;
        }
        self.cpu_stop |= CPU_STOP_GX_STALL;
        if self.cur_cpu == 1 {
            self.set_halt_req(0, 2);
        } else {
            for dma in &mut self.dmas[0..4] {
                dma.stall_if_running();
            }
        }
    }

    fn gx_fifo_unstall(&mut self) {
        self.cpu_stop &= !CPU_STOP_GX_STALL;
    }

    fn enter_sleep_mode(&mut self) {
        if (self.cpu_stop & CPU_STOP_SLEEP) != 0 {
            return;
        }
        self.cpu_stop |= CPU_STOP_SLEEP;
        self.set_halt_req(1, 2);
    }

    fn check_key_irq(&mut self, cpu: usize, oldkey: u32, newkey: u32) {
        let cnt = self.key_cnt[cpu];
        if (cnt & (1 << 14)) == 0 {
            return;
        }
        let mask = u32::from(cnt & 0x03FF);
        let oldk = oldkey & mask;
        let newk = newkey & mask;
        let (oldmatch, newmatch) = if (cnt & (1 << 15)) != 0 {
            (oldk == 0, newk == 0)
        } else {
            (oldk != mask, newk != mask)
        };
        if !oldmatch && newmatch {
            self.set_irq(cpu, IRQ_KEYPAD);
        }
    }

    /// Sets button input mask (active-low bits: 0..9 = A,B,Sel,Start,R,L,U,D,R1,L1; 10..11 = X,Y).
    pub fn set_key_mask(&mut self, mask: u32) {
        let key_lo = mask & 0x3FF;
        let key_hi = (mask >> 10) & 0x3;
        let oldkey = self.key_input;
        self.key_input &= 0xFFFC_FC00;
        self.key_input |= key_lo | (key_hi << 16);
        self.check_key_irq(0, oldkey, self.key_input);
        self.check_key_irq(1, oldkey, self.key_input);
    }

    /// Sets touchscreen coordinates (`x` in `0..256`, `y` in `0..192`) and asserts pen-down.
    pub fn touch_screen(&mut self, x: u16, y: u16) {
        if self.spi.tsc.set_touch_coords(x, y) {
            self.key_input &= !(1 << 22);
        } else {
            self.key_input |= 1 << 22;
        }
    }

    /// Releases the touchscreen stylus.
    pub fn release_screen(&mut self) {
        let _ = self.spi.tsc.set_touch_coords(0x000, 0xFFF);
        self.key_input |= 1 << 22;
    }

    /// Opens or closes the Nintendo DS lid (opening triggers `IRQ_LID_OPEN` on ARM7).
    pub fn set_lid_closed(&mut self, closed: bool) {
        if closed {
            self.key_input |= 1 << 23;
        } else {
            self.key_input &= !(1 << 23);
            self.set_irq(1, IRQ_LID_OPEN);
        }
    }

    /// Enables or disables deterministic Blow Mic noise on the TSC microphone ADC.
    pub fn set_mic_blow(&mut self, blowing: bool) {
        self.spi.tsc.set_mic_blow(blowing);
    }

    // ---- Action dispatchers ----

    pub(crate) fn apply_gx_action(&mut self, act: GxAction) {
        if act.stall {
            self.gx_fifo_stall();
        }
        if act.unstall {
            self.gx_fifo_unstall();
        }
        if let Some(irq_high) = act.fifo_irq {
            if irq_high {
                self.set_irq(0, IRQ_GXFIFO);
            } else {
                self.clear_irq(0, IRQ_GXFIFO);
            }
        }
        if act.fifo_dma {
            self.check_dmas(0, 0x07);
        }
    }

    pub(crate) fn apply_cart_action(&mut self, act: CartAction) {
        if let Some(ts) = act.scheduled_ts {
            self.reschedule(ts);
        }
        if let Some(cpu) = act.dma_cpu {
            let mode = if cpu == 0 { 0x05 } else { 0x12 };
            self.check_dmas(cpu, mode);
        }
        if let Some(cpu) = act.transfer_irq_cpu {
            self.set_irq(cpu, IRQ_CART_XFER_DONE);
        }
    }

    pub(crate) fn apply_gpu_action(&mut self, act: GpuAction) {
        for bit in 0..3 {
            if (act.irqs_arm9 & (1 << bit)) != 0 {
                self.set_irq(0, bit);
            }
            if (act.irqs_arm7 & (1 << bit)) != 0 {
                self.set_irq(1, bit);
            }
        }
        for mode in 1..=4u32 {
            if (act.stop_dma9 & (1 << mode)) != 0 {
                self.stop_dmas(0, mode);
            }
        }
        for mode in 1..=4u32 {
            if (act.check_dma9 & (1 << mode)) != 0 {
                self.check_dmas(0, mode);
            }
        }
        if act.check_dma7_vblank {
            self.check_dmas(1, 0x11);
        }
        let now = self.current_sys_ts();
        if let Some((periodic, delay, func_id, param)) = act.schedule_lcd
            && let Some(ts) =
                self.scheduler.schedule(EventId::Lcd, periodic, now, delay, func_id, param)
        {
            self.reschedule(ts);
        }
        if let Some((periodic, delay, x)) = act.schedule_disp_fifo
            && let Some(ts) =
                self.scheduler.schedule(EventId::DisplayFifo, periodic, now, delay, 0, x)
        {
            self.reschedule(ts);
        }
    }

    // ---- Timers, GPU3D, DMA, and System Events ----

    /// Advances active timers for `cpu` (`0` = ARM9, `1` = ARM7) to its current timestamp.
    #[inline]
    pub fn run_timers(&mut self, cpu: usize) {
        let now = if cpu == 0 { self.cpu_timestamp[0] >> 1 } else { self.cpu_timestamp[1] };
        if self.timers.check_mask[cpu] == 0 {
            self.timers.timestamp[cpu] = now;
            return;
        }
        let mut irqs = 0u32;
        self.timers.run(cpu, now, |_, irq| {
            irqs |= 1 << irq;
        });
        while irqs != 0 {
            let bit = irqs.trailing_zeros();
            irqs &= !(1 << bit);
            self.set_irq(cpu, bit);
        }
    }

    fn timer_get_counter(&mut self, timer: usize) -> u16 {
        self.run_timers(timer >> 2);
        (self.timers.channels[timer].counter >> 10) as u16
    }

    fn timer_start(&mut self, id: usize, cnt: u16) {
        let cpu = id >> 2;
        let now = if cpu == 0 { self.cpu_timestamp[0] >> 1 } else { self.cpu_timestamp[1] };
        let mut irqs = 0u32;
        self.timers.start(id, cnt, now, |_, irq| {
            irqs |= 1 << irq;
        });
        while irqs != 0 {
            let bit = irqs.trailing_zeros();
            irqs &= !(1 << bit);
            self.set_irq(cpu, bit);
        }
    }

    /// Advances the 3D Geometry Engine up to ARM9's current system timestamp.
    pub fn run_gpu3d(&mut self) {
        let ts = self.cpu_timestamp[0] >> 1;
        let act = self.gpu.gpu3d.run(ts);
        self.apply_gx_action(act);
    }

    /// Returns whether any DMA channel on `cpu` is enabled in `mode`.
    #[must_use]
    pub fn dmas_in_mode(&self, cpu: usize, mode: u32) -> bool {
        let base = cpu << 2;
        self.dmas[base..base + 4].iter().any(|d| d.is_in_mode(mode))
    }

    /// Starts any DMA channels on `cpu` armed for `mode`.
    pub fn check_dmas(&mut self, cpu: usize, mode: u32) {
        let base = cpu << 2;
        for i in 0..4 {
            if self.dmas[base + i].start_if_needed(mode) {
                self.stop_cpu(cpu, 1 << i);
            }
        }
    }

    /// Disables repeat-mode DMA channels on `cpu` matching `mode`.
    pub fn stop_dmas(&mut self, cpu: usize, mode: u32) {
        let base = cpu << 2;
        for i in 0..4 {
            self.dmas[base + i].stop_if_needed(mode);
        }
    }

    fn write_dma_cnt(&mut self, idx: usize, val: u32) {
        let cpu = idx >> 2;
        let num = idx & 3;
        match self.dmas[idx].write_cnt(val) {
            DmaWriteAction::None => {}
            DmaWriteAction::Started => self.stop_cpu(cpu, 1 << num),
            DmaWriteAction::CheckCartDma => {
                if self.cart_slot.drq_active(cpu) {
                    let mode = if cpu == 0 { 0x05 } else { 0x12 };
                    self.check_dmas(cpu, mode);
                }
            }
            DmaWriteAction::CheckGxFifoDma => {
                if self.gpu.gpu3d.fifo_dma_ready() {
                    self.check_dmas(0, 0x07);
                }
            }
        }
    }

    /// Steps one ARM9 DMA channel (`idx` in `0..4`).
    pub fn run_dma9(&mut self, idx: usize) {
        if self.dmas[idx].running == 0 || self.cpu_timestamp[0] >= self.cpu_target[0] {
            return;
        }
        self.dmas[idx].executing = true;
        let mut burst_start = self.dmas[idx].running == 2;
        self.dmas[idx].running = 1;
        let is_32 = (self.dmas[idx].cnt & (1 << 26)) != 0;

        // Fast cycle-exact burst for 32-bit Main RAM -> GXFIFO DMA (most 3D geometry uploads).
        if is_32
            && self.dmas[idx].iter_count > 0
            && !self.dmas[idx].stall
            && self.dmas[idx].src_addr_inc == 1
            && self.dmas[idx].dst_addr_inc == 0
            && (self.dmas[idx].cur_src_addr & 0xFFC0_0000) == 0x0200_0000
            && (self.dmas[idx].cur_dst_addr & 0xFFFF_FFC0) == 0x0400_0400
            && self.gpu.gpu3d.geometry_enabled
        {
            let mut src = self.dmas[idx].cur_src_addr;
            let dst = self.dmas[idx].cur_dst_addr;
            let (src_rgn, src_t) = self.arm9_region_and_timings(src);
            let (dst_rgn, dst_t) = self.arm9_region_and_timings(dst);
            let mut iter = self.dmas[idx].iter_count;
            let mut rem = self.dmas[idx].rem_count;
            let mut ts = self.cpu_timestamp[0];
            let target = self.cpu_target[0];
            let mut seq_cyc: Option<u64> = None;

            while iter > 0 && !self.dmas[idx].stall && (src & 0xFFC0_0000) == 0x0200_0000 {
                let cyc2 = if burst_start {
                    burst_start = false;
                    u64::from(self.dmas[idx].unit_timings9_32(true, src_rgn, src_t, dst_rgn, dst_t))
                        << 1
                } else {
                    *seq_cyc.get_or_insert_with(|| {
                        u64::from(
                            self.dmas[idx].unit_timings9_32(false, src_rgn, src_t, dst_rgn, dst_t),
                        ) << 1
                    })
                };
                ts += cyc2;
                let off = (src & MAIN_RAM_MASK & !3) as usize;
                let v = u32::from_le_bytes([
                    self.main_ram[off],
                    self.main_ram[off + 1],
                    self.main_ram[off + 2],
                    self.main_ram[off + 3],
                ]);
                src = src.wrapping_add(4);
                iter -= 1;
                rem -= 1;
                self.cpu_timestamp[0] = ts;
                let act = self.gpu.gpu3d.write_to_gx_fifo(v);
                if act.stall || act.unstall || act.fifo_irq.is_some() || act.fifo_dma {
                    self.dmas[idx].cur_src_addr = src;
                    self.dmas[idx].iter_count = iter;
                    self.dmas[idx].rem_count = rem;
                    self.apply_gx_action(act);
                    iter = self.dmas[idx].iter_count;
                    rem = self.dmas[idx].rem_count;
                    ts = self.cpu_timestamp[0];
                }
                if ts >= target {
                    break;
                }
            }
            self.dmas[idx].cur_src_addr = src;
            self.dmas[idx].iter_count = iter;
            self.dmas[idx].rem_count = rem;
            self.cpu_timestamp[0] = ts;
        }

        while self.dmas[idx].iter_count > 0
            && !self.dmas[idx].stall
            && self.cpu_timestamp[0] < self.cpu_target[0]
        {
            let (src_rgn, src_t) = self.arm9_region_and_timings(self.dmas[idx].cur_src_addr);
            let (dst_rgn, dst_t) = self.arm9_region_and_timings(self.dmas[idx].cur_dst_addr);
            let cyc = if is_32 {
                self.dmas[idx].unit_timings9_32(burst_start, src_rgn, src_t, dst_rgn, dst_t)
            } else {
                self.dmas[idx].unit_timings9_16(burst_start, src_rgn, src_t, dst_rgn, dst_t)
            };
            self.cpu_timestamp[0] += u64::from(cyc) << 1;
            burst_start = false;

            let src = self.dmas[idx].cur_src_addr;
            let dst = self.dmas[idx].cur_dst_addr;
            if is_32 {
                let v = self.arm9_read32(src);
                self.arm9_write32(dst, v);
                self.dmas[idx].cur_src_addr =
                    src.wrapping_add((self.dmas[idx].src_addr_inc << 2) as u32);
                self.dmas[idx].cur_dst_addr =
                    dst.wrapping_add((self.dmas[idx].dst_addr_inc << 2) as u32);
            } else {
                let v = self.arm9_read16(src);
                self.arm9_write16(dst, v);
                self.dmas[idx].cur_src_addr =
                    src.wrapping_add((self.dmas[idx].src_addr_inc << 1) as u32);
                self.dmas[idx].cur_dst_addr =
                    dst.wrapping_add((self.dmas[idx].dst_addr_inc << 1) as u32);
            }

            self.dmas[idx].iter_count -= 1;
            self.dmas[idx].rem_count -= 1;
            if self.cpu_timestamp[0] >= self.cpu_target[0] {
                break;
            }
        }

        self.dmas[idx].executing = false;
        self.dmas[idx].stall = false;

        if self.dmas[idx].rem_count != 0 {
            if self.dmas[idx].iter_count == 0 {
                self.dmas[idx].running = 0;
                self.resume_cpu(0, 1 << idx);
                if self.dmas[idx].start_mode == 0x07 && self.gpu.gpu3d.fifo_dma_ready() {
                    self.check_dmas(0, 0x07);
                }
            }
            return;
        }

        if (self.dmas[idx].cnt & (1 << 25)) == 0 {
            self.dmas[idx].cnt &= !(1 << 31);
        }
        if (self.dmas[idx].cnt & (1 << 30)) != 0 {
            self.set_irq(0, IRQ_DMA0 + idx as u32);
        }
        let start_mode = self.dmas[idx].start_mode;
        self.dmas[idx].running = 0;
        self.dmas[idx].in_progress = false;
        self.resume_cpu(0, 1 << idx);

        if start_mode == 0x05 && self.cart_slot.drq_active(0) {
            self.check_dmas(0, 0x05);
        }
    }

    /// Steps one ARM7 DMA channel (`idx` in `4..8`).
    pub fn run_dma7(&mut self, idx: usize) {
        if self.dmas[idx].running == 0 || self.cpu_timestamp[1] >= self.cpu_target[1] {
            return;
        }
        self.dmas[idx].executing = true;
        let mut burst_start = self.dmas[idx].running == 2;
        self.dmas[idx].running = 1;
        let is_32 = (self.dmas[idx].cnt & (1 << 26)) != 0;

        while self.dmas[idx].iter_count > 0 && !self.dmas[idx].stall {
            let (src_rgn, src_t) = self.arm7_region_and_timings(self.dmas[idx].cur_src_addr);
            let (dst_rgn, dst_t) = self.arm7_region_and_timings(self.dmas[idx].cur_dst_addr);
            let cyc = if is_32 {
                self.dmas[idx].unit_timings7_32(burst_start, src_rgn, src_t, dst_rgn, dst_t)
            } else {
                self.dmas[idx].unit_timings7_16(burst_start, src_rgn, src_t, dst_rgn, dst_t)
            };
            self.cpu_timestamp[1] += u64::from(cyc);
            burst_start = false;

            let src = self.dmas[idx].cur_src_addr;
            let dst = self.dmas[idx].cur_dst_addr;
            if is_32 {
                let v = self.arm7_read32(src, 0xFFFF_FFFF);
                self.arm7_write32(dst, v, 0xFFFF_FFFF);
                self.dmas[idx].cur_src_addr =
                    src.wrapping_add((self.dmas[idx].src_addr_inc << 2) as u32);
                self.dmas[idx].cur_dst_addr =
                    dst.wrapping_add((self.dmas[idx].dst_addr_inc << 2) as u32);
            } else {
                let v = self.arm7_read16(src, 0xFFFF_FFFF);
                self.arm7_write16(dst, v, 0xFFFF_FFFF);
                self.dmas[idx].cur_src_addr =
                    src.wrapping_add((self.dmas[idx].src_addr_inc << 1) as u32);
                self.dmas[idx].cur_dst_addr =
                    dst.wrapping_add((self.dmas[idx].dst_addr_inc << 1) as u32);
            }

            self.dmas[idx].iter_count -= 1;
            self.dmas[idx].rem_count -= 1;
            if self.cpu_timestamp[1] >= self.cpu_target[1] {
                break;
            }
        }

        self.dmas[idx].executing = false;
        self.dmas[idx].stall = false;

        let num = idx - 4;
        if self.dmas[idx].rem_count != 0 {
            if self.dmas[idx].iter_count == 0 {
                self.dmas[idx].running = 0;
                self.resume_cpu(1, 1 << num);
            }
            return;
        }

        if (self.dmas[idx].cnt & (1 << 25)) == 0 {
            self.dmas[idx].cnt &= !(1 << 31);
        }
        if (self.dmas[idx].cnt & (1 << 30)) != 0 {
            self.set_irq(1, IRQ_DMA0 + num as u32);
        }
        let start_mode = self.dmas[idx].start_mode;
        self.dmas[idx].running = 0;
        self.dmas[idx].in_progress = false;
        self.resume_cpu(1, 1 << num);

        if start_mode == 0x12 && self.cart_slot.drq_active(1) {
            self.check_dmas(1, 0x12);
        }
    }

    /// Dispatches all due scheduled hardware events at `timestamp` (software graphics path).
    pub fn run_system(&mut self, timestamp: u64) {
        self.run_system_with_hw(timestamp, None);
    }

    /// Dispatches all due scheduled hardware events at `timestamp`, optionally using a hardware graphics backend.
    pub fn run_system_with_hw<'a>(
        &mut self,
        timestamp: u64,
        mut hw: Option<&mut (dyn HwGraphicsBackend + 'a)>,
    ) {
        self.scheduler.sys_timestamp = timestamp;
        let mut mask = self.scheduler.mask;
        let mut i = 0usize;
        while mask != 0 {
            if (mask & 1) != 0 && self.scheduler.events[i].timestamp <= timestamp {
                self.scheduler.mask &= !(1 << i);
                let func_id = self.scheduler.events[i].func_id;
                let param = self.scheduler.events[i].param;
                if let Some(evt) = EventId::from_index(i) {
                    self.dispatch_event(evt, func_id, param, hw.as_deref_mut());
                }
            }
            mask >>= 1;
            i += 1;
        }
    }

    /// Advances scheduled events during sleep mode (ticks RTC, shifts others forward).
    pub fn run_system_sleep(&mut self, timestamp: u64) {
        let offset = timestamp.saturating_sub(self.scheduler.sys_timestamp);
        self.scheduler.sys_timestamp = timestamp;
        let mut mask = self.scheduler.mask;
        let mut i = 0usize;
        while mask != 0 {
            if (mask & 1) != 0 {
                if i == EventId::Rtc as usize {
                    if self.scheduler.events[i].timestamp <= timestamp {
                        self.scheduler.mask &= !(1 << i);
                        let (irq, next) =
                            self.rtc.clock_timer(self.rcnt, &mut self.scheduler, timestamp);
                        if irq {
                            self.set_irq(1, IRQ_RTC);
                        }
                        if let Some(ts) = next {
                            self.reschedule(ts);
                        }
                    }
                } else if i == EventId::Spu as usize {
                    if self.scheduler.events[i].timestamp <= timestamp {
                        self.scheduler.mask &= !(1 << i);
                        let spu_cycles = self.scheduler.events[i].param;
                        self.dispatch_spu_mix(spu_cycles, timestamp);
                    }
                } else if self.scheduler.events[i].timestamp <= timestamp {
                    self.scheduler.events[i].timestamp += offset;
                }
            }
            mask >>= 1;
            i += 1;
        }
    }

    fn dispatch_spu_mix(&mut self, spu_cycles: u32, now: u64) {
        struct BusSpuView<'a> {
            main_ram: &'a mut [u8; MAIN_RAM_SIZE],
            shared_wram: &'a mut [u8; SHARED_WRAM_SIZE],
            arm7_wram: &'a mut [u8; ARM7_WRAM_SIZE],
            swram7_base: usize,
            swram7_mask: usize,
            vram: &'a mut crate::gpu::vram::Vram,
            jit_active: bool,
            code_dirty_regions: &'a mut u8,
            code_dirty_main_summary: &'a mut u64,
            code_dirty_main: &'a mut [u64; 64],
            code_dirty_swram: &'a mut u32,
            code_dirty_wram7: &'a mut u64,
        }

        impl SpuBus for BusSpuView<'_> {
            fn read32(&self, addr: u32) -> u32 {
                let a = addr & !3;
                match a & 0xFF80_0000 {
                    0x0200_0000 | 0x0280_0000 => {
                        let off = (a & MAIN_RAM_MASK) as usize;
                        u32::from_le_bytes([
                            self.main_ram[off],
                            self.main_ram[off + 1],
                            self.main_ram[off + 2],
                            self.main_ram[off + 3],
                        ])
                    }
                    0x0300_0000 => {
                        if self.swram7_mask != 0 {
                            let off = self.swram7_base + ((a as usize) & self.swram7_mask);
                            u32::from_le_bytes([
                                self.shared_wram[off],
                                self.shared_wram[off + 1],
                                self.shared_wram[off + 2],
                                self.shared_wram[off + 3],
                            ])
                        } else {
                            let off = (a as usize) & (ARM7_WRAM_SIZE - 1);
                            u32::from_le_bytes([
                                self.arm7_wram[off],
                                self.arm7_wram[off + 1],
                                self.arm7_wram[off + 2],
                                self.arm7_wram[off + 3],
                            ])
                        }
                    }
                    0x0380_0000 => {
                        let off = (a as usize) & (ARM7_WRAM_SIZE - 1);
                        u32::from_le_bytes([
                            self.arm7_wram[off],
                            self.arm7_wram[off + 1],
                            self.arm7_wram[off + 2],
                            self.arm7_wram[off + 3],
                        ])
                    }
                    0x0600_0000 | 0x0680_0000 => self.vram.read_arm7_32(a),
                    _ => 0,
                }
            }

            fn write32(&mut self, addr: u32, val: u32) {
                let a = addr & !3;
                match a & 0xFF80_0000 {
                    0x0200_0000 | 0x0280_0000 => {
                        let off = (a & MAIN_RAM_MASK) as usize;
                        self.main_ram[off..off + 4].copy_from_slice(&val.to_le_bytes());
                        if self.jit_active {
                            let page = off >> 10;
                            let wi = page >> 6;
                            self.code_dirty_main[wi] |= 1u64 << (page & 63);
                            *self.code_dirty_main_summary |= 1u64 << wi;
                            *self.code_dirty_regions |= 1;
                        }
                    }
                    0x0300_0000 => {
                        if self.swram7_mask != 0 {
                            let off = self.swram7_base + ((a as usize) & self.swram7_mask);
                            self.shared_wram[off..off + 4].copy_from_slice(&val.to_le_bytes());
                            if self.jit_active {
                                *self.code_dirty_swram |= 1u32 << ((off >> 10) & 31);
                                *self.code_dirty_regions |= 2;
                            }
                        } else {
                            let off = (a as usize) & (ARM7_WRAM_SIZE - 1);
                            self.arm7_wram[off..off + 4].copy_from_slice(&val.to_le_bytes());
                            if self.jit_active {
                                *self.code_dirty_wram7 |= 1u64 << (off >> 10);
                                *self.code_dirty_regions |= 4;
                            }
                        }
                    }
                    0x0380_0000 => {
                        let off = (a as usize) & (ARM7_WRAM_SIZE - 1);
                        self.arm7_wram[off..off + 4].copy_from_slice(&val.to_le_bytes());
                        if self.jit_active {
                            *self.code_dirty_wram7 |= 1u64 << (off >> 10);
                            *self.code_dirty_regions |= 4;
                        }
                    }
                    0x0600_0000 | 0x0680_0000 => self.vram.write_arm7_32(a, val),
                    _ => {}
                }
            }
        }

        let mut view = BusSpuView {
            main_ram: &mut self.main_ram,
            shared_wram: &mut self.shared_wram,
            arm7_wram: &mut self.arm7_wram,
            swram7_base: self.swram7_base,
            swram7_mask: self.swram7_mask,
            vram: &mut self.gpu.vram,
            jit_active: self.jit_active,
            code_dirty_regions: &mut self.code_dirty_regions,
            code_dirty_main_summary: &mut self.code_dirty_main_summary,
            code_dirty_main: &mut self.code_dirty_main,
            code_dirty_swram: &mut self.code_dirty_swram,
            code_dirty_wram7: &mut self.code_dirty_wram7,
        };
        let spu_cyc = if spu_cycles == 0 { 512 } else { spu_cycles };
        if let Some(ts) = self.spu.mix(spu_cyc, &mut view, &mut self.scheduler, now) {
            self.reschedule(ts);
        }
    }

    fn dispatch_event<'a>(
        &mut self,
        evt: EventId,
        func_id: u32,
        param: u32,
        hw: Option<&mut (dyn HwGraphicsBackend + 'a)>,
    ) {
        let now = self.current_sys_ts();
        match evt {
            EventId::Lcd => match func_id {
                LCD_START_HBLANK => {
                    let act = self.gpu.start_hblank_with_hw(param, hw);
                    self.apply_gpu_action(act);
                }
                LCD_START_SCANLINE => {
                    let act = self.gpu.start_scanline_with_hw(param, hw);
                    self.apply_gpu_action(act);
                }
                LCD_FINISH_FRAME => {
                    self.gpu.finish_frame_with_hw(param, hw);
                }
                _ => {}
            },
            EventId::Spu => {
                self.dispatch_spu_mix(param, now);
            }
            EventId::Wifi => {
                let (irq, next) = self.wifi.us_timer(&mut self.scheduler, now);
                if irq {
                    self.set_irq(1, IRQ_WIFI);
                }
                if let Some(ts) = next {
                    self.reschedule(ts);
                }
            }
            EventId::Rtc => {
                let (irq, next) = self.rtc.clock_timer(self.rcnt, &mut self.scheduler, now);
                if irq {
                    self.set_irq(1, IRQ_RTC);
                }
                if let Some(ts) = next {
                    self.reschedule(ts);
                }
            }
            EventId::DisplayFifo => {
                let act = self.gpu.display_fifo(param);
                self.apply_gpu_action(act);
            }
            EventId::CartRomTransfer9 => {
                let act = self.cart_slot.handle_rom_event(0, func_id, &mut self.scheduler, now);
                self.apply_cart_action(act);
            }
            EventId::CartRomTransfer7 => {
                let act = self.cart_slot.handle_rom_event(1, func_id, &mut self.scheduler, now);
                self.apply_cart_action(act);
            }
            EventId::CartSpiTransfer9 => {
                self.cart_slot.spi_transfer_done(0);
            }
            EventId::CartSpiTransfer7 => {
                self.cart_slot.spi_transfer_done(1);
            }
            EventId::SpiTransfer => {
                if self.spi.transfer_done() {
                    self.set_irq(1, IRQ_SPI);
                }
                if self.spi.power_man.power_off_requested {
                    self.running = false;
                }
            }
            EventId::Div => {
                self.math.div_done();
            }
            EventId::Sqrt => {
                self.math.sqrt_done();
            }
        }
    }

    // ---- Empty Slot-2 open-bus helper ----

    #[inline]
    fn gba_rom_open_bus(&self, addr: u32) -> u16 {
        ((((addr & 0x01FF_FFFE) >> 1) & 0xFFFF) as u16) | self.gba_open_bus_decay
    }

    // ---- ARM9 I/O ----

    fn arm9_io_read8(&mut self, addr: u32) -> u8 {
        match addr {
            0x0400_0004 => (self.gpu.disp_stat[0] & 0xFF) as u8,
            0x0400_0005 => (self.gpu.disp_stat[0] >> 8) as u8,
            0x0400_0006 => (self.gpu.v_count & 0xFF) as u8,
            0x0400_0007 => (self.gpu.v_count >> 8) as u8,

            0x0400_0064 => (self.gpu.capture_cnt & 0xFF) as u8,
            0x0400_0065 => ((self.gpu.capture_cnt >> 8) & 0xFF) as u8,
            0x0400_0066 => ((self.gpu.capture_cnt >> 16) & 0xFF) as u8,
            0x0400_0067 => (self.gpu.capture_cnt >> 24) as u8,
            0x0400_006C => (self.gpu.master_brightness_a & 0xFF) as u8,
            0x0400_006D => (self.gpu.master_brightness_a >> 8) as u8,
            0x0400_106C => (self.gpu.master_brightness_b & 0xFF) as u8,
            0x0400_106D => (self.gpu.master_brightness_b >> 8) as u8,

            0x0400_0130 => {
                self.lag_frame_flag = false;
                (self.key_input & 0xFF) as u8
            }
            0x0400_0131 => {
                self.lag_frame_flag = false;
                ((self.key_input >> 8) & 0xFF) as u8
            }
            0x0400_0132 => (self.key_cnt[0] & 0xFF) as u8,
            0x0400_0133 => (self.key_cnt[0] >> 8) as u8,

            0x0400_0180 => (self.ipc.sync9 & 0xFF) as u8,
            0x0400_0181 => (self.ipc.sync9 >> 8) as u8,

            0x0400_01A0 => (self.cart_slot.read_spi_cnt(0) & 0xFF) as u8,
            0x0400_01A1 => (self.cart_slot.read_spi_cnt(0) >> 8) as u8,
            0x0400_01A2 => self.cart_slot.read_spi_data(0),
            0x0400_01A4 => (self.cart_slot.read_rom_cnt(0) & 0xFF) as u8,
            0x0400_01A5 => ((self.cart_slot.read_rom_cnt(0) >> 8) & 0xFF) as u8,
            0x0400_01A6 => ((self.cart_slot.read_rom_cnt(0) >> 16) & 0xFF) as u8,
            0x0400_01A7 => (self.cart_slot.read_rom_cnt(0) >> 24) as u8,

            0x0400_0208 => self.ime[0] as u8,

            0x0400_0240..=0x0400_0246 => self.gpu.vram.vram_cnt[(addr - 0x0400_0240) as usize],
            0x0400_0247 => self.wram_cnt,
            0x0400_0248 => self.gpu.vram.vram_cnt[7],
            0x0400_0249 => self.gpu.vram.vram_cnt[8],

            0x0400_0280 => (self.math.div_cnt & 0xFF) as u8,
            0x0400_0281 => (self.math.div_cnt >> 8) as u8,
            0x0400_0290..=0x0400_0293 => (self.math.div_numerator[0] >> ((addr & 3) * 8)) as u8,
            0x0400_0294..=0x0400_0297 => (self.math.div_numerator[1] >> ((addr & 3) * 8)) as u8,
            0x0400_0298..=0x0400_029B => (self.math.div_denominator[0] >> ((addr & 3) * 8)) as u8,
            0x0400_029C..=0x0400_029F => (self.math.div_denominator[1] >> ((addr & 3) * 8)) as u8,
            0x0400_02A0..=0x0400_02A3 => (self.math.div_quotient[0] >> ((addr & 3) * 8)) as u8,
            0x0400_02A4..=0x0400_02A7 => (self.math.div_quotient[1] >> ((addr & 3) * 8)) as u8,
            0x0400_02A8..=0x0400_02AB => (self.math.div_remainder[0] >> ((addr & 3) * 8)) as u8,
            0x0400_02AC..=0x0400_02AF => (self.math.div_remainder[1] >> ((addr & 3) * 8)) as u8,
            0x0400_02B0 => (self.math.sqrt_cnt & 0xFF) as u8,
            0x0400_02B1 => (self.math.sqrt_cnt >> 8) as u8,
            0x0400_02B4..=0x0400_02B7 => (self.math.sqrt_res >> ((addr & 3) * 8)) as u8,
            0x0400_02B8..=0x0400_02BB => (self.math.sqrt_val[0] >> ((addr & 3) * 8)) as u8,
            0x0400_02BC..=0x0400_02BF => (self.math.sqrt_val[1] >> ((addr & 3) * 8)) as u8,

            0x0400_0300 => self.post_flag9,
            0x0400_0000..=0x0400_005F => self.gpu.gpu2d_a.read8(addr),
            0x0400_1000..=0x0400_105F => self.gpu.gpu2d_b.read8(addr),
            0x0400_0320..=0x0400_06A3 => {
                let ts = self.cpu_timestamp[0] >> 1;
                let (v, act) = self.gpu.gpu3d.read8(addr, ts);
                self.apply_gx_action(act);
                v
            }
            _ => 0,
        }
    }

    fn arm9_io_read16(&mut self, addr: u32) -> u16 {
        match addr {
            0x0400_0004 => self.gpu.disp_stat[0],
            0x0400_0006 => self.gpu.v_count,

            0x0400_0060 => {
                let ts = self.cpu_timestamp[0] >> 1;
                let (v, act) = self.gpu.gpu3d.read16(addr, ts);
                self.apply_gx_action(act);
                v
            }
            0x0400_0064 => (self.gpu.capture_cnt & 0xFFFF) as u16,
            0x0400_0066 => (self.gpu.capture_cnt >> 16) as u16,
            0x0400_006C => self.gpu.master_brightness_a,
            0x0400_106C => self.gpu.master_brightness_b,

            0x0400_00B8 => (self.dmas[0].cnt & 0xFFFF) as u16,
            0x0400_00BA => (self.dmas[0].cnt >> 16) as u16,
            0x0400_00C4 => (self.dmas[1].cnt & 0xFFFF) as u16,
            0x0400_00C6 => (self.dmas[1].cnt >> 16) as u16,
            0x0400_00D0 => (self.dmas[2].cnt & 0xFFFF) as u16,
            0x0400_00D2 => (self.dmas[2].cnt >> 16) as u16,
            0x0400_00DC => (self.dmas[3].cnt & 0xFFFF) as u16,
            0x0400_00DE => (self.dmas[3].cnt >> 16) as u16,

            0x0400_00E0 => (self.dma9_fill[0] & 0xFFFF) as u16,
            0x0400_00E2 => (self.dma9_fill[0] >> 16) as u16,
            0x0400_00E4 => (self.dma9_fill[1] & 0xFFFF) as u16,
            0x0400_00E6 => (self.dma9_fill[1] >> 16) as u16,
            0x0400_00E8 => (self.dma9_fill[2] & 0xFFFF) as u16,
            0x0400_00EA => (self.dma9_fill[2] >> 16) as u16,
            0x0400_00EC => (self.dma9_fill[3] & 0xFFFF) as u16,
            0x0400_00EE => (self.dma9_fill[3] >> 16) as u16,

            0x0400_0100 => self.timer_get_counter(0),
            0x0400_0102 => self.timers.channels[0].cnt,
            0x0400_0104 => self.timer_get_counter(1),
            0x0400_0106 => self.timers.channels[1].cnt,
            0x0400_0108 => self.timer_get_counter(2),
            0x0400_010A => self.timers.channels[2].cnt,
            0x0400_010C => self.timer_get_counter(3),
            0x0400_010E => self.timers.channels[3].cnt,

            0x0400_0130 => {
                self.lag_frame_flag = false;
                (self.key_input & 0xFFFF) as u16
            }
            0x0400_0132 => self.key_cnt[0],

            0x0400_0180 => self.ipc.sync9,
            0x0400_0184 => self.ipc.read_fifo_cnt(0),

            0x0400_01A0 => self.cart_slot.read_spi_cnt(0),
            0x0400_01A2 => u16::from(self.cart_slot.read_spi_data(0)),
            0x0400_01A4 => (self.cart_slot.read_rom_cnt(0) & 0xFFFF) as u16,
            0x0400_01A6 => (self.cart_slot.read_rom_cnt(0) >> 16) as u16,

            0x0400_0204 => self.ex_mem_cnt[0],
            0x0400_0208 => self.ime[0] as u16,
            0x0400_0210 => (self.ie[0] & 0xFFFF) as u16,
            0x0400_0212 => (self.ie[0] >> 16) as u16,
            0x0400_0214 => (self.if_reg[0] & 0xFFFF) as u16,
            0x0400_0216 => (self.if_reg[0] >> 16) as u16,

            0x0400_0240 => {
                u16::from(self.gpu.vram.vram_cnt[0]) | (u16::from(self.gpu.vram.vram_cnt[1]) << 8)
            }
            0x0400_0242 => {
                u16::from(self.gpu.vram.vram_cnt[2]) | (u16::from(self.gpu.vram.vram_cnt[3]) << 8)
            }
            0x0400_0244 => {
                u16::from(self.gpu.vram.vram_cnt[4]) | (u16::from(self.gpu.vram.vram_cnt[5]) << 8)
            }
            0x0400_0246 => u16::from(self.gpu.vram.vram_cnt[6]) | (u16::from(self.wram_cnt) << 8),
            0x0400_0248 => {
                u16::from(self.gpu.vram.vram_cnt[7]) | (u16::from(self.gpu.vram.vram_cnt[8]) << 8)
            }

            0x0400_0280 => self.math.div_cnt,
            0x0400_0290 => (self.math.div_numerator[0] & 0xFFFF) as u16,
            0x0400_0292 => (self.math.div_numerator[0] >> 16) as u16,
            0x0400_0294 => (self.math.div_numerator[1] & 0xFFFF) as u16,
            0x0400_0296 => (self.math.div_numerator[1] >> 16) as u16,
            0x0400_0298 => (self.math.div_denominator[0] & 0xFFFF) as u16,
            0x0400_029A => (self.math.div_denominator[0] >> 16) as u16,
            0x0400_029C => (self.math.div_denominator[1] & 0xFFFF) as u16,
            0x0400_029E => (self.math.div_denominator[1] >> 16) as u16,
            0x0400_02A0 => (self.math.div_quotient[0] & 0xFFFF) as u16,
            0x0400_02A2 => (self.math.div_quotient[0] >> 16) as u16,
            0x0400_02A4 => (self.math.div_quotient[1] & 0xFFFF) as u16,
            0x0400_02A6 => (self.math.div_quotient[1] >> 16) as u16,
            0x0400_02A8 => (self.math.div_remainder[0] & 0xFFFF) as u16,
            0x0400_02AA => (self.math.div_remainder[0] >> 16) as u16,
            0x0400_02AC => (self.math.div_remainder[1] & 0xFFFF) as u16,
            0x0400_02AE => (self.math.div_remainder[1] >> 16) as u16,

            0x0400_02B0 => self.math.sqrt_cnt,
            0x0400_02B4 => (self.math.sqrt_res & 0xFFFF) as u16,
            0x0400_02B6 => (self.math.sqrt_res >> 16) as u16,
            0x0400_02B8 => (self.math.sqrt_val[0] & 0xFFFF) as u16,
            0x0400_02BA => (self.math.sqrt_val[0] >> 16) as u16,
            0x0400_02BC => (self.math.sqrt_val[1] & 0xFFFF) as u16,
            0x0400_02BE => (self.math.sqrt_val[1] >> 16) as u16,

            0x0400_0300 => u16::from(self.post_flag9),
            0x0400_0304 => self.power_control9,

            0x0400_0000..=0x0400_005F => self.gpu.gpu2d_a.read16(addr),
            0x0400_1000..=0x0400_105F => self.gpu.gpu2d_b.read16(addr),
            0x0400_0320..=0x0400_06A3 => {
                let ts = self.cpu_timestamp[0] >> 1;
                let (v, act) = self.gpu.gpu3d.read16(addr, ts);
                self.apply_gx_action(act);
                v
            }
            _ => 0,
        }
    }

    fn arm9_io_read32(&mut self, addr: u32) -> u32 {
        match addr {
            0x0400_0004 => u32::from(self.gpu.disp_stat[0]) | (u32::from(self.gpu.v_count) << 16),
            0x0400_0060 => {
                let ts = self.cpu_timestamp[0] >> 1;
                let (v, act) = self.gpu.gpu3d.read32(addr, ts);
                self.apply_gx_action(act);
                v
            }
            0x0400_0064 => self.gpu.capture_cnt,
            0x0400_006C => u32::from(self.gpu.master_brightness_a),
            0x0400_106C => u32::from(self.gpu.master_brightness_b),

            0x0400_00B0 => self.dmas[0].src_addr,
            0x0400_00B4 => self.dmas[0].dst_addr,
            0x0400_00B8 => self.dmas[0].cnt,
            0x0400_00BC => self.dmas[1].src_addr,
            0x0400_00C0 => self.dmas[1].dst_addr,
            0x0400_00C4 => self.dmas[1].cnt,
            0x0400_00C8 => self.dmas[2].src_addr,
            0x0400_00CC => self.dmas[2].dst_addr,
            0x0400_00D0 => self.dmas[2].cnt,
            0x0400_00D4 => self.dmas[3].src_addr,
            0x0400_00D8 => self.dmas[3].dst_addr,
            0x0400_00DC => self.dmas[3].cnt,

            0x0400_00E0 => self.dma9_fill[0],
            0x0400_00E4 => self.dma9_fill[1],
            0x0400_00E8 => self.dma9_fill[2],
            0x0400_00EC => self.dma9_fill[3],

            0x0400_0100 => {
                u32::from(self.timer_get_counter(0))
                    | (u32::from(self.timers.channels[0].cnt) << 16)
            }
            0x0400_0104 => {
                u32::from(self.timer_get_counter(1))
                    | (u32::from(self.timers.channels[1].cnt) << 16)
            }
            0x0400_0108 => {
                u32::from(self.timer_get_counter(2))
                    | (u32::from(self.timers.channels[2].cnt) << 16)
            }
            0x0400_010C => {
                u32::from(self.timer_get_counter(3))
                    | (u32::from(self.timers.channels[3].cnt) << 16)
            }

            0x0400_0130 => {
                self.lag_frame_flag = false;
                (self.key_input & 0xFFFF) | (u32::from(self.key_cnt[0]) << 16)
            }

            0x0400_0180 => u32::from(self.ipc.sync9),
            0x0400_0184 => u32::from(self.ipc.read_fifo_cnt(0)),

            0x0400_01A0 => {
                u32::from(self.cart_slot.read_spi_cnt(0))
                    | (u32::from(self.cart_slot.read_spi_data(0)) << 16)
            }
            0x0400_01A4 => self.cart_slot.read_rom_cnt(0),

            0x0400_0208 => self.ime[0],
            0x0400_0210 => self.ie[0],
            0x0400_0214 => self.if_reg[0],

            0x0400_0240 => u32::from_le_bytes([
                self.gpu.vram.vram_cnt[0],
                self.gpu.vram.vram_cnt[1],
                self.gpu.vram.vram_cnt[2],
                self.gpu.vram.vram_cnt[3],
            ]),
            0x0400_0244 => u32::from_le_bytes([
                self.gpu.vram.vram_cnt[4],
                self.gpu.vram.vram_cnt[5],
                self.gpu.vram.vram_cnt[6],
                self.wram_cnt,
            ]),
            0x0400_0248 => {
                u32::from(self.gpu.vram.vram_cnt[7]) | (u32::from(self.gpu.vram.vram_cnt[8]) << 8)
            }

            0x0400_0280 => u32::from(self.math.div_cnt),
            0x0400_0290 => self.math.div_numerator[0],
            0x0400_0294 => self.math.div_numerator[1],
            0x0400_0298 => self.math.div_denominator[0],
            0x0400_029C => self.math.div_denominator[1],
            0x0400_02A0 => self.math.div_quotient[0],
            0x0400_02A4 => self.math.div_quotient[1],
            0x0400_02A8 => self.math.div_remainder[0],
            0x0400_02AC => self.math.div_remainder[1],
            0x0400_02B0 => u32::from(self.math.sqrt_cnt),
            0x0400_02B4 => self.math.sqrt_res,
            0x0400_02B8 => self.math.sqrt_val[0],
            0x0400_02BC => self.math.sqrt_val[1],

            0x0400_0300 => u32::from(self.post_flag9),
            0x0400_0304 => u32::from(self.power_control9),

            0x0410_0000 => {
                let (word, irq) = self.ipc.recv(0);
                if let Some((c, bit)) = irq {
                    self.set_irq(c, bit);
                }
                word
            }
            0x0410_0010 => {
                let now = self.current_sys_ts();
                let (word, act) = self.cart_slot.read_rom_data(0, &mut self.scheduler, now);
                self.apply_cart_action(act);
                word
            }

            0x04FF_FA20 => self.get_sys_clock_cycles(0) as u32,
            0x04FF_FA24 => (self.get_sys_clock_cycles(0) >> 32) as u32,

            0x0400_0000..=0x0400_005F => self.gpu.gpu2d_a.read32(addr),
            0x0400_1000..=0x0400_105F => self.gpu.gpu2d_b.read32(addr),
            0x0400_0320..=0x0400_06A3 => {
                let ts = self.cpu_timestamp[0] >> 1;
                let (v, act) = self.gpu.gpu3d.read32(addr, ts);
                self.apply_gx_action(act);
                v
            }
            _ => 0,
        }
    }

    fn arm9_io_write8(&mut self, addr: u32, val: u8) {
        match addr {
            0x0400_0004 => self.gpu.set_disp_stat(0, u16::from(val), 0x00FF),
            0x0400_0005 => self.gpu.set_disp_stat(0, u16::from(val) << 8, 0xFF00),
            0x0400_0006 => self.gpu.set_vcount(u16::from(val), 0x00FF),
            0x0400_0007 => self.gpu.set_vcount(u16::from(val) << 8, 0xFF00),

            0x0400_0060 | 0x0400_0061 => {
                let act = self.gpu.gpu3d.write8(addr, val);
                self.apply_gx_action(act);
            }
            0x0400_0064 => {
                self.gpu.capture_cnt = (self.gpu.capture_cnt & 0xFFFF_FF00) | u32::from(val & 0x1F);
            }
            0x0400_0065 => {
                self.gpu.capture_cnt =
                    (self.gpu.capture_cnt & 0xFFFF_00FF) | (u32::from(val & 0x1F) << 8);
            }
            0x0400_0066 => {
                self.gpu.capture_cnt =
                    (self.gpu.capture_cnt & 0xFF00_FFFF) | (u32::from(val & 0x3F) << 16);
            }
            0x0400_0067 => {
                self.gpu.capture_cnt =
                    (self.gpu.capture_cnt & 0x00FF_FFFF) | (u32::from(val & 0xEF) << 24);
            }
            0x0400_0068 => {
                let ptr = self.gpu.disp_fifo_write_ptr;
                self.gpu.disp_fifo[ptr] = u16::from(val) * 0x0101;
            }
            0x0400_0069 => {}
            0x0400_006A => {
                let ptr = (self.gpu.disp_fifo_write_ptr + 1) & 0xF;
                self.gpu.disp_fifo[ptr] = u16::from(val) * 0x0101;
            }
            0x0400_006B => {
                self.gpu.disp_fifo_write_ptr = (self.gpu.disp_fifo_write_ptr + 2) & 0xF;
            }
            0x0400_006C => {
                self.gpu.master_brightness_a =
                    (self.gpu.master_brightness_a & 0xFF00) | u16::from(val & 0x1F);
            }
            0x0400_006D => {
                self.gpu.master_brightness_a =
                    (self.gpu.master_brightness_a & 0x00FF) | (u16::from(val & 0xC0) << 8);
            }
            0x0400_106C => {
                self.gpu.master_brightness_b =
                    (self.gpu.master_brightness_b & 0xFF00) | u16::from(val & 0x1F);
            }
            0x0400_106D => {
                self.gpu.master_brightness_b =
                    (self.gpu.master_brightness_b & 0x00FF) | (u16::from(val & 0xC0) << 8);
            }

            0x0400_0132 => self.key_cnt[0] = (self.key_cnt[0] & 0xFF00) | u16::from(val),
            0x0400_0133 => self.key_cnt[0] = (self.key_cnt[0] & 0x00FF) | (u16::from(val) << 8),

            0x0400_0181 => {
                if let Some((c, bit)) = self.ipc.write_sync_hi(0, val) {
                    self.set_irq(c, bit);
                }
            }
            0x0400_0188 => {
                let w = u32::from(val) * 0x0101_0101;
                self.arm9_io_write32(addr, w);
            }

            0x0400_01A0 => self.cart_slot.write_spi_cnt(0, u16::from(val), 0x00FF),
            0x0400_01A1 => self.cart_slot.write_spi_cnt(0, u16::from(val) << 8, 0xFF00),
            0x0400_01A2 => {
                let now = self.current_sys_ts();
                if let Some(ts) = self.cart_slot.write_spi_data(0, val, &mut self.scheduler, now) {
                    self.reschedule(ts);
                }
            }
            0x0400_01A4..=0x0400_01A7 => {
                let shift = (addr & 3) * 8;
                let now = self.current_sys_ts();
                let act = self.cart_slot.write_rom_cnt(
                    0,
                    u32::from(val) << shift,
                    0xFF << shift,
                    &mut self.scheduler,
                    now,
                );
                self.apply_cart_action(act);
            }
            0x0400_01A8..=0x0400_01AF => {
                self.cart_slot.write_rom_command(0, (addr - 0x0400_01A8) as usize, val);
            }

            0x0400_0208 => {
                self.ime[0] = u32::from(val & 1);
                self.refresh_irq_event(0);
            }

            0x0400_0240 => self.gpu.vram.map_vram_ab(0, val),
            0x0400_0241 => self.gpu.vram.map_vram_ab(1, val),
            0x0400_0242 => self.gpu.vram.map_vram_cd(2, val),
            0x0400_0243 => self.gpu.vram.map_vram_cd(3, val),
            0x0400_0244 => self.gpu.vram.map_vram_e(val),
            0x0400_0245 => self.gpu.vram.map_vram_fg(5, val),
            0x0400_0246 => self.gpu.vram.map_vram_fg(6, val),
            0x0400_0247 => self.map_shared_wram(val),
            0x0400_0248 => self.gpu.vram.map_vram_h(val),
            0x0400_0249 => self.gpu.vram.map_vram_i(val),

            0x0400_0300 => {
                let mut v = val;
                if (self.post_flag9 & 1) != 0 {
                    v |= 1;
                }
                self.post_flag9 = v & 3;
            }

            0x0400_0000..=0x0400_005F => self.gpu.write_engine_a_8(addr, val),
            0x0400_1000..=0x0400_105F => self.gpu.gpu2d_b.write8(addr, val),
            0x0400_0320..=0x0400_06A3 => {
                let act = self.gpu.gpu3d.write8(addr, val);
                self.apply_gx_action(act);
            }
            _ => {}
        }
    }

    fn arm9_io_write16(&mut self, addr: u32, val: u16) {
        match addr {
            0x0400_0004 => self.gpu.set_disp_stat(0, val, 0xFFFF),
            0x0400_0006 => self.gpu.set_vcount(val, 0xFFFF),

            0x0400_0060 => {
                let act = self.gpu.gpu3d.write16(addr, val);
                self.apply_gx_action(act);
            }
            0x0400_0064 => {
                self.gpu.capture_cnt =
                    (self.gpu.capture_cnt & 0xFFFF_0000) | u32::from(val & 0x1F1F);
            }
            0x0400_0066 => {
                self.gpu.capture_cnt =
                    (self.gpu.capture_cnt & 0x0000_FFFF) | (u32::from(val & 0xEF3F) << 16);
            }
            0x0400_0068 => {
                let ptr = self.gpu.disp_fifo_write_ptr;
                self.gpu.disp_fifo[ptr] = val;
            }
            0x0400_006A => {
                let ptr = (self.gpu.disp_fifo_write_ptr + 1) & 0xF;
                self.gpu.disp_fifo[ptr] = val;
                self.gpu.disp_fifo_write_ptr = (self.gpu.disp_fifo_write_ptr + 2) & 0xF;
            }
            0x0400_006C => self.gpu.master_brightness_a = val & 0xC01F,
            0x0400_106C => self.gpu.master_brightness_b = val & 0xC01F,

            0x0400_00B8 => self.write_dma_cnt(0, (self.dmas[0].cnt & 0xFFFF_0000) | u32::from(val)),
            0x0400_00BA => {
                self.write_dma_cnt(0, (self.dmas[0].cnt & 0x0000_FFFF) | (u32::from(val) << 16));
            }
            0x0400_00C4 => self.write_dma_cnt(1, (self.dmas[1].cnt & 0xFFFF_0000) | u32::from(val)),
            0x0400_00C6 => {
                self.write_dma_cnt(1, (self.dmas[1].cnt & 0x0000_FFFF) | (u32::from(val) << 16));
            }
            0x0400_00D0 => self.write_dma_cnt(2, (self.dmas[2].cnt & 0xFFFF_0000) | u32::from(val)),
            0x0400_00D2 => {
                self.write_dma_cnt(2, (self.dmas[2].cnt & 0x0000_FFFF) | (u32::from(val) << 16));
            }
            0x0400_00DC => self.write_dma_cnt(3, (self.dmas[3].cnt & 0xFFFF_0000) | u32::from(val)),
            0x0400_00DE => {
                self.write_dma_cnt(3, (self.dmas[3].cnt & 0x0000_FFFF) | (u32::from(val) << 16));
            }

            0x0400_00E0 => self.dma9_fill[0] = (self.dma9_fill[0] & 0xFFFF_0000) | u32::from(val),
            0x0400_00E2 => {
                self.dma9_fill[0] = (self.dma9_fill[0] & 0x0000_FFFF) | (u32::from(val) << 16);
            }
            0x0400_00E4 => self.dma9_fill[1] = (self.dma9_fill[1] & 0xFFFF_0000) | u32::from(val),
            0x0400_00E6 => {
                self.dma9_fill[1] = (self.dma9_fill[1] & 0x0000_FFFF) | (u32::from(val) << 16);
            }
            0x0400_00E8 => self.dma9_fill[2] = (self.dma9_fill[2] & 0xFFFF_0000) | u32::from(val),
            0x0400_00EA => {
                self.dma9_fill[2] = (self.dma9_fill[2] & 0x0000_FFFF) | (u32::from(val) << 16);
            }
            0x0400_00EC => self.dma9_fill[3] = (self.dma9_fill[3] & 0xFFFF_0000) | u32::from(val),
            0x0400_00EE => {
                self.dma9_fill[3] = (self.dma9_fill[3] & 0x0000_FFFF) | (u32::from(val) << 16);
            }

            0x0400_0100 => self.timers.channels[0].reload = val,
            0x0400_0102 => self.timer_start(0, val),
            0x0400_0104 => self.timers.channels[1].reload = val,
            0x0400_0106 => self.timer_start(1, val),
            0x0400_0108 => self.timers.channels[2].reload = val,
            0x0400_010A => self.timer_start(2, val),
            0x0400_010C => self.timers.channels[3].reload = val,
            0x0400_010E => self.timer_start(3, val),

            0x0400_0132 => self.key_cnt[0] = val,

            0x0400_0180 => {
                if let Some((c, bit)) = self.ipc.write_sync16(0, val) {
                    self.set_irq(c, bit);
                }
            }
            0x0400_0184 => {
                let mut irqs = 0u32;
                self.ipc.write_fifo_cnt(0, val, |_, bit| irqs |= 1 << bit);
                while irqs != 0 {
                    let b = irqs.trailing_zeros();
                    irqs &= !(1 << b);
                    self.set_irq(0, b);
                }
            }
            0x0400_0188 => self.arm9_io_write32(addr, u32::from(val) | (u32::from(val) << 16)),

            0x0400_01A0 => self.cart_slot.write_spi_cnt(0, val, 0xFFFF),
            0x0400_01A2 => {
                let now = self.current_sys_ts();
                if let Some(ts) =
                    self.cart_slot.write_spi_data(0, (val & 0xFF) as u8, &mut self.scheduler, now)
                {
                    self.reschedule(ts);
                }
            }
            0x0400_01A4 => {
                let now = self.current_sys_ts();
                let act = self.cart_slot.write_rom_cnt(
                    0,
                    u32::from(val),
                    0x0000_FFFF,
                    &mut self.scheduler,
                    now,
                );
                self.apply_cart_action(act);
            }
            0x0400_01A6 => {
                let now = self.current_sys_ts();
                let act = self.cart_slot.write_rom_cnt(
                    0,
                    u32::from(val) << 16,
                    0xFFFF_0000,
                    &mut self.scheduler,
                    now,
                );
                self.apply_cart_action(act);
            }
            0x0400_01A8 => {
                self.cart_slot.write_rom_command(0, 0, (val & 0xFF) as u8);
                self.cart_slot.write_rom_command(0, 1, (val >> 8) as u8);
            }
            0x0400_01AA => {
                self.cart_slot.write_rom_command(0, 2, (val & 0xFF) as u8);
                self.cart_slot.write_rom_command(0, 3, (val >> 8) as u8);
            }
            0x0400_01AC => {
                self.cart_slot.write_rom_command(0, 4, (val & 0xFF) as u8);
                self.cart_slot.write_rom_command(0, 5, (val >> 8) as u8);
            }
            0x0400_01AE => {
                self.cart_slot.write_rom_command(0, 6, (val & 0xFF) as u8);
                self.cart_slot.write_rom_command(0, 7, (val >> 8) as u8);
            }
            0x0400_01B8 => {
                self.cart_slot.write_key2_seed0(0, u64::from(val) << 32, 0x7F_0000_0000);
            }
            0x0400_01BA => {
                self.cart_slot.write_key2_seed1(0, u64::from(val) << 32, 0x7F_0000_0000);
            }

            0x0400_0204 => self.set_ex_mem_cnt(0, val, 0xFFFF),
            0x0400_0208 => {
                self.ime[0] = u32::from(val & 1);
                self.refresh_irq_event(0);
            }
            0x0400_0210 => {
                self.ie[0] = (self.ie[0] & 0xFFFF_0000) | u32::from(val);
                self.refresh_irq_event(0);
            }
            0x0400_0212 => {
                self.ie[0] = (self.ie[0] & 0x0000_FFFF) | (u32::from(val) << 16);
                self.refresh_irq_event(0);
            }
            0x0400_0214 => {
                self.if_reg[0] &= !u32::from(val);
                if self.gpu.gpu3d.fifo_irq_state() {
                    self.set_irq(0, IRQ_GXFIFO);
                } else {
                    self.refresh_irq_event(0);
                }
            }
            0x0400_0216 => {
                self.if_reg[0] &= !(u32::from(val) << 16);
                if self.gpu.gpu3d.fifo_irq_state() {
                    self.set_irq(0, IRQ_GXFIFO);
                } else {
                    self.refresh_irq_event(0);
                }
            }

            0x0400_0240 => {
                self.gpu.vram.map_vram_ab(0, (val & 0xFF) as u8);
                self.gpu.vram.map_vram_ab(1, (val >> 8) as u8);
            }
            0x0400_0242 => {
                self.gpu.vram.map_vram_cd(2, (val & 0xFF) as u8);
                self.gpu.vram.map_vram_cd(3, (val >> 8) as u8);
            }
            0x0400_0244 => {
                self.gpu.vram.map_vram_e((val & 0xFF) as u8);
                self.gpu.vram.map_vram_fg(5, (val >> 8) as u8);
            }
            0x0400_0246 => {
                self.gpu.vram.map_vram_fg(6, (val & 0xFF) as u8);
                self.map_shared_wram((val >> 8) as u8);
            }
            0x0400_0248 => {
                self.gpu.vram.map_vram_h((val & 0xFF) as u8);
                self.gpu.vram.map_vram_i((val >> 8) as u8);
            }

            0x0400_0280 => {
                self.math.div_cnt = val;
                let delay = self.math.start_div();
                self.scheduler.cancel(EventId::Div);
                let now = self.current_sys_ts();
                if let Some(ts) = self.scheduler.schedule(EventId::Div, false, now, delay, 0, 0) {
                    self.reschedule(ts);
                }
            }
            0x0400_02B0 => {
                self.math.sqrt_cnt = val;
                let delay = self.math.start_sqrt();
                self.scheduler.cancel(EventId::Sqrt);
                let now = self.current_sys_ts();
                if let Some(ts) = self.scheduler.schedule(EventId::Sqrt, false, now, delay, 0, 0) {
                    self.reschedule(ts);
                }
            }

            0x0400_0300 => {
                let mut v = (val & 0xFF) as u8;
                if (self.post_flag9 & 1) != 0 {
                    v |= 1;
                }
                self.post_flag9 = v & 3;
            }
            0x0400_0304 => {
                self.power_control9 = val & 0x820F;
                self.gpu.set_power_cnt(u32::from(self.power_control9));
            }

            0x0400_0000..=0x0400_005F => self.gpu.write_engine_a_16(addr, val),
            0x0400_1000..=0x0400_105F => self.gpu.gpu2d_b.write16(addr, val),
            0x0400_0320..=0x0400_06A3 => {
                let act = self.gpu.gpu3d.write16(addr, val);
                self.apply_gx_action(act);
            }
            _ => {}
        }
    }

    fn arm9_io_write32(&mut self, addr: u32, val: u32) {
        match addr {
            0x0400_0004 => {
                self.gpu.set_disp_stat(0, (val & 0xFFFF) as u16, 0xFFFF);
                self.gpu.set_vcount((val >> 16) as u16, 0xFFFF);
            }
            0x0400_0060 => {
                let act = self.gpu.gpu3d.write32(addr, val);
                self.apply_gx_action(act);
            }
            0x0400_0064 => self.gpu.capture_cnt = val & 0xEF3F_1F1F,
            0x0400_0068 => self.gpu.write_disp_fifo(val),
            0x0400_006C => self.gpu.master_brightness_a = (val & 0xC01F) as u16,
            0x0400_106C => self.gpu.master_brightness_b = (val & 0xC01F) as u16,

            0x0400_00B0 => self.dmas[0].src_addr = val,
            0x0400_00B4 => self.dmas[0].dst_addr = val,
            0x0400_00B8 => self.write_dma_cnt(0, val),
            0x0400_00BC => self.dmas[1].src_addr = val,
            0x0400_00C0 => self.dmas[1].dst_addr = val,
            0x0400_00C4 => self.write_dma_cnt(1, val),
            0x0400_00C8 => self.dmas[2].src_addr = val,
            0x0400_00CC => self.dmas[2].dst_addr = val,
            0x0400_00D0 => self.write_dma_cnt(2, val),
            0x0400_00D4 => self.dmas[3].src_addr = val,
            0x0400_00D8 => self.dmas[3].dst_addr = val,
            0x0400_00DC => self.write_dma_cnt(3, val),

            0x0400_00E0 => self.dma9_fill[0] = val,
            0x0400_00E4 => self.dma9_fill[1] = val,
            0x0400_00E8 => self.dma9_fill[2] = val,
            0x0400_00EC => self.dma9_fill[3] = val,

            0x0400_0100 => {
                self.timers.channels[0].reload = (val & 0xFFFF) as u16;
                self.timer_start(0, (val >> 16) as u16);
            }
            0x0400_0104 => {
                self.timers.channels[1].reload = (val & 0xFFFF) as u16;
                self.timer_start(1, (val >> 16) as u16);
            }
            0x0400_0108 => {
                self.timers.channels[2].reload = (val & 0xFFFF) as u16;
                self.timer_start(2, (val >> 16) as u16);
            }
            0x0400_010C => {
                self.timers.channels[3].reload = (val & 0xFFFF) as u16;
                self.timer_start(3, (val >> 16) as u16);
            }

            0x0400_0130 => self.key_cnt[0] = (val >> 16) as u16,

            0x0400_0180 | 0x0400_0184 => self.arm9_io_write16(addr, (val & 0xFFFF) as u16),
            0x0400_0188 => {
                if let Some((c, bit)) = self.ipc.send(0, val) {
                    self.set_irq(c, bit);
                }
            }

            0x0400_01A0 => {
                self.cart_slot.write_spi_cnt(0, (val & 0xFFFF) as u16, 0xFFFF);
                let now = self.current_sys_ts();
                if let Some(ts) = self.cart_slot.write_spi_data(
                    0,
                    ((val >> 16) & 0xFF) as u8,
                    &mut self.scheduler,
                    now,
                ) {
                    self.reschedule(ts);
                }
            }
            0x0400_01A4 => {
                let now = self.current_sys_ts();
                let act =
                    self.cart_slot.write_rom_cnt(0, val, 0xFFFF_FFFF, &mut self.scheduler, now);
                self.apply_cart_action(act);
            }
            0x0400_01A8 => {
                for i in 0..4 {
                    self.cart_slot.write_rom_command(0, i, ((val >> (i * 8)) & 0xFF) as u8);
                }
            }
            0x0400_01AC => {
                for i in 0..4 {
                    self.cart_slot.write_rom_command(0, 4 + i, ((val >> (i * 8)) & 0xFF) as u8);
                }
            }
            0x0400_01B0 => self.cart_slot.write_key2_seed0(0, u64::from(val), 0xFFFF_FFFF),
            0x0400_01B4 => self.cart_slot.write_key2_seed1(0, u64::from(val), 0xFFFF_FFFF),

            0x0400_0208 => {
                self.ime[0] = val & 1;
                self.refresh_irq_event(0);
            }
            0x0400_0210 => {
                self.ie[0] = val;
                self.refresh_irq_event(0);
            }
            0x0400_0214 => {
                self.if_reg[0] &= !val;
                if self.gpu.gpu3d.fifo_irq_state() {
                    self.set_irq(0, IRQ_GXFIFO);
                } else {
                    self.refresh_irq_event(0);
                }
            }

            0x0400_0240 => {
                self.gpu.vram.map_vram_ab(0, (val & 0xFF) as u8);
                self.gpu.vram.map_vram_ab(1, ((val >> 8) & 0xFF) as u8);
                self.gpu.vram.map_vram_cd(2, ((val >> 16) & 0xFF) as u8);
                self.gpu.vram.map_vram_cd(3, (val >> 24) as u8);
            }
            0x0400_0244 => {
                self.gpu.vram.map_vram_e((val & 0xFF) as u8);
                self.gpu.vram.map_vram_fg(5, ((val >> 8) & 0xFF) as u8);
                self.gpu.vram.map_vram_fg(6, ((val >> 16) & 0xFF) as u8);
                self.map_shared_wram((val >> 24) as u8);
            }
            0x0400_0248 => {
                self.gpu.vram.map_vram_h((val & 0xFF) as u8);
                self.gpu.vram.map_vram_i(((val >> 8) & 0xFF) as u8);
            }

            0x0400_0280 => {
                self.math.div_cnt = val as u16;
                let delay = self.math.start_div();
                self.scheduler.cancel(EventId::Div);
                let now = self.current_sys_ts();
                if let Some(ts) = self.scheduler.schedule(EventId::Div, false, now, delay, 0, 0) {
                    self.reschedule(ts);
                }
            }
            0x0400_0290 => {
                self.math.div_numerator[0] = val;
                let delay = self.math.start_div();
                self.scheduler.cancel(EventId::Div);
                let now = self.current_sys_ts();
                if let Some(ts) = self.scheduler.schedule(EventId::Div, false, now, delay, 0, 0) {
                    self.reschedule(ts);
                }
            }
            0x0400_0294 => {
                self.math.div_numerator[1] = val;
                let delay = self.math.start_div();
                self.scheduler.cancel(EventId::Div);
                let now = self.current_sys_ts();
                if let Some(ts) = self.scheduler.schedule(EventId::Div, false, now, delay, 0, 0) {
                    self.reschedule(ts);
                }
            }
            0x0400_0298 => {
                self.math.div_denominator[0] = val;
                let delay = self.math.start_div();
                self.scheduler.cancel(EventId::Div);
                let now = self.current_sys_ts();
                if let Some(ts) = self.scheduler.schedule(EventId::Div, false, now, delay, 0, 0) {
                    self.reschedule(ts);
                }
            }
            0x0400_029C => {
                self.math.div_denominator[1] = val;
                let delay = self.math.start_div();
                self.scheduler.cancel(EventId::Div);
                let now = self.current_sys_ts();
                if let Some(ts) = self.scheduler.schedule(EventId::Div, false, now, delay, 0, 0) {
                    self.reschedule(ts);
                }
            }
            0x0400_02B0 => {
                self.math.sqrt_cnt = val as u16;
                let delay = self.math.start_sqrt();
                self.scheduler.cancel(EventId::Sqrt);
                let now = self.current_sys_ts();
                if let Some(ts) = self.scheduler.schedule(EventId::Sqrt, false, now, delay, 0, 0) {
                    self.reschedule(ts);
                }
            }
            0x0400_02B8 => {
                self.math.sqrt_val[0] = val;
                let delay = self.math.start_sqrt();
                self.scheduler.cancel(EventId::Sqrt);
                let now = self.current_sys_ts();
                if let Some(ts) = self.scheduler.schedule(EventId::Sqrt, false, now, delay, 0, 0) {
                    self.reschedule(ts);
                }
            }
            0x0400_02BC => {
                self.math.sqrt_val[1] = val;
                let delay = self.math.start_sqrt();
                self.scheduler.cancel(EventId::Sqrt);
                let now = self.current_sys_ts();
                if let Some(ts) = self.scheduler.schedule(EventId::Sqrt, false, now, delay, 0, 0) {
                    self.reschedule(ts);
                }
            }

            0x0400_0304 => {
                self.power_control9 = (val & 0x820F) as u16;
                self.gpu.set_power_cnt(u32::from(self.power_control9));
            }
            0x0410_0010 => {
                let now = self.current_sys_ts();
                let act =
                    self.cart_slot.write_rom_data(0, val, 0xFFFF_FFFF, &mut self.scheduler, now);
                self.apply_cart_action(act);
            }

            0x0400_0000..=0x0400_005F => self.gpu.write_engine_a_32(addr, val),
            0x0400_1000..=0x0400_105F => self.gpu.gpu2d_b.write32(addr, val),
            0x0400_0320..=0x0400_06A3 => {
                let act = self.gpu.gpu3d.write32(addr, val);
                self.apply_gx_action(act);
            }
            _ => {}
        }
    }

    // ---- ARM7 I/O ----

    fn arm7_io_read8(&mut self, addr: u32) -> u8 {
        match addr {
            0x0400_0004 => (self.gpu.disp_stat[1] & 0xFF) as u8,
            0x0400_0005 => (self.gpu.disp_stat[1] >> 8) as u8,
            0x0400_0006 => (self.gpu.v_count & 0xFF) as u8,
            0x0400_0007 => (self.gpu.v_count >> 8) as u8,

            0x0400_0130 => (self.key_input & 0xFF) as u8,
            0x0400_0131 => ((self.key_input >> 8) & 0xFF) as u8,
            0x0400_0132 => (self.key_cnt[1] & 0xFF) as u8,
            0x0400_0133 => (self.key_cnt[1] >> 8) as u8,
            0x0400_0134 => (self.rcnt & 0xFF) as u8,
            0x0400_0135 => (self.rcnt >> 8) as u8,
            0x0400_0136 => ((self.key_input >> 16) & 0xFF) as u8,
            0x0400_0137 => (self.key_input >> 24) as u8,

            0x0400_0138 => (self.rtc.read() & 0xFF) as u8,

            0x0400_0180 => (self.ipc.sync7 & 0xFF) as u8,
            0x0400_0181 => (self.ipc.sync7 >> 8) as u8,

            0x0400_01A0 => (self.cart_slot.read_spi_cnt(1) & 0xFF) as u8,
            0x0400_01A1 => (self.cart_slot.read_spi_cnt(1) >> 8) as u8,
            0x0400_01A2 => self.cart_slot.read_spi_data(1),
            0x0400_01A4 => (self.cart_slot.read_rom_cnt(1) & 0xFF) as u8,
            0x0400_01A5 => ((self.cart_slot.read_rom_cnt(1) >> 8) & 0xFF) as u8,
            0x0400_01A6 => ((self.cart_slot.read_rom_cnt(1) >> 16) & 0xFF) as u8,
            0x0400_01A7 => (self.cart_slot.read_rom_cnt(1) >> 24) as u8,

            0x0400_01C2 => self.spi.read_data(),

            0x0400_0208 => self.ime[1] as u8,
            0x0400_0240 => self.gpu.vram.vram_stat,
            0x0400_0241 => self.wram_cnt,

            0x0400_0300 => self.post_flag7,
            0x0400_0304 => (self.power_control7 & 0xFF) as u8,

            0x0400_0400..=0x0400_051F => self.spu.read8(addr),
            _ => 0,
        }
    }

    fn arm7_io_read16(&mut self, addr: u32) -> u16 {
        match addr {
            0x0400_0004 => self.gpu.disp_stat[1],
            0x0400_0006 => self.gpu.v_count,

            0x0400_00B8 => (self.dmas[4].cnt & 0xFFFF) as u16,
            0x0400_00BA => (self.dmas[4].cnt >> 16) as u16,
            0x0400_00C4 => (self.dmas[5].cnt & 0xFFFF) as u16,
            0x0400_00C6 => (self.dmas[5].cnt >> 16) as u16,
            0x0400_00D0 => (self.dmas[6].cnt & 0xFFFF) as u16,
            0x0400_00D2 => (self.dmas[6].cnt >> 16) as u16,
            0x0400_00DC => (self.dmas[7].cnt & 0xFFFF) as u16,
            0x0400_00DE => (self.dmas[7].cnt >> 16) as u16,

            0x0400_0100 => self.timer_get_counter(4),
            0x0400_0102 => self.timers.channels[4].cnt,
            0x0400_0104 => self.timer_get_counter(5),
            0x0400_0106 => self.timers.channels[5].cnt,
            0x0400_0108 => self.timer_get_counter(6),
            0x0400_010A => self.timers.channels[6].cnt,
            0x0400_010C => self.timer_get_counter(7),
            0x0400_010E => self.timers.channels[7].cnt,

            0x0400_0130 => (self.key_input & 0xFFFF) as u16,
            0x0400_0132 => self.key_cnt[1],
            0x0400_0134 => self.rcnt,
            0x0400_0136 => (self.key_input >> 16) as u16,
            0x0400_0138 => self.rtc.read(),

            0x0400_0180 => self.ipc.sync7,
            0x0400_0184 => self.ipc.read_fifo_cnt(1),

            0x0400_01A0 => self.cart_slot.read_spi_cnt(1),
            0x0400_01A2 => u16::from(self.cart_slot.read_spi_data(1)),
            0x0400_01A4 => (self.cart_slot.read_rom_cnt(1) & 0xFFFF) as u16,
            0x0400_01A6 => (self.cart_slot.read_rom_cnt(1) >> 16) as u16,

            0x0400_01C0 => self.spi.read_cnt(),
            0x0400_01C2 => u16::from(self.spi.read_data()),

            0x0400_0204 => self.ex_mem_cnt[1],
            0x0400_0206 => {
                if (self.power_control7 & (1 << 1)) == 0 {
                    0
                } else {
                    self.wifi_wait_cnt
                }
            }
            0x0400_0208 => self.ime[1] as u16,
            0x0400_0210 => (self.ie[1] & 0xFFFF) as u16,
            0x0400_0212 => (self.ie[1] >> 16) as u16,
            0x0400_0214 => (self.if_reg[1] & 0xFFFF) as u16,
            0x0400_0216 => (self.if_reg[1] >> 16) as u16,

            0x0400_0300 => u16::from(self.post_flag7),
            0x0400_0304 => self.power_control7,
            0x0400_0308 => self.arm7_bios_prot,

            0x0400_0400..=0x0400_051F => self.spu.read16(addr),
            _ => 0,
        }
    }

    fn arm7_io_read32(&mut self, addr: u32) -> u32 {
        match addr {
            0x0400_0004 => u32::from(self.gpu.disp_stat[1]) | (u32::from(self.gpu.v_count) << 16),

            0x0400_00B0 => self.dmas[4].src_addr,
            0x0400_00B4 => self.dmas[4].dst_addr,
            0x0400_00B8 => self.dmas[4].cnt,
            0x0400_00BC => self.dmas[5].src_addr,
            0x0400_00C0 => self.dmas[5].dst_addr,
            0x0400_00C4 => self.dmas[5].cnt,
            0x0400_00C8 => self.dmas[6].src_addr,
            0x0400_00CC => self.dmas[6].dst_addr,
            0x0400_00D0 => self.dmas[6].cnt,
            0x0400_00D4 => self.dmas[7].src_addr,
            0x0400_00D8 => self.dmas[7].dst_addr,
            0x0400_00DC => self.dmas[7].cnt,

            0x0400_0100 => {
                u32::from(self.timer_get_counter(4))
                    | (u32::from(self.timers.channels[4].cnt) << 16)
            }
            0x0400_0104 => {
                u32::from(self.timer_get_counter(5))
                    | (u32::from(self.timers.channels[5].cnt) << 16)
            }
            0x0400_0108 => {
                u32::from(self.timer_get_counter(6))
                    | (u32::from(self.timers.channels[6].cnt) << 16)
            }
            0x0400_010C => {
                u32::from(self.timer_get_counter(7))
                    | (u32::from(self.timers.channels[7].cnt) << 16)
            }

            0x0400_0130 => (self.key_input & 0xFFFF) | (u32::from(self.key_cnt[1]) << 16),
            0x0400_0134 => u32::from(self.rcnt) | (self.key_input & 0xFFFF_0000),
            0x0400_0138 => u32::from(self.rtc.read()),

            0x0400_0180 => u32::from(self.ipc.sync7),
            0x0400_0184 => u32::from(self.ipc.read_fifo_cnt(1)),

            0x0400_01A0 => {
                u32::from(self.cart_slot.read_spi_cnt(1))
                    | (u32::from(self.cart_slot.read_spi_data(1)) << 16)
            }
            0x0400_01A4 => self.cart_slot.read_rom_cnt(1),

            0x0400_01C0 => u32::from(self.spi.read_cnt()) | (u32::from(self.spi.read_data()) << 16),

            0x0400_0208 => self.ime[1],
            0x0400_0210 => self.ie[1],
            0x0400_0214 => self.if_reg[1],

            0x0400_0304 => u32::from(self.power_control7),
            0x0400_0308 => u32::from(self.arm7_bios_prot),

            0x0410_0000 => {
                let (word, irq) = self.ipc.recv(1);
                if let Some((c, bit)) = irq {
                    self.set_irq(c, bit);
                }
                word
            }
            0x0410_0010 => {
                let now = self.current_sys_ts();
                let (word, act) = self.cart_slot.read_rom_data(1, &mut self.scheduler, now);
                self.apply_cart_action(act);
                word
            }

            0x0400_0400..=0x0400_051F => self.spu.read32(addr),
            _ => 0,
        }
    }

    fn arm7_io_write8(&mut self, addr: u32, val: u8, pc: u32) {
        match addr {
            0x0400_0004 => self.gpu.set_disp_stat(1, u16::from(val), 0x00FF),
            0x0400_0005 => self.gpu.set_disp_stat(1, u16::from(val) << 8, 0xFF00),
            0x0400_0006 => self.gpu.set_vcount(u16::from(val), 0x00FF),
            0x0400_0007 => self.gpu.set_vcount(u16::from(val) << 8, 0xFF00),

            0x0400_0132 => self.key_cnt[1] = (self.key_cnt[1] & 0xFF00) | u16::from(val),
            0x0400_0133 => self.key_cnt[1] = (self.key_cnt[1] & 0x00FF) | (u16::from(val) << 8),
            0x0400_0134 => self.rcnt = (self.rcnt & 0xFF00) | u16::from(val),
            0x0400_0135 => self.rcnt = (self.rcnt & 0x00FF) | (u16::from(val) << 8),
            0x0400_0138 => {
                if self.rtc.write(u16::from(val), true, self.rcnt) {
                    self.set_irq(1, IRQ_RTC);
                }
            }

            0x0400_0181 => {
                if let Some((c, bit)) = self.ipc.write_sync_hi(1, val) {
                    self.set_irq(c, bit);
                }
            }
            0x0400_0188 => self.arm7_io_write32(addr, u32::from(val) * 0x0101_0101, pc),

            0x0400_01A0 => self.cart_slot.write_spi_cnt(1, u16::from(val), 0x00FF),
            0x0400_01A1 => self.cart_slot.write_spi_cnt(1, u16::from(val) << 8, 0xFF00),
            0x0400_01A2 => {
                let now = self.current_sys_ts();
                if let Some(ts) = self.cart_slot.write_spi_data(1, val, &mut self.scheduler, now) {
                    self.reschedule(ts);
                }
            }
            0x0400_01A4..=0x0400_01A7 => {
                let shift = (addr & 3) * 8;
                let now = self.current_sys_ts();
                let act = self.cart_slot.write_rom_cnt(
                    1,
                    u32::from(val) << shift,
                    0xFF << shift,
                    &mut self.scheduler,
                    now,
                );
                self.apply_cart_action(act);
            }
            0x0400_01A8..=0x0400_01AF => {
                self.cart_slot.write_rom_command(1, (addr - 0x0400_01A8) as usize, val);
            }

            0x0400_01C2 => {
                let now = self.current_sys_ts();
                if let Some(ts) = self.spi.write_data(val, &mut self.scheduler, now) {
                    self.reschedule(ts);
                }
            }

            0x0400_0208 => {
                self.ime[1] = u32::from(val & 1);
                self.refresh_irq_event(1);
            }

            0x0400_0300 => {
                if pc < 0x4000 && (self.post_flag7 & 1) == 0 {
                    self.post_flag7 = val & 1;
                }
            }
            0x0400_0301 => match val & 0xC0 {
                0x40 => self.running = false,
                0x80 => self.set_halt_req(1, 1),
                0xC0 => self.enter_sleep_mode(),
                _ => {}
            },

            0x0400_0400..=0x0400_051F => self.spu.write8(addr, val),
            _ => {}
        }
    }

    fn arm7_io_write16(&mut self, addr: u32, val: u16, pc: u32) {
        match addr {
            0x0400_0004 => self.gpu.set_disp_stat(1, val, 0xFFFF),
            0x0400_0006 => self.gpu.set_vcount(val, 0xFFFF),

            0x0400_00B8 => self.write_dma_cnt(4, (self.dmas[4].cnt & 0xFFFF_0000) | u32::from(val)),
            0x0400_00BA => {
                self.write_dma_cnt(4, (self.dmas[4].cnt & 0x0000_FFFF) | (u32::from(val) << 16));
            }
            0x0400_00C4 => self.write_dma_cnt(5, (self.dmas[5].cnt & 0xFFFF_0000) | u32::from(val)),
            0x0400_00C6 => {
                self.write_dma_cnt(5, (self.dmas[5].cnt & 0x0000_FFFF) | (u32::from(val) << 16));
            }
            0x0400_00D0 => self.write_dma_cnt(6, (self.dmas[6].cnt & 0xFFFF_0000) | u32::from(val)),
            0x0400_00D2 => {
                self.write_dma_cnt(6, (self.dmas[6].cnt & 0x0000_FFFF) | (u32::from(val) << 16));
            }
            0x0400_00DC => self.write_dma_cnt(7, (self.dmas[7].cnt & 0xFFFF_0000) | u32::from(val)),
            0x0400_00DE => {
                self.write_dma_cnt(7, (self.dmas[7].cnt & 0x0000_FFFF) | (u32::from(val) << 16));
            }

            0x0400_0100 => self.timers.channels[4].reload = val,
            0x0400_0102 => self.timer_start(4, val),
            0x0400_0104 => self.timers.channels[5].reload = val,
            0x0400_0106 => self.timer_start(5, val),
            0x0400_0108 => self.timers.channels[6].reload = val,
            0x0400_010A => self.timer_start(6, val),
            0x0400_010C => self.timers.channels[7].reload = val,
            0x0400_010E => self.timer_start(7, val),

            0x0400_0132 => self.key_cnt[1] = val,
            0x0400_0134 => self.rcnt = val,
            0x0400_0138 => {
                if self.rtc.write(val, false, self.rcnt) {
                    self.set_irq(1, IRQ_RTC);
                }
            }

            0x0400_0180 => {
                if let Some((c, bit)) = self.ipc.write_sync16(1, val) {
                    self.set_irq(c, bit);
                }
            }
            0x0400_0184 => {
                let mut irqs = 0u32;
                self.ipc.write_fifo_cnt(1, val, |_, bit| irqs |= 1 << bit);
                while irqs != 0 {
                    let b = irqs.trailing_zeros();
                    irqs &= !(1 << b);
                    self.set_irq(1, b);
                }
            }
            0x0400_0188 => self.arm7_io_write32(addr, u32::from(val) | (u32::from(val) << 16), pc),

            0x0400_01A0 => self.cart_slot.write_spi_cnt(1, val, 0xFFFF),
            0x0400_01A2 => {
                let now = self.current_sys_ts();
                if let Some(ts) =
                    self.cart_slot.write_spi_data(1, (val & 0xFF) as u8, &mut self.scheduler, now)
                {
                    self.reschedule(ts);
                }
            }
            0x0400_01A4 => {
                let now = self.current_sys_ts();
                let act = self.cart_slot.write_rom_cnt(
                    1,
                    u32::from(val),
                    0x0000_FFFF,
                    &mut self.scheduler,
                    now,
                );
                self.apply_cart_action(act);
            }
            0x0400_01A6 => {
                let now = self.current_sys_ts();
                let act = self.cart_slot.write_rom_cnt(
                    1,
                    u32::from(val) << 16,
                    0xFFFF_0000,
                    &mut self.scheduler,
                    now,
                );
                self.apply_cart_action(act);
            }
            0x0400_01A8 => {
                self.cart_slot.write_rom_command(1, 0, (val & 0xFF) as u8);
                self.cart_slot.write_rom_command(1, 1, (val >> 8) as u8);
            }
            0x0400_01AA => {
                self.cart_slot.write_rom_command(1, 2, (val & 0xFF) as u8);
                self.cart_slot.write_rom_command(1, 3, (val >> 8) as u8);
            }
            0x0400_01AC => {
                self.cart_slot.write_rom_command(1, 4, (val & 0xFF) as u8);
                self.cart_slot.write_rom_command(1, 5, (val >> 8) as u8);
            }
            0x0400_01AE => {
                self.cart_slot.write_rom_command(1, 6, (val & 0xFF) as u8);
                self.cart_slot.write_rom_command(1, 7, (val >> 8) as u8);
            }
            0x0400_01B8 => {
                self.cart_slot.write_key2_seed0(1, u64::from(val) << 32, 0x7F_0000_0000);
            }
            0x0400_01BA => {
                self.cart_slot.write_key2_seed1(1, u64::from(val) << 32, 0x7F_0000_0000);
            }

            0x0400_01C0 => self.spi.write_cnt(val),
            0x0400_01C2 => {
                let now = self.current_sys_ts();
                if let Some(ts) = self.spi.write_data((val & 0xFF) as u8, &mut self.scheduler, now)
                {
                    self.reschedule(ts);
                }
            }

            0x0400_0204 => self.set_ex_mem_cnt(1, val, 0xFFFF),
            0x0400_0206 => {
                if (self.power_control7 & (1 << 1)) != 0 {
                    self.set_wifi_wait_cnt(val);
                }
            }

            0x0400_0208 => {
                self.ime[1] = u32::from(val & 1);
                self.refresh_irq_event(1);
            }
            0x0400_0210 => {
                self.ie[1] = (self.ie[1] & 0xFFFF_0000) | u32::from(val);
                self.refresh_irq_event(1);
            }
            0x0400_0212 => {
                self.ie[1] = (self.ie[1] & 0x0000_FFFF) | (u32::from(val) << 16);
                self.refresh_irq_event(1);
            }
            0x0400_0214 => {
                self.if_reg[1] &= !u32::from(val);
                self.refresh_irq_event(1);
            }
            0x0400_0216 => {
                self.if_reg[1] &= !(u32::from(val) << 16);
                self.refresh_irq_event(1);
            }

            0x0400_0300 => {
                if pc < 0x4000 && (self.post_flag7 & 1) == 0 {
                    self.post_flag7 = (val & 1) as u8;
                }
            }
            0x0400_0304 => {
                let change = self.power_control7 ^ val;
                self.power_control7 = val & 0x0003;
                self.spu.set_power_cnt(u32::from(val & 1));
                let now = self.current_sys_ts();
                if let Some(ts) = self.wifi.set_power_cnt(val & 2, &mut self.scheduler, now) {
                    self.reschedule(ts);
                }
                if (change & 2) != 0 {
                    self.update_wifi_timings();
                }
            }
            0x0400_0308 => {
                if self.arm7_bios_prot == 0 {
                    self.arm7_bios_prot = val & 0xFFFE;
                }
            }

            0x0400_0400..=0x0400_051F => self.spu.write16(addr, val),
            _ => {}
        }
    }

    fn arm7_io_write32(&mut self, addr: u32, val: u32, pc: u32) {
        match addr {
            0x0400_0004 => {
                self.gpu.set_disp_stat(1, (val & 0xFFFF) as u16, 0xFFFF);
                self.gpu.set_vcount((val >> 16) as u16, 0xFFFF);
            }

            0x0400_00B0 => self.dmas[4].src_addr = val,
            0x0400_00B4 => self.dmas[4].dst_addr = val,
            0x0400_00B8 => self.write_dma_cnt(4, val),
            0x0400_00BC => self.dmas[5].src_addr = val,
            0x0400_00C0 => self.dmas[5].dst_addr = val,
            0x0400_00C4 => self.write_dma_cnt(5, val),
            0x0400_00C8 => self.dmas[6].src_addr = val,
            0x0400_00CC => self.dmas[6].dst_addr = val,
            0x0400_00D0 => self.write_dma_cnt(6, val),
            0x0400_00D4 => self.dmas[7].src_addr = val,
            0x0400_00D8 => self.dmas[7].dst_addr = val,
            0x0400_00DC => self.write_dma_cnt(7, val),

            0x0400_0100 => {
                self.timers.channels[4].reload = (val & 0xFFFF) as u16;
                self.timer_start(4, (val >> 16) as u16);
            }
            0x0400_0104 => {
                self.timers.channels[5].reload = (val & 0xFFFF) as u16;
                self.timer_start(5, (val >> 16) as u16);
            }
            0x0400_0108 => {
                self.timers.channels[6].reload = (val & 0xFFFF) as u16;
                self.timer_start(6, (val >> 16) as u16);
            }
            0x0400_010C => {
                self.timers.channels[7].reload = (val & 0xFFFF) as u16;
                self.timer_start(7, (val >> 16) as u16);
            }

            0x0400_0130 => self.key_cnt[1] = (val >> 16) as u16,
            0x0400_0134 => self.rcnt = (val & 0xFFFF) as u16,
            0x0400_0138 => {
                if self.rtc.write((val & 0xFFFF) as u16, false, self.rcnt) {
                    self.set_irq(1, IRQ_RTC);
                }
            }

            0x0400_0180 | 0x0400_0184 => self.arm7_io_write16(addr, (val & 0xFFFF) as u16, pc),
            0x0400_0188 => {
                if let Some((c, bit)) = self.ipc.send(1, val) {
                    self.set_irq(c, bit);
                }
            }

            0x0400_01A0 => {
                self.cart_slot.write_spi_cnt(1, (val & 0xFFFF) as u16, 0xFFFF);
                let now = self.current_sys_ts();
                if let Some(ts) = self.cart_slot.write_spi_data(
                    1,
                    ((val >> 16) & 0xFF) as u8,
                    &mut self.scheduler,
                    now,
                ) {
                    self.reschedule(ts);
                }
            }
            0x0400_01A4 => {
                let now = self.current_sys_ts();
                let act =
                    self.cart_slot.write_rom_cnt(1, val, 0xFFFF_FFFF, &mut self.scheduler, now);
                self.apply_cart_action(act);
            }
            0x0400_01A8 => {
                for i in 0..4 {
                    self.cart_slot.write_rom_command(1, i, ((val >> (i * 8)) & 0xFF) as u8);
                }
            }
            0x0400_01AC => {
                for i in 0..4 {
                    self.cart_slot.write_rom_command(1, 4 + i, ((val >> (i * 8)) & 0xFF) as u8);
                }
            }
            0x0400_01B0 => self.cart_slot.write_key2_seed0(1, u64::from(val), 0xFFFF_FFFF),
            0x0400_01B4 => self.cart_slot.write_key2_seed1(1, u64::from(val), 0xFFFF_FFFF),

            0x0400_01C0 => {
                self.spi.write_cnt((val & 0xFFFF) as u16);
                let now = self.current_sys_ts();
                if let Some(ts) =
                    self.spi.write_data(((val >> 16) & 0xFF) as u8, &mut self.scheduler, now)
                {
                    self.reschedule(ts);
                }
            }

            0x0400_0208 => {
                self.ime[1] = val & 1;
                self.refresh_irq_event(1);
            }
            0x0400_0210 => {
                self.ie[1] = val;
                self.refresh_irq_event(1);
            }
            0x0400_0214 => {
                self.if_reg[1] &= !val;
                self.refresh_irq_event(1);
            }

            0x0400_0304 => {
                let v16 = (val & 0xFFFF) as u16;
                let change = self.power_control7 ^ v16;
                self.power_control7 = v16 & 0x0003;
                self.spu.set_power_cnt(u32::from(v16 & 1));
                let now = self.current_sys_ts();
                if let Some(ts) = self.wifi.set_power_cnt(v16 & 2, &mut self.scheduler, now) {
                    self.reschedule(ts);
                }
                if (change & 2) != 0 {
                    self.update_wifi_timings();
                }
            }
            0x0400_0308 => {
                if self.arm7_bios_prot == 0 {
                    self.arm7_bios_prot = (val & 0xFFFE) as u16;
                }
            }
            0x0410_0010 => {
                let now = self.current_sys_ts();
                let act =
                    self.cart_slot.write_rom_data(1, val, 0xFFFF_FFFF, &mut self.scheduler, now);
                self.apply_cart_action(act);
            }

            0x0400_0400..=0x0400_051F => self.spu.write32(addr, val),
            _ => {}
        }
    }

    /// Inserts a parsed Slot-1 cartridge into the bus.
    pub fn insert_cart(&mut self, cart: Cartridge) {
        self.cart_slot.insert_cart(cart);
    }

    #[cold]
    #[inline(never)]
    fn arm9_read8_slow(&mut self, addr: u32) -> u8 {
        if (addr & 0xFFFF_F000) == 0xFFFF_0000 {
            return self.arm9_bios[(addr & 0xFFF) as usize];
        }
        match addr & 0xFF00_0000 {
            0x0300_0000 => {
                if self.swram9_mask != 0 {
                    self.shared_wram[self.swram9_base + ((addr as usize) & self.swram9_mask)]
                } else {
                    0
                }
            }
            0x0400_0000 => self.arm9_io_read8(addr),
            0x0500_0000 => {
                let bit = if (addr & 0x400) != 0 { 1 << 9 } else { 1 << 1 };
                if (self.power_control9 & bit) == 0 {
                    return 0;
                }
                self.gpu.vram.read_palette8(addr)
            }
            0x0600_0000 => match addr & 0x00E0_0000 {
                0x0000_0000 => self.gpu.vram.read_abg8(addr),
                0x0020_0000 => self.gpu.vram.read_bbg8(addr),
                0x0040_0000 => self.gpu.vram.read_aobj8(addr),
                0x0060_0000 => self.gpu.vram.read_bobj8(addr),
                _ => self.gpu.vram.read_lcdc8(addr),
            },
            0x0700_0000 => {
                let bit = if (addr & 0x400) != 0 { 1 << 9 } else { 1 << 1 };
                if (self.power_control9 & bit) == 0 {
                    return 0;
                }
                self.gpu.vram.read_oam8(addr)
            }
            0x0800_0000 | 0x0900_0000 => {
                if (self.ex_mem_cnt[0] & (1 << 7)) != 0 {
                    return 0;
                }
                if (addr & 1) != 0 {
                    (self.gba_rom_open_bus(addr - 1) >> 8) as u8
                } else {
                    (self.gba_rom_open_bus(addr) & 0xFF) as u8
                }
            }
            0x0A00_0000 => {
                if (self.ex_mem_cnt[0] & (1 << 7)) != 0 {
                    0
                } else {
                    0xFF
                }
            }
            _ => 0,
        }
    }

    #[cold]
    #[inline(never)]
    fn arm9_read16_slow(&mut self, addr: u32) -> u16 {
        if (addr & 0xFFFF_F000) == 0xFFFF_0000 {
            return read_u16_pow2(&self.arm9_bios, addr);
        }
        match addr & 0xFF00_0000 {
            0x0300_0000 => {
                if self.swram9_mask != 0 {
                    let off = (self.swram9_base + ((addr as usize) & self.swram9_mask))
                        & (SHARED_WRAM_SIZE - 2);
                    u16::from_le_bytes([self.shared_wram[off], self.shared_wram[off + 1]])
                } else {
                    0
                }
            }
            0x0400_0000 => self.arm9_io_read16(addr),
            0x0500_0000 => {
                let bit = if (addr & 0x400) != 0 { 1 << 9 } else { 1 << 1 };
                if (self.power_control9 & bit) == 0 {
                    return 0;
                }
                self.gpu.vram.read_palette16(addr)
            }
            0x0600_0000 => match addr & 0x00E0_0000 {
                0x0000_0000 => self.gpu.vram.read_abg16(addr),
                0x0020_0000 => self.gpu.vram.read_bbg16(addr),
                0x0040_0000 => self.gpu.vram.read_aobj16(addr),
                0x0060_0000 => self.gpu.vram.read_bobj16(addr),
                _ => self.gpu.vram.read_lcdc16(addr),
            },
            0x0700_0000 => {
                let bit = if (addr & 0x400) != 0 { 1 << 9 } else { 1 << 1 };
                if (self.power_control9 & bit) == 0 {
                    return 0;
                }
                self.gpu.vram.read_oam16(addr)
            }
            0x0800_0000 | 0x0900_0000 => {
                if (self.ex_mem_cnt[0] & (1 << 7)) != 0 {
                    0
                } else {
                    self.gba_rom_open_bus(addr)
                }
            }
            0x0A00_0000 => {
                if (self.ex_mem_cnt[0] & (1 << 7)) != 0 {
                    0
                } else {
                    0xFFFF
                }
            }
            _ => 0,
        }
    }

    #[cold]
    #[inline(never)]
    fn arm9_read32_slow(&mut self, addr: u32) -> u32 {
        if (addr & 0xFFFF_F000) == 0xFFFF_0000 {
            return read_u32_pow2(&self.arm9_bios, addr);
        }
        match addr & 0xFF00_0000 {
            0x0300_0000 => {
                if self.swram9_mask != 0 {
                    let off = (self.swram9_base + ((addr as usize) & self.swram9_mask))
                        & (SHARED_WRAM_SIZE - 4);
                    u32::from_le_bytes([
                        self.shared_wram[off],
                        self.shared_wram[off + 1],
                        self.shared_wram[off + 2],
                        self.shared_wram[off + 3],
                    ])
                } else {
                    0
                }
            }
            0x0400_0000 => self.arm9_io_read32(addr),
            0x0500_0000 => {
                let bit = if (addr & 0x400) != 0 { 1 << 9 } else { 1 << 1 };
                if (self.power_control9 & bit) == 0 {
                    return 0;
                }
                self.gpu.vram.read_palette32(addr)
            }
            0x0600_0000 => match addr & 0x00E0_0000 {
                0x0000_0000 => self.gpu.vram.read_abg32(addr),
                0x0020_0000 => self.gpu.vram.read_bbg32(addr),
                0x0040_0000 => self.gpu.vram.read_aobj32(addr),
                0x0060_0000 => self.gpu.vram.read_bobj32(addr),
                _ => self.gpu.vram.read_lcdc32(addr),
            },
            0x0700_0000 => {
                let bit = if (addr & 0x400) != 0 { 1 << 9 } else { 1 << 1 };
                if (self.power_control9 & bit) == 0 {
                    return 0;
                }
                self.gpu.vram.read_oam32(addr & 0x7FF)
            }
            0x0800_0000 | 0x0900_0000 => {
                if (self.ex_mem_cnt[0] & (1 << 7)) != 0 {
                    0
                } else {
                    u32::from(self.gba_rom_open_bus(addr))
                        | (u32::from(self.gba_rom_open_bus(addr + 2)) << 16)
                }
            }
            0x0A00_0000 => {
                if (self.ex_mem_cnt[0] & (1 << 7)) != 0 {
                    0
                } else {
                    0xFFFF_FFFF
                }
            }
            _ => 0,
        }
    }

    #[cold]
    #[inline(never)]
    fn arm9_write8_slow(&mut self, addr: u32, val: u8) {
        match addr & 0xFF00_0000 {
            0x0300_0000 => {
                if self.swram9_mask != 0 {
                    let off = self.swram9_base + ((addr as usize) & self.swram9_mask);
                    self.shared_wram[off] = val;
                    self.note_swram_write(off);
                }
            }
            0x0400_0000 => self.arm9_io_write8(addr, val),
            _ => {}
        }
    }

    #[cold]
    #[inline(never)]
    fn arm9_write16_slow(&mut self, addr: u32, val: u16) {
        match addr & 0xFF00_0000 {
            0x0300_0000 => {
                if self.swram9_mask != 0 {
                    let off = (self.swram9_base + ((addr as usize) & self.swram9_mask))
                        & (SHARED_WRAM_SIZE - 2);
                    self.shared_wram[off..off + 2].copy_from_slice(&val.to_le_bytes());
                    self.note_swram_write(off);
                }
            }
            0x0400_0000 => self.arm9_io_write16(addr, val),
            0x0500_0000 => {
                let bit = if (addr & 0x400) != 0 { 1 << 9 } else { 1 << 1 };
                if (self.power_control9 & bit) != 0 {
                    self.gpu.vram.write_palette16(addr, val);
                }
            }
            0x0600_0000 => match addr & 0x00E0_0000 {
                0x0000_0000 => self.gpu.vram.write_abg16(addr, val),
                0x0020_0000 => self.gpu.vram.write_bbg16(addr, val),
                0x0040_0000 => self.gpu.vram.write_aobj16(addr, val),
                0x0060_0000 => self.gpu.vram.write_bobj16(addr, val),
                _ => self.gpu.vram.write_lcdc16(addr, val),
            },
            0x0700_0000 => {
                let bit = if (addr & 0x400) != 0 { 1 << 9 } else { 1 << 1 };
                if (self.power_control9 & bit) != 0 {
                    self.gpu.vram.write_oam16(addr, val);
                }
            }
            _ => {}
        }
    }

    #[cold]
    #[inline(never)]
    fn arm9_write32_slow(&mut self, addr: u32, val: u32) {
        match addr & 0xFF00_0000 {
            0x0300_0000 => {
                if self.swram9_mask != 0 {
                    let off = (self.swram9_base + ((addr as usize) & self.swram9_mask))
                        & (SHARED_WRAM_SIZE - 4);
                    self.shared_wram[off..off + 4].copy_from_slice(&val.to_le_bytes());
                    self.note_swram_write(off);
                }
            }
            0x0400_0000 => self.arm9_io_write32(addr, val),
            0x0500_0000 => {
                let bit = if (addr & 0x400) != 0 { 1 << 9 } else { 1 << 1 };
                if (self.power_control9 & bit) != 0 {
                    self.gpu.vram.write_palette32(addr, val);
                }
            }
            0x0600_0000 => match addr & 0x00E0_0000 {
                0x0000_0000 => self.gpu.vram.write_abg32(addr, val),
                0x0020_0000 => self.gpu.vram.write_bbg32(addr, val),
                0x0040_0000 => self.gpu.vram.write_aobj32(addr, val),
                0x0060_0000 => self.gpu.vram.write_bobj32(addr, val),
                _ => self.gpu.vram.write_lcdc32(addr, val),
            },
            0x0700_0000 => {
                let bit = if (addr & 0x400) != 0 { 1 << 9 } else { 1 << 1 };
                if (self.power_control9 & bit) != 0 {
                    self.gpu.vram.write_oam32(addr, val);
                }
            }
            _ => {}
        }
    }

    #[cold]
    #[inline(never)]
    fn arm7_read8_slow(&mut self, addr: u32, pc: u32) -> u8 {
        if addr < 0x4000 {
            if pc >= 0x4000
                || (addr < u32::from(self.arm7_bios_prot) && pc >= u32::from(self.arm7_bios_prot))
            {
                return 0xFF;
            }
            return self.arm7_bios[addr as usize];
        }
        match addr & 0xFF80_0000 {
            0x0300_0000 => {
                if self.swram7_mask != 0 {
                    self.shared_wram[self.swram7_base + ((addr as usize) & self.swram7_mask)]
                } else {
                    self.arm7_wram[(addr as usize) & (ARM7_WRAM_SIZE - 1)]
                }
            }
            0x0400_0000 => self.arm7_io_read8(addr),
            0x0480_0000 => {
                if addr < 0x0481_0000 && (self.power_control7 & 2) != 0 {
                    if (addr & 1) != 0 {
                        (self.wifi.read16(addr - 1) >> 8) as u8
                    } else {
                        (self.wifi.read16(addr) & 0xFF) as u8
                    }
                } else {
                    0
                }
            }
            0x0600_0000 | 0x0680_0000 => self.gpu.vram.read_arm7_8(addr),
            0x0800_0000 | 0x0880_0000 | 0x0900_0000 | 0x0980_0000 => {
                if (self.ex_mem_cnt[0] & (1 << 7)) == 0 {
                    return 0;
                }
                if (addr & 1) != 0 {
                    (self.gba_rom_open_bus(addr - 1) >> 8) as u8
                } else {
                    (self.gba_rom_open_bus(addr) & 0xFF) as u8
                }
            }
            0x0A00_0000 | 0x0A80_0000 => {
                if (self.ex_mem_cnt[0] & (1 << 7)) == 0 {
                    0
                } else {
                    0xFF
                }
            }
            _ => 0,
        }
    }

    #[cold]
    #[inline(never)]
    fn arm7_read16_slow(&mut self, addr: u32, pc: u32) -> u16 {
        if addr < 0x4000 {
            if pc >= 0x4000
                || (addr < u32::from(self.arm7_bios_prot) && pc >= u32::from(self.arm7_bios_prot))
            {
                return 0xFFFF;
            }
            return read_u16_pow2(&self.arm7_bios, addr);
        }
        match addr & 0xFF80_0000 {
            0x0300_0000 => {
                if self.swram7_mask != 0 {
                    let off = (self.swram7_base + ((addr as usize) & self.swram7_mask))
                        & (SHARED_WRAM_SIZE - 2);
                    u16::from_le_bytes([self.shared_wram[off], self.shared_wram[off + 1]])
                } else {
                    read_u16_pow2(&self.arm7_wram, addr)
                }
            }
            0x0400_0000 => self.arm7_io_read16(addr),
            0x0480_0000 => {
                if addr < 0x0481_0000 && (self.power_control7 & 2) != 0 {
                    self.wifi.read16(addr)
                } else {
                    0
                }
            }
            0x0600_0000 | 0x0680_0000 => self.gpu.vram.read_arm7_16(addr),
            0x0800_0000 | 0x0880_0000 | 0x0900_0000 | 0x0980_0000 => {
                if (self.ex_mem_cnt[0] & (1 << 7)) == 0 { 0 } else { self.gba_rom_open_bus(addr) }
            }
            0x0A00_0000 | 0x0A80_0000 => {
                if (self.ex_mem_cnt[0] & (1 << 7)) == 0 {
                    0
                } else {
                    0xFFFF
                }
            }
            _ => 0,
        }
    }

    #[cold]
    #[inline(never)]
    fn arm7_read32_slow(&mut self, addr: u32, pc: u32) -> u32 {
        if addr < 0x4000 {
            if pc >= 0x4000
                || (addr < u32::from(self.arm7_bios_prot) && pc >= u32::from(self.arm7_bios_prot))
            {
                return 0xFFFF_FFFF;
            }
            return read_u32_pow2(&self.arm7_bios, addr);
        }
        match addr & 0xFF80_0000 {
            0x0300_0000 => {
                if self.swram7_mask != 0 {
                    let off = (self.swram7_base + ((addr as usize) & self.swram7_mask))
                        & (SHARED_WRAM_SIZE - 4);
                    u32::from_le_bytes([
                        self.shared_wram[off],
                        self.shared_wram[off + 1],
                        self.shared_wram[off + 2],
                        self.shared_wram[off + 3],
                    ])
                } else {
                    read_u32_pow2(&self.arm7_wram, addr)
                }
            }
            0x0400_0000 => self.arm7_io_read32(addr),
            0x0480_0000 => {
                if addr < 0x0481_0000 && (self.power_control7 & 2) != 0 {
                    u32::from(self.wifi.read16(addr))
                        | (u32::from(self.wifi.read16(addr + 2)) << 16)
                } else {
                    0
                }
            }
            0x0600_0000 | 0x0680_0000 => self.gpu.vram.read_arm7_32(addr),
            0x0800_0000 | 0x0880_0000 | 0x0900_0000 | 0x0980_0000 => {
                if (self.ex_mem_cnt[0] & (1 << 7)) == 0 {
                    0
                } else {
                    u32::from(self.gba_rom_open_bus(addr))
                        | (u32::from(self.gba_rom_open_bus(addr + 2)) << 16)
                }
            }
            0x0A00_0000 | 0x0A80_0000 => {
                if (self.ex_mem_cnt[0] & (1 << 7)) == 0 {
                    0
                } else {
                    0xFFFF_FFFF
                }
            }
            _ => 0,
        }
    }

    #[cold]
    #[inline(never)]
    fn arm7_write8_slow(&mut self, addr: u32, val: u8, pc: u32) {
        match addr & 0xFF80_0000 {
            0x0300_0000 => {
                if self.swram7_mask != 0 {
                    let off = self.swram7_base + ((addr as usize) & self.swram7_mask);
                    self.shared_wram[off] = val;
                    self.note_swram_write(off);
                } else {
                    self.arm7_wram[(addr as usize) & (ARM7_WRAM_SIZE - 1)] = val;
                    self.note_wram7_write(addr);
                }
            }
            0x0400_0000 => self.arm7_io_write8(addr, val, pc),
            0x0600_0000 | 0x0680_0000 => self.gpu.vram.write_arm7_8(addr, val),
            _ => {}
        }
    }

    #[cold]
    #[inline(never)]
    fn arm7_write16_slow(&mut self, addr: u32, val: u16, pc: u32) {
        match addr & 0xFF80_0000 {
            0x0300_0000 => {
                if self.swram7_mask != 0 {
                    let off = (self.swram7_base + ((addr as usize) & self.swram7_mask))
                        & (SHARED_WRAM_SIZE - 2);
                    self.shared_wram[off..off + 2].copy_from_slice(&val.to_le_bytes());
                    self.note_swram_write(off);
                } else {
                    write_u16_pow2(&mut self.arm7_wram, addr, val);
                    self.note_wram7_write(addr);
                }
            }
            0x0400_0000 => self.arm7_io_write16(addr, val, pc),
            0x0480_0000 => {
                if addr < 0x0481_0000 && (self.power_control7 & 2) != 0 {
                    let now = self.current_sys_ts();
                    let (irq, next) = self.wifi.write16(addr, val, &mut self.scheduler, now);
                    if irq {
                        self.set_irq(1, IRQ_WIFI);
                    }
                    if let Some(ts) = next {
                        self.reschedule(ts);
                    }
                }
            }
            0x0600_0000 | 0x0680_0000 => self.gpu.vram.write_arm7_16(addr, val),
            _ => {}
        }
    }

    #[cold]
    #[inline(never)]
    fn arm7_write32_slow(&mut self, addr: u32, val: u32, pc: u32) {
        match addr & 0xFF80_0000 {
            0x0300_0000 => {
                if self.swram7_mask != 0 {
                    let off = (self.swram7_base + ((addr as usize) & self.swram7_mask))
                        & (SHARED_WRAM_SIZE - 4);
                    self.shared_wram[off..off + 4].copy_from_slice(&val.to_le_bytes());
                    self.note_swram_write(off);
                } else {
                    write_u32_pow2(&mut self.arm7_wram, addr, val);
                    self.note_wram7_write(addr);
                }
            }
            0x0400_0000 => self.arm7_io_write32(addr, val, pc),
            0x0480_0000 => {
                if addr < 0x0481_0000 && (self.power_control7 & 2) != 0 {
                    let now = self.current_sys_ts();
                    let (irq0, next0) =
                        self.wifi.write16(addr, (val & 0xFFFF) as u16, &mut self.scheduler, now);
                    if irq0 {
                        self.set_irq(1, IRQ_WIFI);
                    }
                    if let Some(ts) = next0 {
                        self.reschedule(ts);
                    }
                    let (irq1, next1) =
                        self.wifi.write16(addr + 2, (val >> 16) as u16, &mut self.scheduler, now);
                    if irq1 {
                        self.set_irq(1, IRQ_WIFI);
                    }
                    if let Some(ts) = next1 {
                        self.reschedule(ts);
                    }
                }
            }
            0x0600_0000 | 0x0680_0000 => self.gpu.vram.write_arm7_32(addr, val),
            _ => {}
        }
    }
}

#[inline(always)]
fn read_u16_pow2<const N: usize>(buf: &[u8; N], addr: u32) -> u16 {
    let off = (addr as usize) & (N - 2);
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline(always)]
fn read_u32_pow2<const N: usize>(buf: &[u8; N], addr: u32) -> u32 {
    let off = (addr as usize) & (N - 4);
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline(always)]
fn write_u16_pow2<const N: usize>(buf: &mut [u8; N], addr: u32, val: u16) {
    let off = (addr as usize) & (N - 2);
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

#[inline(always)]
fn write_u32_pow2<const N: usize>(buf: &mut [u8; N], addr: u32, val: u32) {
    let off = (addr as usize) & (N - 4);
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

impl ArmBus for Bus {
    #[inline(always)]
    fn arm9_read8(&mut self, addr: u32) -> u8 {
        if (addr & 0xFF00_0000) == 0x0200_0000 {
            return self.main_ram[(addr & MAIN_RAM_MASK) as usize];
        }
        self.arm9_read8_slow(addr)
    }

    #[inline(always)]
    fn arm9_read16(&mut self, mut addr: u32) -> u16 {
        addr &= !1;
        if (addr & 0xFF00_0000) == 0x0200_0000 {
            return read_u16_pow2(&self.main_ram, addr);
        }
        self.arm9_read16_slow(addr)
    }

    #[inline(always)]
    fn arm9_read32(&mut self, mut addr: u32) -> u32 {
        addr &= !3;
        if (addr & 0xFF00_0000) == 0x0200_0000 {
            return read_u32_pow2(&self.main_ram, addr);
        }
        self.arm9_read32_slow(addr)
    }

    #[inline(always)]
    fn arm9_write8(&mut self, addr: u32, val: u8) {
        if (addr & 0xFF00_0000) == 0x0200_0000 {
            self.main_ram[(addr & MAIN_RAM_MASK) as usize] = val;
            self.note_main_ram_write(addr);
            return;
        }
        self.arm9_write8_slow(addr, val);
    }

    #[inline(always)]
    fn arm9_write16(&mut self, mut addr: u32, val: u16) {
        addr &= !1;
        if (addr & 0xFF00_0000) == 0x0200_0000 {
            write_u16_pow2(&mut self.main_ram, addr, val);
            self.note_main_ram_write(addr);
            return;
        }
        self.arm9_write16_slow(addr, val);
    }

    #[inline(always)]
    fn arm9_write32(&mut self, mut addr: u32, val: u32) {
        addr &= !3;
        if (addr & 0xFF00_0000) == 0x0200_0000 {
            write_u32_pow2(&mut self.main_ram, addr, val);
            self.note_main_ram_write(addr);
            return;
        }
        self.arm9_write32_slow(addr, val);
    }

    #[inline(always)]
    fn arm7_read8(&mut self, addr: u32, pc: u32) -> u8 {
        if (addr & 0xFF00_0000) == 0x0300_0000 {
            if (addr & 0x0080_0000) != 0 || self.swram7_mask == 0 {
                return self.arm7_wram[(addr as usize) & (ARM7_WRAM_SIZE - 1)];
            }
            return self.shared_wram[self.swram7_base + ((addr as usize) & self.swram7_mask)];
        }
        if (addr & 0xFF00_0000) == 0x0200_0000 {
            return self.main_ram[(addr & MAIN_RAM_MASK) as usize];
        }
        self.arm7_read8_slow(addr, pc)
    }

    #[inline(always)]
    fn arm7_read16(&mut self, mut addr: u32, pc: u32) -> u16 {
        addr &= !1;
        if (addr & 0xFF00_0000) == 0x0300_0000 {
            if (addr & 0x0080_0000) != 0 || self.swram7_mask == 0 {
                return read_u16_pow2(&self.arm7_wram, addr);
            }
            let off =
                (self.swram7_base + ((addr as usize) & self.swram7_mask)) & (SHARED_WRAM_SIZE - 2);
            return u16::from_le_bytes([self.shared_wram[off], self.shared_wram[off + 1]]);
        }
        if (addr & 0xFF00_0000) == 0x0200_0000 {
            return read_u16_pow2(&self.main_ram, addr);
        }
        self.arm7_read16_slow(addr, pc)
    }

    #[inline(always)]
    fn arm7_read32(&mut self, mut addr: u32, pc: u32) -> u32 {
        addr &= !3;
        if (addr & 0xFF00_0000) == 0x0300_0000 {
            if (addr & 0x0080_0000) != 0 || self.swram7_mask == 0 {
                return read_u32_pow2(&self.arm7_wram, addr);
            }
            let off =
                (self.swram7_base + ((addr as usize) & self.swram7_mask)) & (SHARED_WRAM_SIZE - 4);
            return u32::from_le_bytes([
                self.shared_wram[off],
                self.shared_wram[off + 1],
                self.shared_wram[off + 2],
                self.shared_wram[off + 3],
            ]);
        }
        if (addr & 0xFF00_0000) == 0x0200_0000 {
            return read_u32_pow2(&self.main_ram, addr);
        }
        self.arm7_read32_slow(addr, pc)
    }

    #[inline(always)]
    fn arm7_write8(&mut self, addr: u32, val: u8, pc: u32) {
        if (addr & 0xFF00_0000) == 0x0300_0000 {
            if (addr & 0x0080_0000) != 0 || self.swram7_mask == 0 {
                self.arm7_wram[(addr as usize) & (ARM7_WRAM_SIZE - 1)] = val;
                self.note_wram7_write(addr);
            } else {
                let off = self.swram7_base + ((addr as usize) & self.swram7_mask);
                self.shared_wram[off] = val;
                self.note_swram_write(off);
            }
            return;
        }
        if (addr & 0xFF00_0000) == 0x0200_0000 {
            self.main_ram[(addr & MAIN_RAM_MASK) as usize] = val;
            self.note_main_ram_write(addr);
            return;
        }
        self.arm7_write8_slow(addr, val, pc);
    }

    #[inline(always)]
    fn arm7_write16(&mut self, mut addr: u32, val: u16, pc: u32) {
        addr &= !1;
        if (addr & 0xFF00_0000) == 0x0300_0000 {
            if (addr & 0x0080_0000) != 0 || self.swram7_mask == 0 {
                write_u16_pow2(&mut self.arm7_wram, addr, val);
                self.note_wram7_write(addr);
            } else {
                let off = (self.swram7_base + ((addr as usize) & self.swram7_mask))
                    & (SHARED_WRAM_SIZE - 2);
                self.shared_wram[off..off + 2].copy_from_slice(&val.to_le_bytes());
                self.note_swram_write(off);
            }
            return;
        }
        if (addr & 0xFF00_0000) == 0x0200_0000 {
            write_u16_pow2(&mut self.main_ram, addr, val);
            self.note_main_ram_write(addr);
            return;
        }
        self.arm7_write16_slow(addr, val, pc);
    }

    #[inline(always)]
    fn arm7_write32(&mut self, mut addr: u32, val: u32, pc: u32) {
        addr &= !3;
        if (addr & 0xFF00_0000) == 0x0300_0000 {
            if (addr & 0x0080_0000) != 0 || self.swram7_mask == 0 {
                write_u32_pow2(&mut self.arm7_wram, addr, val);
                self.note_wram7_write(addr);
            } else {
                let off = (self.swram7_base + ((addr as usize) & self.swram7_mask))
                    & (SHARED_WRAM_SIZE - 4);
                self.shared_wram[off..off + 4].copy_from_slice(&val.to_le_bytes());
                self.note_swram_write(off);
            }
            return;
        }
        if (addr & 0xFF00_0000) == 0x0200_0000 {
            write_u32_pow2(&mut self.main_ram, addr, val);
            self.note_main_ram_write(addr);
            return;
        }
        self.arm7_write32_slow(addr, val, pc);
    }

    #[inline(always)]
    fn arm9_bus_timings(&self, slot14: usize) -> [u8; 4] {
        let (_, row) = self.arm9_region_and_timings((slot14 as u32) << 14);
        [row[0], row[1], row[2], row[3]]
    }

    #[inline(always)]
    fn arm9_clock_shift(&self) -> u8 {
        1
    }

    #[inline(always)]
    fn arm7_bus_timings(&self, slot15: usize) -> [u8; 4] {
        self.arm7_region_and_timings((slot15 as u32) << 15).1
    }

    #[inline]
    fn halt_interrupted(&self, cpu: usize) -> bool {
        if cpu == 0 && (self.ime[0] & 1) == 0 {
            return false;
        }
        (self.if_reg[cpu] & self.ie[cpu]) != 0
    }

    #[inline]
    fn ime_enabled(&self, cpu: usize) -> bool {
        (self.ime[cpu] & 1) != 0
    }

    #[inline(always)]
    fn irq_pending(&self, cpu: usize) -> bool {
        (self.ime[cpu] & 1) != 0 && (self.ie[cpu] & self.if_reg[cpu]) != 0
    }

    #[inline(always)]
    fn take_halt_req(&mut self, cpu: usize) -> u8 {
        let v = self.halt_req[cpu];
        if v != 0 {
            self.halt_req[cpu] = 0;
            self.cpu_event_mask[cpu] &= !2;
        }
        v
    }

    #[inline(always)]
    fn cpu_timestamp(&self, cpu: usize) -> u64 {
        self.cpu_timestamp[cpu]
    }

    #[inline(always)]
    fn set_cpu_timestamp(&mut self, cpu: usize, ts: u64) {
        self.cpu_timestamp[cpu] = ts;
    }

    #[inline(always)]
    fn cpu_target(&self, cpu: usize) -> u64 {
        self.cpu_target[cpu]
    }

    fn stop_bad_exception_region(&mut self) {
        self.running = false;
    }

    #[inline(always)]
    fn cpu_event_mask(&self, cpu: usize) -> u8 {
        self.cpu_event_mask[cpu]
    }

    #[inline(always)]
    fn clear_target_event(&mut self, cpu: usize) {
        self.cpu_event_mask[cpu] &= !4;
    }

    #[inline(always)]
    fn arm7_code_read16(&mut self, mut addr: u32) -> u16 {
        addr &= !1;
        let rgn = addr & 0xFF00_0000;
        if rgn == 0x0300_0000 {
            if (addr & 0x0080_0000) != 0 || self.swram7_mask == 0 {
                return read_u16_pow2(&self.arm7_wram, addr);
            }
            let off =
                (self.swram7_base + ((addr as usize) & self.swram7_mask)) & (SHARED_WRAM_SIZE - 2);
            return u16::from_le_bytes([self.shared_wram[off], self.shared_wram[off + 1]]);
        }
        if addr < 0x0000_4000 {
            return read_u16_pow2(&self.arm7_bios, addr);
        }
        if rgn == 0x0200_0000 {
            return read_u16_pow2(&self.main_ram, addr);
        }
        self.arm7_read16_slow(addr, addr)
    }

    #[inline(always)]
    fn arm7_code_read32(&mut self, mut addr: u32) -> u32 {
        addr &= !3;
        let rgn = addr & 0xFF00_0000;
        if rgn == 0x0300_0000 {
            if (addr & 0x0080_0000) != 0 || self.swram7_mask == 0 {
                return read_u32_pow2(&self.arm7_wram, addr);
            }
            let off =
                (self.swram7_base + ((addr as usize) & self.swram7_mask)) & (SHARED_WRAM_SIZE - 4);
            return u32::from_le_bytes([
                self.shared_wram[off],
                self.shared_wram[off + 1],
                self.shared_wram[off + 2],
                self.shared_wram[off + 3],
            ]);
        }
        if addr < 0x0000_4000 {
            return read_u32_pow2(&self.arm7_bios, addr);
        }
        if rgn == 0x0200_0000 {
            return read_u32_pow2(&self.main_ram, addr);
        }
        self.arm7_read32_slow(addr, addr)
    }

    #[inline(always)]
    fn main_ram(&self) -> Option<&[u8; 0x40_0000]> {
        Some(&self.main_ram)
    }

    #[inline(always)]
    fn main_ram_mut(&mut self) -> Option<&mut [u8; 0x40_0000]> {
        Some(&mut self.main_ram)
    }

    #[inline(always)]
    fn arm7_wram(&self) -> Option<&[u8; 0x1_0000]> {
        Some(&self.arm7_wram)
    }

    #[inline(always)]
    fn arm7_wram_mut(&mut self) -> Option<&mut [u8; 0x1_0000]> {
        Some(&mut self.arm7_wram)
    }

    #[inline(always)]
    fn mark_main_ram_dirty(&mut self, addr: u32) {
        self.note_main_ram_write(addr);
    }

    #[inline(always)]
    fn mark_wram7_dirty(&mut self, addr: u32) {
        self.note_wram7_write(addr);
    }
}
