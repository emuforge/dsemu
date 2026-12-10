//! ARM9 hardware 64-bit integer divider and square root coprocessor (`0x04000280..0x040002BF`).

/// Hardware divider and square root unit.
#[derive(Clone, Debug, Default)]
pub struct MathUnit {
    /// `DIVCNT` (`0x04000280`).
    pub div_cnt: u16,
    /// `DIV_NUMER` low/high words (`0x04000290..0x04000297`).
    pub div_numerator: [u32; 2],
    /// `DIV_DENOM` low/high words (`0x04000298..0x0400029F`).
    pub div_denominator: [u32; 2],
    /// `DIV_RESULT` low/high words (`0x040002A0..0x040002A7`).
    pub div_quotient: [u32; 2],
    /// `DIVREM_RESULT` low/high words (`0x040002A8..0x040002AF`).
    pub div_remainder: [u32; 2],

    /// `SQRTCNT` (`0x040002B0`).
    pub sqrt_cnt: u16,
    /// `SQRT_PARAM` low/high words (`0x040002B8..0x040002BF`).
    pub sqrt_val: [u32; 2],
    /// `SQRT_RESULT` (`0x040002B4`).
    pub sqrt_res: u32,
}

impl MathUnit {
    /// Resets control registers (matches melonDS `NDS::Reset`).
    pub fn reset(&mut self) {
        self.div_cnt = 0;
        self.sqrt_cnt = 0;
    }

    /// Marks divider busy and returns the completion delay in 33 MHz cycles (18 or 34).
    #[inline]
    pub fn start_div(&mut self) -> i32 {
        self.div_cnt |= 0x8000;
        if (self.div_cnt & 0x3) == 0 { 18 } else { 34 }
    }

    /// Completes the scheduled division operation.
    pub fn div_done(&mut self) {
        self.div_cnt &= !0xC000;

        match self.div_cnt & 0x0003 {
            0x0000 => {
                let num = self.div_numerator[0] as i32;
                let den = self.div_denominator[0] as i32;
                if den == 0 {
                    self.div_quotient[0] = if num < 0 { 1 } else { u32::MAX };
                    self.div_quotient[1] = if num < 0 { u32::MAX } else { 0 };
                    self.set_rem(i64::from(num));
                } else if num == i32::MIN && den == -1 {
                    self.set_quot(0x8000_0000u64 as i64);
                } else {
                    self.set_quot(i64::from(num / den));
                    self.set_rem(i64::from(num % den));
                }
            }
            0x0001 | 0x0003 => {
                let num = self.num_i64();
                let den = self.div_denominator[0] as i32;
                if den == 0 {
                    self.set_quot(if num < 0 { 1 } else { -1 });
                    self.set_rem(num);
                } else if num == i64::MIN && den == -1 {
                    self.set_quot(i64::MIN);
                    self.set_rem(0);
                } else {
                    let den64 = i64::from(den);
                    self.set_quot(num / den64);
                    self.set_rem(num % den64);
                }
            }
            _ => {
                let num = self.num_i64();
                let den = self.den_i64();
                if den == 0 {
                    self.set_quot(if num < 0 { 1 } else { -1 });
                    self.set_rem(num);
                } else if num == i64::MIN && den == -1 {
                    self.set_quot(i64::MIN);
                    self.set_rem(0);
                } else {
                    self.set_quot(num / den);
                    self.set_rem(num % den);
                }
            }
        }

        if (self.div_denominator[0] | self.div_denominator[1]) == 0 {
            self.div_cnt |= 0x4000;
        }
    }

    /// Marks square root busy and returns the completion delay in 33 MHz cycles (13).
    #[inline]
    pub fn start_sqrt(&mut self) -> i32 {
        self.sqrt_cnt |= 0x8000;
        13
    }

    /// Completes the scheduled integer square root operation.
    pub fn sqrt_done(&mut self) {
        self.sqrt_cnt &= !0x8000;

        let (mut val, nbits, topshift) = if (self.sqrt_cnt & 0x0001) != 0 {
            let v = u64::from(self.sqrt_val[0]) | (u64::from(self.sqrt_val[1]) << 32);
            (v, 32u32, 62u32)
        } else {
            (u64::from(self.sqrt_val[0]), 16u32, 30u32)
        };

        let mut res: u32 = 0;
        let mut rem: u64 = 0;
        for _ in 0..nbits {
            rem = (rem << 2) + ((val >> topshift) & 0x3);
            val <<= 2;
            res <<= 1;

            let prod = (u64::from(res) << 1) + 1;
            if rem >= prod {
                rem -= prod;
                res += 1;
            }
        }
        self.sqrt_res = res;
    }

    #[inline]
    fn num_i64(&self) -> i64 {
        (u64::from(self.div_numerator[0]) | (u64::from(self.div_numerator[1]) << 32)) as i64
    }

    #[inline]
    fn den_i64(&self) -> i64 {
        (u64::from(self.div_denominator[0]) | (u64::from(self.div_denominator[1]) << 32)) as i64
    }

    #[inline]
    fn set_quot(&mut self, v: i64) {
        let u = v as u64;
        self.div_quotient[0] = u as u32;
        self.div_quotient[1] = (u >> 32) as u32;
    }

    #[inline]
    fn set_rem(&mut self, v: i64) {
        let u = v as u64;
        self.div_remainder[0] = u as u32;
        self.div_remainder[1] = (u >> 32) as u32;
    }
}
