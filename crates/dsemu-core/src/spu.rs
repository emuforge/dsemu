//! Nintendo DS 16-channel Sound Processing Unit (SPU) and 2 capture units.
//!
//! Ported from melonDS `SPU.cpp` (GPL-3.0-or-later), keeping strictly hardware-faithful
//! mixing (no non-hardware interpolation extras). Outputs deterministic 48,000 Hz stereo
//! `i16` samples resampled from the native 32,728.5 Hz (`33,513,982 / 1024`) hardware clock.

use crate::scheduler::{EventId, Scheduler};

/// Output sample rate emitted to audio front ends (Hz).
pub const OUTPUT_SAMPLE_RATE: u64 = 48_000;
/// Native NTR system clock (Hz).
const SYS_CLOCK_HZ: u64 = 33_513_982;

const ADPCM_INDEX_TABLE: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

const ADPCM_TABLE: [u16; 89] = [
    0x0007, 0x0008, 0x0009, 0x000A, 0x000B, 0x000C, 0x000D, 0x000E, 0x0010, 0x0011, 0x0013, 0x0015,
    0x0017, 0x0019, 0x001C, 0x001F, 0x0022, 0x0025, 0x0029, 0x002D, 0x0032, 0x0037, 0x003C, 0x0042,
    0x0049, 0x0050, 0x0058, 0x0061, 0x006B, 0x0076, 0x0082, 0x008F, 0x009D, 0x00AD, 0x00BE, 0x00D1,
    0x00E6, 0x00FD, 0x0117, 0x0133, 0x0151, 0x0173, 0x0198, 0x01C1, 0x01EE, 0x0220, 0x0256, 0x0292,
    0x02D4, 0x031C, 0x036C, 0x03C3, 0x0424, 0x048E, 0x0502, 0x0583, 0x0610, 0x06AB, 0x0756, 0x0812,
    0x08E0, 0x09C3, 0x0ABD, 0x0BD0, 0x0CFF, 0x0E4C, 0x0FBA, 0x114C, 0x1307, 0x14EE, 0x1706, 0x1954,
    0x1BDC, 0x1EA5, 0x21B6, 0x2515, 0x28CA, 0x2CDF, 0x315B, 0x364B, 0x3BB9, 0x41B2, 0x4844, 0x4F7E,
    0x5771, 0x602F, 0x69CE, 0x7462, 0x7FFF,
];

const ADPCM_DIFF_TABLE: [[i32; 8]; 89] = {
    let mut table = [[0i32; 8]; 89];
    let mut idx = 0usize;
    while idx < 89 {
        let val = ADPCM_TABLE[idx] as i32;
        let mut nib = 0usize;
        while nib < 8 {
            let mut diff = val >> 3;
            if (nib & 1) != 0 {
                diff += val >> 2;
            }
            if (nib & 2) != 0 {
                diff += val >> 1;
            }
            if (nib & 4) != 0 {
                diff += val;
            }
            table[idx][nib] = diff;
            nib += 1;
        }
        idx += 1;
    }
    table
};

const PSG_TABLE: [[i16; 8]; 8] = [
    [-0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF, 0x7FFF],
    [-0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF, 0x7FFF, 0x7FFF],
    [-0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF],
    [-0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF],
    [-0x7FFF, -0x7FFF, -0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF],
    [-0x7FFF, -0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF],
    [-0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF, 0x7FFF],
    [-0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF, -0x7FFF],
];

/// One of the 16 SPU hardware channels (PCM8, PCM16, IMA-ADPCM, PSG 8-13, Noise 14-15).
#[derive(Clone, Debug)]
pub struct SpuChannel {
    pub(crate) num: u32,
    pub(crate) cnt: u32,
    pub(crate) src_addr: u32,
    pub(crate) timer_reload: u16,
    pub(crate) loop_pos: u32,
    pub(crate) length: u32,
    pub(crate) volume: u8,
    pub(crate) volume_shift: u8,
    pub(crate) pan: u8,
    pub(crate) key_on: bool,
    pub(crate) timer: u32,
    pub(crate) pos: i32,
    pub(crate) cur_sample: i16,
    pub(crate) noise_val: u16,
    pub(crate) adpcm_val: i32,
    pub(crate) adpcm_index: i32,
    pub(crate) adpcm_val_loop: i32,
    pub(crate) adpcm_index_loop: i32,
    pub(crate) adpcm_cur_byte: u8,
    pub(crate) fifo: [u32; 8],
    pub(crate) fifo_read_pos: u32,
    pub(crate) fifo_write_pos: u32,
    pub(crate) fifo_read_offset: u32,
    pub(crate) fifo_level: u32,
}

impl SpuChannel {
    fn new(num: u32) -> Self {
        let mut ch = Self {
            num,
            cnt: 0,
            src_addr: 0,
            timer_reload: 0,
            loop_pos: 0,
            length: 0,
            volume: 0,
            volume_shift: 4,
            pan: 0,
            key_on: false,
            timer: 0,
            pos: 0,
            cur_sample: 0,
            noise_val: 0x7FFF,
            adpcm_val: 0,
            adpcm_index: 0,
            adpcm_val_loop: 0,
            adpcm_index_loop: 0,
            adpcm_cur_byte: 0,
            fifo: [0; 8],
            fifo_read_pos: 0,
            fifo_write_pos: 0,
            fifo_read_offset: 0,
            fifo_level: 0,
        };
        ch.reset();
        ch
    }

    fn reset(&mut self) {
        self.key_on = false;
        self.set_cnt(0);
        self.src_addr = 0;
        self.timer_reload = 0;
        self.loop_pos = 0;
        self.length = 0;
        self.timer = 0;
        self.pos = 0;
        self.cur_sample = 0;
        self.noise_val = 0x7FFF;
        self.adpcm_val = 0;
        self.adpcm_index = 0;
        self.adpcm_val_loop = 0;
        self.adpcm_index_loop = 0;
        self.adpcm_cur_byte = 0;
        self.fifo = [0; 8];
        self.fifo_read_pos = 0;
        self.fifo_write_pos = 0;
        self.fifo_read_offset = 0;
        self.fifo_level = 0;
    }

    fn set_cnt(&mut self, val: u32) {
        let old_cnt = self.cnt;
        self.cnt = val & 0xFF7F_837F;
        self.volume = (self.cnt & 0x7F) as u8;
        if self.volume == 127 {
            self.volume += 1;
        }
        const VOL_SHIFT: [u8; 4] = [4, 3, 2, 0];
        self.volume_shift = VOL_SHIFT[((self.cnt >> 8) & 0x3) as usize];
        self.pan = ((self.cnt >> 16) & 0x7F) as u8;
        if self.pan == 127 {
            self.pan += 1;
        }
        if (val & (1 << 31)) != 0 && (old_cnt & (1 << 31)) == 0 {
            self.key_on = true;
        }
    }

    fn set_src_addr(&mut self, val: u32) {
        self.src_addr = val & 0x07FF_FFFC;
    }

    fn set_timer_reload(&mut self, val: u32) {
        self.timer_reload = (val & 0xFFFF) as u16;
    }

    fn set_loop_pos(&mut self, val: u32) {
        self.loop_pos = (val & 0xFFFF) << 2;
    }

    fn set_length(&mut self, val: u32) {
        self.length = (val & 0x001F_FFFF) << 2;
    }

    fn fifo_buffer_data<R: FnMut(u32) -> u32>(&mut self, read32: &mut R) {
        let total_len = self.loop_pos.wrapping_add(self.length);
        if self.fifo_read_offset >= total_len {
            let repeat_mode = (self.cnt >> 27) & 0x3;
            if (repeat_mode & 1) != 0 {
                self.fifo_read_offset = self.loop_pos;
            } else if (repeat_mode & 2) != 0 {
                return;
            }
        }

        let mut burst_len = 16u32;
        if self.fifo_read_offset.wrapping_add(16) > total_len {
            burst_len = total_len.saturating_sub(self.fifo_read_offset);
        }

        let addr_base = self.src_addr.wrapping_add(self.fifo_read_offset);
        if addr_base >= 0x0000_4000 {
            let mut i = 0;
            while i < burst_len {
                let addr = self.src_addr.wrapping_add(self.fifo_read_offset);
                self.fifo[self.fifo_write_pos as usize] = read32(addr);
                self.fifo_read_offset = self.fifo_read_offset.wrapping_add(4);
                self.fifo_write_pos = (self.fifo_write_pos + 1) & 0x7;
                i += 4;
            }
        } else {
            let mut i = 0;
            while i < burst_len {
                self.fifo[self.fifo_write_pos as usize] = 0;
                self.fifo_read_offset = self.fifo_read_offset.wrapping_add(4);
                self.fifo_write_pos = (self.fifo_write_pos + 1) & 0x7;
                i += 4;
            }
        }

        self.fifo_level = self.fifo_level.wrapping_add(burst_len);
    }

    fn fifo_read_u8<R: FnMut(u32) -> u32>(&mut self, read32: &mut R) -> u8 {
        let word = self.fifo[(self.fifo_read_pos >> 2) as usize];
        let shift = (self.fifo_read_pos & 3) * 8;
        let ret = (word >> shift) as u8;
        self.fifo_read_pos = (self.fifo_read_pos + 1) & 0x1F;
        self.fifo_level = self.fifo_level.wrapping_sub(1);
        if self.fifo_level <= 16 {
            self.fifo_buffer_data(read32);
        }
        ret
    }

    fn fifo_read_u16<R: FnMut(u32) -> u32>(&mut self, read32: &mut R) -> u16 {
        let word = self.fifo[(self.fifo_read_pos >> 2) as usize];
        let shift = (self.fifo_read_pos & 2) * 8;
        let ret = (word >> shift) as u16;
        self.fifo_read_pos = (self.fifo_read_pos + 2) & 0x1F;
        self.fifo_level = self.fifo_level.wrapping_sub(2);
        if self.fifo_level <= 16 {
            self.fifo_buffer_data(read32);
        }
        ret
    }

    fn fifo_read_u32<R: FnMut(u32) -> u32>(&mut self, read32: &mut R) -> u32 {
        let ret = self.fifo[(self.fifo_read_pos >> 2) as usize];
        self.fifo_read_pos = (self.fifo_read_pos + 4) & 0x1F;
        self.fifo_level = self.fifo_level.wrapping_sub(4);
        if self.fifo_level <= 16 {
            self.fifo_buffer_data(read32);
        }
        ret
    }

    fn start<R: FnMut(u32) -> u32>(&mut self, read32: &mut R) {
        self.timer = u32::from(self.timer_reload);
        self.pos = if ((self.cnt >> 29) & 0x3) == 3 { -1 } else { -3 };
        self.noise_val = 0x7FFF;
        self.cur_sample = 0;
        self.fifo_read_pos = 0;
        self.fifo_write_pos = 0;
        self.fifo_read_offset = 0;
        self.fifo_level = 0;

        if ((self.cnt >> 29) & 0x3) != 3 {
            self.fifo_buffer_data(read32);
            self.fifo_buffer_data(read32);
        }
    }

    fn next_sample_pcm8<R: FnMut(u32) -> u32>(&mut self, read32: &mut R) {
        self.pos += 1;
        if self.pos < 0 {
            return;
        }
        let total = self.loop_pos.wrapping_add(self.length);
        if (self.pos as u32) >= total {
            let repeat = (self.cnt >> 27) & 0x3;
            if (repeat & 1) != 0 {
                self.pos = self.loop_pos as i32;
            } else if (repeat & 2) != 0 {
                self.cur_sample = 0;
                self.cnt &= !(1 << 31);
                return;
            }
        }
        let val = self.fifo_read_u8(read32) as i8;
        self.cur_sample = i16::from(val) << 8;
    }

    fn next_sample_pcm16<R: FnMut(u32) -> u32>(&mut self, read32: &mut R) {
        self.pos += 1;
        if self.pos < 0 {
            return;
        }
        let total = self.loop_pos.wrapping_add(self.length);
        if ((self.pos as u32) << 1) >= total {
            let repeat = (self.cnt >> 27) & 0x3;
            if (repeat & 1) != 0 {
                self.pos = (self.loop_pos >> 1) as i32;
            } else if (repeat & 2) != 0 {
                self.cur_sample = 0;
                self.cnt &= !(1 << 31);
                return;
            }
        }
        self.cur_sample = self.fifo_read_u16(read32) as i16;
    }

    fn next_sample_adpcm<R: FnMut(u32) -> u32>(&mut self, read32: &mut R) {
        self.pos += 1;
        if self.pos < 8 {
            if self.pos == 0 {
                let header = self.fifo_read_u32(read32);
                self.adpcm_val = i32::from((header & 0xFFFF) as i16);
                self.adpcm_index = ((header >> 16) & 0x7F) as i32;
                if self.adpcm_index > 88 {
                    self.adpcm_index = 88;
                }
                self.adpcm_val_loop = self.adpcm_val;
                self.adpcm_index_loop = self.adpcm_index;
            }
            return;
        }

        let total = self.loop_pos.wrapping_add(self.length);
        if ((self.pos as u32) >> 1) >= total {
            let repeat = (self.cnt >> 27) & 0x3;
            if (repeat & 1) != 0 {
                self.pos = (self.loop_pos << 1) as i32;
                self.adpcm_val = self.adpcm_val_loop;
                self.adpcm_index = self.adpcm_index_loop;
                self.adpcm_cur_byte = self.fifo_read_u8(read32);
            } else if (repeat & 2) != 0 {
                self.cur_sample = 0;
                self.cnt &= !(1 << 31);
                return;
            }
        } else {
            if (self.pos & 1) == 0 {
                self.adpcm_cur_byte = self.fifo_read_u8(read32);
            } else {
                self.adpcm_cur_byte >>= 4;
            }

            let nib = (self.adpcm_cur_byte & 0xF) as usize;
            let diff = ADPCM_DIFF_TABLE[self.adpcm_index as usize][nib & 7];
            if (nib & 8) != 0 {
                self.adpcm_val = (self.adpcm_val - diff).max(-0x7FFF);
            } else {
                self.adpcm_val = (self.adpcm_val + diff).min(0x7FFF);
            }

            self.adpcm_index = (self.adpcm_index + ADPCM_INDEX_TABLE[nib & 7]).clamp(0, 88);

            if (self.pos as u32) == (self.loop_pos << 1) {
                self.adpcm_val_loop = self.adpcm_val;
                self.adpcm_index_loop = self.adpcm_index;
            }
        }

        self.cur_sample = self.adpcm_val as i16;
    }

    fn next_sample_psg(&mut self) {
        self.pos += 1;
        let duty = ((self.cnt >> 24) & 0x7) as usize;
        self.cur_sample = PSG_TABLE[duty][(self.pos & 0x7) as usize];
    }

    fn next_sample_noise(&mut self) {
        if (self.noise_val & 1) != 0 {
            self.noise_val = (self.noise_val >> 1) ^ 0x6000;
            self.cur_sample = -0x7FFF;
        } else {
            self.noise_val >>= 1;
            self.cur_sample = 0x7FFF;
        }
    }

    fn do_run<R: FnMut(u32) -> u32>(&mut self, cycles: u32, read32: &mut R) -> i32 {
        let kind = match (self.cnt >> 29) & 0x3 {
            0 => 0u32,
            1 => 1,
            2 => 2,
            3 if self.num >= 14 => 4,
            3 if self.num >= 8 => 3,
            _ => return 0,
        };
        if (self.cnt & (1 << 31)) == 0 {
            return 0;
        }
        if kind < 3 && self.length.wrapping_add(self.loop_pos) < 16 {
            return 0;
        }
        if self.key_on {
            self.start(read32);
            self.key_on = false;
        }

        self.timer = self.timer.wrapping_add(cycles);
        if (self.timer >> 16) != 0 {
            let reload = u32::from(self.timer_reload);
            match kind {
                0 => {
                    while (self.timer >> 16) != 0 {
                        self.timer = reload.wrapping_add(self.timer.wrapping_sub(0x1_0000));
                        self.next_sample_pcm8(read32);
                        if (self.cnt & (1 << 31)) == 0 {
                            break;
                        }
                    }
                }
                1 => {
                    while (self.timer >> 16) != 0 {
                        self.timer = reload.wrapping_add(self.timer.wrapping_sub(0x1_0000));
                        self.next_sample_pcm16(read32);
                        if (self.cnt & (1 << 31)) == 0 {
                            break;
                        }
                    }
                }
                2 => {
                    while (self.timer >> 16) != 0 {
                        self.timer = reload.wrapping_add(self.timer.wrapping_sub(0x1_0000));
                        self.next_sample_adpcm(read32);
                        if (self.cnt & (1 << 31)) == 0 {
                            break;
                        }
                    }
                }
                3 => {
                    while (self.timer >> 16) != 0 {
                        self.timer = reload.wrapping_add(self.timer.wrapping_sub(0x1_0000));
                        self.next_sample_psg();
                    }
                }
                _ => {
                    while (self.timer >> 16) != 0 {
                        self.timer = reload.wrapping_add(self.timer.wrapping_sub(0x1_0000));
                        self.next_sample_noise();
                    }
                }
            }
        }

        let val = i32::from(self.cur_sample) << self.volume_shift;
        val.wrapping_mul(i32::from(self.volume))
    }

    #[inline]
    fn pan_output(&self, input: i32, left: &mut i32, right: &mut i32) {
        let p = i64::from(self.pan);
        *left = left.wrapping_add(((i64::from(input) * (128 - p)) >> 10) as i32);
        *right = right.wrapping_add(((i64::from(input) * p) >> 10) as i32);
    }
}

/// One of the 2 hardware SPU sound capture units.
#[derive(Clone, Debug, Default)]
pub struct SpuCaptureUnit {
    pub(crate) cnt: u8,
    pub(crate) dst_addr: u32,
    pub(crate) timer_reload: u16,
    pub(crate) length: u32,
    pub(crate) timer: u32,
    pub(crate) pos: i32,
    pub(crate) fifo: [u32; 4],
    pub(crate) fifo_read_pos: u32,
    pub(crate) fifo_write_pos: u32,
    pub(crate) fifo_write_offset: u32,
    pub(crate) fifo_level: u32,
}

impl SpuCaptureUnit {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn set_cnt(&mut self, mut val: u8) {
        if (val & 0x80) != 0 && (self.cnt & 0x80) == 0 {
            self.start();
        }
        val &= 0x8F;
        if (val & 0x80) == 0 {
            val &= !0x01;
        }
        self.cnt = val;
    }

    fn set_dst_addr(&mut self, val: u32) {
        self.dst_addr = val & 0x07FF_FFFC;
    }

    fn set_timer_reload(&mut self, val: u32) {
        self.timer_reload = (val & 0xFFFF) as u16;
    }

    fn set_length(&mut self, val: u32) {
        self.length = val << 2;
        if self.length == 0 {
            self.length = 4;
        }
    }

    fn start(&mut self) {
        self.timer = u32::from(self.timer_reload);
        self.pos = 0;
        self.fifo_read_pos = 0;
        self.fifo_write_pos = 0;
        self.fifo_write_offset = 0;
        self.fifo_level = 0;
    }

    fn fifo_flush<W: FnMut(u32, u32)>(&mut self, write32: &mut W) {
        for _ in 0..4 {
            let addr = self.dst_addr.wrapping_add(self.fifo_write_offset);
            write32(addr, self.fifo[self.fifo_read_pos as usize]);
            self.fifo_read_pos = (self.fifo_read_pos + 1) & 0x3;
            self.fifo_level = self.fifo_level.wrapping_sub(4);
            self.fifo_write_offset = self.fifo_write_offset.wrapping_add(4);
            if self.fifo_write_offset >= self.length {
                self.fifo_write_offset = 0;
                break;
            }
        }
    }

    fn fifo_write_u8<W: FnMut(u32, u32)>(&mut self, val: u8, write32: &mut W) {
        let word_idx = (self.fifo_write_pos >> 2) as usize;
        let shift = (self.fifo_write_pos & 3) * 8;
        self.fifo[word_idx] = (self.fifo[word_idx] & !(0xFF << shift)) | (u32::from(val) << shift);
        self.fifo_write_pos = (self.fifo_write_pos + 1) & 0xF;
        self.fifo_level += 1;
        if self.fifo_level >= 16 {
            self.fifo_flush(write32);
        }
    }

    fn fifo_write_u16<W: FnMut(u32, u32)>(&mut self, val: u16, write32: &mut W) {
        let word_idx = (self.fifo_write_pos >> 2) as usize;
        let shift = (self.fifo_write_pos & 2) * 8;
        self.fifo[word_idx] =
            (self.fifo[word_idx] & !(0xFFFF << shift)) | (u32::from(val) << shift);
        self.fifo_write_pos = (self.fifo_write_pos + 2) & 0xF;
        self.fifo_level += 2;
        if self.fifo_level >= 16 {
            self.fifo_flush(write32);
        }
    }

    fn run<W: FnMut(u32, u32)>(&mut self, cycles: u32, sample: i32, write32: &mut W) {
        self.timer = self.timer.wrapping_add(cycles);
        if (self.cnt & 0x08) != 0 {
            while (self.timer >> 16) != 0 {
                self.timer =
                    u32::from(self.timer_reload).wrapping_add(self.timer.wrapping_sub(0x1_0000));
                self.fifo_write_u8(((sample >> 8) as i8) as u8, write32);
                self.pos += 1;
                if (self.pos as u32) >= self.length {
                    if self.fifo_level >= 4 {
                        self.fifo_flush(write32);
                    }
                    if (self.cnt & 0x04) != 0 {
                        self.cnt &= 0x7F;
                        return;
                    }
                    self.pos = 0;
                }
            }
        } else {
            while (self.timer >> 16) != 0 {
                self.timer =
                    u32::from(self.timer_reload).wrapping_add(self.timer.wrapping_sub(0x1_0000));
                self.fifo_write_u16((sample as i16) as u16, write32);
                self.pos += 2;
                if (self.pos as u32) >= self.length {
                    if self.fifo_level >= 4 {
                        self.fifo_flush(write32);
                    }
                    if (self.cnt & 0x04) != 0 {
                        self.cnt &= 0x7F;
                        return;
                    }
                    self.pos = 0;
                }
            }
        }
    }
}

/// Memory access interface used by [`Spu::mix`] for DMA reads and sound capture writes.
pub trait SpuBus {
    /// Reads a 32-bit word from the ARM7 address space.
    fn read32(&self, addr: u32) -> u32;
    /// Writes a 32-bit word to the ARM7 address space (sound capture).
    fn write32(&mut self, addr: u32, val: u32);
}

/// Nintendo DS SPU with 16 channels, 2 capture units, and deterministic 48 kHz resampler.
#[derive(Clone, Debug)]
pub struct Spu {
    pub(crate) cnt: u16,
    pub(crate) master_volume: u8,
    pub(crate) bias: u16,
    pub(crate) apply_bias: bool,
    pub(crate) degrade_10bit: bool,
    pub(crate) mute: bool,
    pub(crate) mix_interval: u32,
    pub(crate) channels: [SpuChannel; 16],
    pub(crate) capture: [SpuCaptureUnit; 2],

    // Deterministic integer resampler from 33,513,982 / mix_interval Hz to 48,000 Hz.
    pub(crate) prev_hw_sample: [i16; 2],
    pub(crate) resample_phase: u64,
    /// Interleaved stereo 48 kHz `i16` samples produced during the current frame.
    pub output_samples: Vec<i16>,
}

impl Default for Spu {
    fn default() -> Self {
        Self::new()
    }
}

impl Spu {
    /// Creates a new NTR SPU configured for 32,728.5 Hz hardware mixing and 48 kHz output.
    #[must_use]
    pub fn new() -> Self {
        Self {
            cnt: 0,
            master_volume: 0,
            bias: 0,
            apply_bias: true,
            degrade_10bit: false,
            mute: true,
            mix_interval: 1024,
            channels: core::array::from_fn(|i| SpuChannel::new(i as u32)),
            capture: [SpuCaptureUnit::default(), SpuCaptureUnit::default()],
            prev_hw_sample: [0, 0],
            resample_phase: 0,
            output_samples: Vec::with_capacity(2048),
        }
    }

    /// Resets all SPU channels, capture units, and schedules the first `EventId::Spu`.
    pub fn reset(&mut self, sched: &mut Scheduler, now: u64) -> Option<u64> {
        self.cnt = 0;
        self.master_volume = 0;
        self.bias = 0;
        self.mute = true;
        self.mix_interval = 1024;
        for ch in &mut self.channels {
            ch.reset();
        }
        self.capture[0].reset();
        self.capture[1].reset();
        self.prev_hw_sample = [0, 0];
        self.resample_phase = 0;
        self.output_samples.clear();
        sched.schedule(EventId::Spu, false, now, 1024, 0, 0)
    }

    /// Updates `POWCNT2` sound enable bit (bit 0).
    pub fn set_power_cnt(&mut self, val: u32) {
        self.mute = (val & 1) == 0;
    }

    /// Sets `SOUNDBIAS` (`0x04000504`) directly (used during direct boot).
    pub fn set_bias(&mut self, bias: u16) {
        self.bias = bias & 0x3FF;
    }

    /// Clears the per-frame stereo audio output buffer.
    pub fn clear_output(&mut self) {
        self.output_samples.clear();
    }

    /// Runs one SPU mix tick (`spu_cycles` at 16 MHz), pushes resampled 48 kHz stereo output,
    /// and reschedules `EventId::Spu`.
    pub fn mix<B: SpuBus>(
        &mut self,
        spu_cycles: u32,
        bus: &mut B,
        sched: &mut Scheduler,
        now: u64,
    ) -> Option<u64> {
        let mut left = 0i32;
        let mut right = 0i32;
        let mut left_out = 0i32;
        let mut right_out = 0i32;

        if (self.cnt & (1 << 15)) != 0 {
            let mut read32 = |addr: u32| bus.read32(addr);
            let ch0 = if (self.channels[0].cnt & (1 << 31)) != 0 {
                self.channels[0].do_run(spu_cycles, &mut read32)
            } else {
                0
            };
            let ch1 = if (self.channels[1].cnt & (1 << 31)) != 0 {
                self.channels[1].do_run(spu_cycles, &mut read32)
            } else {
                0
            };
            let ch2 = if (self.channels[2].cnt & (1 << 31)) != 0 {
                self.channels[2].do_run(spu_cycles, &mut read32)
            } else {
                0
            };
            let ch3 = if (self.channels[3].cnt & (1 << 31)) != 0 {
                self.channels[3].do_run(spu_cycles, &mut read32)
            } else {
                0
            };

            if ch0 != 0 {
                self.channels[0].pan_output(ch0, &mut left, &mut right);
            }
            if ch2 != 0 {
                self.channels[2].pan_output(ch2, &mut left, &mut right);
            }

            if ch1 != 0 && (self.cnt & (1 << 12)) == 0 {
                self.channels[1].pan_output(ch1, &mut left, &mut right);
            }
            if ch3 != 0 && (self.cnt & (1 << 13)) == 0 {
                self.channels[3].pan_output(ch3, &mut left, &mut right);
            }

            for ch in &mut self.channels[4..16] {
                if (ch.cnt & (1 << 31)) != 0 {
                    let s = ch.do_run(spu_cycles, &mut read32);
                    if s != 0 {
                        ch.pan_output(s, &mut left, &mut right);
                    }
                }
            }

            let mut write32 = |addr: u32, val: u32| bus.write32(addr, val);
            if (self.capture[0].cnt & 0x80) != 0 {
                let val = (left >> 8).clamp(-0x8000, 0x7FFF);
                self.capture[0].run(spu_cycles, val, &mut write32);
            }
            if (self.capture[1].cnt & 0x80) != 0 {
                let val = (right >> 8).clamp(-0x8000, 0x7FFF);
                self.capture[1].run(spu_cycles, val, &mut write32);
            }

            left_out = match self.cnt & 0x0300 {
                0x0000 => left,
                0x0100 => {
                    ((i64::from(ch1) * i64::from(128 - i32::from(self.channels[1].pan))) >> 10)
                        as i32
                }
                0x0200 => {
                    ((i64::from(ch3) * i64::from(128 - i32::from(self.channels[3].pan))) >> 10)
                        as i32
                }
                _ => {
                    let p1 = i64::from(128 - i32::from(self.channels[1].pan));
                    let p3 = i64::from(128 - i32::from(self.channels[3].pan));
                    (((i64::from(ch1) * p1) >> 10) + ((i64::from(ch3) * p3) >> 10)) as i32
                }
            };

            right_out = match self.cnt & 0x0C00 {
                0x0000 => right,
                0x0400 => ((i64::from(ch1) * i64::from(self.channels[1].pan)) >> 10) as i32,
                0x0800 => ((i64::from(ch3) * i64::from(self.channels[3].pan)) >> 10) as i32,
                _ => {
                    let p1 = i64::from(self.channels[1].pan);
                    let p3 = i64::from(self.channels[3].pan);
                    (((i64::from(ch1) * p1) >> 10) + ((i64::from(ch3) * p3) >> 10)) as i32
                }
            };
        }

        left_out = ((i64::from(left_out) * i64::from(self.master_volume)) >> 7) as i32;
        right_out = ((i64::from(right_out) * i64::from(self.master_volume)) >> 7) as i32;
        left_out >>= 8;
        right_out >>= 8;

        if self.apply_bias {
            let bias_off = (i32::from(self.bias) << 6) - 0x8000;
            left_out += bias_off;
            right_out += bias_off;
        }

        let mut sample = if self.mute {
            [0i16, 0i16]
        } else {
            [left_out.clamp(-0x8000, 0x7FFF) as i16, right_out.clamp(-0x8000, 0x7FFF) as i16]
        };

        if self.degrade_10bit {
            sample[0] &= !0x003F;
            sample[1] &= !0x003F;
        }

        // Exact integer linear resampling from native hardware rate to 48,000 Hz.
        let step = u64::from(self.mix_interval) * OUTPUT_SAMPLE_RATE;
        self.resample_phase += step;
        while self.resample_phase >= SYS_CLOCK_HZ {
            self.resample_phase -= SYS_CLOCK_HZ;
            let pos = step - self.resample_phase;
            let frac = ((pos * 256) / step) as i32;
            let inv = 256 - frac;
            let out_l = ((i32::from(self.prev_hw_sample[0]) * inv + i32::from(sample[0]) * frac)
                >> 8) as i16;
            let out_r = ((i32::from(self.prev_hw_sample[1]) * inv + i32::from(sample[1]) * frac)
                >> 8) as i16;
            self.output_samples.push(out_l);
            self.output_samples.push(out_r);
        }
        self.prev_hw_sample = sample;

        sched.schedule(EventId::Spu, true, now, self.mix_interval as i32, 0, self.mix_interval >> 1)
    }

    /// Reads an 8-bit SPU I/O register (`0x04000400..0x0400051F`).
    #[must_use]
    pub fn read8(&self, addr: u32) -> u8 {
        if addr < 0x0400_0500 {
            let ch = &self.channels[((addr >> 4) & 0xF) as usize];
            match addr & 0xF {
                0x0 => (ch.cnt & 0xFF) as u8,
                0x1 => ((ch.cnt >> 8) & 0xFF) as u8,
                0x2 => ((ch.cnt >> 16) & 0xFF) as u8,
                0x3 => (ch.cnt >> 24) as u8,
                _ => 0,
            }
        } else {
            match addr {
                0x0400_0500 => (self.cnt & 0x7F) as u8,
                0x0400_0501 => (self.cnt >> 8) as u8,
                0x0400_0508 => self.capture[0].cnt,
                0x0400_0509 => self.capture[1].cnt,
                _ => 0,
            }
        }
    }

    /// Reads a 16-bit SPU I/O register (`0x04000400..0x0400051F`).
    #[must_use]
    pub fn read16(&self, addr: u32) -> u16 {
        if addr < 0x0400_0500 {
            let ch = &self.channels[((addr >> 4) & 0xF) as usize];
            match addr & 0xF {
                0x0 => (ch.cnt & 0xFFFF) as u16,
                0x2 => (ch.cnt >> 16) as u16,
                _ => 0,
            }
        } else {
            match addr {
                0x0400_0500 => self.cnt,
                0x0400_0504 => self.bias,
                0x0400_0508 => {
                    u16::from(self.capture[0].cnt) | (u16::from(self.capture[1].cnt) << 8)
                }
                _ => 0,
            }
        }
    }

    /// Reads a 32-bit SPU I/O register (`0x04000400..0x0400051F`).
    #[must_use]
    pub fn read32(&self, addr: u32) -> u32 {
        if addr < 0x0400_0500 {
            let ch = &self.channels[((addr >> 4) & 0xF) as usize];
            if (addr & 0xF) == 0 { ch.cnt } else { 0 }
        } else {
            match addr {
                0x0400_0500 => u32::from(self.cnt),
                0x0400_0504 => u32::from(self.bias),
                0x0400_0508 => {
                    u32::from(self.capture[0].cnt) | (u32::from(self.capture[1].cnt) << 8)
                }
                0x0400_0510 => self.capture[0].dst_addr,
                0x0400_0518 => self.capture[1].dst_addr,
                _ => 0,
            }
        }
    }

    /// Writes an 8-bit SPU I/O register (`0x04000400..0x0400051F`).
    pub fn write8(&mut self, addr: u32, val: u8) {
        if addr < 0x0400_0500 {
            let ch = &mut self.channels[((addr >> 4) & 0xF) as usize];
            match addr & 0xF {
                0x0 => ch.set_cnt((ch.cnt & 0xFFFF_FF00) | u32::from(val)),
                0x1 => ch.set_cnt((ch.cnt & 0xFFFF_00FF) | (u32::from(val) << 8)),
                0x2 => ch.set_cnt((ch.cnt & 0xFF00_FFFF) | (u32::from(val) << 16)),
                0x3 => ch.set_cnt((ch.cnt & 0x00FF_FFFF) | (u32::from(val) << 24)),
                _ => {}
            }
        } else {
            match addr {
                0x0400_0500 => {
                    self.cnt = (self.cnt & 0xBF00) | u16::from(val & 0x7F);
                    self.master_volume = (self.cnt & 0x7F) as u8;
                    if self.master_volume == 127 {
                        self.master_volume += 1;
                    }
                }
                0x0400_0501 => {
                    self.cnt = (self.cnt & 0x007F) | (u16::from(val & 0xBF) << 8);
                }
                0x0400_0508 => self.capture[0].set_cnt(val),
                0x0400_0509 => self.capture[1].set_cnt(val),
                _ => {}
            }
        }
    }

    /// Writes a 16-bit SPU I/O register (`0x04000400..0x0400051F`).
    pub fn write16(&mut self, addr: u32, val: u16) {
        if addr < 0x0400_0500 {
            let ch = &mut self.channels[((addr >> 4) & 0xF) as usize];
            match addr & 0xF {
                0x0 => ch.set_cnt((ch.cnt & 0xFFFF_0000) | u32::from(val)),
                0x2 => ch.set_cnt((ch.cnt & 0x0000_FFFF) | (u32::from(val) << 16)),
                0x8 => {
                    ch.set_timer_reload(u32::from(val));
                    if (addr & 0xF0) == 0x10 {
                        self.capture[0].set_timer_reload(u32::from(val));
                    } else if (addr & 0xF0) == 0x30 {
                        self.capture[1].set_timer_reload(u32::from(val));
                    }
                }
                0xA => ch.set_loop_pos(u32::from(val)),
                0xC => ch.set_length(((ch.length >> 2) & 0xFFFF_0000) | u32::from(val)),
                0xE => ch.set_length(((ch.length >> 2) & 0x0000_FFFF) | (u32::from(val) << 16)),
                _ => {}
            }
        } else {
            match addr {
                0x0400_0500 => {
                    self.cnt = val & 0xBF7F;
                    self.master_volume = (self.cnt & 0x7F) as u8;
                    if self.master_volume == 127 {
                        self.master_volume += 1;
                    }
                }
                0x0400_0504 => self.bias = val & 0x3FF,
                0x0400_0508 => {
                    self.capture[0].set_cnt((val & 0xFF) as u8);
                    self.capture[1].set_cnt((val >> 8) as u8);
                }
                0x0400_0514 => self.capture[0].set_length(u32::from(val)),
                0x0400_051C => self.capture[1].set_length(u32::from(val)),
                _ => {}
            }
        }
    }

    /// Writes a 32-bit SPU I/O register (`0x04000400..0x0400051F`).
    pub fn write32(&mut self, addr: u32, val: u32) {
        if addr < 0x0400_0500 {
            let ch = &mut self.channels[((addr >> 4) & 0xF) as usize];
            match addr & 0xF {
                0x0 => ch.set_cnt(val),
                0x4 => ch.set_src_addr(val),
                0x8 => {
                    ch.set_loop_pos(val >> 16);
                    let tmr = val & 0xFFFF;
                    ch.set_timer_reload(tmr);
                    if (addr & 0xF0) == 0x10 {
                        self.capture[0].set_timer_reload(tmr);
                    } else if (addr & 0xF0) == 0x30 {
                        self.capture[1].set_timer_reload(tmr);
                    }
                }
                0xC => ch.set_length(val),
                _ => {}
            }
        } else {
            match addr {
                0x0400_0500 => {
                    self.cnt = (val & 0xBF7F) as u16;
                    self.master_volume = (self.cnt & 0x7F) as u8;
                    if self.master_volume == 127 {
                        self.master_volume += 1;
                    }
                }
                0x0400_0504 => self.bias = (val & 0x3FF) as u16,
                0x0400_0508 => {
                    self.capture[0].set_cnt((val & 0xFF) as u8);
                    self.capture[1].set_cnt(((val >> 8) & 0xFF) as u8);
                }
                0x0400_0510 => self.capture[0].set_dst_addr(val),
                0x0400_0514 => self.capture[0].set_length(val & 0xFFFF),
                0x0400_0518 => self.capture[1].set_dst_addr(val),
                0x0400_051C => self.capture[1].set_length(val & 0xFFFF),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spu_psg_channel_generates_nonzero_48khz_audio() {
        let mut spu = Spu::new();
        let mut sched = Scheduler::new();
        spu.reset(&mut sched, 0);
        spu.set_power_cnt(1);
        spu.set_bias(0x200);
        spu.write16(0x0400_0500, 0x807F); // master enable + max volume

        // Channel 8: PSG 50% duty, full volume, center pan, start.
        spu.write16(0x0400_0488, 0xFE00); // timer reload
        spu.write32(0x0400_0480, (1 << 31) | (3 << 29) | (3 << 24) | (64 << 16) | 127);

        struct DummySpuBus;
        impl SpuBus for DummySpuBus {
            fn read32(&self, _addr: u32) -> u32 {
                0
            }
            fn write32(&mut self, _addr: u32, _val: u32) {}
        }
        let mut bus = DummySpuBus;
        for _ in 0..546 {
            spu.mix(512, &mut bus, &mut sched, 0);
        }
        // ~1 frame of 48 kHz stereo audio (~800 stereo frames = ~1600 i16 samples).
        assert!(spu.output_samples.len() > 1500);
        assert!(spu.output_samples.iter().any(|&s| s > 1000));
        assert!(spu.output_samples.iter().any(|&s| s < -1000));
    }
}
