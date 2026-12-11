//! Nintendo DS Real-Time Clock (Seiko S-35180A) connected to ARM7 I/O `0x04000138`.
//!
//! Ported from melonDS `RTC.cpp` (GPL-3.0-or-later).

use crate::scheduler::{EventId, Scheduler};

/// Persistent RTC chip registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RtcStateData {
    pub(crate) status_reg1: u8,
    pub(crate) status_reg2: u8,
    pub(crate) date_time: [u8; 7],
    pub(crate) alarm1: [u8; 3],
    pub(crate) alarm2: [u8; 3],
    pub(crate) clock_adjust: u8,
    pub(crate) free_reg: u8,
    pub(crate) irq_flag: u8,
    pub(crate) minute_count: u32,
}

impl Default for RtcStateData {
    fn default() -> Self {
        let mut s = Self {
            status_reg1: 0x80 | (1 << 1),
            status_reg2: 0,
            date_time: [0; 7],
            alarm1: [0; 3],
            alarm2: [0; 3],
            clock_adjust: 0,
            free_reg: 0,
            irq_flag: 0,
            minute_count: 0,
        };
        s.date_time[1] = 1;
        s.date_time[2] = 1;
        s
    }
}

/// Nintendo DS bit-banged serial RTC controller.
#[derive(Clone, Debug)]
pub struct Rtc {
    pub(crate) io: u16,
    pub(crate) input: u8,
    pub(crate) input_bit: u32,
    pub(crate) input_pos: u32,
    pub(crate) output: [u8; 8],
    pub(crate) output_bit: u32,
    pub(crate) output_pos: u32,
    pub(crate) cur_cmd: u8,
    /// Persistent RTC register file.
    pub state: RtcStateData,
    pub(crate) timer_error: i32,
    pub(crate) clock_count: u32,
}

impl Default for Rtc {
    fn default() -> Self {
        Self::new()
    }
}

impl Rtc {
    /// Creates a new RTC initialized with power-lost status bit set and 24-hour mode enabled.
    #[must_use]
    pub fn new() -> Self {
        Self {
            io: 0,
            input: 0,
            input_bit: 0,
            input_pos: 0,
            output: [0; 8],
            output_bit: 0,
            output_pos: 0,
            cur_cmd: 0,
            state: RtcStateData::default(),
            timer_error: 0,
            clock_count: 0,
        }
    }

    /// Resets serial transfer state and schedules the first 32,768 Hz RTC timer tick.
    pub fn reset(&mut self, sched: &mut Scheduler, now: u64) -> Option<u64> {
        self.io = 0;
        self.input = 0;
        self.input_bit = 0;
        self.input_pos = 0;
        self.output = [0; 8];
        self.output_bit = 0;
        self.output_pos = 0;
        self.cur_cmd = 0;
        self.clock_count = 0;
        self.schedule_timer(true, sched, now)
    }

    /// Converts whole local seconds since `1970-01-01 00:00:00` into
    /// `(year, month, day, hour, minute, second)` clamped to the Nintendo DS RTC range
    /// (`2000-01-01 00:00:00`..=`2099-12-31 23:59:59`).
    #[must_use]
    pub const fn unix_to_date_time(seconds: u64) -> (i32, i32, i32, i32, i32, i32) {
        /// `2000-01-01 00:00:00` in whole seconds since `1970-01-01 00:00:00`.
        const MIN_DS_UNIX: u64 = 946_684_800;
        /// `2099-12-31 23:59:59` in whole seconds since `1970-01-01 00:00:00`.
        const MAX_DS_UNIX: u64 = 4_102_444_799;

        let clamped = if seconds < MIN_DS_UNIX {
            MIN_DS_UNIX
        } else if seconds > MAX_DS_UNIX {
            MAX_DS_UNIX
        } else {
            seconds
        };

        let days = (clamped / 86_400) as i64;
        let rem = (clamped % 86_400) as i32;
        let hour = rem / 3600;
        let minute = (rem % 3600) / 60;
        let second = rem % 60;

        // Howard Hinnant's civil-from-days Gregorian calendar conversion.
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as i32;
        let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as i32;
        let year = (if month <= 2 { y + 1 } else { y }) as i32;
        (year, month, day, hour, minute, second)
    }

    /// Sets the RTC date and time from local seconds since `1970-01-01 00:00:00`
    /// (clamped to `2000-01-01 00:00:00`..=`2099-12-31 23:59:59`).
    pub fn set_unix_time(&mut self, seconds: u64) {
        let (year, month, day, hour, minute, second) = Self::unix_to_date_time(seconds);
        self.set_date_time(year, month, day, hour, minute, second);
    }

    /// Sets the RTC date and time (clamped to 2000-2099) and clears the power-lost flag.
    pub fn set_date_time(
        &mut self,
        year: i32,
        month: i32,
        day: i32,
        hour: i32,
        minute: i32,
        second: i32,
    ) {
        let mut monthdays = [0, 31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        let mut year = year % 100;
        if year < 0 {
            year = 0;
        }
        if (year & 3) == 0 {
            monthdays[2] = 29;
        }
        let month = if (1..=12).contains(&month) { month } else { 1 };
        let day = if (1..=monthdays[month as usize]).contains(&day) { day } else { 1 };
        let mut hour = if (0..=23).contains(&hour) { hour } else { 0 };
        let minute = if (0..=59).contains(&minute) { minute } else { 0 };
        let second = if (0..=59).contains(&second) { second } else { 0 };

        let mut numdays = (year * 365) + ((year + 3) / 4);
        for &d in &monthdays[1..month as usize] {
            numdays += d;
        }
        numdays += day - 1;
        let dow = (6 + numdays) % 7;

        let pm = if hour >= 12 { 0x40 } else { 0 };
        if (self.state.status_reg1 & (1 << 1)) == 0 && pm != 0 {
            hour -= 12;
        }

        self.state.date_time[0] = bcd(year as u8);
        self.state.date_time[1] = bcd(month as u8);
        self.state.date_time[2] = bcd(day as u8);
        self.state.date_time[3] = dow as u8;
        self.state.date_time[4] = bcd(hour as u8) | pm;
        self.state.date_time[5] = bcd(minute as u8);
        self.state.date_time[6] = bcd(second as u8);
        self.state.status_reg1 &= !0x80;
    }

    /// Reads the current RTC date and time as `(year, month, day, hour, minute, second)`.
    #[must_use]
    pub fn get_date_time(&self) -> (i32, i32, i32, i32, i32, i32) {
        let year = i32::from(from_bcd(self.state.date_time[0])) + 2000;
        let month = i32::from(from_bcd(self.state.date_time[1] & 0x3F));
        let day = i32::from(from_bcd(self.state.date_time[2] & 0x3F));
        let mut hour = i32::from(from_bcd(self.state.date_time[4] & 0x3F));
        if (self.state.status_reg1 & (1 << 1)) == 0 && (self.state.date_time[4] & 0x40) != 0 {
            hour += 12;
        }
        let minute = i32::from(from_bcd(self.state.date_time[5] & 0x7F));
        let second = i32::from(from_bcd(self.state.date_time[6] & 0x7F));
        (year, month, day, hour, minute, second)
    }

    /// Reads the `RTC` I/O register (`0x04000138`).
    #[inline]
    #[must_use]
    pub fn read(&self) -> u16 {
        self.io
    }

    /// Writes the `RTC` I/O register (`0x04000138`).
    /// Returns `true` if writing `StatusReg2` raised an RTC IRQ edge.
    pub fn write(&mut self, mut val: u16, byte: bool, rcnt: u16) -> bool {
        if byte {
            val |= self.io & 0xFF00;
        }

        let mut irq_raised = false;
        if (val & 0x0004) != 0 {
            if (self.io & 0x0004) == 0 {
                self.input = 0;
                self.input_bit = 0;
                self.input_pos = 0;
                self.output = [0; 8];
                self.output_bit = 0;
                self.output_pos = 0;
            } else if (val & 0x0002) == 0 {
                if (val & 0x0010) != 0 {
                    if (val & 0x0001) != 0 {
                        self.input |= 1 << self.input_bit;
                    }
                    self.input_bit += 1;
                    if self.input_bit >= 8 {
                        self.input_bit = 0;
                        let b = self.input;
                        irq_raised |= self.byte_in(b, rcnt);
                        self.input = 0;
                        self.input_pos += 1;
                    }
                } else {
                    if (self.output[self.output_pos as usize] & (1 << self.output_bit)) != 0 {
                        self.io |= 0x0001;
                    } else {
                        self.io &= 0xFFFE;
                    }
                    self.output_bit += 1;
                    if self.output_bit >= 8 {
                        self.output_bit = 0;
                        if self.output_pos < 7 {
                            self.output_pos += 1;
                        }
                    }
                }
            }
        }

        if (val & 0x0010) != 0 {
            self.io = val;
        } else {
            self.io = (self.io & 0x0001) | (val & 0xFFFE);
        }

        irq_raised
    }

    /// Advances the 32,768 Hz RTC clock by one tick and reschedules `EventId::Rtc`.
    /// Returns `(irq_raised, next_timestamp)`.
    pub fn clock_timer(
        &mut self,
        rcnt: u16,
        sched: &mut Scheduler,
        now: u64,
    ) -> (bool, Option<u64>) {
        self.clock_count = self.clock_count.wrapping_add(1);
        let mut irq = false;

        if (self.clock_count & 0x7FFF) == 0 {
            irq |= self.count_second(rcnt);
        } else if (self.clock_count & 0x7FFF) == 4 {
            self.state.irq_flag &= !0x01;
        }

        irq |= self.process_irq(1, rcnt);
        let next = self.schedule_timer(false, sched, now);
        (irq, next)
    }

    fn reset_state(&mut self) {
        self.state = RtcStateData {
            status_reg1: 0,
            status_reg2: 0,
            date_time: [0, 1, 1, 0, 0, 0, 0],
            alarm1: [0; 3],
            alarm2: [0; 3],
            clock_adjust: 0,
            free_reg: 0,
            irq_flag: 0,
            minute_count: 0,
        };
    }

    fn schedule_timer(&mut self, first: bool, sched: &mut Scheduler, now: u64) -> Option<u64> {
        if first {
            self.timer_error = 0;
        }
        let sysclock = 33_513_982i32 + self.timer_error;
        let delay = sysclock >> 15;
        self.timer_error = sysclock & 0x7FFF;
        sched.schedule(EventId::Rtc, !first, now, delay, 0, 0)
    }

    fn set_irq(&mut self, irq: u8, rcnt: u16) -> bool {
        let oldstat = self.state.irq_flag;
        self.state.irq_flag |= irq;
        self.state.status_reg1 |= irq;
        if (oldstat & 0x30) == 0 && (self.state.irq_flag & 0x30) != 0 {
            return (rcnt & 0xC100) == 0x8100;
        }
        false
    }

    fn clear_irq(&mut self, irq: u8) {
        self.state.irq_flag &= !irq;
    }

    fn process_irq(&mut self, kind: i32, rcnt: u16) -> bool {
        let mut raised = false;

        // INT1
        match self.state.status_reg2 & 0x0F {
            0b0000 => {
                if kind == 2 {
                    self.clear_irq(0x10);
                }
            }
            0b0001 | 0b0101 => {
                if (kind == 1 && (self.clock_count & 0x3FF) == 0) || kind == 2 {
                    let mut mask = 0u32;
                    if (self.state.alarm1[2] & (1 << 0)) != 0 {
                        mask |= 0x4000;
                    }
                    if (self.state.alarm1[2] & (1 << 1)) != 0 {
                        mask |= 0x2000;
                    }
                    if (self.state.alarm1[2] & (1 << 2)) != 0 {
                        mask |= 0x1000;
                    }
                    if (self.state.alarm1[2] & (1 << 3)) != 0 {
                        mask |= 0x0800;
                    }
                    if (self.state.alarm1[2] & (1 << 4)) != 0 {
                        mask |= 0x0400;
                    }
                    if mask != 0 && (self.clock_count & mask) != mask {
                        raised |= self.set_irq(0x10, rcnt);
                    } else {
                        self.clear_irq(0x10);
                    }
                }
            }
            0b0010 | 0b0110 => {
                if kind == 0 || (kind == 2 && (self.state.irq_flag & 0x01) != 0) {
                    raised |= self.set_irq(0x10, rcnt);
                }
            }
            0b0011 => {
                if kind == 0 || (kind == 2 && (self.state.irq_flag & 0x01) != 0) {
                    raised |= self.set_irq(0x10, rcnt);
                } else if kind == 1
                    && self.state.date_time[6] == 0x30
                    && (self.clock_count & 0x7FFF) == 0
                {
                    self.clear_irq(0x10);
                }
            }
            0b0111 => {
                if kind == 0 || (kind == 2 && (self.state.irq_flag & 0x01) != 0) {
                    raised |= self.set_irq(0x10, rcnt);
                } else if kind == 1
                    && self.state.date_time[6] == 0x00
                    && (self.clock_count & 0x7FFF) == 256
                {
                    self.clear_irq(0x10);
                }
            }
            0b0100 => {
                if kind == 0 {
                    let mut cond = true;
                    if (self.state.alarm1[0] & (1 << 7)) != 0 {
                        cond = cond && ((self.state.alarm1[0] & 0x07) == self.state.date_time[3]);
                    }
                    if (self.state.alarm1[1] & (1 << 7)) != 0 {
                        cond = cond && ((self.state.alarm1[1] & 0x7F) == self.state.date_time[4]);
                    }
                    if (self.state.alarm1[2] & (1 << 7)) != 0 {
                        cond = cond && ((self.state.alarm1[2] & 0x7F) == self.state.date_time[5]);
                    }
                    if cond {
                        raised |= self.set_irq(0x10, rcnt);
                    } else {
                        self.clear_irq(0x10);
                    }
                }
            }
            _ => {
                if kind == 1 {
                    raised |= self.set_irq(0x10, rcnt);
                    self.clear_irq(0x10);
                }
            }
        }

        // INT2
        if (self.state.status_reg2 & (1 << 6)) != 0 {
            if kind == 0 {
                let mut cond = true;
                if (self.state.alarm2[0] & (1 << 7)) != 0 {
                    cond = cond && ((self.state.alarm2[0] & 0x07) == self.state.date_time[3]);
                }
                if (self.state.alarm2[1] & (1 << 7)) != 0 {
                    cond = cond && ((self.state.alarm2[1] & 0x7F) == self.state.date_time[4]);
                }
                if (self.state.alarm2[2] & (1 << 7)) != 0 {
                    cond = cond && ((self.state.alarm2[2] & 0x7F) == self.state.date_time[5]);
                }
                if cond {
                    raised |= self.set_irq(0x20, rcnt);
                } else {
                    self.clear_irq(0x20);
                }
            }
        } else if kind == 2 {
            self.clear_irq(0x20);
        }

        raised
    }

    fn days_in_month(&self) -> u8 {
        match self.state.date_time[1] {
            0x01 | 0x03 | 0x05 | 0x07 | 0x08 | 0x10 | 0x12 => 0x31,
            0x04 | 0x06 | 0x09 | 0x11 => 0x30,
            0x02 => {
                let year = from_bcd(self.state.date_time[0]);
                if (year & 3) == 0 { 0x29 } else { 0x28 }
            }
            _ => 0,
        }
    }

    fn count_year(&mut self) {
        self.state.date_time[0] = bcd_inc(self.state.date_time[0]);
    }

    fn count_month(&mut self) {
        self.state.date_time[1] = bcd_inc(self.state.date_time[1]);
        if self.state.date_time[1] > 0x12 {
            self.state.date_time[1] = 1;
            self.count_year();
        }
    }

    fn check_end_of_month(&mut self) {
        if self.state.date_time[2] > self.days_in_month() {
            self.state.date_time[2] = 1;
            self.count_month();
        }
    }

    fn count_day(&mut self) {
        self.state.date_time[3] += 1;
        if self.state.date_time[3] >= 7 {
            self.state.date_time[3] = 0;
        }
        self.state.date_time[2] = bcd_inc(self.state.date_time[2]);
        self.check_end_of_month();
    }

    fn count_hour(&mut self) {
        let mut hour = bcd_inc(self.state.date_time[4] & 0x3F);
        let mut pm = self.state.date_time[4] & 0x40;
        if (self.state.status_reg1 & (1 << 1)) != 0 {
            if hour >= 0x24 {
                hour = 0;
                self.count_day();
            }
            pm = if hour >= 0x12 { 0x40 } else { 0 };
        } else if hour >= 0x12 {
            hour = 0;
            if pm != 0 {
                self.count_day();
            }
            pm ^= 0x40;
        }
        self.state.date_time[4] = hour | pm;
    }

    fn count_minute(&mut self, rcnt: u16) -> bool {
        self.state.minute_count = self.state.minute_count.wrapping_add(1);
        self.state.date_time[5] = bcd_inc(self.state.date_time[5]);
        if self.state.date_time[5] >= 0x60 {
            self.state.date_time[5] = 0;
            self.count_hour();
        }
        self.state.irq_flag |= 0x01;
        self.process_irq(0, rcnt)
    }

    fn count_second(&mut self, rcnt: u16) -> bool {
        self.state.date_time[6] = bcd_inc(self.state.date_time[6]);
        if self.state.date_time[6] >= 0x60 {
            self.state.date_time[6] = 0;
            return self.count_minute(rcnt);
        }
        false
    }

    fn write_date_time(&mut self, num: u32, val: u8) {
        match num {
            1 => self.state.date_time[0] = bcd_sanitize(val, 0x00, 0x99),
            2 => self.state.date_time[1] = bcd_sanitize(val & 0x1F, 0x01, 0x12),
            3 => {
                self.state.date_time[2] = bcd_sanitize(val & 0x3F, 0x01, 0x31);
                self.check_end_of_month();
            }
            4 => self.state.date_time[3] = bcd_sanitize(val & 0x07, 0x00, 0x06),
            5 => {
                let mut hour = val & 0x3F;
                let mut pm = val & 0x40;
                if (self.state.status_reg1 & (1 << 1)) != 0 {
                    hour = bcd_sanitize(hour, 0x00, 0x23);
                    pm = if hour >= 0x12 { 0x40 } else { 0 };
                } else {
                    hour = bcd_sanitize(hour, 0x00, 0x11);
                }
                self.state.date_time[4] = hour | pm;
            }
            6 => self.state.date_time[5] = bcd_sanitize(val & 0x7F, 0x00, 0x59),
            7 => self.state.date_time[6] = bcd_sanitize(val & 0x7F, 0x00, 0x59),
            _ => {}
        }
    }

    fn cmd_read(&mut self) {
        if (self.cur_cmd & 0x0F) == 0x06 {
            match self.cur_cmd & 0x70 {
                0x00 => {
                    self.output[0] = self.state.status_reg1;
                    self.state.status_reg1 &= 0x0F;
                }
                0x40 => self.output[0] = self.state.status_reg2,
                0x20 => self.output[..7].copy_from_slice(&self.state.date_time),
                0x60 => self.output[..3].copy_from_slice(&self.state.date_time[4..7]),
                0x10 => {
                    if (self.state.status_reg2 & 0x04) != 0 {
                        self.output[..3].copy_from_slice(&self.state.alarm1);
                    } else {
                        self.output[0] = self.state.alarm1[2];
                    }
                }
                0x50 => self.output[..3].copy_from_slice(&self.state.alarm2),
                0x30 => self.output[0] = self.state.clock_adjust,
                0x70 => self.output[0] = self.state.free_reg,
                _ => {}
            }
        }
    }

    fn cmd_write(&mut self, val: u8, rcnt: u16) -> bool {
        if (self.cur_cmd & 0x0F) != 0x06 {
            return false;
        }
        match self.cur_cmd & 0x70 {
            0x00 => {
                if self.input_pos == 1 {
                    let oldval = self.state.status_reg1;
                    if (val & 1) != 0 {
                        self.reset_state();
                    }
                    self.state.status_reg1 = (self.state.status_reg1 & 0xF0) | (val & 0x0E);
                    if ((self.state.status_reg1 ^ oldval) & (1 << 1)) != 0 {
                        let mut hour = self.state.date_time[4] & 0x3F;
                        let mut pm = self.state.date_time[4] & 0x40;
                        if (self.state.status_reg1 & (1 << 1)) != 0 {
                            if pm != 0 {
                                hour = hour.wrapping_add(0x12);
                                if (hour & 0x0F) >= 0x0A {
                                    hour = hour.wrapping_add(0x06);
                                }
                            }
                            hour = bcd_sanitize(hour, 0x00, 0x23);
                        } else if hour >= 0x12 {
                            pm = 0x40;
                            hour = hour.wrapping_sub(0x12);
                            if (hour & 0x0F) >= 0x0A {
                                hour = hour.wrapping_sub(0x06);
                            }
                            hour = bcd_sanitize(hour, 0x00, 0x11);
                        } else {
                            pm = 0;
                            hour = bcd_sanitize(hour, 0x00, 0x11);
                        }
                        self.state.date_time[4] = hour | pm;
                    }
                }
            }
            0x40 => {
                if self.input_pos == 1 {
                    self.state.status_reg2 = val;
                    return self.process_irq(2, rcnt);
                }
            }
            0x20 => {
                if self.input_pos <= 7 {
                    self.write_date_time(self.input_pos, val);
                }
            }
            0x60 => {
                if self.input_pos <= 3 {
                    self.write_date_time(self.input_pos + 4, val);
                }
            }
            0x10 => {
                if (self.state.status_reg2 & 0x04) != 0 {
                    if self.input_pos <= 3 {
                        self.state.alarm1[(self.input_pos - 1) as usize] = val;
                    }
                } else if self.input_pos == 1 {
                    self.state.alarm1[2] = val;
                }
            }
            0x50 => {
                if self.input_pos <= 3 {
                    self.state.alarm2[(self.input_pos - 1) as usize] = val;
                }
            }
            0x30 => {
                if self.input_pos == 1 {
                    self.state.clock_adjust = val;
                }
            }
            0x70 if self.input_pos == 1 => {
                self.state.free_reg = val;
            }
            _ => {}
        }
        false
    }

    fn byte_in(&mut self, val: u8, rcnt: u16) -> bool {
        if self.input_pos == 0 {
            if (val & 0xF0) == 0x60 {
                const REV: [u8; 16] = [
                    0x06, 0x86, 0x46, 0xC6, 0x26, 0xA6, 0x66, 0xE6, 0x16, 0x96, 0x56, 0xD6, 0x36,
                    0xB6, 0x76, 0xF6,
                ];
                self.cur_cmd = REV[(val & 0x0F) as usize];
            } else {
                self.cur_cmd = val;
            }
            if (self.cur_cmd & 0x80) != 0 {
                self.cmd_read();
            }
            return false;
        }
        self.cmd_write(val, rcnt)
    }
}

#[inline]
const fn bcd(val: u8) -> u8 {
    (val % 10) | ((val / 10) << 4)
}

#[inline]
const fn from_bcd(val: u8) -> u8 {
    (val & 0x0F) + ((val >> 4) * 10)
}

#[inline]
const fn bcd_inc(mut val: u8) -> u8 {
    val = val.wrapping_add(1);
    if (val & 0x0F) >= 0x0A {
        val = val.wrapping_add(0x06);
    }
    if (val & 0xF0) >= 0xA0 {
        val = val.wrapping_add(0x60);
    }
    val
}

#[inline]
const fn bcd_sanitize(val: u8, vmin: u8, vmax: u8) -> u8 {
    if val < vmin || val > vmax || (val & 0x0F) >= 0x0A || (val & 0xF0) >= 0xA0 {
        vmin
    } else {
        val
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rtc_send_byte(rtc: &mut Rtc, byte: u8) {
        for bit in 0..8 {
            let b = u16::from((byte >> bit) & 1);
            // CS=1, SCK=0, SIO=b, dir=write (0x10)
            rtc.write(0x0014 | b, true, 0);
            // CS=1, SCK=1, SIO=b, dir=write
            rtc.write(0x0016 | b, true, 0);
        }
    }

    fn rtc_recv_byte(rtc: &mut Rtc) -> u8 {
        let mut out = 0u8;
        for bit in 0..8 {
            rtc.write(0x0004, true, 0);
            let b = (rtc.read() & 1) as u8;
            out |= b << bit;
            rtc.write(0x0006, true, 0);
        }
        out
    }

    #[test]
    fn rtc_serial_read_date_time_and_tick() {
        let mut rtc = Rtc::new();
        let mut sched = Scheduler::new();
        rtc.reset(&mut sched, 0);
        rtc.set_date_time(2026, 2, 28, 23, 59, 59);

        // Advance 32,768 ticks (1 second) -> rolls over to 2026-03-01 00:00:00.
        for _ in 0..32768 {
            rtc.clock_timer(0, &mut sched, 0);
        }
        assert_eq!(rtc.get_date_time(), (2026, 3, 1, 0, 0, 0));

        // Read back 7 DateTime bytes via bit-banged command 0x65 (read DateTime).
        rtc.write(0x0000, true, 0); // CS low
        rtc.write(0x0006, true, 0); // CS high, SCK high
        rtc_send_byte(&mut rtc, 0x65);
        let mut dt = [0u8; 7];
        for slot in &mut dt {
            *slot = rtc_recv_byte(&mut rtc);
        }
        assert_eq!(dt[0], 0x26); // 2026
        assert_eq!(dt[1], 0x03); // March
        assert_eq!(dt[2], 0x01); // 1st
        assert_eq!(dt[4] & 0x3F, 0x00); // 00h
        assert_eq!(dt[5], 0x00); // 00m
        assert_eq!(dt[6], 0x00); // 00s
    }

    #[test]
    fn rtc_unix_time_converts_leap_years_and_clamps_to_ds_range() {
        let mut rtc = Rtc::new();
        rtc.set_unix_time(946_684_800);
        assert_eq!(rtc.get_date_time(), (2000, 1, 1, 0, 0, 0));

        // 2000-02-29 12:34:56 (leap day)
        rtc.set_unix_time(951_827_696);
        assert_eq!(rtc.get_date_time(), (2000, 2, 29, 12, 34, 56));

        // 2024-02-29 23:59:59 (leap day)
        rtc.set_unix_time(1_709_251_199);
        assert_eq!(rtc.get_date_time(), (2024, 2, 29, 23, 59, 59));

        // 2099-12-31 23:59:59 (DS RTC upper bound)
        rtc.set_unix_time(4_102_444_799);
        assert_eq!(rtc.get_date_time(), (2099, 12, 31, 23, 59, 59));

        // Out-of-range timestamps clamp cleanly to [2000-01-01, 2099-12-31].
        rtc.set_unix_time(0);
        assert_eq!(rtc.get_date_time(), (2000, 1, 1, 0, 0, 0));
        rtc.set_unix_time(u64::MAX);
        assert_eq!(rtc.get_date_time(), (2099, 12, 31, 23, 59, 59));
    }
}
