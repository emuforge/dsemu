# Sound Processing Unit (SPU)

The Nintendo DS SPU (`crates/dsemu-core/src/spu.rs`) runs exclusively on the ARM7 side at a
native sample rate of `32,728.5 Hz` (`33,513,982 / 1,024`), driven by scheduled `EventId::Spu`
ticks every `1,024` system cycles (`512` 16 MHz SPU cycles).

## Registers (`0x0400_0400`..`0x0400_051F` on ARM7)

| Address range | Register(s) | Purpose |
|---|---|---|
| `0x0400_0400`..`0x0400_04FF` | `SOUNDxCNT`, `SOUNDxSAD`, `SOUNDxTMR`, `SOUNDxPNT`, `SOUNDxLEN` | Per-channel control, source address, 16-bit timer reload, loop start, length (`x = 0..15`) |
| `0x0400_0500` | `SOUNDCNT` | Master volume (0..127), left/right output source select (mixer, ch1, ch3, ch1+ch3), master enable (bit 15) |
| `0x0400_0504` | `SOUNDBIAS` | 10-bit DC bias level (default `0x0200`) |
| `0x0400_0508`, `0x0400_0509` | `SNDCAP0CNT`, `SNDCAP1CNT` | Capture 0/1 enable, source (mixer vs channel 0/2), add with ch1/ch3, one-shot/loop, 8/16-bit PCM |
| `0x0400_0510`..`0x0400_051F` | `SNDCAPxDAD`, `SNDCAPxLEN` | Capture destination RAM address and word length |

## Channels and capture units

- **16 audio channels (`0..15`):**
  - All 16 channels support **8-bit signed PCM**, **16-bit signed PCM**, and **4-bit IMA-ADPCM**
    (32-bit header holding initial sample + step table index, followed by 4-bit nibbles, saving
    loop state when crossing `SOUNDxPNT`) in manual, loop, or one-shot modes.
  - **Channels `8..13`** also support PSG square waves with 8 duty cycles (`12.5%`..`87.5%` and
    `0%`).
  - **Channels `14..15`** also support 15-bit LFSR white noise.
- **2 sound capture units (`SNDCAP0`, `SNDCAP1`):** Driven by Channel 1 and Channel 3 timers,
  writing mixed left/right audio (or channel 0/2 + optional channel 1/3 sum) back into
  ARM7-accessible RAM via `SpuBus` in 8-bit or 16-bit PCM (used by games for reverb/echo effects).

## Mixing and deterministic resampling

### Step-by-step: generating one stereo SPU sample

1. `EventId::Spu` fires every `1,024` system cycles.
2. Each active channel steps its timer counter by `512` SPU cycles, advancing PCM/ADPCM/PSG/noise
   samples (fetching PCM/ADPCM bytes through `SpuBus` as needed), scales by volume (`0..127`) and
   volume divider (`1`, `1/2`, `1/4`, `1/16`), and pans into left/right accumulators.
3. Active capture units (`SNDCAP0`/`SNDCAP1`) record their selected source (left/right mixer or
   channel output) into capture FIFOs and flush words back to RAM.
4. `SOUNDCNT` selects left and right sources (mixer, channel 1, channel 3, or ch1 + ch3), scales
   by master volume, applies `SOUNDBIAS`, and clamps to signed 16-bit output.
5. A deterministic integer linear resampler converts native `32,728.5 Hz` stereo frames into
   `48,000 Hz` interleaved stereo `i16` samples (`Nds::audio_samples()`).

## Sources and known gaps

- **Sources:** Ported from melonDS (`SPU.cpp`) and GBATEK.
- **Known gaps:** Per emuforge core purity rules, non-hardware interpolation extras from melonDS
  (`InterpCos`, `InterpCubic`, `InterpSNESGauss`) are intentionally excluded from `dsemu-core`.
