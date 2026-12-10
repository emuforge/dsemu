//! Nintendo DS DMA controller (4 channels on ARM9, 4 channels on ARM7)
//! with exact Main RAM burst timing tables ported from melonDS (`DMA.cpp`, `DMA_Timings.cpp`).

/// Memory region tags for ARM9 bus timing and DMA arbitration.
pub const MEM9_MAIN_RAM: u32 = 0x0000_0008;
/// ARM9 GBA ROM slot region tag.
pub const MEM9_GBA_ROM: u32 = 0x0002_0000;

/// Memory region tags for ARM7 bus timing and DMA arbitration.
pub const MEM7_MAIN_RAM: u32 = 0x0000_0002;
/// ARM7 Wi-Fi region 0 tag.
pub const MEM7_WIFI0: u32 = 0x0000_0010;
/// ARM7 Wi-Fi region 1 tag.
pub const MEM7_WIFI1: u32 = 0x0000_0020;
/// ARM7 GBA ROM slot region tag.
pub const MEM7_GBA_ROM: u32 = 0x0000_0100;

/// IRQ bit offset for DMA0 (`IRQ_DMA0 = 8`).
pub const IRQ_DMA0: u32 = 8;

/// Which Main RAM burst table a DMA channel is currently stepping through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum BurstTableKind {
    /// Dummy zero-terminated table.
    #[default]
    Dummy = 0,
    /// 16-bit Main RAM read to regular bus.
    Read16Regular = 1,
    /// 16-bit Main RAM read to GBA/Wi-Fi (seq=4).
    Read16Slow4 = 2,
    /// 16-bit Main RAM read to GBA/Wi-Fi (seq=6).
    Read16Slow6 = 3,
    /// 32-bit Main RAM read to 16-bit bus.
    Read32Bus16 = 4,
    /// 32-bit Main RAM read to 32-bit bus.
    Read32Bus32 = 5,
    /// 32-bit Main RAM read to GBA/Wi-Fi (seq=4).
    Read32Slow4 = 6,
    /// 32-bit Main RAM read to GBA/Wi-Fi (seq=6).
    Read32Slow6 = 7,
    /// 16-bit regular bus write to Main RAM.
    Write16Regular = 8,
    /// 16-bit GBA/Wi-Fi (seq=4) write to Main RAM.
    Write16Slow4 = 9,
    /// 16-bit GBA/Wi-Fi (seq=6) write to Main RAM.
    Write16Slow6 = 10,
    /// 32-bit 16-bit bus write to Main RAM.
    Write32Bus16 = 11,
    /// 32-bit 32-bit bus write to Main RAM.
    Write32Bus32 = 12,
    /// 32-bit GBA/Wi-Fi (seq=4) write to Main RAM.
    Write32Slow4 = 13,
    /// 32-bit GBA/Wi-Fi (seq=6) write to Main RAM.
    Write32Slow6 = 14,
}

impl BurstTableKind {
    #[inline]
    const fn table(self) -> &'static [u8] {
        match self {
            Self::Dummy => &MRAM_DUMMY,
            Self::Read16Regular => &MRAM_READ16_REGULAR,
            Self::Read16Slow4 => &MRAM_READ16_SLOW4,
            Self::Read16Slow6 => &MRAM_READ16_SLOW6,
            Self::Read32Bus16 => &MRAM_READ32_BUS16,
            Self::Read32Bus32 => &MRAM_READ32_BUS32,
            Self::Read32Slow4 => &MRAM_READ32_SLOW4,
            Self::Read32Slow6 => &MRAM_READ32_SLOW6,
            Self::Write16Regular => &MRAM_WRITE16_REGULAR,
            Self::Write16Slow4 => &MRAM_WRITE16_SLOW4,
            Self::Write16Slow6 => &MRAM_WRITE16_SLOW6,
            Self::Write32Bus16 => &MRAM_WRITE32_BUS16,
            Self::Write32Bus32 => &MRAM_WRITE32_BUS32,
            Self::Write32Slow4 => &MRAM_WRITE32_SLOW4,
            Self::Write32Slow6 => &MRAM_WRITE32_SLOW6,
        }
    }

    #[inline]
    fn get(self, idx: usize) -> u8 {
        let t = self.table();
        if idx < t.len() { t[idx] } else { 0 }
    }
}

const MRAM_DUMMY: [u8; 1] = [0];

const MRAM_READ16_REGULAR: [u8; 243] = {
    let mut t = [2u8; 243];
    t[0] = 7;
    t[1] = 3;
    t[120] = 7;
    t[121] = 3;
    t[240] = 7;
    t[241] = 3;
    t[242] = 0;
    t
};

const MRAM_READ16_SLOW4: [u8; 97] = {
    let mut t = [5u8; 97];
    t[0] = 8;
    t[1] = 6;
    t[96] = 0;
    t
};

const MRAM_READ16_SLOW6: [u8; 241] = {
    let mut t = [7u8; 241];
    t[0] = 10;
    t[1] = 8;
    let mut i = 34;
    while i < 238 {
        t[i] = 12;
        t[i + 1] = 8;
        i += 34;
    }
    t[238] = 12;
    t[239] = 8;
    t[240] = 0;
    t
};

const MRAM_READ32_BUS16: [u8; 81] = {
    let mut t = [3u8; 81];
    t[0] = 9;
    t[1] = 4;
    t[79] = 9;
    t[80] = 0;
    t
};

const MRAM_READ32_BUS32: [u8; 119] = {
    let mut t = [2u8; 119];
    t[0] = 9;
    t[1] = 3;
    t[118] = 0;
    t
};

const MRAM_READ32_SLOW4: [u8; 137] = {
    let mut t = [9u8; 137];
    t[0] = 14;
    t[1] = 10;
    let mut i = 27;
    while i < 135 {
        t[i] = 13;
        t[i + 1] = 10;
        i += 27;
    }
    t[135] = 13;
    t[136] = 0;
    t
};

const MRAM_READ32_SLOW6: [u8; 97] = {
    let mut t = [13u8; 97];
    t[0] = 18;
    t[1] = 14;
    let mut i = 19;
    while i < 95 {
        t[i] = 17;
        t[i + 1] = 14;
        i += 19;
    }
    t[95] = 17;
    t[96] = 0;
    t
};

const MRAM_WRITE16_REGULAR: [u8; 121] = {
    let mut t = [2u8; 121];
    t[0] = 8;
    t[120] = 0;
    t
};

const MRAM_WRITE16_SLOW4: [u8; 49] = {
    let mut t = [5u8; 49];
    t[0] = 10;
    t[48] = 0;
    t
};

const MRAM_WRITE16_SLOW6: [u8; 36] = {
    let mut t = [7u8; 36];
    t[0] = 9;
    t[35] = 0;
    t
};

const MRAM_WRITE32_BUS16: [u8; 61] = {
    let mut t = [4u8; 61];
    t[0] = 9;
    t[60] = 0;
    t
};

const MRAM_WRITE32_BUS32: [u8; 81] = {
    let mut t = [3u8; 81];
    t[0] = 9;
    t[80] = 0;
    t
};

const MRAM_WRITE32_SLOW4: [u8; 25] = {
    let mut t = [10u8; 25];
    t[0] = 15;
    t[24] = 0;
    t
};

const MRAM_WRITE32_SLOW6: [u8; 20] = {
    let mut t = [14u8; 20];
    t[0] = 16;
    t[19] = 0;
    t
};

/// Result of a `write_cnt` call that may trigger external start checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DmaWriteAction {
    /// No external check needed.
    None,
    /// Immediate start requested (caller stops the CPU).
    Started,
    /// Slot-1 cartridge DMA check needed on `cpu`.
    CheckCartDma,
    /// GXFIFO DMA check needed on ARM9.
    CheckGxFifoDma,
}

/// One DMA channel (ARM9 channels 0..3 or ARM7 channels 0..3).
#[derive(Clone, Debug)]
pub struct DmaChannel {
    /// Owning CPU (0 = ARM9, 1 = ARM7).
    pub cpu: u8,
    /// Channel number within CPU (0..3).
    pub num: u8,
    /// Configured source address (`DMAxSAD`).
    pub src_addr: u32,
    /// Configured destination address (`DMAxDAD`).
    pub dst_addr: u32,
    /// Control register (`DMAxCNT`).
    pub cnt: u32,

    /// Decoded start mode (`0..7` on ARM9, `0x10..0x13` on ARM7).
    pub start_mode: u32,
    /// Active source address.
    pub cur_src_addr: u32,
    /// Active destination address.
    pub cur_dst_addr: u32,
    /// Remaining units for the whole transfer.
    pub rem_count: u32,
    /// Remaining units for the current iteration (e.g. 112-word GXFIFO chunks).
    pub iter_count: u32,
    /// Source step direction (-1, 0, +1).
    pub src_addr_inc: i32,
    /// Destination step direction (-1, 0, +1).
    pub dst_addr_inc: i32,
    /// Hardware transfer count mask.
    pub count_mask: u32,

    /// 0 = idle, 1 = running, 2 = starting new burst.
    pub running: u32,
    /// Whether a multi-chunk transfer is in progress.
    pub in_progress: bool,
    /// Whether `run()` is currently executing on the stack.
    pub executing: bool,
    /// Set by GXFIFO stall while `executing` is true.
    pub stall: bool,
    /// Whether this channel targets GXFIFO from Main RAM.
    pub is_gxfifo_dma: bool,

    /// Index into the current Main RAM burst table.
    pub mram_burst_count: u32,
    /// Current Main RAM burst table selection.
    pub mram_burst_table: BurstTableKind,
}

impl DmaChannel {
    /// Creates a reset DMA channel for `cpu` (0 = ARM9, 1 = ARM7) and channel `num` (0..3).
    #[must_use]
    pub fn new(cpu: u8, num: u8) -> Self {
        let count_mask = if cpu == 0 {
            0x001F_FFFF
        } else if num == 3 {
            0x0000_FFFF
        } else {
            0x0000_3FFF
        };
        Self {
            cpu,
            num,
            src_addr: 0,
            dst_addr: 0,
            cnt: 0,
            start_mode: 0,
            cur_src_addr: 0,
            cur_dst_addr: 0,
            rem_count: 0,
            iter_count: 0,
            src_addr_inc: 0,
            dst_addr_inc: 0,
            count_mask,
            running: 0,
            in_progress: false,
            executing: false,
            stall: false,
            is_gxfifo_dma: false,
            mram_burst_count: 0,
            mram_burst_table: BurstTableKind::Dummy,
        }
    }

    /// Resets channel state.
    pub fn reset(&mut self) {
        self.src_addr = 0;
        self.dst_addr = 0;
        self.cnt = 0;
        self.start_mode = 0;
        self.cur_src_addr = 0;
        self.cur_dst_addr = 0;
        self.rem_count = 0;
        self.iter_count = 0;
        self.src_addr_inc = 0;
        self.dst_addr_inc = 0;
        self.running = 0;
        self.in_progress = false;
        self.executing = false;
        self.stall = false;
        self.is_gxfifo_dma = false;
        self.mram_burst_count = 0;
        self.mram_burst_table = BurstTableKind::Dummy;
    }

    /// Returns whether this channel is enabled in `mode`.
    #[inline]
    #[must_use]
    pub fn is_in_mode(&self, mode: u32) -> bool {
        self.start_mode == mode && (self.cnt & 0x8000_0000) != 0
    }

    /// Returns whether this channel is currently running.
    #[inline]
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.running != 0
    }

    /// Stops repeat mode if enabled in `mode`.
    #[inline]
    pub fn stop_if_needed(&mut self, mode: u32) {
        if self.start_mode == mode {
            self.cnt &= !0x8000_0000;
        }
    }

    /// Marks stall if currently executing on the stack.
    #[inline]
    pub fn stall_if_running(&mut self) {
        if self.executing {
            self.stall = true;
        }
    }

    /// Writes `DMAxCNT` and returns any start action needed.
    pub fn write_cnt(&mut self, val: u32) -> DmaWriteAction {
        let old_cnt = self.cnt;
        self.cnt = val;

        if (old_cnt & 0x8000_0000) == 0 && (val & 0x8000_0000) != 0 {
            self.cur_src_addr = self.src_addr;
            self.cur_dst_addr = self.dst_addr;

            self.dst_addr_inc = match self.cnt & 0x0060_0000 {
                0x0020_0000 => -1,
                0x0040_0000 => 0,
                _ => 1,
            };
            self.src_addr_inc = match self.cnt & 0x0180_0000 {
                0x0080_0000 => -1,
                0x0100_0000 => 0,
                _ => 1,
            };

            self.start_mode = if self.cpu == 0 {
                (self.cnt >> 27) & 0x7
            } else {
                ((self.cnt >> 28) & 0x3) | 0x10
            };

            if (self.start_mode & 0x7) == 0 {
                if self.start() {
                    return DmaWriteAction::Started;
                }
            } else if self.start_mode == 0x05 || self.start_mode == 0x12 {
                return DmaWriteAction::CheckCartDma;
            } else if self.start_mode == 0x07 {
                return DmaWriteAction::CheckGxFifoDma;
            }
        }
        DmaWriteAction::None
    }

    /// Starts the DMA channel if enabled in `mode`; returns true if newly started.
    #[inline]
    pub fn start_if_needed(&mut self, mode: u32) -> bool {
        if self.start_mode == mode && (self.cnt & 0x8000_0000) != 0 { self.start() } else { false }
    }

    /// Begins a DMA burst; returns `true` if newly started (caller must stop the CPU).
    pub fn start(&mut self) -> bool {
        if self.running != 0 {
            return false;
        }
        if !self.in_progress {
            self.rem_count = self.cnt & self.count_mask;
            if self.rem_count == 0 {
                self.rem_count = self.count_mask + 1;
            }
        }
        self.iter_count =
            if self.start_mode == 0x07 && self.rem_count > 112 { 112 } else { self.rem_count };
        if (self.cnt & 0x0180_0000) == 0x0180_0000 {
            self.cur_src_addr = self.src_addr;
        }
        if (self.cnt & 0x0060_0000) == 0x0060_0000 {
            self.cur_dst_addr = self.dst_addr;
        }
        self.is_gxfifo_dma = self.cpu == 0
            && (self.cur_src_addr >> 24) == 0x02
            && self.cur_dst_addr == 0x0400_0400
            && self.dst_addr_inc == 0;
        self.running = 2;
        self.mram_burst_table = BurstTableKind::Dummy;
        self.in_progress = true;
        true
    }

    /// Computes ARM9 16-bit unit timing (in 33 MHz cycles before clock shift).
    pub fn unit_timings9_16(
        &mut self,
        burst_start: bool,
        regions: &[u32],
        timings: &[[u8; 8]],
    ) -> u32 {
        let src_id = (self.cur_src_addr >> 14) as usize;
        let dst_id = (self.cur_dst_addr >> 14) as usize;
        let src_rgn = regions[src_id];
        let dst_rgn = regions[dst_id];
        let src_n = u32::from(timings[src_id][4]);
        let src_s = u32::from(timings[src_id][5]);
        let dst_n = u32::from(timings[dst_id][4]);
        let dst_s = u32::from(timings[dst_id][5]);

        if src_rgn == MEM9_MAIN_RAM {
            if dst_rgn == MEM9_MAIN_RAM {
                return 16;
            }
            if self.src_addr_inc > 0 {
                if burst_start || self.mram_burst_table.get(self.mram_burst_count as usize) == 0 {
                    self.mram_burst_count = 0;
                    self.mram_burst_table = if dst_rgn == MEM9_GBA_ROM {
                        if dst_s == 4 {
                            BurstTableKind::Read16Slow4
                        } else {
                            BurstTableKind::Read16Slow6
                        }
                    } else {
                        BurstTableKind::Read16Regular
                    };
                }
                let ret = u32::from(self.mram_burst_table.get(self.mram_burst_count as usize));
                self.mram_burst_count += 1;
                ret
            } else {
                (if (self.cur_src_addr & 0x1F) == 0x1E { 7 } else { 8 })
                    + (if burst_start { dst_n } else { dst_s })
            }
        } else if dst_rgn == MEM9_MAIN_RAM {
            if self.dst_addr_inc > 0 {
                if burst_start || self.mram_burst_table.get(self.mram_burst_count as usize) == 0 {
                    self.mram_burst_count = 0;
                    self.mram_burst_table = if src_rgn == MEM9_GBA_ROM {
                        if src_s == 4 {
                            BurstTableKind::Write16Slow4
                        } else {
                            BurstTableKind::Write16Slow6
                        }
                    } else {
                        BurstTableKind::Write16Regular
                    };
                }
                let ret = u32::from(self.mram_burst_table.get(self.mram_burst_count as usize));
                self.mram_burst_count += 1;
                ret
            } else {
                (if burst_start { src_n } else { src_s }) + 7
            }
        } else if (src_rgn & dst_rgn) != 0 {
            src_n + dst_n + 1
        } else if burst_start {
            src_n + dst_n
        } else {
            src_s + dst_s
        }
    }

    /// Computes ARM9 32-bit unit timing (in 33 MHz cycles before clock shift).
    pub fn unit_timings9_32(
        &mut self,
        burst_start: bool,
        regions: &[u32],
        timings: &[[u8; 8]],
    ) -> u32 {
        let src_id = (self.cur_src_addr >> 14) as usize;
        let dst_id = (self.cur_dst_addr >> 14) as usize;
        let src_rgn = regions[src_id];
        let dst_rgn = regions[dst_id];
        let src_n = u32::from(timings[src_id][6]);
        let src_s = u32::from(timings[src_id][7]);
        let dst_n = u32::from(timings[dst_id][6]);
        let dst_s = u32::from(timings[dst_id][7]);

        if src_rgn == MEM9_MAIN_RAM {
            if dst_rgn == MEM9_MAIN_RAM {
                return 18;
            }
            if self.src_addr_inc > 0 {
                if burst_start || self.mram_burst_table.get(self.mram_burst_count as usize) == 0 {
                    self.mram_burst_count = 0;
                    self.mram_burst_table = if dst_rgn == MEM9_GBA_ROM {
                        if dst_s == 8 {
                            BurstTableKind::Read32Slow4
                        } else {
                            BurstTableKind::Read32Slow6
                        }
                    } else if dst_n == 2 {
                        BurstTableKind::Read32Bus16
                    } else {
                        BurstTableKind::Read32Bus32
                    };
                }
                let ret = u32::from(self.mram_burst_table.get(self.mram_burst_count as usize));
                self.mram_burst_count += 1;
                ret
            } else {
                (if (self.cur_src_addr & 0x1F) == 0x1C {
                    if dst_n == 2 { 7 } else { 8 }
                } else {
                    9
                }) + (if burst_start { dst_n } else { dst_s })
            }
        } else if dst_rgn == MEM9_MAIN_RAM {
            if self.dst_addr_inc > 0 {
                if burst_start || self.mram_burst_table.get(self.mram_burst_count as usize) == 0 {
                    self.mram_burst_count = 0;
                    self.mram_burst_table = if src_rgn == MEM9_GBA_ROM {
                        if src_s == 8 {
                            BurstTableKind::Write32Slow4
                        } else {
                            BurstTableKind::Write32Slow6
                        }
                    } else if src_n == 2 {
                        BurstTableKind::Write32Bus16
                    } else {
                        BurstTableKind::Write32Bus32
                    };
                }
                let ret = u32::from(self.mram_burst_table.get(self.mram_burst_count as usize));
                self.mram_burst_count += 1;
                ret
            } else {
                (if burst_start { src_n } else { src_s }) + 8
            }
        } else if (src_rgn & dst_rgn) != 0 {
            src_n + dst_n + 1
        } else if burst_start {
            src_n + dst_n
        } else {
            src_s + dst_s
        }
    }

    /// Computes ARM7 16-bit unit timing.
    pub fn unit_timings7_16(
        &mut self,
        burst_start: bool,
        regions: &[u32],
        timings: &[[u8; 4]],
    ) -> u32 {
        let src_id = (self.cur_src_addr >> 15) as usize;
        let dst_id = (self.cur_dst_addr >> 15) as usize;
        let src_rgn = regions[src_id];
        let dst_rgn = regions[dst_id];
        let src_n = u32::from(timings[src_id][0]);
        let src_s = u32::from(timings[src_id][1]);
        let dst_n = u32::from(timings[dst_id][0]);
        let dst_s = u32::from(timings[dst_id][1]);

        if src_rgn == MEM7_MAIN_RAM {
            if dst_rgn == MEM7_MAIN_RAM {
                return 16;
            }
            if self.src_addr_inc > 0 {
                if burst_start || self.mram_burst_table.get(self.mram_burst_count as usize) == 0 {
                    self.mram_burst_count = 0;
                    self.mram_burst_table = if dst_rgn == MEM7_GBA_ROM
                        || dst_rgn == MEM7_WIFI0
                        || dst_rgn == MEM7_WIFI1
                    {
                        if dst_s == 4 {
                            BurstTableKind::Read16Slow4
                        } else {
                            BurstTableKind::Read16Slow6
                        }
                    } else {
                        BurstTableKind::Read16Regular
                    };
                }
                let ret = u32::from(self.mram_burst_table.get(self.mram_burst_count as usize));
                self.mram_burst_count += 1;
                ret
            } else {
                (if (self.cur_src_addr & 0x1F) == 0x1E { 7 } else { 8 })
                    + (if burst_start { dst_n } else { dst_s })
            }
        } else if dst_rgn == MEM7_MAIN_RAM {
            if self.dst_addr_inc > 0 {
                if burst_start || self.mram_burst_table.get(self.mram_burst_count as usize) == 0 {
                    self.mram_burst_count = 0;
                    self.mram_burst_table = if src_rgn == MEM7_GBA_ROM
                        || src_rgn == MEM7_WIFI0
                        || src_rgn == MEM7_WIFI1
                    {
                        if src_s == 4 {
                            BurstTableKind::Write16Slow4
                        } else {
                            BurstTableKind::Write16Slow6
                        }
                    } else {
                        BurstTableKind::Write16Regular
                    };
                }
                let ret = u32::from(self.mram_burst_table.get(self.mram_burst_count as usize));
                self.mram_burst_count += 1;
                ret
            } else {
                (if burst_start { src_n } else { src_s }) + 7
            }
        } else if (src_rgn & dst_rgn) != 0 {
            src_n + dst_n + 1
        } else if burst_start {
            src_n + dst_n
        } else {
            src_s + dst_s
        }
    }

    /// Computes ARM7 32-bit unit timing.
    pub fn unit_timings7_32(
        &mut self,
        burst_start: bool,
        regions: &[u32],
        timings: &[[u8; 4]],
    ) -> u32 {
        let src_id = (self.cur_src_addr >> 15) as usize;
        let dst_id = (self.cur_dst_addr >> 15) as usize;
        let src_rgn = regions[src_id];
        let dst_rgn = regions[dst_id];
        let src_n = u32::from(timings[src_id][2]);
        let src_s = u32::from(timings[src_id][3]);
        let dst_n = u32::from(timings[dst_id][2]);
        let dst_s = u32::from(timings[dst_id][3]);

        if src_rgn == MEM7_MAIN_RAM {
            if dst_rgn == MEM7_MAIN_RAM {
                return 18;
            }
            if self.src_addr_inc > 0 {
                if burst_start || self.mram_burst_table.get(self.mram_burst_count as usize) == 0 {
                    self.mram_burst_count = 0;
                    self.mram_burst_table = if dst_rgn == MEM7_GBA_ROM
                        || dst_rgn == MEM7_WIFI0
                        || dst_rgn == MEM7_WIFI1
                    {
                        if dst_s == 8 {
                            BurstTableKind::Read32Slow4
                        } else {
                            BurstTableKind::Read32Slow6
                        }
                    } else if dst_n == 2 {
                        BurstTableKind::Read32Bus16
                    } else {
                        BurstTableKind::Read32Bus32
                    };
                }
                let ret = u32::from(self.mram_burst_table.get(self.mram_burst_count as usize));
                self.mram_burst_count += 1;
                ret
            } else {
                (if (self.cur_src_addr & 0x1F) == 0x1C {
                    if dst_n == 2 { 7 } else { 8 }
                } else {
                    9
                }) + (if burst_start { dst_n } else { dst_s })
            }
        } else if dst_rgn == MEM7_MAIN_RAM {
            if self.dst_addr_inc > 0 {
                if burst_start || self.mram_burst_table.get(self.mram_burst_count as usize) == 0 {
                    self.mram_burst_count = 0;
                    self.mram_burst_table = if src_rgn == MEM7_GBA_ROM
                        || src_rgn == MEM7_WIFI0
                        || src_rgn == MEM7_WIFI1
                    {
                        if src_s == 8 {
                            BurstTableKind::Write32Slow4
                        } else {
                            BurstTableKind::Write32Slow6
                        }
                    } else if src_n == 2 {
                        BurstTableKind::Write32Bus16
                    } else {
                        BurstTableKind::Write32Bus32
                    };
                }
                let ret = u32::from(self.mram_burst_table.get(self.mram_burst_count as usize));
                self.mram_burst_count += 1;
                ret
            } else {
                (if burst_start { src_n } else { src_s }) + 8
            }
        } else if (src_rgn & dst_rgn) != 0 {
            src_n + dst_n + 1
        } else if burst_start {
            src_n + dst_n
        } else {
            src_s + dst_s
        }
    }
}
