//! Nintendo DS hardware timers (4 channels on ARM9, 4 channels on ARM7).

/// Prescaler shift exponents (1, 64, 256, 1024 system cycles per tick).
const TIMER_PRESCALER: [u32; 4] = [0, 6, 8, 10];

/// IRQ bit offset for Timer 0 (`IRQ_Timer0 = 3`).
pub const IRQ_TIMER0: u32 = 3;

/// One hardware timer channel.
#[derive(Clone, Copy, Debug, Default)]
pub struct Timer {
    /// 16-bit reload value written to `TMxCNT_L`.
    pub reload: u16,
    /// Control register `TMxCNT_H`.
    pub cnt: u16,
    /// Internal fixed-point counter (upper 16 bits at `>> 10`, overflow at bit 26).
    pub counter: u32,
    /// Left-shift applied to incoming 33 MHz cycles (`10 - prescaler`).
    pub cycle_shift: u32,
}

/// All 8 DS hardware timers (0..4 for ARM9, 4..8 for ARM7).
#[derive(Clone, Debug)]
pub struct Timers {
    /// Channel states.
    pub channels: [Timer; 8],
    /// Bitmask of actively ticking non-cascade timers per CPU.
    pub check_mask: [u8; 2],
    /// Last 33 MHz timestamp each CPU's timers were synced to.
    pub timestamp: [u64; 2],
}

impl Default for Timers {
    fn default() -> Self {
        Self::new()
    }
}

impl Timers {
    /// Creates reset timers.
    #[must_use]
    pub fn new() -> Self {
        Self { channels: [Timer::default(); 8], check_mask: [0; 2], timestamp: [0; 2] }
    }

    /// Resets all 8 timers.
    pub fn reset(&mut self) {
        self.channels = [Timer::default(); 8];
        self.check_mask = [0; 2];
        self.timestamp = [0; 2];
    }

    /// Advances all active timers on `cpu` (0 = ARM9, 1 = ARM7) to `now` (33 MHz ticks),
    /// invoking `on_irq(cpu, irq_bit)` on overflow when IRQ enable is set.
    #[inline]
    pub fn run<F>(&mut self, cpu: usize, now: u64, mut on_irq: F)
    where
        F: FnMut(usize, u32),
    {
        let timermask = self.check_mask[cpu];
        let cycles = (now.wrapping_sub(self.timestamp[cpu])) as i64;
        if cycles != 0 {
            let base = cpu << 2;
            if (timermask & 0x1) != 0 {
                self.run_one(base, cycles as i32, &mut on_irq);
            }
            if (timermask & 0x2) != 0 {
                self.run_one(base + 1, cycles as i32, &mut on_irq);
            }
            if (timermask & 0x4) != 0 {
                self.run_one(base + 2, cycles as i32, &mut on_irq);
            }
            if (timermask & 0x8) != 0 {
                self.run_one(base + 3, cycles as i32, &mut on_irq);
            }
            self.timestamp[cpu] = self.timestamp[cpu].wrapping_add(cycles as u64);
        }
    }

    fn run_one<F>(&mut self, tid: usize, cycles: i32, on_irq: &mut F)
    where
        F: FnMut(usize, u32),
    {
        let shift = self.channels[tid].cycle_shift;
        self.channels[tid].counter =
            self.channels[tid].counter.wrapping_add((cycles as u32).wrapping_shl(shift));
        while (self.channels[tid].counter >> 26) != 0 {
            self.channels[tid].counter = self.channels[tid].counter.wrapping_sub(1 << 26);
            self.handle_overflow(tid, on_irq);
        }
    }

    fn handle_overflow<F>(&mut self, mut tid: usize, on_irq: &mut F)
    where
        F: FnMut(usize, u32),
    {
        let reload = self.channels[tid].reload;
        self.channels[tid].counter =
            self.channels[tid].counter.wrapping_add(u32::from(reload) << 10);
        if (self.channels[tid].cnt & (1 << 6)) != 0 {
            on_irq(tid >> 2, IRQ_TIMER0 + (tid as u32 & 0x3));
        }

        if (tid & 0x3) == 3 {
            return;
        }

        loop {
            tid += 1;
            if (self.channels[tid].cnt & 0x84) != 0x84 {
                break;
            }
            self.channels[tid].counter = self.channels[tid].counter.wrapping_add(1 << 10);
            if (self.channels[tid].counter >> 26) == 0 {
                break;
            }
            self.channels[tid].counter = u32::from(self.channels[tid].reload) << 10;
            if (self.channels[tid].cnt & (1 << 6)) != 0 {
                on_irq(tid >> 2, IRQ_TIMER0 + (tid as u32 & 0x3));
            }
            if (tid & 0x3) == 3 {
                break;
            }
        }
    }

    /// Syncs the CPU's timers and returns the 16-bit counter value of `tid`.
    #[inline]
    pub fn get_counter<F>(&mut self, tid: usize, now: u64, on_irq: F) -> u16
    where
        F: FnMut(usize, u32),
    {
        self.run(tid >> 2, now, on_irq);
        (self.channels[tid].counter >> 10) as u16
    }

    /// Writes `TMxCNT_H` after syncing the CPU's timers.
    pub fn start<F>(&mut self, tid: usize, cnt: u16, now: u64, on_irq: F)
    where
        F: FnMut(usize, u32),
    {
        let cpu = tid >> 2;
        let cur_start = self.channels[tid].cnt & (1 << 7);
        let new_start = cnt & (1 << 7);

        self.run(cpu, now, on_irq);

        let timer = &mut self.channels[tid];
        timer.cnt = cnt;
        timer.cycle_shift = 10 - TIMER_PRESCALER[(cnt & 0x03) as usize];
        if cur_start == 0 && new_start != 0 {
            timer.counter = u32::from(timer.reload) << 10;
        }

        let bit = 1u8 << (tid & 0x3);
        if (cnt & 0x84) == 0x80 {
            self.check_mask[cpu] |= bit;
        } else {
            self.check_mask[cpu] &= !bit;
        }
    }
}
