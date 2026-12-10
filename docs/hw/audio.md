# Sound Processing Unit (SPU)

The Nintendo DS SPU (`spu::Spu`) runs on the ARM7 side at a native sample rate of 32,728.5 Hz (`33,513,982 / 1024`), driven by scheduled `EventId::Spu` ticks every 1,024 master cycles (512 SPU 16 MHz cycles).

## Channels and Capture Units

- **16 audio channels:**
  - Channels 0..15 support 8-bit signed PCM, 16-bit signed PCM, and 4-bit IMA-ADPCM with one-shot and loop modes.
  - Channels 8..13 additionally support PSG pulse waves with 8 duty cycles.
  - Channels 14..15 additionally support 15-bit LFSR white noise.
- **2 sound capture units (`SNDCAP0`, `SNDCAP1`):** Capture mixed left/right output (or add with channel 1/3) back into ARM7-accessible RAM in 8-bit or 16-bit PCM format.
- **Hardware mixer:** Channels are panned, scaled by channel volume/shift, optionally routed directly (channels 1 and 3), scaled by `SOUNDCNT` master volume, shifted, biased by `SOUNDBIAS`, and clamped to 16-bit signed output.

## Output Resampling and Core Purity

Per emuforge core rules, `dsemu-core` implements only the hardware mixer behavior (no non-hardware cosine/cubic/Gaussian interpolation filters). A deterministic integer linear resampler converts native 32,728.5 Hz stereo samples into 48,000 Hz interleaved stereo `i16` samples for frontends.
