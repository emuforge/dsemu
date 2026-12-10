//! Dual-CPU event scheduler running on the 33.513982 MHz ARM7 system clock.

/// Maximum system clock cycles per dual-CPU synchronization slice.
pub const MAX_ITERATION_CYCLES: u64 = 64;
/// Margin before an upcoming event where the slice stretches to land on it.
pub const ITERATION_CYCLE_MARGIN: u64 = 8;

/// Hardware events scheduled on the 33.513982 MHz system clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum EventId {
    /// LCD scanline / HBlank / VBlank progression.
    Lcd = 0,
    /// SPU 32,768 Hz audio sample tick.
    Spu = 1,
    /// Wireless timer stub.
    Wifi = 2,
    /// Real-time clock second tick.
    Rtc = 3,
    /// Display FIFO DMA transfer.
    DisplayFifo = 4,
    /// Slot-1 ROM transfer completion (ARM9).
    CartRomTransfer9 = 5,
    /// Slot-1 SPI transfer completion (ARM9).
    CartSpiTransfer9 = 6,
    /// Slot-1 ROM transfer completion (ARM7).
    CartRomTransfer7 = 7,
    /// Slot-1 SPI transfer completion (ARM7).
    CartSpiTransfer7 = 8,
    /// ARM7 SPI bus transfer completion (firmware, touchscreen, powerman).
    SpiTransfer = 9,
    /// ARM9 hardware divider completion.
    Div = 10,
    /// ARM9 hardware square root completion.
    Sqrt = 11,
}

/// Total number of NTR scheduled event slots.
pub const EVENT_COUNT: usize = 12;

impl EventId {
    /// Converts a raw index into an `EventId`.
    #[inline]
    #[must_use]
    pub const fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::Lcd),
            1 => Some(Self::Spu),
            2 => Some(Self::Wifi),
            3 => Some(Self::Rtc),
            4 => Some(Self::DisplayFifo),
            5 => Some(Self::CartRomTransfer9),
            6 => Some(Self::CartSpiTransfer9),
            7 => Some(Self::CartRomTransfer7),
            8 => Some(Self::CartSpiTransfer7),
            9 => Some(Self::SpiTransfer),
            10 => Some(Self::Div),
            11 => Some(Self::Sqrt),
            _ => None,
        }
    }
}

/// One scheduled event slot.
#[derive(Clone, Copy, Debug, Default)]
pub struct SchedEvent {
    /// System timestamp (33 MHz ticks) when this event fires.
    pub timestamp: u64,
    /// Subsystem-specific callback selector.
    pub func_id: u32,
    /// Subsystem-specific parameter.
    pub param: u32,
}

/// Bitmask-indexed event scheduler matching melonDS's scheduling semantics.
#[derive(Clone, Debug)]
pub struct Scheduler {
    /// Scheduled event slots.
    pub events: [SchedEvent; EVENT_COUNT],
    /// Bitmask of currently active events.
    pub mask: u32,
    /// Current system timestamp in 33.513982 MHz cycles.
    pub sys_timestamp: u64,
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl Scheduler {
    /// Creates a reset scheduler at timestamp 0.
    #[must_use]
    pub fn new() -> Self {
        Self { events: [SchedEvent::default(); EVENT_COUNT], mask: 0, sys_timestamp: 0 }
    }

    /// Resets all scheduled events and timestamps to zero.
    pub fn reset(&mut self) {
        self.events = [SchedEvent::default(); EVENT_COUNT];
        self.mask = 0;
        self.sys_timestamp = 0;
    }

    /// Schedules an event at `base_ts + delay` (or `evt.timestamp + delay` if `periodic`).
    /// Returns the scheduled timestamp so the caller can tighten the active CPU target.
    #[inline]
    pub fn schedule(
        &mut self,
        id: EventId,
        periodic: bool,
        base_ts: u64,
        delay: i32,
        func_id: u32,
        param: u32,
    ) -> Option<u64> {
        let bit = 1u32 << (id as usize);
        if (self.mask & bit) != 0 {
            return None;
        }
        let evt = &mut self.events[id as usize];
        if periodic {
            evt.timestamp = evt.timestamp.wrapping_add(delay as i64 as u64);
        } else {
            evt.timestamp = base_ts.wrapping_add(delay as i64 as u64);
        }
        evt.func_id = func_id;
        evt.param = param;
        self.mask |= bit;
        Some(evt.timestamp)
    }

    /// Cancels a scheduled event.
    #[inline]
    pub fn cancel(&mut self, id: EventId) {
        self.mask &= !(1u32 << (id as usize));
    }

    /// Computes the next synchronization target timestamp in normal mode.
    #[inline]
    #[must_use]
    pub fn next_target(&self) -> u64 {
        let mut min_event = u64::MAX;
        let mut m = self.mask;
        while m != 0 {
            let idx = m.trailing_zeros() as usize;
            let ts = self.events[idx].timestamp;
            if ts < min_event {
                min_event = ts;
            }
            m &= m - 1;
        }
        let max = self.sys_timestamp + MAX_ITERATION_CYCLES;
        if min_event < max + ITERATION_CYCLE_MARGIN { min_event } else { max }
    }

    /// Computes the next target timestamp in sleep mode (only SPU and RTC advance).
    #[inline]
    #[must_use]
    pub fn next_target_sleep(&self) -> u64 {
        let mut min_event = u64::MAX;
        for id in [EventId::Spu, EventId::Rtc] {
            let bit = 1u32 << (id as usize);
            if (self.mask & bit) != 0 {
                let ts = self.events[id as usize].timestamp;
                if ts < min_event {
                    min_event = ts;
                }
            }
        }
        min_event
    }
}
