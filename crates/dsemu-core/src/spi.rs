//! ARM7 SPI bus, generated NTR SPI firmware, power management IC, and touchscreen/mic controller.
//!
//! Ported from melonDS `SPI.cpp` and `SPI_Firmware.cpp` (GPL-3.0-or-later).
//! Microphone input (TSC channel `0x60`) returns centered silence (`0x800`) when idle and
//! deterministic white noise when Blow Mic input is held.

use crate::scheduler::{EventId, Scheduler};

/// Default generated NTR SPI firmware size (128 KB).
pub const DEFAULT_FIRMWARE_LEN: usize = 0x20000;

/// Default MAC address in generated firmware.
pub const DEFAULT_MAC: [u8; 6] = [0x00, 0x09, 0xBF, 0x11, 0x22, 0x33];

/// Marker placed at header offset `0x08..0x0C` for built-in generated firmware.
pub const GENERATED_FIRMWARE_ID: [u8; 4] = *b"DSEM";

const BBINIT: [u8; 0x69] = [
    0x03, 0x17, 0x40, 0x00, 0x1B, 0x6C, 0x48, 0x80, 0x38, 0x00, 0x35, 0x07, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC7, 0xBB, 0x01, 0x24, 0x7F,
    0x5A, 0x01, 0x3F, 0x01, 0x3F, 0x36, 0x1D, 0x00, 0x78, 0x35, 0x55, 0x12, 0x34, 0x1C, 0x00, 0x01,
    0x0E, 0x38, 0x03, 0x70, 0xC5, 0x2A, 0x0A, 0x08, 0x04, 0x01, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFE,
    0xFE, 0xFE, 0xFE, 0xFC, 0xFC, 0xFA, 0xFA, 0xFA, 0xFA, 0xFA, 0xF8, 0xF8, 0xF6, 0x00, 0x12, 0x14,
    0x12, 0x41, 0x23, 0x03, 0x04, 0x70, 0x35, 0x0E, 0x2C, 0x2C, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x0E, 0x00, 0x00, 0x12, 0x28, 0x1C,
];

const RFINIT: [u8; 0x29] = [
    0x31, 0x4C, 0x4F, 0x21, 0x00, 0x10, 0xB0, 0x08, 0xFA, 0x15, 0x26, 0xE6, 0xC1, 0x01, 0x0E, 0x50,
    0x05, 0x00, 0x6D, 0x12, 0x00, 0x00, 0x01, 0xFF, 0x0E, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x06,
    0x06, 0x00, 0x00, 0x00, 0x18, 0x00, 0x02, 0x00, 0x00,
];

const CHANDATA: [u8; 0x3C] = [
    0x1E, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0E, 0x0E, 0x0E, 0x0E, 0x0E, 0x0E, 0x0E, 0x16, 0x26,
    0x1C, 0x1C, 0x1C, 0x1D, 0x1D, 0x1D, 0x1E, 0x1E, 0x1E, 0x1E, 0x1F, 0x1E, 0x1F, 0x18, 0x01, 0x4B,
    0x4B, 0x4B, 0x4B, 0x4C, 0x4C, 0x4C, 0x4C, 0x4C, 0x4C, 0x4C, 0x4D, 0x4D, 0x4D, 0x02, 0x6C, 0x71,
    0x76, 0x5B, 0x40, 0x45, 0x4A, 0x2F, 0x34, 0x39, 0x3E, 0x03, 0x08, 0x14,
];

const INIT_VALS: [u16; 16] = [
    0x0002, 0x0017, 0x0026, 0x1818, 0x0048, 0x4840, 0x0058, 0x0042, 0x0146, 0x8064, 0xE6E6, 0x2443,
    0x000E, 0x0001, 0x0001, 0x0402,
];

/// Nintendo DS CRC-16 (Modbus polynomial `0xA001`), matching `SPI.cpp`.
#[must_use]
pub fn crc16(data: &[u8], mut start: u32) -> u16 {
    const BLARG: [u32; 8] = [0xC0C1, 0xC181, 0xC301, 0xC601, 0xCC01, 0xD801, 0xF001, 0xA001];
    for &b in data {
        start ^= u32::from(b);
        for (j, &poly) in BLARG.iter().enumerate() {
            if (start & 1) != 0 {
                start >>= 1;
                start ^= poly << (7 - j);
            } else {
                start >>= 1;
            }
        }
    }
    (start & 0xFFFF) as u16
}

#[inline]
fn write_u16_le(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

/// System language stored in DS SPI firmware user settings (`0x64` bits `0..=2`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum FirmwareLanguage {
    /// Japanese (`0`).
    Japanese = 0,
    /// English (`1`, default).
    #[default]
    English = 1,
    /// French (`2`).
    French = 2,
    /// German (`3`).
    German = 3,
    /// Italian (`4`).
    Italian = 4,
    /// Spanish (`5`).
    Spanish = 5,
}

impl FirmwareLanguage {
    /// Returns the 3-bit DS firmware language code (`0..=5`).
    #[inline]
    #[must_use]
    pub const fn as_u16(self) -> u16 {
        self as u16
    }
}

/// User profile fields stored in the generated NTR SPI firmware's user settings blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FirmwareProfile {
    /// System language (`0x64` bits `0..=2`).
    pub language: FirmwareLanguage,
    /// Favorite color index (`0..=15` at offset `0x02`).
    pub favorite_color: u8,
    /// Birthday month (`1..=12` at offset `0x03`).
    pub birthday_month: u8,
    /// Birthday day (`1..=31`, clamped to the month's length, at offset `0x04`).
    pub birthday_day: u8,
    /// Player nickname (up to 10 UTF-16 code units at offset `0x06`).
    pub nickname: String,
}

impl Default for FirmwareProfile {
    fn default() -> Self {
        Self {
            language: FirmwareLanguage::English,
            favorite_color: 0,
            birthday_month: 1,
            birthday_day: 1,
            nickname: "dsemu".to_string(),
        }
    }
}

/// SPI flash firmware image (128 KB generated NTR firmware by default).
#[derive(Clone, Debug)]
pub struct Firmware {
    /// Raw firmware bytes (power-of-two length: 128 KB, 256 KB, or 512 KB).
    pub data: Vec<u8>,
    /// Address wrap mask (`data.len() - 1`).
    pub mask: u32,
}

impl Default for Firmware {
    fn default() -> Self {
        Self::new_ntr()
    }
}

impl Firmware {
    /// Generates a clean 128 KB NTR SPI firmware image with default `dsemu` user settings.
    #[must_use]
    pub fn new_ntr() -> Self {
        Self::new_ntr_with_profile(&FirmwareProfile::default())
    }

    /// Generates a clean 128 KB NTR SPI firmware image populated with `profile`.
    #[must_use]
    pub fn new_ntr_with_profile(profile: &FirmwareProfile) -> Self {
        let mut buf = vec![0xFFu8; DEFAULT_FIRMWARE_LEN];
        let mask = (DEFAULT_FIRMWARE_LEN - 1) as u32;

        // Zero header (512 bytes) before populating fields.
        buf[..512].fill(0);

        // Header identification and console type (DS Lite = 0x20, Wifi W006 = 6).
        buf[0x08..0x0C].copy_from_slice(&GENERATED_FIRMWARE_ID);
        buf[0x1D] = 0x20; // DSLite
        write_u16_le(&mut buf, 0x20, ((0x7FE00u32 & mask) >> 3) as u16);

        // Wi-Fi calibration block.
        write_u16_le(&mut buf, 0x2C, 0x0138);
        buf[0x2E] = 0x00;
        buf[0x2F] = 0x06; // W006
        buf[0x30..0x36].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
        buf[0x36..0x3C].copy_from_slice(&DEFAULT_MAC);
        write_u16_le(&mut buf, 0x3C, 0x3FFE);
        buf[0x3E..0x40].copy_from_slice(&[0xFF, 0xFF]);
        buf[0x40] = 0x03; // RFChipType::Type3
        buf[0x41] = 0x94;
        buf[0x42] = 0x29;
        buf[0x43] = 0x02;
        for (i, &v) in INIT_VALS.iter().enumerate() {
            write_u16_le(&mut buf, 0x44 + i * 2, v);
        }
        buf[0x64..0x64 + BBINIT.len()].copy_from_slice(&BBINIT);
        buf[0xCD] = 0x00;
        buf[0xCE..0xCE + RFINIT.len()].copy_from_slice(&RFINIT);
        buf[0xF7] = 0x02; // BBIndicesPerChannel
        buf[0xF8..0xF8 + CHANDATA.len()].copy_from_slice(&CHANDATA);
        buf[0x134..0x134 + 46].fill(0xFF);
        buf[0x2FF] = 0x80;

        // Access points (3 x 256 bytes at user_offset - 0x400).
        let user_off = (0x7FE00u32 & mask) as usize;
        let ap_base = user_off - 0x400;
        for ap_idx in 0..3 {
            let ap = &mut buf[ap_base + ap_idx * 256..ap_base + (ap_idx + 1) * 256];
            ap.fill(0);
            if ap_idx == 0 {
                let ssid = b"dsemuAP";
                ap[0x40..0x40 + ssid.len()].copy_from_slice(ssid);
                ap[0xE7] = 0x00; // Normal
            } else {
                ap[0xE7] = 0xFF; // NotConfigured
            }
            ap[0xEF] = 0x01; // ConnectionConfigured
        }

        let mut fw = Self { data: buf, mask };
        fw.apply_profile(profile);
        fw
    }

    /// Writes `profile` into both 256-byte user settings blocks, reapplies 1:1 touchscreen
    /// calibration, and recomputes all firmware CRC-16 checksums.
    pub fn apply_profile(&mut self, profile: &FirmwareProfile) {
        const MAX_MONTH_DAYS: [u8; 13] = [0, 31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        let color = profile.favorite_color.min(15);
        let month = profile.birthday_month.clamp(1, 12);
        let day = profile.birthday_day.clamp(1, MAX_MONTH_DAYS[usize::from(month)]);
        let utf16: Vec<u16> = profile.nickname.encode_utf16().take(10).collect();

        let user_off = self.user_settings_offset();
        for slot in 0..2 {
            let base = (user_off + slot * 256) & (self.mask as usize);
            if base + 256 <= self.data.len() {
                let ud = &mut self.data[base..base + 256];
                ud.fill(0);
                write_u16_le(ud, 0x00, 5); // Version
                ud[0x02] = color;
                ud[0x03] = month;
                ud[0x04] = day;
                for (i, &ch) in utf16.iter().enumerate() {
                    write_u16_le(ud, 0x06 + i * 2, ch);
                }
                write_u16_le(ud, 0x1A, utf16.len() as u16);
                // Language (bits 0..=2) | Max backlight (3 << 4).
                write_u16_le(ud, 0x64, profile.language.as_u16() | (3 << 4));
            }
        }
        self.apply_touch_calibration();
        self.update_checksums();
    }

    /// Returns the byte offset of the two 256-byte user settings blocks.
    #[inline]
    #[must_use]
    pub fn user_settings_offset(&self) -> usize {
        ((u32::from(read_u16_le(&self.data, 0x20)) << 3) & self.mask) as usize
    }

    /// Sets 1:1 touchscreen calibration in both user data blocks (matching `FirmwareMem::Reset`).
    pub fn apply_touch_calibration(&mut self) {
        let user_off = self.user_settings_offset();
        for slot in 0..2 {
            let base = (user_off + slot * 256) & (self.mask as usize);
            if base + 0x64 <= self.data.len() {
                write_u16_le(&mut self.data, base + 0x58, 0);
                write_u16_le(&mut self.data, base + 0x5A, 0);
                self.data[base + 0x5C] = 0;
                self.data[base + 0x5D] = 0;
                write_u16_le(&mut self.data, base + 0x5E, 255 << 4);
                write_u16_le(&mut self.data, base + 0x60, 191 << 4);
                self.data[base + 0x62] = 255;
                self.data[base + 0x63] = 191;
            }
        }
    }

    /// Recomputes Wi-Fi, access point, and user data CRC-16 checksums.
    pub fn update_checksums(&mut self) {
        let wifi_len = usize::from(read_u16_le(&self.data, 0x2C));
        if 0x2C + wifi_len <= self.data.len() {
            let crc = crc16(&self.data[0x2C..0x2C + wifi_len], 0x0000);
            write_u16_le(&mut self.data, 0x2A, crc);
        }

        let user_off = self.user_settings_offset();
        if user_off >= 0x400 {
            let ap_base = user_off - 0x400;
            for ap_idx in 0..3 {
                let off = (ap_base + ap_idx * 256) & (self.mask as usize);
                if off + 256 <= self.data.len() {
                    let crc = crc16(&self.data[off..off + 0xFE], 0x0000);
                    write_u16_le(&mut self.data, off + 0xFE, crc);
                }
            }
        }

        for slot in 0..2 {
            let off = (user_off + slot * 256) & (self.mask as usize);
            if off + 256 <= self.data.len() {
                let crc = crc16(&self.data[off..off + 0x70], 0xFFFF);
                write_u16_le(&mut self.data, off + 0x72, crc);
            }
        }
    }

    /// Verifies a stored 16-bit CRC against a slice of firmware memory.
    #[must_use]
    pub fn verify_crc16(&self, start: u32, offset: usize, len: usize, crc_offset: usize) -> bool {
        let off = offset & (self.mask as usize);
        let coff = crc_offset & (self.mask as usize);
        let stored = read_u16_le(&self.data, coff);
        let calc = crc16(&self.data[off..off + len], start);
        stored == calc
    }

    /// Returns the effective 256-byte user settings block (matching `GetEffectiveUserData`).
    #[must_use]
    pub fn effective_user_data(&self) -> &[u8] {
        let user_off = self.user_settings_offset();
        let off0 = user_off & (self.mask as usize);
        let off1 = (user_off + 256) & (self.mask as usize);
        let ok0 = self.verify_crc16(0xFFFF, off0, 0x70, off0 + 0x72);
        let ok1 = self.verify_crc16(0xFFFF, off1, 0x70, off1 + 0x72);
        let chosen = if ok0 && ok1 {
            let c0 = read_u16_le(&self.data, off0 + 0x70);
            let c1 = read_u16_le(&self.data, off1 + 0x70);
            if c0 >= c1 { off0 } else { off1 }
        } else if ok1 {
            off1
        } else {
            off0
        };
        &self.data[chosen..chosen + 256]
    }

    /// Returns header values needed for NTR direct boot (`user_settings_off`, `data_gfx_crc`, `gui_wifi_crc`).
    #[must_use]
    pub fn direct_boot_header_fields(&self) -> (u32, u16, u16) {
        let user_off = u32::from(read_u16_le(&self.data, 0x20)) << 3;
        let data_gfx_crc = read_u16_le(&self.data, 0x26);
        let gui_wifi_crc = read_u16_le(&self.data, 0x04);
        (user_off, data_gfx_crc, gui_wifi_crc)
    }
}

/// SPI device 1: Firmware flash memory (`M45PE10` / `M45PE20` / `M45PE40`).
#[derive(Clone, Debug)]
pub struct FirmwareMem {
    /// Underlying SPI flash firmware image.
    pub firmware: Firmware,
    pub(crate) hold: bool,
    pub(crate) data_pos: u32,
    pub(crate) data: u8,
    pub(crate) cur_cmd: u8,
    pub(crate) status_reg: u8,
    pub(crate) addr: u32,
}

impl Default for FirmwareMem {
    fn default() -> Self {
        Self::new(Firmware::new_ntr())
    }
}

impl FirmwareMem {
    /// Creates a firmware SPI device backed by the given firmware image.
    #[must_use]
    pub fn new(firmware: Firmware) -> Self {
        let mut mem = Self {
            firmware,
            hold: false,
            data_pos: 0,
            data: 0,
            cur_cmd: 0,
            status_reg: 0,
            addr: 0,
        };
        mem.reset();
        mem
    }

    /// Resets transfer state, sets 1:1 touchscreen calibration, and refreshes CRCs.
    pub fn reset(&mut self) {
        self.firmware.apply_touch_calibration();
        self.firmware.update_checksums();
        self.hold = false;
        self.cur_cmd = 0;
        self.data_pos = 0;
        self.data = 0;
        self.status_reg = 0;
        self.addr = 0;
    }

    /// Reads the last byte shifted out by firmware SPI.
    #[inline]
    #[must_use]
    pub fn read(&self) -> u8 {
        self.data
    }

    /// Writes a byte to the firmware SPI command/data state machine.
    pub fn write(&mut self, val: u8) {
        if !self.hold {
            self.cur_cmd = val;
            self.hold = true;
            self.data = 0;
            self.data_pos = 1;
            self.addr = 0;

            match self.cur_cmd {
                0x04 => {
                    self.status_reg &= !(1 << 1);
                    self.data = 0;
                }
                0x06 => {
                    self.status_reg |= 1 << 1;
                    self.data = 0;
                }
                _ => {}
            }
            return;
        }

        match self.cur_cmd {
            0x03 => {
                if self.data_pos < 4 {
                    self.addr = (self.addr << 8) | u32::from(val);
                    self.data = 0;
                } else {
                    let idx = (self.addr & self.firmware.mask) as usize;
                    self.data = self.firmware.data[idx];
                    self.addr = self.addr.wrapping_add(1);
                }
                self.data_pos += 1;
            }
            0x05 => {
                self.data = self.status_reg;
            }
            0x0A => {
                if self.data_pos < 4 {
                    self.addr = (self.addr << 8) | u32::from(val);
                    self.data = 0;
                } else {
                    let idx = (self.addr & self.firmware.mask) as usize;
                    self.firmware.data[idx] = val;
                    self.data = val;
                    self.addr = self.addr.wrapping_add(1);
                }
                self.data_pos += 1;
            }
            0x9F => {
                self.data = match self.data_pos {
                    1 => 0x20,
                    2 => 0x40,
                    3 => 0x12,
                    _ => 0,
                };
                self.data_pos += 1;
            }
            _ => {
                self.data = 0xFF;
            }
        }
    }

    /// Releases chip-select and ends the current firmware SPI command.
    pub fn release(&mut self) {
        self.hold = false;
        self.data_pos = 0;
        self.cur_cmd = 0;
    }
}

/// SPI device 0: Power Management IC.
#[derive(Clone, Debug)]
pub struct PowerMan {
    pub(crate) hold: bool,
    pub(crate) data_pos: u32,
    pub(crate) data: u8,
    pub(crate) index: u8,
    pub(crate) registers: [u8; 8],
    pub(crate) reg_masks: [u8; 8],
    /// Set to true if software requests power-off (`reg 0` bit 6).
    pub power_off_requested: bool,
}

impl Default for PowerMan {
    fn default() -> Self {
        let mut pm = Self {
            hold: false,
            data_pos: 0,
            data: 0,
            index: 0,
            registers: [0; 8],
            reg_masks: [0; 8],
            power_off_requested: false,
        };
        pm.reset();
        pm
    }
}

impl PowerMan {
    /// Resets PowerMan registers to NTR power-on defaults.
    pub fn reset(&mut self) {
        self.hold = false;
        self.data_pos = 0;
        self.index = 0;
        self.data = 0;
        self.registers = [0; 8];
        self.reg_masks = [0; 8];
        self.registers[4] = 0x40;
        self.reg_masks[0] = 0x7F;
        self.reg_masks[1] = 0x00;
        self.reg_masks[2] = 0x01;
        self.reg_masks[3] = 0x03;
        self.reg_masks[4] = 0x0F;
        self.power_off_requested = false;
    }

    /// Reads the last PowerMan SPI response byte.
    #[inline]
    #[must_use]
    pub fn read(&self) -> u8 {
        self.data
    }

    /// Writes a command or data byte to the PowerMan IC.
    pub fn write(&mut self, val: u8) {
        if !self.hold {
            self.index = val;
            self.hold = true;
            self.data = 0;
            self.data_pos = 1;
            return;
        }

        if self.data_pos == 1 {
            let reg_id = usize::from(self.index & 0x07);
            if (self.index & 0x80) != 0 {
                self.data = self.registers[reg_id];
            } else {
                self.registers[reg_id] = (self.registers[reg_id] & !self.reg_masks[reg_id])
                    | (val & self.reg_masks[reg_id]);
                if reg_id == 0 && (val & 0x40) != 0 {
                    self.power_off_requested = true;
                }
            }
        } else {
            self.data = 0;
        }
    }

    /// Releases chip-select on the PowerMan IC.
    pub fn release(&mut self) {
        self.hold = false;
        self.data_pos = 0;
    }
}

/// SPI device 2: Touchscreen controller and microphone ADC.
#[derive(Clone, Debug)]
pub struct Tsc {
    pub(crate) hold: bool,
    pub(crate) data_pos: u32,
    pub(crate) data: u8,
    pub(crate) control_byte: u8,
    pub(crate) conv_result: u16,
    pub(crate) touch_x: u16,
    pub(crate) touch_y: u16,
    pub(crate) mic_blow: bool,
    pub(crate) mic_lfsr: u32,
}

impl Default for Tsc {
    fn default() -> Self {
        Self {
            hold: false,
            data_pos: 0,
            data: 0,
            control_byte: 0,
            conv_result: 0,
            touch_x: 0,
            touch_y: 0xFFF,
            mic_blow: false,
            mic_lfsr: Self::DEFAULT_MIC_LFSR,
        }
    }
}

impl Tsc {
    /// Deterministic initial xorshift32 seed for synthetic Blow Mic white noise.
    pub const DEFAULT_MIC_LFSR: u32 = 0x6D2B_79F5;

    /// Resets touchscreen controller state with stylus released and microphone idle.
    pub fn reset(&mut self) {
        self.hold = false;
        self.data_pos = 0;
        self.control_byte = 0;
        self.data = 0;
        self.conv_result = 0;
        self.touch_x = 0;
        self.touch_y = 0xFFF;
        self.mic_blow = false;
        self.mic_lfsr = Self::DEFAULT_MIC_LFSR;
    }

    /// Enables or disables synthetic deterministic Blow Mic noise on TSC channel `0x60`.
    pub fn set_mic_blow(&mut self, blowing: bool) {
        self.mic_blow = blowing;
    }

    /// Returns whether synthetic Blow Mic noise is currently held.
    #[inline]
    #[must_use]
    pub fn mic_blow(&self) -> bool {
        self.mic_blow
    }

    /// Produces the next deterministic 12-bit microphone ADC sample when blowing into the mic.
    fn next_mic_noise(&mut self) -> u16 {
        let mut x = if self.mic_lfsr == 0 { Self::DEFAULT_MIC_LFSR } else { self.mic_lfsr };
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.mic_lfsr = x;
        // Scale signed 16-bit white noise to ~75% amplitude centered at 0x800 (0x200..=0xE00),
        // giving strong zero-crossings and peak-to-peak swing without rail saturation.
        let raw = (x >> 16) as i16;
        let sample = raw - (raw / 4);
        ((sample as u16) ^ 0x8000) >> 4
    }

    /// Updates touchscreen coordinates (`y == 0xFFF` means released).
    /// Returns `true` if screen is currently touched (`EXTKEYIN` pen-down bit should be cleared).
    pub fn set_touch_coords(&mut self, x: u16, y: u16) -> bool {
        if y == 0xFFF {
            self.touch_x = x;
            self.touch_y = 0xFFF;
            return false;
        }
        self.touch_x = x << 4;
        self.touch_y = y << 4;
        true
    }

    /// Reads the last byte shifted out by the TSC.
    #[inline]
    #[must_use]
    pub fn read(&self) -> u8 {
        self.data
    }

    /// Writes a TSC control or dummy byte.
    pub fn write(&mut self, val: u8) {
        self.data = match self.data_pos {
            1 => ((self.conv_result >> 5) & 0x7F) as u8,
            2 => ((self.conv_result << 3) & 0xFF) as u8,
            _ => 0,
        };

        if (val & 0x80) != 0 {
            self.control_byte = val;
            self.data_pos = 1;

            self.conv_result = match self.control_byte & 0x70 {
                0x10 => self.touch_y,
                0x50 => self.touch_x,
                // Microphone ADC: centered silence (0x800) when idle, deterministic white noise when blowing.
                0x60 => {
                    if self.mic_blow {
                        self.next_mic_noise()
                    } else {
                        0x0800
                    }
                }
                _ => 0x0FFF,
            };

            if (self.control_byte & 0x08) != 0 {
                self.conv_result &= 0x0FF0;
            }
        } else {
            self.data_pos += 1;
        }
    }

    /// Releases chip-select on the touchscreen controller.
    pub fn release(&mut self) {
        self.hold = false;
        self.data_pos = 0;
    }
}

/// ARM7 SPI host controller (`SPICNT` at `0x040001C0`, `SPIDATA` at `0x040001C2`).
#[derive(Clone, Debug, Default)]
pub struct SpiHost {
    pub(crate) cnt: u16,
    /// Power management IC (SPI device 0).
    pub power_man: PowerMan,
    /// SPI flash firmware (SPI device 1).
    pub firmware_mem: FirmwareMem,
    /// Touchscreen controller (SPI device 2).
    pub tsc: Tsc,
}

impl SpiHost {
    /// Creates a new ARM7 SPI host with the given firmware image.
    #[must_use]
    pub fn new(firmware: Firmware) -> Self {
        let mut host = Self {
            cnt: 0,
            power_man: PowerMan::default(),
            firmware_mem: FirmwareMem::new(firmware),
            tsc: Tsc::default(),
        };
        host.reset();
        host
    }

    /// Resets SPI host and all attached devices.
    pub fn reset(&mut self) {
        self.cnt = 0;
        self.power_man.reset();
        self.firmware_mem.reset();
        self.tsc.reset();
    }

    /// Reads `SPICNT` (`0x040001C0`).
    #[inline]
    #[must_use]
    pub fn read_cnt(&self) -> u16 {
        self.cnt
    }

    /// Writes `SPICNT` (`0x040001C0`).
    pub fn write_cnt(&mut self, val: u16) {
        if (self.cnt & (1 << 15)) != 0 && (val & (1 << 15)) == 0 {
            let dev = (self.cnt >> 8) & 0x3;
            self.release_device(dev);
        }
        self.cnt = (self.cnt & 0x0080) | (val & 0xCF03);
    }

    /// Reads `SPIDATA` (`0x040001C2`).
    #[inline]
    #[must_use]
    pub fn read_data(&self) -> u8 {
        if (self.cnt & (1 << 15)) == 0 || (self.cnt & (1 << 7)) != 0 {
            return 0;
        }
        match (self.cnt >> 8) & 0x3 {
            0 => self.power_man.read(),
            1 => self.firmware_mem.read(),
            2 => self.tsc.read(),
            _ => 0,
        }
    }

    /// Writes a byte to the selected SPI device and schedules `EventId::SpiTransfer`.
    /// Returns the scheduled completion timestamp if scheduled.
    pub fn write_data(&mut self, val: u8, sched: &mut Scheduler, now: u64) -> Option<u64> {
        if (self.cnt & (1 << 15)) == 0 || (self.cnt & (1 << 7)) != 0 {
            return None;
        }

        self.cnt |= 1 << 7;
        let dev = (self.cnt >> 8) & 0x3;
        let release = (self.cnt & (1 << 11)) == 0;
        match dev {
            0 => {
                self.power_man.write(val);
                if release {
                    self.power_man.release();
                }
            }
            1 => {
                self.firmware_mem.write(val);
                if release {
                    self.firmware_mem.release();
                }
            }
            2 => {
                self.tsc.write(val);
                if release {
                    self.tsc.release();
                }
            }
            _ => {}
        }

        let delay = 8 * (8 << (self.cnt & 0x3));
        sched.schedule(EventId::SpiTransfer, false, now, delay, 0, 0)
    }

    /// Called when `EventId::SpiTransfer` fires. Returns `true` if ARM7 `IRQ_SPI` (bit 23) should fire.
    pub fn transfer_done(&mut self) -> bool {
        self.cnt &= !(1 << 7);
        (self.cnt & (1 << 14)) != 0
    }

    fn release_device(&mut self, dev: u16) {
        match dev {
            0 => self.power_man.release(),
            1 => self.firmware_mem.release(),
            2 => self.tsc.release(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_firmware_has_valid_crcs_and_reads_via_spi() {
        let fw = Firmware::new_ntr();
        let mask = fw.mask as usize;
        let wifi_len = usize::from(read_u16_le(&fw.data, 0x2C));
        assert!(fw.verify_crc16(0x0000, 0x2C, wifi_len, 0x2A));
        assert!(fw.verify_crc16(0x0000, 0x7FA00 & mask, 0xFE, 0x7FAFE & mask));
        assert!(fw.verify_crc16(0x0000, 0x7FB00 & mask, 0xFE, 0x7FBFE & mask));
        assert!(fw.verify_crc16(0x0000, 0x7FC00 & mask, 0xFE, 0x7FCFE & mask));
        assert!(fw.verify_crc16(0xFFFF, 0x7FE00 & mask, 0x70, 0x7FE72 & mask));
        assert!(fw.verify_crc16(0xFFFF, 0x7FF00 & mask, 0x70, 0x7FF72 & mask));

        let mut spi = SpiHost::new(fw);
        let mut sched = Scheduler::new();
        // Select firmware (dev 1), enable (bit 15), hold CS (bit 11).
        spi.write_cnt(0x8900);
        // Send READ command (0x03) + 24-bit address 0x000008 ("DSEM").
        for b in [0x03u8, 0x00, 0x00, 0x08] {
            spi.write_data(b, &mut sched, 0);
            spi.transfer_done();
        }
        let mut out = [0u8; 4];
        for slot in &mut out {
            spi.write_data(0, &mut sched, 0);
            spi.transfer_done();
            *slot = spi.read_data();
        }
        assert_eq!(&out, b"DSEM");
    }

    #[test]
    fn tsc_returns_touch_and_silent_mic() {
        let mut spi = SpiHost::default();
        let mut sched = Scheduler::new();
        assert!(spi.tsc.set_touch_coords(128, 96));
        // Select TSC (dev 2), enable (bit 15), hold CS (bit 11).
        spi.write_cnt(0x8A00);
        // Command 0xD0 -> channel 0x50 (TouchX = 128 << 4 = 0x800).
        spi.write_data(0xD0, &mut sched, 0);
        spi.transfer_done();
        spi.write_data(0x00, &mut sched, 0);
        spi.transfer_done();
        let hi = spi.read_data();
        spi.write_data(0x00, &mut sched, 0);
        spi.transfer_done();
        let lo = spi.read_data();
        let adc = ((u16::from(hi) << 5) | (u16::from(lo) >> 3)) & 0x0FFF;
        assert_eq!(adc, 128 << 4);

        // Command 0xE0 -> channel 0x60 (silent mic = 0x800 when idle).
        spi.write_data(0xE0, &mut sched, 0);
        spi.transfer_done();
        spi.write_data(0x00, &mut sched, 0);
        spi.transfer_done();
        let mhi = spi.read_data();
        spi.write_data(0x00, &mut sched, 0);
        spi.transfer_done();
        let mlo = spi.read_data();
        let mic = ((u16::from(mhi) << 5) | (u16::from(mlo) >> 3)) & 0x0FFF;
        assert_eq!(mic, 0x0800);
    }

    #[test]
    fn tsc_blow_mic_generates_deterministic_noise_centered_around_silence() {
        let read_mic = |spi: &mut SpiHost, sched: &mut Scheduler, cmd: u8| -> u16 {
            spi.write_data(cmd, sched, 0);
            spi.transfer_done();
            spi.write_data(0x00, sched, 0);
            spi.transfer_done();
            let hi = spi.read_data();
            spi.write_data(0x00, sched, 0);
            spi.transfer_done();
            let lo = spi.read_data();
            ((u16::from(hi) << 5) | (u16::from(lo) >> 3)) & 0x0FFF
        };

        let mut spi_a = SpiHost::default();
        let mut spi_b = SpiHost::default();
        let mut sched = Scheduler::new();
        spi_a.write_cnt(0x8A00);
        spi_b.write_cnt(0x8A00);
        spi_a.tsc.set_mic_blow(true);
        spi_b.tsc.set_mic_blow(true);

        let mut min_v = u16::MAX;
        let mut max_v = 0u16;
        let mut below_mid = 0u32;
        let mut above_mid = 0u32;
        for _ in 0..64 {
            let a = read_mic(&mut spi_a, &mut sched, 0xE0);
            let b = read_mic(&mut spi_b, &mut sched, 0xE0);
            assert_eq!(a, b, "blow mic noise must be deterministic");
            assert!((0x200..=0xE00).contains(&a), "sample {a:#x} out of expected range");
            min_v = min_v.min(a);
            max_v = max_v.max(a);
            if a < 0x800 {
                below_mid += 1;
            } else if a > 0x800 {
                above_mid += 1;
            }
        }
        assert!(max_v - min_v > 0x800, "noise swing too small: {min_v:#x}..={max_v:#x}");
        assert!(
            below_mid > 10 && above_mid > 10,
            "noise must cross center: {below_mid}/{above_mid}"
        );

        // 8-bit conversion mode (bit 3 set: 0xE8) clears the low 4 bits.
        let sample_8bit = read_mic(&mut spi_a, &mut sched, 0xE8);
        assert_eq!(sample_8bit & 0x000F, 0);

        // Releasing Blow Mic immediately returns centered silence (0x800).
        spi_a.tsc.set_mic_blow(false);
        assert_eq!(read_mic(&mut spi_a, &mut sched, 0xE0), 0x0800);
    }

    #[test]
    fn firmware_profile_encodes_language_color_birthday_and_nickname_with_valid_crcs() {
        let profile = FirmwareProfile {
            language: FirmwareLanguage::French,
            favorite_color: 11, // Blue
            birthday_month: 2,
            birthday_day: 31, // Clamps to 29
            nickname: "PlayerOneLong".to_string(),
        };
        let fw = Firmware::new_ntr_with_profile(&profile);
        let mask = fw.mask as usize;
        assert!(fw.verify_crc16(0xFFFF, 0x7FE00 & mask, 0x70, 0x7FE72 & mask));
        assert!(fw.verify_crc16(0xFFFF, 0x7FF00 & mask, 0x70, 0x7FF72 & mask));

        let ud = fw.effective_user_data();
        assert_eq!(read_u16_le(ud, 0x00), 5);
        assert_eq!(ud[0x02], 11);
        assert_eq!(ud[0x03], 2);
        assert_eq!(ud[0x04], 29);
        assert_eq!(read_u16_le(ud, 0x1A), 10);
        let decoded: Vec<u16> = (0..10).map(|i| read_u16_le(ud, 0x06 + i * 2)).collect();
        assert_eq!(String::from_utf16(&decoded).unwrap(), "PlayerOneL");
        assert_eq!(read_u16_le(ud, 0x64), FirmwareLanguage::French.as_u16() | (3 << 4));
    }
}
