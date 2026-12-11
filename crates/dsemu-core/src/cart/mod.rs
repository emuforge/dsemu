//! Nintendo DS Slot-1 cartridge interface, ROM header, KEY1/KEY2 crypto, and transfers.
//!
//! Ported from melonDS `NDSCart.cpp`, `NDSCart/CartCommon.cpp`, `NDSCart/CartRetail.cpp`,
//! `NDSCart/CartRetailIR.cpp`, and `ROMList.cpp` (GPL-3.0-or-later).

pub mod rom_list;
pub mod save;

use crate::scheduler::{EventId, Scheduler};
use save::CartSave;

/// Scheduler `func_id` for receiving a ROM data word.
pub const ROM_XFER_RECEIVE: u32 = 0;
/// Scheduler `func_id` for transmitting a ROM data word (`WR=1`).
pub const ROM_XFER_SEND: u32 = 1;
/// Scheduler `func_id` for completing a ROM command transfer.
pub const ROM_XFER_END: u32 = 2;

/// Parsed Nintendo DS ROM header (`0x000..0x200`).
#[derive(Clone, Debug, Default)]
pub struct NdsHeader {
    /// 12-byte ASCII game title (`0x000..0x00C`).
    pub game_title: [u8; 12],
    /// 4-byte ASCII game code (`0x00C..0x010`).
    pub game_code: [u8; 4],
    /// 2-byte ASCII maker code (`0x010..0x012`).
    pub maker_code: [u8; 2],
    /// Console unit code (`0x00` = NTR, `0x02` = NTR+TWL, `0x03` = TWL).
    pub unit_code: u8,
    /// KEY2 encryption seed select (`0x013`).
    pub encryption_seed: u8,
    /// Cartridge capacity shift (`128 KB << device_capacity`, `0x014`).
    pub device_capacity: u8,
    /// Region code (`0x01D`).
    pub nds_region: u8,
    /// ROM revision byte (`0x01E`).
    pub rom_version: u8,
    /// Autostart flags (`0x01F`).
    pub autostart: u8,
    /// ARM9 binary offset in ROM (`0x020`).
    pub arm9_rom_offset: u32,
    /// ARM9 entry point address (`0x024`).
    pub arm9_entry_address: u32,
    /// ARM9 RAM load address (`0x028`).
    pub arm9_ram_address: u32,
    /// ARM9 binary size in bytes (`0x02C`).
    pub arm9_size: u32,
    /// ARM7 binary offset in ROM (`0x030`).
    pub arm7_rom_offset: u32,
    /// ARM7 entry point address (`0x034`).
    pub arm7_entry_address: u32,
    /// ARM7 RAM load address (`0x038`).
    pub arm7_ram_address: u32,
    /// ARM7 binary size in bytes (`0x03C`).
    pub arm7_size: u32,
    /// Normal-mode `ROMCTRL` timing word (`0x060`).
    pub normal_card_control: u32,
    /// Secure-area `ROMCTRL` timing word (`0x064`).
    pub secure_card_control: u32,
    /// CRC-16 of the 2 KB secure area (`0x06C`).
    pub secure_area_crc: u16,
    /// Total header size in bytes (`0x084`).
    pub header_size: u32,
    /// CRC-16 of header bytes `0x000..0x15E` (`0x15E`).
    pub header_crc: u16,
    /// DSi modcrypt/region start offset (`0x092`).
    pub dsi_region_start: u16,
    /// DSi region mask (`0x1BF`).
    pub dsi_region_mask: u32,
}

impl NdsHeader {
    /// Parses a DS header from at least `0x200` bytes.
    #[must_use]
    pub fn parse(rom: &[u8]) -> Option<Self> {
        if rom.len() < 0x200 {
            return None;
        }
        let u16_at = |off: usize| u16::from_le_bytes([rom[off], rom[off + 1]]);
        let u32_at =
            |off: usize| u32::from_le_bytes([rom[off], rom[off + 1], rom[off + 2], rom[off + 3]]);

        let mut game_title = [0u8; 12];
        game_title.copy_from_slice(&rom[0x00..0x0C]);
        let mut game_code = [0u8; 4];
        game_code.copy_from_slice(&rom[0x0C..0x10]);
        let mut maker_code = [0u8; 2];
        maker_code.copy_from_slice(&rom[0x10..0x12]);

        Some(Self {
            game_title,
            game_code,
            maker_code,
            unit_code: rom[0x12],
            encryption_seed: rom[0x13],
            device_capacity: rom[0x14],
            nds_region: rom[0x1D],
            rom_version: rom[0x1E],
            autostart: rom[0x1F],
            arm9_rom_offset: u32_at(0x20),
            arm9_entry_address: u32_at(0x24),
            arm9_ram_address: u32_at(0x28),
            arm9_size: u32_at(0x2C),
            arm7_rom_offset: u32_at(0x30),
            arm7_entry_address: u32_at(0x34),
            arm7_ram_address: u32_at(0x38),
            arm7_size: u32_at(0x3C),
            normal_card_control: u32_at(0x60),
            secure_card_control: u32_at(0x64),
            secure_area_crc: u16_at(0x6C),
            header_size: u32_at(0x84),
            header_crc: u16_at(0x15E),
            dsi_region_start: u16_at(0x92),
            dsi_region_mask: u32_at(0x1B0),
        })
    }

    /// Returns the 4-byte game code as a little-endian `u32`.
    #[inline]
    #[must_use]
    pub fn game_code_u32(&self) -> u32 {
        u32::from_le_bytes(self.game_code)
    }

    /// Returns `true` if the header has DSi flags set (`unit_code & 0x02`).
    #[inline]
    #[must_use]
    pub fn is_dsi(&self) -> bool {
        (self.unit_code & 0x02) != 0
    }

    /// Matches melonDS `NDSHeader::IsHomebrew()`.
    #[inline]
    #[must_use]
    pub fn is_homebrew(&self) -> bool {
        self.arm9_rom_offset < 0x4000 || self.game_code_u32() == 0x2323_2323
    }

    /// Basic structural validation matching melonDS `ValidateROM`.
    #[must_use]
    pub fn validate(&self, rom_len: u32) -> bool {
        if self.arm9_rom_offset < 0x200
            || self.arm9_rom_offset.saturating_add(self.arm9_size) > rom_len
        {
            return false;
        }
        if self.arm7_rom_offset < 0x200
            || self.arm7_rom_offset.saturating_add(self.arm7_size) > rom_len
        {
            return false;
        }
        true
    }
}

/// Action returned by Slot-1 register writes / event callbacks for the bus to dispatch.
#[derive(Clone, Copy, Debug, Default)]
pub struct CartAction {
    /// Earliest scheduled event timestamp, if any.
    pub scheduled_ts: Option<u64>,
    /// Raise transfer-complete IRQ (bit 19) on this CPU (`0` = ARM9, `1` = ARM7).
    pub transfer_irq_cpu: Option<usize>,
    /// Trigger Slot-1 DMA check on this CPU (`0` = ARM9 mode 5, `1` = ARM7 mode 0x12).
    pub dma_cpu: Option<usize>,
}

/// Loaded Nintendo DS cartridge (ROM + SPI save chip).
#[derive(Clone, Debug)]
pub struct Cartridge {
    /// Power-of-two padded ROM bytes.
    pub rom: Vec<u8>,
    /// ROM address wrap mask (`rom.len() - 1`).
    pub rom_mask: u32,
    /// Cartridge chip ID returned by `0x90`/`0x10`/`0xB8`.
    pub chip_id: u32,
    /// Parsed 512-byte DS cartridge header.
    pub header: NdsHeader,
    pub(crate) is_dsi: bool,
    pub(crate) dsi_mode: bool,
    pub(crate) dsi_base: u32,
    pub(crate) lenient_addressing: bool,
    pub(crate) reset_state: bool,
    pub(crate) cmd_enc_mode: u32,
    pub(crate) data_enc_mode: u32,
    pub(crate) rom_cmd: [u8; 8],
    pub(crate) rom_addr: u32,
    /// SPI save chip and optional IR transceiver.
    pub save: CartSave,
}

impl Cartridge {
    /// Parses raw `.nds` bytes and constructs a retail/homebrew cartridge.
    #[must_use]
    pub fn from_rom(raw: &[u8], initial_save: Option<&[u8]>) -> Option<Self> {
        if raw.len() < 0x1000 || raw.len() > 512 * 1024 * 1024 {
            return None;
        }
        let padded_len = raw.len().next_power_of_two().max(0x1000);
        let mut rom = vec![0xFFu8; padded_len];
        rom[..raw.len()].copy_from_slice(raw);

        let header = NdsHeader::parse(&rom)?;
        if !header.validate(padded_len as u32) {
            return None;
        }

        let mut dsi = header.is_dsi();
        let mut bad_dsi = false;
        if dsi && header.dsi_region_mask == 0 {
            bad_dsi = true;
            dsi = false;
        }

        let game_code = header.game_code_u32();
        let homebrew = header.is_homebrew();
        let save_mem_type =
            rom_list::lookup_save_type(game_code).unwrap_or(if homebrew { 0 } else { 2 });

        let cart_rom_size = padded_len as u32;
        let mut chip_id = 0x0000_00C2u32;
        if (1024 * 1024..=128 * 1024 * 1024).contains(&cart_rom_size) {
            chip_id |= ((cart_rom_size >> 20) - 1) << 8;
        } else {
            chip_id |= 0x100u32.wrapping_sub(cart_rom_size >> 28) << 8;
        }
        if (8..=10).contains(&save_mem_type) {
            chip_id |= 0x0800_0000;
        }
        if dsi {
            chip_id |= 0x4000_0000;
        }

        let ir_version = if (game_code & 0xFF) as u8 == b'I' {
            if (((game_code >> 8) & 0xFF) as u8) < b'P' { 1 } else { 2 }
        } else {
            0
        };

        let is_dsi = header.is_dsi() && !bad_dsi;
        let dsi_base = u32::from(header.dsi_region_start) << 19;
        let save =
            CartSave::new(if homebrew { 0 } else { save_mem_type }, ir_version, initial_save);

        Some(Self {
            rom,
            rom_mask: cart_rom_size - 1,
            chip_id,
            header,
            is_dsi,
            dsi_mode: false,
            dsi_base,
            lenient_addressing: homebrew,
            reset_state: true,
            cmd_enc_mode: 0,
            data_enc_mode: 0,
            rom_cmd: [0; 8],
            rom_addr: 0,
            save,
        })
    }

    /// Resets cartridge state and save chip SPI state.
    pub fn reset(&mut self) {
        self.reset_state = false;
        self.set_reset_state(true);
        self.save.reset();
    }

    /// Configures KEY2 command/data mode for direct boot.
    pub fn setup_direct_boot(&mut self) {
        self.cmd_enc_mode = 2;
        self.data_enc_mode = 2;
        self.dsi_mode = false;
    }

    /// Updates the cartridge `/RES` line state.
    pub fn set_reset_state(&mut self, reset: bool) {
        if reset == self.reset_state {
            return;
        }
        self.cmd_enc_mode = 0;
        self.data_enc_mode = 0;
        self.dsi_mode = false;
        self.rom_cmd = [0; 8];
        self.rom_addr = 0;
        self.reset_state = reset;
    }

    fn rom_read32(&mut self) -> u32 {
        let addr_hi = self.rom_addr & self.rom_mask & !0xFFF;
        let mut addr_lo = self.rom_addr & 0xFFF;
        let ret = if (addr_lo & 3) != 0 {
            let b0 = u32::from(self.rom[(addr_hi | addr_lo) as usize]);
            addr_lo = (addr_lo + 1) & 0xFFF;
            let b1 = u32::from(self.rom[(addr_hi | addr_lo) as usize]);
            addr_lo = (addr_lo + 1) & 0xFFF;
            let b2 = u32::from(self.rom[(addr_hi | addr_lo) as usize]);
            addr_lo = (addr_lo + 1) & 0xFFF;
            let b3 = u32::from(self.rom[(addr_hi | addr_lo) as usize]);
            addr_lo = (addr_lo + 1) & 0xFFF;
            b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
        } else {
            let idx = (addr_hi | addr_lo) as usize;
            let val = u32::from_le_bytes([
                self.rom[idx],
                self.rom[idx + 1],
                self.rom[idx + 2],
                self.rom[idx + 3],
            ]);
            addr_lo = (addr_lo + 4) & 0xFFF;
            val
        };
        self.rom_addr = addr_hi | addr_lo;
        ret
    }

    fn rom_command_start(&mut self, key1: &mut Key1State, cmd: &[u8; 8]) {
        if self.reset_state {
            return;
        }
        match self.cmd_enc_mode {
            0 => {
                self.rom_cmd = *cmd;
                match self.rom_cmd[0] {
                    0x00 => {
                        self.rom_addr = ((u32::from(self.rom_cmd[1]) << 24)
                            | (u32::from(self.rom_cmd[2]) << 16)
                            | (u32::from(self.rom_cmd[3]) << 8)
                            | u32::from(self.rom_cmd[4]))
                            & 0xFFF;
                    }
                    0x3C => {
                        self.cmd_enc_mode = 1;
                        let id = self.header.game_code_u32();
                        key1.init_keycode(id, 2, 2);
                        self.dsi_mode = false;
                    }
                    0x3D if self.is_dsi => {
                        self.cmd_enc_mode = 1;
                        let id = self.header.game_code_u32();
                        key1.init_keycode(id, 1, 2);
                        self.dsi_mode = true;
                    }
                    _ => {}
                }
            }
            1 => {
                let mut words = [
                    u32::from_be_bytes([cmd[4], cmd[5], cmd[6], cmd[7]]),
                    u32::from_be_bytes([cmd[0], cmd[1], cmd[2], cmd[3]]),
                ];
                key1.decrypt(&mut words);
                let hi = words[1].to_be_bytes();
                let lo = words[0].to_be_bytes();
                self.rom_cmd[..4].copy_from_slice(&hi);
                self.rom_cmd[4..8].copy_from_slice(&lo);

                match self.rom_cmd[0] & 0xF0 {
                    0x40 => self.data_enc_mode = 2,
                    0x20 => {
                        self.rom_addr = u32::from(self.rom_cmd[2] & 0xF0) << 8;
                        if self.dsi_mode {
                            self.rom_addr =
                                self.rom_addr.wrapping_sub(0x1000).wrapping_add(self.dsi_base);
                        }
                    }
                    0xA0 => self.cmd_enc_mode = 2,
                    _ => {}
                }
            }
            2 => {
                self.rom_cmd = *cmd;
                if self.rom_cmd[0] == 0xB7 {
                    self.rom_addr = ((u32::from(self.rom_cmd[1]) << 24)
                        | (u32::from(self.rom_cmd[2]) << 16)
                        | (u32::from(self.rom_cmd[3]) << 8)
                        | u32::from(self.rom_cmd[4]))
                        & self.rom_mask;
                    if !self.lenient_addressing {
                        if self.rom_addr < 0x8000 {
                            self.rom_addr = 0x8000 + (self.rom_addr & 0x1FF);
                        }
                        if self.is_dsi
                            && self.rom_addr >= self.dsi_base
                            && (!self.dsi_mode || self.rom_addr < self.dsi_base + 0x3000)
                        {
                            self.rom_addr = 0x8000 + (self.rom_addr & 0x1FF);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn rom_command_receive(&mut self) -> u32 {
        if self.reset_state {
            return 0;
        }
        match self.cmd_enc_mode {
            0 => match self.rom_cmd[0] {
                0x9F => 0xFFFF_FFFF,
                0x00 => self.rom_read32(),
                0x90 => self.chip_id,
                _ => 0,
            },
            1 => match self.rom_cmd[0] & 0xF0 {
                0x10 => self.chip_id,
                0x20 => self.rom_read32(),
                _ => 0,
            },
            2 => match self.rom_cmd[0] {
                0xB7 => self.rom_read32(),
                0xB8 => self.chip_id,
                _ => 0,
            },
            _ => 0,
        }
    }
}

/// Blowfish KEY1 cipher state for secure-area encryption/decryption.
#[derive(Clone, Debug)]
pub struct Key1State {
    pub(crate) key_buf: Box<[u32; 0x412]>,
    pub(crate) base_key_table: Box<[u32; 0x412]>,
}

impl Default for Key1State {
    fn default() -> Self {
        Self { key_buf: Box::new([0u32; 0x412]), base_key_table: Box::new([0u32; 0x412]) }
    }
}

impl Key1State {
    /// Loads the 0x1048-byte Blowfish key table from ARM7 BIOS (`0x0030..0x1078`).
    /// For FreeBIOS, this region is all zeros (matching melonDS behavior).
    pub fn load_from_bios7(&mut self, bios7: &[u8]) {
        if bios7.len() >= 0x30 + 0x412 * 4 {
            for i in 0..0x412 {
                let off = 0x30 + i * 4;
                self.base_key_table[i] = u32::from_le_bytes([
                    bios7[off],
                    bios7[off + 1],
                    bios7[off + 2],
                    bios7[off + 3],
                ]);
            }
        } else {
            self.base_key_table.fill(0);
        }
    }

    /// Encrypts one 64-bit block (`[lo, hi]`) with Blowfish KEY1.
    pub fn encrypt(&self, data: &mut [u32; 2]) {
        let mut y = data[0];
        let mut x = data[1];
        for i in 0..=0xF {
            let z = self.key_buf[i] ^ x;
            x = self.key_buf[0x012 + ((z >> 24) as usize)];
            x = x.wrapping_add(self.key_buf[0x112 + (((z >> 16) & 0xFF) as usize)]);
            x ^= self.key_buf[0x212 + (((z >> 8) & 0xFF) as usize)];
            x = x.wrapping_add(self.key_buf[0x312 + ((z & 0xFF) as usize)]);
            x ^= y;
            y = z;
        }
        data[0] = x ^ self.key_buf[0x10];
        data[1] = y ^ self.key_buf[0x11];
    }

    /// Decrypts one 64-bit block (`[lo, hi]`) with Blowfish KEY1.
    pub fn decrypt(&self, data: &mut [u32; 2]) {
        let mut y = data[0];
        let mut x = data[1];
        for i in (0x2..=0x11).rev() {
            let z = self.key_buf[i] ^ x;
            x = self.key_buf[0x012 + ((z >> 24) as usize)];
            x = x.wrapping_add(self.key_buf[0x112 + (((z >> 16) & 0xFF) as usize)]);
            x ^= self.key_buf[0x212 + (((z >> 8) & 0xFF) as usize)];
            x = x.wrapping_add(self.key_buf[0x312 + ((z & 0xFF) as usize)]);
            x ^= y;
            y = z;
        }
        data[0] = x ^ self.key_buf[0x1];
        data[1] = y ^ self.key_buf[0x0];
    }

    fn apply_keycode(&mut self, keycode: &mut [u32; 3], modulo: usize) {
        let mut hi = [keycode[1], keycode[2]];
        self.encrypt(&mut hi);
        keycode[1] = hi[0];
        keycode[2] = hi[1];

        let mut lo = [keycode[0], keycode[1]];
        self.encrypt(&mut lo);
        keycode[0] = lo[0];
        keycode[1] = lo[1];

        for i in 0..=0x11 {
            self.key_buf[i] ^= keycode[i % modulo].swap_bytes();
        }
        let mut temp = [0u32; 2];
        for i in (0..=0x410).step_by(2) {
            self.encrypt(&mut temp);
            self.key_buf[i] = temp[1];
            self.key_buf[i + 1] = temp[0];
        }
    }

    /// Expands the Blowfish key buffer for `idcode` at the requested encryption `level`.
    pub fn init_keycode(&mut self, idcode: u32, level: u32, modulo: usize) {
        self.key_buf.copy_from_slice(&self.base_key_table[..]);
        let mut keycode = [idcode, idcode >> 1, idcode << 1];
        if level >= 1 {
            self.apply_keycode(&mut keycode, modulo);
        }
        if level >= 2 {
            self.apply_keycode(&mut keycode, modulo);
        }
        if level >= 3 {
            keycode[1] <<= 1;
            keycode[2] >>= 1;
            self.apply_keycode(&mut keycode, modulo);
        }
    }
}

/// Per-CPU Slot-1 register interface (`[0]` = ARM9, `[1]` = ARM7).
#[derive(Clone, Debug, Default)]
pub struct CartInterface {
    pub(crate) spi_cnt: u16,
    pub(crate) spi_data: u8,
    pub(crate) rom_cnt: u32,
    pub(crate) rom_command: [u8; 8],
    pub(crate) key2_seed0: u64,
    pub(crate) key2_seed1: u64,
    pub(crate) rom_transfer_pos: u32,
    pub(crate) rom_transfer_len: u32,
    pub(crate) rom_data: [u32; 2],
    pub(crate) rom_data_pos_cpu: usize,
    pub(crate) rom_data_pos_cart: usize,
    pub(crate) rom_data_count: u32,
    pub(crate) rom_data_late: bool,
    pub(crate) spi_selected: bool,
}

impl CartInterface {
    /// Resets per-CPU Slot-1 registers and FIFO state.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Nintendo DS Slot-1 cartridge controller.
#[derive(Clone, Debug)]
pub struct NdsCartSlot {
    /// ARM9 (`[0]`) and ARM7 (`[1]`) Slot-1 register interfaces.
    pub interfaces: [CartInterface; 2],
    /// CPU currently owning Slot-1 (`EXMEMCNT` bit 11: `0` = ARM9, `1` = ARM7).
    pub cpu_select: usize,
    pub(crate) power_state: u8,
    pub(crate) cart_active: bool,
    /// Currently inserted cartridge, if any.
    pub cart: Option<Cartridge>,
    /// Blowfish KEY1 state.
    pub key1: Key1State,
    pub(crate) key2_x: u64,
    pub(crate) key2_y: u64,
}

impl Default for NdsCartSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl NdsCartSlot {
    /// Creates an empty NTR Slot-1 cartridge controller.
    #[must_use]
    pub fn new() -> Self {
        Self {
            interfaces: [CartInterface::default(), CartInterface::default()],
            cpu_select: 0,
            power_state: 2,
            cart_active: false,
            cart: None,
            key1: Key1State::default(),
            key2_x: 0,
            key2_y: 0,
        }
    }

    /// Resets the Slot-1 controller and any inserted cartridge.
    pub fn reset(&mut self) {
        self.power_state = 2;
        self.interfaces[0].reset();
        self.interfaces[1].reset();
        self.key2_x = 0;
        self.key2_y = 0;
        if let Some(cart) = self.cart.as_mut() {
            cart.reset();
        }
        self.update_cart_state();
    }

    /// Inserts a cartridge and re-encrypts its secure area if decrypted (matching melonDS `SetCart`).
    pub fn insert_cart(&mut self, mut cart: Cartridge) {
        cart.reset();
        self.cart = Some(cart);
        self.cart_active = true;
        self.update_cart_state();

        let Some(c) = self.cart.as_mut() else { return };
        let arm9_off = c.header.arm9_rom_offset as usize;
        if (0x4000..0x8000).contains(&arm9_off) && arm9_off + 0x800 <= c.rom.len() {
            let w0 = u32::from_le_bytes([
                c.rom[arm9_off],
                c.rom[arm9_off + 1],
                c.rom[arm9_off + 2],
                c.rom[arm9_off + 3],
            ]);
            let w4 = u32::from_le_bytes([
                c.rom[arm9_off + 0x10],
                c.rom[arm9_off + 0x11],
                c.rom[arm9_off + 0x12],
                c.rom[arm9_off + 0x13],
            ]);
            if w0 == 0xE7FF_DEFF && w4 != 0xE7FF_DEFF {
                c.rom[arm9_off..arm9_off + 8].copy_from_slice(b"encryObj");
                let game_code = c.header.game_code_u32();
                self.key1.init_keycode(game_code, 3, 2);
                for i in (0..0x800).step_by(8) {
                    let off = arm9_off + i;
                    let mut pair = [
                        u32::from_le_bytes([
                            c.rom[off],
                            c.rom[off + 1],
                            c.rom[off + 2],
                            c.rom[off + 3],
                        ]),
                        u32::from_le_bytes([
                            c.rom[off + 4],
                            c.rom[off + 5],
                            c.rom[off + 6],
                            c.rom[off + 7],
                        ]),
                    ];
                    self.key1.encrypt(&mut pair);
                    c.rom[off..off + 4].copy_from_slice(&pair[0].to_le_bytes());
                    c.rom[off + 4..off + 8].copy_from_slice(&pair[1].to_le_bytes());
                }
                self.key1.init_keycode(game_code, 2, 2);
                let mut pair = [
                    u32::from_le_bytes([
                        c.rom[arm9_off],
                        c.rom[arm9_off + 1],
                        c.rom[arm9_off + 2],
                        c.rom[arm9_off + 3],
                    ]),
                    u32::from_le_bytes([
                        c.rom[arm9_off + 4],
                        c.rom[arm9_off + 5],
                        c.rom[arm9_off + 6],
                        c.rom[arm9_off + 7],
                    ]),
                ];
                self.key1.encrypt(&mut pair);
                c.rom[arm9_off..arm9_off + 4].copy_from_slice(&pair[0].to_le_bytes());
                c.rom[arm9_off + 4..arm9_off + 8].copy_from_slice(&pair[1].to_le_bytes());
            }
        }
    }

    /// Decrypts the 2 KB secure area into `out` (used during direct boot).
    pub fn decrypt_secure_area(&mut self, out: &mut [u8; 0x800]) {
        let Some(c) = self.cart.as_ref() else {
            out.fill(0);
            return;
        };
        let game_code = c.header.game_code_u32();
        let arm9_base = c.header.arm9_rom_offset as usize;
        if arm9_base + 0x800 > c.rom.len() {
            out.fill(0);
            return;
        }
        out.copy_from_slice(&c.rom[arm9_base..arm9_base + 0x800]);

        self.key1.init_keycode(game_code, 2, 2);
        let mut first = [
            u32::from_le_bytes([out[0], out[1], out[2], out[3]]),
            u32::from_le_bytes([out[4], out[5], out[6], out[7]]),
        ];
        self.key1.decrypt(&mut first);
        out[0..4].copy_from_slice(&first[0].to_le_bytes());
        out[4..8].copy_from_slice(&first[1].to_le_bytes());

        self.key1.init_keycode(game_code, 3, 2);
        for i in (0..0x800).step_by(8) {
            let mut pair = [
                u32::from_le_bytes([out[i], out[i + 1], out[i + 2], out[i + 3]]),
                u32::from_le_bytes([out[i + 4], out[i + 5], out[i + 6], out[i + 7]]),
            ];
            self.key1.decrypt(&mut pair);
            out[i..i + 4].copy_from_slice(&pair[0].to_le_bytes());
            out[i + 4..i + 8].copy_from_slice(&pair[1].to_le_bytes());
        }

        if &out[..8] == b"encryObj" {
            out[0..4].copy_from_slice(&0xE7FF_DEFFu32.to_le_bytes());
            out[4..8].copy_from_slice(&0xE7FF_DEFFu32.to_le_bytes());
        } else {
            for i in (0..0x800).step_by(4) {
                out[i..i + 4].copy_from_slice(&0xE7FF_DEFFu32.to_le_bytes());
            }
        }
    }

    /// Configures Slot-1 registers and cartridge encryption mode for direct boot.
    pub fn setup_direct_boot(&mut self) {
        self.power_state = 2;
        self.interfaces[0].rom_cnt = 1 << 29;
        self.interfaces[1].rom_cnt = 1 << 29;
        self.update_cart_state();
        if let Some(c) = self.cart.as_mut() {
            c.setup_direct_boot();
        }
    }

    /// Selects which CPU owns Slot-1 (`0` = ARM9, `1` = ARM7, from `EXMEMCNT` bit 11).
    pub fn set_cpu_select(&mut self, sel: usize) {
        self.cpu_select = sel & 1;
        if ((self.interfaces[0].rom_cnt ^ self.interfaces[1].rom_cnt) & (1 << 29)) != 0 {
            self.update_cart_state();
        }
    }

    fn update_cart_state(&mut self) {
        let Some(cart) = self.cart.as_mut() else {
            self.cart_active = false;
            return;
        };
        self.cart_active = self.power_state == 2;
        let reset =
            !self.cart_active || (self.interfaces[self.cpu_select].rom_cnt & (1 << 29)) == 0;
        cart.set_reset_state(reset);
    }

    #[inline]
    fn rom_event(cpu: usize) -> EventId {
        if cpu == 0 { EventId::CartRomTransfer9 } else { EventId::CartRomTransfer7 }
    }

    #[inline]
    fn spi_event(cpu: usize) -> EventId {
        if cpu == 0 { EventId::CartSpiTransfer9 } else { EventId::CartSpiTransfer7 }
    }

    /// Reads `AUXSPICNT` (`0x040001A0`) for `cpu`.
    #[inline]
    #[must_use]
    pub fn read_spi_cnt(&self, cpu: usize) -> u16 {
        self.interfaces[cpu].spi_cnt
    }

    /// Writes `AUXSPICNT` (`0x040001A0`) for `cpu`.
    pub fn write_spi_cnt(&mut self, cpu: usize, val: u16, mask: u16) {
        let val = val & mask;
        if self.interfaces[cpu].spi_selected && self.cart_active && self.cpu_select == cpu {
            let old = self.interfaces[cpu].spi_cnt;
            if let Some(cart) = self.cart.as_mut() {
                if (old & !val & (1 << 13)) != 0 {
                    cart.save.spi_release();
                } else if (!old & val & (1 << 13)) != 0 {
                    cart.save.spi_select();
                }
            }
        }
        let cur = self.interfaces[cpu].spi_cnt;
        self.interfaces[cpu].spi_cnt = (cur & (!mask | 0x0080)) | (val & 0xE043);
    }

    /// Reads `AUXSPIDATA` (`0x040001A2`) for `cpu`.
    #[inline]
    #[must_use]
    pub fn read_spi_data(&self, cpu: usize) -> u8 {
        let cnt = self.interfaces[cpu].spi_cnt;
        if (cnt & (1 << 15)) == 0 || (cnt & (1 << 13)) == 0 || (cnt & (1 << 7)) != 0 {
            return 0;
        }
        self.interfaces[cpu].spi_data
    }

    /// Writes `AUXSPIDATA` (`0x040001A2`) for `cpu` and schedules SPI transfer completion.
    pub fn write_spi_data(
        &mut self,
        cpu: usize,
        val: u8,
        sched: &mut Scheduler,
        now: u64,
    ) -> Option<u64> {
        let cnt = self.interfaces[cpu].spi_cnt;
        if (cnt & (1 << 15)) == 0 || (cnt & (1 << 13)) == 0 || (cnt & (1 << 7)) != 0 {
            return None;
        }
        self.interfaces[cpu].spi_cnt |= 1 << 7;
        let hold = (cnt & (1 << 6)) != 0;

        let out = if self.cart_active {
            if self.cpu_select == cpu {
                if let Some(cart) = self.cart.as_mut() {
                    if !self.interfaces[cpu].spi_selected {
                        cart.save.spi_select();
                    }
                    let resp = cart.save.spi_transfer(val);
                    if !hold {
                        cart.save.spi_release();
                    }
                    resp
                } else {
                    0xFF
                }
            } else {
                0xFF
            }
        } else if self.power_state == 1 {
            0xFF
        } else {
            0
        };

        self.interfaces[cpu].spi_data = out;
        self.interfaces[cpu].spi_selected = hold;

        let delay = 8 * (8 << (cnt & 0x3));
        sched.schedule(Self::spi_event(cpu), false, now, delay, 0, 0)
    }

    /// Clears the SPI busy flag when `EventId::CartSpiTransfer9/7` fires.
    pub fn spi_transfer_done(&mut self, cpu: usize) {
        self.interfaces[cpu].spi_cnt &= !(1 << 7);
    }

    /// Reads `ROMCTRL` (`0x040001A4`) for `cpu`.
    #[inline]
    #[must_use]
    pub fn read_rom_cnt(&self, cpu: usize) -> u32 {
        self.interfaces[cpu].rom_cnt
    }

    /// Writes one byte of `GCCMD` (`0x040001A8..0x040001AF`) for `cpu`.
    pub fn write_rom_command(&mut self, cpu: usize, index: usize, val: u8) {
        self.interfaces[cpu].rom_command[index & 7] = val;
    }

    /// Writes KEY2 seed 0 register (`0x040001B0`/`0x040001B8`) for `cpu`.
    pub fn write_key2_seed0(&mut self, cpu: usize, val: u64, mask: u64) {
        let iface = &mut self.interfaces[cpu];
        iface.key2_seed0 = (iface.key2_seed0 & !mask) | (val & mask);
    }

    /// Writes KEY2 seed 1 register (`0x040001B4`/`0x040001BA`) for `cpu`.
    pub fn write_key2_seed1(&mut self, cpu: usize, val: u64, mask: u64) {
        let iface = &mut self.interfaces[cpu];
        iface.key2_seed1 = (iface.key2_seed1 & !mask) | (val & mask);
    }

    /// Writes `ROMCTRL` (`0x040001A4`) for `cpu`, starting a ROM command if bit 31 rises.
    pub fn write_rom_cnt(
        &mut self,
        cpu: usize,
        val: u32,
        mask: u32,
        sched: &mut Scheduler,
        now: u64,
    ) -> CartAction {
        let mut action = CartAction::default();
        let val = val & mask;
        let old_cnt = self.interfaces[cpu].rom_cnt;
        let reset_rel = (val & !old_cnt) & (1 << 29);
        let xfer_start = (val & !old_cnt) & (1 << 31);
        self.interfaces[cpu].rom_cnt = (old_cnt & (!mask | 0x2080_0000)) | (val & 0xFF7F_7FFF);

        if reset_rel != 0 && self.cpu_select == cpu {
            self.update_cart_state();
        }

        if (val & (1 << 15)) != 0 {
            let s0 = self.interfaces[cpu].key2_seed0;
            let s1 = self.interfaces[cpu].key2_seed1;
            let mut kx = 0u64;
            let mut ky = 0u64;
            for i in 0..39 {
                if (s0 & (1u64 << i)) != 0 {
                    kx |= 1u64 << (38 - i);
                }
                if (s1 & (1u64 << i)) != 0 {
                    ky |= 1u64 << (38 - i);
                }
            }
            self.key2_x = kx;
            self.key2_y = ky;
        }

        let spi_cnt = self.interfaces[cpu].spi_cnt;
        if (spi_cnt & (1 << 15)) == 0 || (spi_cnt & (1 << 13)) != 0 || xfer_start == 0 {
            return action;
        }

        let rom_cnt = self.interfaces[cpu].rom_cnt;
        let mut data_size = (rom_cnt >> 24) & 0x7;
        if data_size == 7 {
            data_size = 4;
        } else if data_size > 0 {
            data_size = 0x100 << data_size;
        }

        self.interfaces[cpu].rom_transfer_pos = 0;
        self.interfaces[cpu].rom_transfer_len = data_size;

        if self.cart_active && self.cpu_select == cpu {
            let cmd = self.interfaces[cpu].rom_command;
            if let Some(cart) = self.cart.as_mut() {
                cart.rom_command_start(&mut self.key1, &cmd);
            }
        }

        self.interfaces[cpu].rom_data_pos_cpu = 0;
        self.interfaces[cpu].rom_data_pos_cart = 0;
        self.interfaces[cpu].rom_data_count = 0;
        self.interfaces[cpu].rom_data_late = false;

        let xfer_cycle: u32 = if (rom_cnt & (1 << 27)) != 0 { 8 } else { 5 };
        let mut cmd_delay = 8 + (rom_cnt & 0x1FFF);
        if data_size != 0 {
            cmd_delay += (rom_cnt >> 16) & 0x3F;
        }

        let evt = Self::rom_event(cpu);
        if (rom_cnt & (1 << 30)) == 0 {
            if data_size == 0 {
                action.scheduled_ts = sched.schedule(
                    evt,
                    false,
                    now,
                    (xfer_cycle * cmd_delay) as i32,
                    ROM_XFER_END,
                    0,
                );
            } else {
                action.scheduled_ts = sched.schedule(
                    evt,
                    false,
                    now,
                    (xfer_cycle * (cmd_delay + 4)) as i32,
                    ROM_XFER_RECEIVE,
                    0,
                );
            }
        } else {
            self.interfaces[cpu].rom_cnt |= 1 << 23;
            action.dma_cpu = Some(cpu);
            let func = if data_size == 0 { ROM_XFER_END } else { ROM_XFER_SEND };
            action.scheduled_ts =
                sched.schedule(evt, false, now, (xfer_cycle * cmd_delay) as i32, func, 0);
        }

        action
    }

    /// Dispatches a scheduled `EventId::CartRomTransfer9/7` event (`func_id` = `ROM_XFER_*`).
    pub fn handle_rom_event(
        &mut self,
        cpu: usize,
        func_id: u32,
        sched: &mut Scheduler,
        now: u64,
    ) -> CartAction {
        match func_id {
            ROM_XFER_RECEIVE => self.rom_receive_data(cpu, sched, now),
            ROM_XFER_SEND => self.rom_send_data(cpu, sched, now),
            ROM_XFER_END => self.rom_end_transfer(cpu),
            _ => CartAction::default(),
        }
    }

    fn rom_receive_data(&mut self, cpu: usize, sched: &mut Scheduler, now: u64) -> CartAction {
        let mut action = CartAction::default();
        let data = if self.cart_active {
            if self.cpu_select == cpu {
                self.cart.as_mut().map_or(0, Cartridge::rom_command_receive)
            } else {
                0xFFFF_FFFF
            }
        } else if self.power_state == 1 {
            0xFFFF_FFFF
        } else {
            0
        };

        let iface = &mut self.interfaces[cpu];
        let slot = iface.rom_data_pos_cart;
        iface.rom_data[slot] = data;
        iface.rom_data_pos_cart ^= 1;
        iface.rom_data_count += 1;
        iface.rom_transfer_pos += 4;

        iface.rom_cnt |= 1 << 23;
        action.dma_cpu = Some(cpu);

        if iface.rom_data_count < 2 {
            action.scheduled_ts = self.rom_advance_receive(cpu, sched, now);
        } else {
            iface.rom_data_late = true;
        }
        action
    }

    fn rom_advance_receive(&mut self, cpu: usize, sched: &mut Scheduler, now: u64) -> Option<u64> {
        let iface = &self.interfaces[cpu];
        if iface.rom_transfer_pos >= iface.rom_transfer_len {
            return None;
        }
        let xfer_cycle: u32 = if (iface.rom_cnt & (1 << 27)) != 0 { 8 } else { 5 };
        let mut delay = 4;
        if (iface.rom_transfer_pos & 0x1FF) == 0 {
            delay += (iface.rom_cnt >> 16) & 0x3F;
        }
        sched.schedule(
            Self::rom_event(cpu),
            false,
            now,
            (xfer_cycle * delay) as i32,
            ROM_XFER_RECEIVE,
            0,
        )
    }

    fn rom_send_data(&mut self, cpu: usize, sched: &mut Scheduler, now: u64) -> CartAction {
        let mut action = CartAction::default();
        let iface = &mut self.interfaces[cpu];
        if iface.rom_data_count == 0 {
            iface.rom_data_late = true;
            return action;
        }

        iface.rom_data_pos_cart ^= 1;
        iface.rom_data_count -= 1;
        iface.rom_transfer_pos += 4;
        if iface.rom_transfer_pos < iface.rom_transfer_len {
            iface.rom_cnt |= 1 << 23;
            action.dma_cpu = Some(cpu);
        }
        action.scheduled_ts = self.rom_advance_send(cpu, sched, now);
        action
    }

    fn rom_advance_send(&mut self, cpu: usize, sched: &mut Scheduler, now: u64) -> Option<u64> {
        let iface = &self.interfaces[cpu];
        let xfer_cycle: u32 = if (iface.rom_cnt & (1 << 27)) != 0 { 8 } else { 5 };
        let mut delay = 4;
        if iface.rom_transfer_pos < iface.rom_transfer_len {
            if (iface.rom_transfer_pos & 0x1FF) == 0 {
                delay += (iface.rom_cnt >> 16) & 0x3F;
            }
            sched.schedule(
                Self::rom_event(cpu),
                false,
                now,
                (xfer_cycle * delay) as i32,
                ROM_XFER_SEND,
                0,
            )
        } else {
            sched.schedule(
                Self::rom_event(cpu),
                false,
                now,
                (xfer_cycle * delay) as i32,
                ROM_XFER_END,
                0,
            )
        }
    }

    fn rom_end_transfer(&mut self, cpu: usize) -> CartAction {
        let iface = &mut self.interfaces[cpu];
        iface.rom_cnt &= !(1 << 31);
        iface.rom_transfer_pos = 0;
        iface.rom_transfer_len = 0;
        let irq = if (iface.spi_cnt & (1 << 14)) != 0 { Some(cpu) } else { None };
        CartAction { scheduled_ts: None, transfer_irq_cpu: irq, dma_cpu: None }
    }

    /// Reads one 32-bit word from `GCDATAIN` (`0x04100010`).
    pub fn read_rom_data(
        &mut self,
        cpu: usize,
        sched: &mut Scheduler,
        now: u64,
    ) -> (u32, CartAction) {
        let mut action = CartAction::default();
        let ret = self.interfaces[cpu].rom_data[self.interfaces[cpu].rom_data_pos_cpu];
        if (self.interfaces[cpu].rom_cnt & (1 << 30)) != 0 {
            return (ret, action);
        }

        let iface = &mut self.interfaces[cpu];
        iface.rom_data_pos_cpu ^= 1;
        if iface.rom_data_count > 0 {
            iface.rom_data_count -= 1;
        }
        iface.rom_cnt &= !(1 << 23);

        if iface.rom_transfer_pos < iface.rom_transfer_len {
            if iface.rom_data_late {
                iface.rom_data_late = false;
                action.scheduled_ts = self.rom_advance_receive(cpu, sched, now);
            }
        } else if iface.rom_data_count == 0 {
            action = self.rom_end_transfer(cpu);
        } else {
            iface.rom_cnt |= 1 << 23;
            action.dma_cpu = Some(cpu);
        }
        (ret, action)
    }

    /// Writes one 32-bit word to `GCDATAIN` (`0x04100010`) during WR=1 transfers.
    pub fn write_rom_data(
        &mut self,
        cpu: usize,
        val: u32,
        mask: u32,
        sched: &mut Scheduler,
        now: u64,
    ) -> CartAction {
        if (self.interfaces[cpu].rom_cnt & (1 << 30)) == 0 {
            return CartAction::default();
        }
        let iface = &mut self.interfaces[cpu];
        let pos = iface.rom_data_pos_cpu;
        iface.rom_data[pos] = (iface.rom_data[pos] & !mask) | (val & mask);
        if (mask & 0xFF00_0000) == 0 {
            return CartAction::default();
        }
        iface.rom_data_pos_cpu ^= 1;
        if iface.rom_data_count < 2 {
            iface.rom_data_count += 1;
        }
        iface.rom_cnt &= !(1 << 23);
        if iface.rom_data_late {
            iface.rom_data_late = false;
            return self.rom_send_data(cpu, sched, now);
        }
        CartAction::default()
    }

    /// Returns `true` if Slot-1 DRQ (`ROMCnt` bit 23) is currently active for `cpu`.
    #[inline]
    #[must_use]
    pub fn drq_active(&self, cpu: usize) -> bool {
        (self.interfaces[cpu].rom_cnt & (1 << 23)) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_dummy_rom(game_code: [u8; 4]) -> Vec<u8> {
        let mut rom = vec![0u8; 0x10000];
        rom[0x00..0x08].copy_from_slice(b"TESTGAME");
        rom[0x0C..0x10].copy_from_slice(&game_code);
        // ARM9 at 0x4000, size 0x1000; ARM7 at 0x6000, size 0x800.
        rom[0x20..0x24].copy_from_slice(&0x4000u32.to_le_bytes());
        rom[0x28..0x2C].copy_from_slice(&0x0200_0000u32.to_le_bytes());
        rom[0x2C..0x30].copy_from_slice(&0x1000u32.to_le_bytes());
        rom[0x30..0x34].copy_from_slice(&0x6000u32.to_le_bytes());
        rom[0x38..0x3C].copy_from_slice(&0x0238_0000u32.to_le_bytes());
        rom[0x3C..0x40].copy_from_slice(&0x0800u32.to_le_bytes());
        // Decrypted secure area marker at 0x4000 + sentinel data at 0x4010.
        rom[0x4000..0x4004].copy_from_slice(&0xE7FF_DEFFu32.to_le_bytes());
        rom[0x4004..0x4008].copy_from_slice(&0xE7FF_DEFFu32.to_le_bytes());
        rom[0x4010..0x4014].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        // Test word at 0x8000 for 0xB7 read.
        rom[0x8000..0x8004].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        rom
    }

    #[test]
    fn secure_area_round_trip_and_b7_read() {
        let rom = make_dummy_rom(*b"ASME");
        let cart = Cartridge::from_rom(&rom, None).expect("valid dummy rom");
        let mut slot = NdsCartSlot::new();
        slot.insert_cart(cart);
        slot.setup_direct_boot();

        let mut dec = [0u8; 0x800];
        slot.decrypt_secure_area(&mut dec);
        assert_eq!(u32::from_le_bytes([dec[0], dec[1], dec[2], dec[3]]), 0xE7FF_DEFF);
        assert_eq!(u32::from_le_bytes([dec[0x10], dec[0x11], dec[0x12], dec[0x13]]), 0x1234_5678);

        // Perform a 0xB7 read of 4 bytes at 0x8000 via ARM9.
        let mut sched = Scheduler::new();
        slot.write_spi_cnt(0, 0x8000, 0xFFFF); // ROM mode, enabled
        let cmd = [0xB7u8, 0x00, 0x00, 0x80, 0x00, 0, 0, 0];
        for (i, &b) in cmd.iter().enumerate() {
            slot.write_rom_command(0, i, b);
        }
        // Start transfer, datasize=7 (4 bytes), release reset.
        let act =
            slot.write_rom_cnt(0, (1 << 31) | (1 << 29) | (7 << 24), 0xFFFF_FFFF, &mut sched, 0);
        assert!(act.scheduled_ts.is_some());
        let evt = sched.events[EventId::CartRomTransfer9 as usize];
        sched.cancel(EventId::CartRomTransfer9);
        let ract = slot.handle_rom_event(0, evt.func_id, &mut sched, evt.timestamp);
        assert_eq!(ract.dma_cpu, Some(0));
        let (word, _end_act) = slot.read_rom_data(0, &mut sched, evt.timestamp);
        assert_eq!(word, 0xDEAD_BEEF);
    }

    #[test]
    fn eeprom_flash_and_ir_save_round_trips() {
        // EEPROM 64 KB
        let mut ee = CartSave::new(3, 0, None);
        ee.spi_select();
        ee.spi_transfer(0x06); // WREN
        ee.spi_release();
        ee.spi_select();
        for b in [0x02u8, 0x01, 0x20, 0xAB, 0xCD] {
            ee.spi_transfer(b);
        }
        ee.spi_release();
        ee.spi_select();
        ee.spi_transfer(0x03);
        ee.spi_transfer(0x01);
        ee.spi_transfer(0x20);
        assert_eq!(ee.spi_transfer(0), 0xAB);
        assert_eq!(ee.spi_transfer(0), 0xCD);
        ee.spi_release();

        // Pokemon IR cart (Flash 512 KB + IR v2): ID 0x08 -> 0xAA, passthrough 0x00 -> Flash.
        let mut ir = CartSave::new(6, 2, None);
        ir.spi_select();
        ir.spi_transfer(0x08);
        assert_eq!(ir.spi_transfer(0), 0xAA);
        ir.spi_release();

        ir.spi_select();
        ir.spi_transfer(0x00); // passthrough
        ir.spi_transfer(0x06); // WREN
        ir.spi_release();

        ir.spi_select();
        for b in [0x00u8, 0x0A, 0x00, 0x02, 0x00, 0x5A] {
            ir.spi_transfer(b);
        }
        ir.spi_release();

        ir.spi_select();
        for b in [0x00u8, 0x03, 0x00, 0x02, 0x00] {
            ir.spi_transfer(b);
        }
        assert_eq!(ir.spi_transfer(0), 0x5A);
        ir.spi_release();
    }
}
