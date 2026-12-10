//! Slot-1 cartridge SPI save memory (EEPROM tiny, EEPROM/FRAM, Flash) and IR transceiver.
//!
//! Ported from melonDS `NDSCart/CartRetail.cpp` and `NDSCart/CartRetailIR.cpp` (GPL-3.0-or-later).

/// Cartridge SPI save chip family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveChipKind {
    /// No SPI save memory present.
    None,
    /// 512-byte tiny EEPROM (8-bit address with high/low bank commands).
    EepromTiny,
    /// Standard SPI EEPROM / FRAM (8 KB, 64 KB, or 128 KB).
    Eeprom,
    /// SPI Flash (256 KB, 512 KB, or 1 MB).
    Flash,
}

/// SPI save chip + optional infrared transceiver wrapper (Pokemon HG/SS, B/W, B2/W2).
#[derive(Clone, Debug)]
pub struct CartSave {
    /// Save chip type.
    pub kind: SaveChipKind,
    /// Raw battery-backed save memory bytes.
    pub data: Vec<u8>,
    /// Set whenever save memory has been modified.
    pub dirty: bool,

    // SPI save state.
    pub(crate) pos: u32,
    pub(crate) cmd: u8,
    pub(crate) addr: u32,
    pub(crate) status: u8,
    pub(crate) save_len: u32,

    // Optional IR transceiver wrapper (0 = none, 1 = Walk with Me, 2 = Pokemon).
    pub(crate) ir_version: u8,
    pub(crate) ir_cmd: u8,
    pub(crate) ir_pos: u32,
}

impl Default for CartSave {
    fn default() -> Self {
        Self::new(0, 0, None)
    }
}

impl CartSave {
    /// Creates save memory from a melonDS `SaveMemType` (0..=7; NAND 8..=10 deferred to None)
    /// and optional IR transceiver version (`0`, `1`, or `2`).
    #[must_use]
    pub fn new(save_mem_type: u8, ir_version: u8, initial_data: Option<&[u8]>) -> Self {
        let (kind, len) = match save_mem_type {
            1 => (SaveChipKind::EepromTiny, 512),
            2 => (SaveChipKind::Eeprom, 8 * 1024),
            3 => (SaveChipKind::Eeprom, 64 * 1024),
            4 => (SaveChipKind::Eeprom, 128 * 1024),
            5 => (SaveChipKind::Flash, 256 * 1024),
            6 => (SaveChipKind::Flash, 512 * 1024),
            7 => (SaveChipKind::Flash, 1024 * 1024),
            _ => (SaveChipKind::None, 0),
        };

        let mut data = vec![0xFFu8; len];
        if let Some(src) = initial_data {
            let copy_len = src.len().min(len);
            data[..copy_len].copy_from_slice(&src[..copy_len]);
        }

        Self {
            kind,
            data,
            dirty: false,
            pos: 0,
            cmd: 0,
            addr: 0,
            status: 0,
            save_len: 0,
            ir_version,
            ir_cmd: 0,
            ir_pos: 0,
        }
    }

    /// Resets SPI command/address registers without erasing save memory.
    pub fn reset(&mut self) {
        self.pos = 0;
        self.cmd = 0;
        self.addr = 0;
        self.status = 0;
        self.save_len = 0;
        self.ir_cmd = 0;
        self.ir_pos = 0;
    }

    /// Replaces save RAM contents (e.g. loading a `.sav` file).
    pub fn load_data(&mut self, src: &[u8]) {
        if self.data.is_empty() {
            return;
        }
        let n = src.len().min(self.data.len());
        self.data[..n].copy_from_slice(&src[..n]);
        self.dirty = false;
    }

    /// Asserts SPI chip-select to start a new command sequence.
    pub fn spi_select(&mut self) {
        self.pos = 0;
        self.ir_pos = 0;
    }

    /// Releases SPI chip-select and clears the write-enable latch if bytes were written in this command.
    pub fn spi_release(&mut self) {
        if (self.status & (1 << 1)) != 0 && self.save_len > 0 {
            self.status &= !(1 << 1);
            self.save_len = 0;
        }
    }

    /// Transfers one byte over the cartridge SPI bus.
    pub fn spi_transfer(&mut self, val: u8) -> u8 {
        if self.ir_version != 0 {
            if self.ir_pos == 0 {
                self.ir_cmd = val;
                self.ir_pos += 1;
                return 0;
            }
            let ret = match self.ir_cmd {
                0x00 => self.sram_transfer(val),
                0x08 => 0xAA,
                _ => 0x00,
            };
            self.ir_pos += 1;
            return ret;
        }
        self.sram_transfer(val)
    }

    fn sram_transfer(&mut self, val: u8) -> u8 {
        if self.kind == SaveChipKind::None {
            return 0;
        }

        let mut ret = 0xFF;
        if self.pos == 0 {
            match val {
                0x04 => {
                    self.status &= !(1 << 1);
                    return 0;
                }
                0x06 => {
                    self.status |= 1 << 1;
                    return 0;
                }
                _ => {
                    self.cmd = val;
                    self.addr = 0;
                }
            }
        } else {
            ret = match self.kind {
                SaveChipKind::EepromTiny => self.write_eeprom_tiny(val),
                SaveChipKind::Eeprom => self.write_eeprom(val),
                SaveChipKind::Flash => self.write_flash(val),
                SaveChipKind::None => 0,
            };
        }

        self.pos += 1;
        ret
    }

    fn write_eeprom_tiny(&mut self, val: u8) -> u8 {
        match self.cmd {
            0x01 => {
                if self.pos == 1 {
                    self.status = (self.status & 0x01) | (val & 0x0C);
                }
                0
            }
            0x05 => self.status | 0xF0,
            0x02 | 0x0A => {
                if self.pos < 2 {
                    self.addr = u32::from(val);
                    self.save_len = 0;
                } else {
                    if (self.status & (1 << 1)) != 0 {
                        let off = if self.cmd == 0x0A { 0x100 } else { 0 };
                        let idx = ((self.addr + off) & 0x1FF) as usize;
                        self.data[idx] = val;
                        self.dirty = true;
                        self.save_len += 1;
                    }
                    self.addr = self.addr.wrapping_add(1);
                }
                0
            }
            0x03 | 0x0B => {
                if self.pos < 2 {
                    self.addr = u32::from(val);
                    0
                } else {
                    let off = if self.cmd == 0x0B { 0x100 } else { 0 };
                    let idx = ((self.addr + off) & 0x1FF) as usize;
                    let ret = self.data[idx];
                    self.addr = self.addr.wrapping_add(1);
                    ret
                }
            }
            _ => 0xFF,
        }
    }

    fn write_eeprom(&mut self, val: u8) -> u8 {
        let addr_size = if self.data.len() > 65536 { 3 } else { 2 };
        let mask = (self.data.len() - 1) as u32;
        match self.cmd {
            0x01 => {
                if self.pos == 1 {
                    self.status = (self.status & 0x01) | (val & 0x0C);
                }
                0
            }
            0x05 => self.status,
            0x02 => {
                if self.pos <= addr_size {
                    self.addr = (self.addr << 8) | u32::from(val);
                    self.save_len = 0;
                } else {
                    if (self.status & (1 << 1)) != 0 {
                        let idx = (self.addr & mask) as usize;
                        self.data[idx] = val;
                        self.dirty = true;
                        self.save_len += 1;
                    }
                    self.addr = self.addr.wrapping_add(1);
                }
                0
            }
            0x03 => {
                if self.pos <= addr_size {
                    self.addr = (self.addr << 8) | u32::from(val);
                    0
                } else {
                    let idx = (self.addr & mask) as usize;
                    let ret = self.data[idx];
                    self.addr = self.addr.wrapping_add(1);
                    ret
                }
            }
            _ => 0xFF,
        }
    }

    fn write_flash(&mut self, val: u8) -> u8 {
        let mask = (self.data.len() - 1) as u32;
        match self.cmd {
            0x05 => self.status,
            0x02 => {
                if self.pos <= 3 {
                    self.addr = (self.addr << 8) | u32::from(val);
                    self.save_len = 0;
                } else {
                    if (self.status & (1 << 1)) != 0 {
                        let idx = (self.addr & mask) as usize;
                        self.data[idx] = 0;
                        self.dirty = true;
                        self.save_len += 1;
                    }
                    self.addr = self.addr.wrapping_add(1);
                }
                0
            }
            0x03 => {
                if self.pos <= 3 {
                    self.addr = (self.addr << 8) | u32::from(val);
                    0
                } else {
                    let idx = (self.addr & mask) as usize;
                    let ret = self.data[idx];
                    self.addr = self.addr.wrapping_add(1);
                    ret
                }
            }
            0x0A => {
                if self.pos <= 3 {
                    self.addr = (self.addr << 8) | u32::from(val);
                    self.save_len = 0;
                } else {
                    if (self.status & (1 << 1)) != 0 {
                        let idx = (self.addr & mask) as usize;
                        self.data[idx] = val;
                        self.dirty = true;
                        self.save_len += 1;
                    }
                    self.addr = self.addr.wrapping_add(1);
                }
                0
            }
            0x0B => {
                if self.pos <= 3 {
                    self.addr = (self.addr << 8) | u32::from(val);
                    0
                } else if self.pos == 4 {
                    0
                } else {
                    let idx = (self.addr & mask) as usize;
                    let ret = self.data[idx];
                    self.addr = self.addr.wrapping_add(1);
                    ret
                }
            }
            0xD8 => {
                if self.pos <= 3 {
                    self.addr = (self.addr << 8) | u32::from(val);
                    self.save_len = 0;
                }
                if self.pos == 3 && (self.status & (1 << 1)) != 0 {
                    for _ in 0..0x10000 {
                        let idx = (self.addr & mask) as usize;
                        self.data[idx] = 0;
                        self.addr = self.addr.wrapping_add(1);
                    }
                    self.dirty = true;
                    self.save_len = 0x10000;
                }
                0
            }
            0xDB => {
                if self.pos <= 3 {
                    self.addr = (self.addr << 8) | u32::from(val);
                    self.save_len = 0;
                }
                if self.pos == 3 && (self.status & (1 << 1)) != 0 {
                    for _ in 0..0x100 {
                        let idx = (self.addr & mask) as usize;
                        self.data[idx] = 0;
                        self.addr = self.addr.wrapping_add(1);
                    }
                    self.dirty = true;
                    self.save_len = 0x100;
                }
                0
            }
            _ => 0xFF,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_eeprom_writes_preserve_wren_until_write_release() {
        let mut save = CartSave::new(2, 0, None);

        // First write transaction: WREN -> release -> WRITE 0x11 at 0x0010 -> release.
        save.spi_select();
        save.spi_transfer(0x06);
        save.spi_release();
        save.spi_select();
        for b in [0x02u8, 0x00, 0x10, 0x11] {
            save.spi_transfer(b);
        }
        save.spi_release();
        assert_eq!(save.data[0x10], 0x11);
        assert!(save.dirty);

        // Second write transaction while dirty is still true must keep WREN latched across release.
        save.spi_select();
        save.spi_transfer(0x06);
        save.spi_release();
        save.spi_select();
        for b in [0x02u8, 0x00, 0x11, 0x22] {
            save.spi_transfer(b);
        }
        save.spi_release();
        assert_eq!(save.data[0x11], 0x22);
    }
}
