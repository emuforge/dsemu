//! Deterministic savestates for `dsemu-core` via `forge-state`.
//!
//! Every hardware subsystem is serialized in fixed, versioned little-endian sections.
//! Before loading in place, `forge_state::check` validates the stream framing; after
//! loading, derived caches (ARM9 PU/TCM maps, bus waitstate tables, Shared WRAM
//! offsets, VRAM mapping tables and flat mirrors, and the 3D frame cache) are
//! reconstructed deterministically.

use forge_state::{StateIo, Stateful};

use crate::Nds;
use crate::arm::{Arm7, Arm9, ArmState};
use crate::bus::{Bus, WifiStub};
use crate::cart::save::{CartSave, SaveChipKind};
use crate::cart::{CartInterface, Cartridge, NdsCartSlot};
use crate::dma::{BurstTableKind, DmaChannel};
use crate::fifo::Fifo;
use crate::gpu::Gpu;
use crate::gpu::gpu2d::Gpu2d;
use crate::gpu::gpu3d::{CmdFifoEntry, Gpu3d, Polygon, Vertex};
use crate::gpu::vram::Vram;
use crate::ipc::Ipc;
use crate::math::MathUnit;
use crate::rtc::{Rtc, RtcStateData};
use crate::scheduler::Scheduler;
use crate::spi::{FirmwareMem, PowerMan, SpiHost, Tsc};
use crate::spu::{Spu, SpuCaptureUnit, SpuChannel};
use crate::timers::Timers;

fn state_usize(v: &mut usize, io: &mut StateIo) {
    let mut wide = *v as u64;
    wide.state(io);
    if io.loading() {
        *v = wide as usize;
    }
}

fn state_opt_u32(v: &mut Option<u32>, io: &mut StateIo) {
    let mut present = v.is_some();
    present.state(io);
    let mut val = v.unwrap_or(0);
    val.state(io);
    if io.loading() {
        *v = if present { Some(val) } else { None };
    }
}

fn state_u32_slice(slice: &mut [u32], io: &mut StateIo) {
    for v in slice {
        v.state(io);
    }
}

fn state_u16_slice(slice: &mut [u16], io: &mut StateIo) {
    for v in slice {
        v.state(io);
    }
}

fn state_i32_slice(slice: &mut [i32], io: &mut StateIo) {
    for v in slice {
        v.state(io);
    }
}

fn state_i16_slice(slice: &mut [i16], io: &mut StateIo) {
    for v in slice {
        v.state(io);
    }
}

fn state_u64_slice(slice: &mut [u64], io: &mut StateIo) {
    for v in slice {
        v.state(io);
    }
}

fn state_arm_state(s: &mut ArmState, io: &mut StateIo) {
    let ArmState {
        num,
        cycles,
        halted,
        code_region,
        code_cycles,
        data_region,
        data_cycles,
        r,
        cpsr,
        r_fiq,
        r_svc,
        r_abt,
        r_irq,
        r_und,
        cur_instr,
        next_instr,
        exception_base,
        thumb,
    } = s;
    num.state(io);
    cycles.state(io);
    halted.state(io);
    code_region.state(io);
    code_cycles.state(io);
    data_region.state(io);
    data_cycles.state(io);
    state_u32_slice(r, io);
    cpsr.state(io);
    state_u32_slice(r_fiq, io);
    state_u32_slice(r_svc, io);
    state_u32_slice(r_abt, io);
    state_u32_slice(r_irq, io);
    state_u32_slice(r_und, io);
    cur_instr.state(io);
    state_u32_slice(next_instr, io);
    exception_base.state(io);
    if io.loading() {
        *thumb = (*cpsr & 0x20) != 0;
    }
}

fn state_arm9(cpu: &mut Arm9, io: &mut StateIo) {
    io.section(*b"ARM9", 1, |io, _| {
        state_arm_state(&mut cpu.state, io);
        cpu.cp15_control.state(io);
        cpu.rng_seed.state(io);
        cpu.trace_process_id.state(io);
        cpu.dtcm_setting.state(io);
        cpu.itcm_setting.state(io);
        cpu.region_code_cycles.state(io);
        io.bytes(&mut cpu.itcm[..]);
        io.bytes(&mut cpu.dtcm[..]);
        cpu.pu_code_cacheable.state(io);
        cpu.pu_data_cacheable.state(io);
        cpu.pu_data_cache_write.state(io);
        cpu.pu_code_rw.state(io);
        cpu.pu_data_rw.state(io);
        state_u32_slice(&mut cpu.pu_region, io);
        cpu.pu_use_user.state(io);
    });
}

fn state_arm7(cpu: &mut Arm7, io: &mut StateIo) {
    io.section(*b"ARM7", 1, |io, _| {
        state_arm_state(&mut cpu.state, io);
    });
}

fn state_scheduler(sched: &mut Scheduler, io: &mut StateIo) {
    io.section(*b"SCHD", 1, |io, _| {
        for evt in &mut sched.events {
            evt.timestamp.state(io);
            evt.func_id.state(io);
            evt.param.state(io);
        }
        sched.mask.state(io);
        sched.sys_timestamp.state(io);
    });
}

fn state_timers(t: &mut Timers, io: &mut StateIo) {
    io.section(*b"TIMR", 1, |io, _| {
        for ch in &mut t.channels {
            ch.reload.state(io);
            ch.cnt.state(io);
            ch.counter.state(io);
            ch.cycle_shift.state(io);
        }
        io.bytes(&mut t.check_mask);
        state_u64_slice(&mut t.timestamp, io);
    });
}

fn burst_kind_from_u8(v: u8) -> BurstTableKind {
    match v {
        1 => BurstTableKind::Read16Regular,
        2 => BurstTableKind::Read16Slow4,
        3 => BurstTableKind::Read16Slow6,
        4 => BurstTableKind::Read32Bus16,
        5 => BurstTableKind::Read32Bus32,
        6 => BurstTableKind::Read32Slow4,
        7 => BurstTableKind::Read32Slow6,
        8 => BurstTableKind::Write16Regular,
        9 => BurstTableKind::Write16Slow4,
        10 => BurstTableKind::Write16Slow6,
        11 => BurstTableKind::Write32Bus16,
        12 => BurstTableKind::Write32Bus32,
        13 => BurstTableKind::Write32Slow4,
        14 => BurstTableKind::Write32Slow6,
        _ => BurstTableKind::Dummy,
    }
}

fn state_dma(d: &mut DmaChannel, io: &mut StateIo) {
    let DmaChannel {
        cpu,
        num,
        src_addr,
        dst_addr,
        cnt,
        start_mode,
        cur_src_addr,
        cur_dst_addr,
        rem_count,
        iter_count,
        src_addr_inc,
        dst_addr_inc,
        count_mask,
        running,
        in_progress,
        executing,
        stall,
        is_gxfifo_dma,
        mram_burst_count,
        mram_burst_table,
    } = d;
    cpu.state(io);
    num.state(io);
    src_addr.state(io);
    dst_addr.state(io);
    cnt.state(io);
    start_mode.state(io);
    cur_src_addr.state(io);
    cur_dst_addr.state(io);
    rem_count.state(io);
    iter_count.state(io);
    src_addr_inc.state(io);
    dst_addr_inc.state(io);
    count_mask.state(io);
    running.state(io);
    in_progress.state(io);
    executing.state(io);
    stall.state(io);
    is_gxfifo_dma.state(io);
    mram_burst_count.state(io);
    let mut tbl = *mram_burst_table as u8;
    tbl.state(io);
    if io.loading() {
        *mram_burst_table = burst_kind_from_u8(tbl);
    }
}

fn state_fifo_u32<const N: usize>(f: &mut Fifo<u32, N>, io: &mut StateIo) {
    state_u32_slice(&mut f.entries, io);
    f.occupied.state(io);
    f.read_pos.state(io);
    f.write_pos.state(io);
}

fn state_fifo_gx<const N: usize>(f: &mut Fifo<CmdFifoEntry, N>, io: &mut StateIo) {
    for e in &mut f.entries {
        e.param.state(io);
        e.command.state(io);
    }
    f.occupied.state(io);
    f.read_pos.state(io);
    f.write_pos.state(io);
}

fn state_ipc(ipc: &mut Ipc, io: &mut StateIo) {
    io.section(*b"IPC\0", 1, |io, _| {
        ipc.sync9.state(io);
        ipc.sync7.state(io);
        ipc.fifo_cnt9.state(io);
        ipc.fifo_cnt7.state(io);
        state_fifo_u32(&mut ipc.fifo9, io);
        state_fifo_u32(&mut ipc.fifo7, io);
    });
}

fn state_math(m: &mut MathUnit, io: &mut StateIo) {
    io.section(*b"MATH", 1, |io, _| {
        m.div_cnt.state(io);
        state_u32_slice(&mut m.div_numerator, io);
        state_u32_slice(&mut m.div_denominator, io);
        state_u32_slice(&mut m.div_quotient, io);
        state_u32_slice(&mut m.div_remainder, io);
        m.sqrt_cnt.state(io);
        state_u32_slice(&mut m.sqrt_val, io);
        m.sqrt_res.state(io);
    });
}

fn state_wifi(w: &mut WifiStub, io: &mut StateIo) {
    io.section(*b"WIFI", 1, |io, _| {
        let WifiStub {
            ram,
            io: wio,
            bb_regs,
            bb_regs_ro,
            random,
            enabled,
            power_on,
            timer_error,
            us_timestamp,
            us_counter,
            us_compare,
            block_beacon_irq14,
            cmd_counter,
            us_until_power_on,
        } = w;
        io.bytes(&mut ram[..]);
        state_u16_slice(&mut wio[..], io);
        io.bytes(bb_regs);
        io.bytes(bb_regs_ro);
        random.state(io);
        enabled.state(io);
        power_on.state(io);
        timer_error.state(io);
        us_timestamp.state(io);
        us_counter.state(io);
        us_compare.state(io);
        block_beacon_irq14.state(io);
        cmd_counter.state(io);
        us_until_power_on.state(io);
    });
}

fn state_rtc(r: &mut Rtc, io: &mut StateIo) {
    io.section(*b"RTC\0", 1, |io, _| {
        let Rtc {
            io: rio,
            input,
            input_bit,
            input_pos,
            output,
            output_bit,
            output_pos,
            cur_cmd,
            state,
            timer_error,
            clock_count,
        } = r;
        rio.state(io);
        input.state(io);
        input_bit.state(io);
        input_pos.state(io);
        io.bytes(output);
        output_bit.state(io);
        output_pos.state(io);
        cur_cmd.state(io);
        let RtcStateData {
            status_reg1,
            status_reg2,
            date_time,
            alarm1,
            alarm2,
            clock_adjust,
            free_reg,
            irq_flag,
            minute_count,
        } = state;
        status_reg1.state(io);
        status_reg2.state(io);
        io.bytes(date_time);
        io.bytes(alarm1);
        io.bytes(alarm2);
        clock_adjust.state(io);
        free_reg.state(io);
        irq_flag.state(io);
        minute_count.state(io);
        timer_error.state(io);
        clock_count.state(io);
    });
}

fn state_spi(spi: &mut SpiHost, io: &mut StateIo) {
    io.section(*b"SPI\0", 2, |io, ver| {
        spi.cnt.state(io);
        let PowerMan { hold, data_pos, data, index, registers, reg_masks, power_off_requested } =
            &mut spi.power_man;
        hold.state(io);
        data_pos.state(io);
        data.state(io);
        index.state(io);
        io.bytes(registers);
        io.bytes(reg_masks);
        power_off_requested.state(io);

        let FirmwareMem { firmware: _, hold, data_pos, data, cur_cmd, status_reg, addr } =
            &mut spi.firmware_mem;
        hold.state(io);
        data_pos.state(io);
        data.state(io);
        cur_cmd.state(io);
        status_reg.state(io);
        addr.state(io);

        let Tsc {
            hold,
            data_pos,
            data,
            control_byte,
            conv_result,
            touch_x,
            touch_y,
            mic_blow,
            mic_lfsr,
        } = &mut spi.tsc;
        hold.state(io);
        data_pos.state(io);
        data.state(io);
        control_byte.state(io);
        conv_result.state(io);
        touch_x.state(io);
        touch_y.state(io);
        if ver >= 2 {
            mic_blow.state(io);
            mic_lfsr.state(io);
        } else if io.loading() {
            *mic_blow = false;
            *mic_lfsr = Tsc::DEFAULT_MIC_LFSR;
        }
    });
}

fn state_cart_interface(iface: &mut CartInterface, io: &mut StateIo) {
    let CartInterface {
        spi_cnt,
        spi_data,
        rom_cnt,
        rom_command,
        key2_seed0,
        key2_seed1,
        rom_transfer_pos,
        rom_transfer_len,
        rom_data,
        rom_data_pos_cpu,
        rom_data_pos_cart,
        rom_data_count,
        rom_data_late,
        spi_selected,
    } = iface;
    spi_cnt.state(io);
    spi_data.state(io);
    rom_cnt.state(io);
    io.bytes(rom_command);
    key2_seed0.state(io);
    key2_seed1.state(io);
    rom_transfer_pos.state(io);
    rom_transfer_len.state(io);
    state_u32_slice(rom_data, io);
    state_usize(rom_data_pos_cpu, io);
    state_usize(rom_data_pos_cart, io);
    rom_data_count.state(io);
    rom_data_late.state(io);
    spi_selected.state(io);
}

fn save_kind_to_u8(k: SaveChipKind) -> u8 {
    match k {
        SaveChipKind::None => 0,
        SaveChipKind::EepromTiny => 1,
        SaveChipKind::Eeprom => 2,
        SaveChipKind::Flash => 3,
    }
}

fn save_kind_from_u8(v: u8) -> SaveChipKind {
    match v {
        1 => SaveChipKind::EepromTiny,
        2 => SaveChipKind::Eeprom,
        3 => SaveChipKind::Flash,
        _ => SaveChipKind::None,
    }
}

fn state_cart_slot(slot: &mut NdsCartSlot, io: &mut StateIo) {
    io.section(*b"CART", 1, |io, _| {
        state_cart_interface(&mut slot.interfaces[0], io);
        state_cart_interface(&mut slot.interfaces[1], io);
        state_usize(&mut slot.cpu_select, io);
        slot.power_state.state(io);
        slot.cart_active.state(io);
        state_u32_slice(&mut slot.key1.key_buf[..], io);
        slot.key2_x.state(io);
        slot.key2_y.state(io);

        let mut has_cart = slot.cart.is_some();
        has_cart.state(io);
        if has_cart {
            if let Some(cart) = slot.cart.as_mut() {
                let Cartridge {
                    rom: _,
                    rom_mask: _,
                    chip_id: _,
                    header: _,
                    is_dsi: _,
                    dsi_mode,
                    dsi_base: _,
                    lenient_addressing: _,
                    reset_state,
                    cmd_enc_mode,
                    data_enc_mode,
                    rom_cmd,
                    rom_addr,
                    save,
                } = cart;
                dsi_mode.state(io);
                reset_state.state(io);
                cmd_enc_mode.state(io);
                data_enc_mode.state(io);
                io.bytes(rom_cmd);
                rom_addr.state(io);

                let CartSave {
                    kind,
                    data,
                    dirty,
                    pos,
                    cmd,
                    addr,
                    status,
                    save_len,
                    ir_version,
                    ir_cmd,
                    ir_pos,
                } = save;
                let mut k = save_kind_to_u8(*kind);
                k.state(io);
                if io.loading() {
                    *kind = save_kind_from_u8(k);
                }
                io.blob(data);
                dirty.state(io);
                pos.state(io);
                cmd.state(io);
                addr.state(io);
                status.state(io);
                save_len.state(io);
                ir_version.state(io);
                ir_cmd.state(io);
                ir_pos.state(io);
            } else if io.loading() {
                io.fail("savestate requires an inserted cartridge");
            }
        }
    });
}

fn state_spu(spu: &mut Spu, io: &mut StateIo) {
    io.section(*b"SPU\0", 1, |io, _| {
        spu.cnt.state(io);
        spu.master_volume.state(io);
        spu.bias.state(io);
        spu.apply_bias.state(io);
        spu.degrade_10bit.state(io);
        spu.mute.state(io);
        spu.mix_interval.state(io);
        for ch in &mut spu.channels {
            let SpuChannel {
                num,
                cnt,
                src_addr,
                timer_reload,
                loop_pos,
                length,
                volume,
                volume_shift,
                pan,
                key_on,
                timer,
                pos,
                cur_sample,
                noise_val,
                adpcm_val,
                adpcm_index,
                adpcm_val_loop,
                adpcm_index_loop,
                adpcm_cur_byte,
                fifo,
                fifo_read_pos,
                fifo_write_pos,
                fifo_read_offset,
                fifo_level,
            } = ch;
            num.state(io);
            cnt.state(io);
            src_addr.state(io);
            timer_reload.state(io);
            loop_pos.state(io);
            length.state(io);
            volume.state(io);
            volume_shift.state(io);
            pan.state(io);
            key_on.state(io);
            timer.state(io);
            pos.state(io);
            cur_sample.state(io);
            noise_val.state(io);
            adpcm_val.state(io);
            adpcm_index.state(io);
            adpcm_val_loop.state(io);
            adpcm_index_loop.state(io);
            adpcm_cur_byte.state(io);
            state_u32_slice(fifo, io);
            fifo_read_pos.state(io);
            fifo_write_pos.state(io);
            fifo_read_offset.state(io);
            fifo_level.state(io);
        }
        for cap in &mut spu.capture {
            let SpuCaptureUnit {
                cnt,
                dst_addr,
                timer_reload,
                length,
                timer,
                pos,
                fifo,
                fifo_read_pos,
                fifo_write_pos,
                fifo_write_offset,
                fifo_level,
            } = cap;
            cnt.state(io);
            dst_addr.state(io);
            timer_reload.state(io);
            length.state(io);
            timer.state(io);
            pos.state(io);
            state_u32_slice(fifo, io);
            fifo_read_pos.state(io);
            fifo_write_pos.state(io);
            fifo_write_offset.state(io);
            fifo_level.state(io);
        }
        state_i16_slice(&mut spu.prev_hw_sample, io);
        spu.resample_phase.state(io);
        if io.loading() {
            spu.output_samples.clear();
        }
    });
}

fn state_vram(vram: &mut Vram, io: &mut StateIo) {
    io.section(*b"VRAM", 1, |io, _| {
        io.bytes(&mut vram.palette[..]);
        io.bytes(&mut vram.oam[..]);
        for bank in &mut vram.banks {
            io.bytes(bank);
        }
        io.bytes(&mut vram.vram_cnt);
    });
}

fn state_gpu2d(g: &mut Gpu2d, io: &mut StateIo) {
    let Gpu2d {
        num,
        enabled,
        disp_cnt,
        disp_cnt_latch,
        layer_enable,
        obj_enable,
        forced_blank,
        bg_cnt,
        bg_x_pos,
        bg_y_pos,
        bg_x_ref,
        bg_y_ref,
        bg_x_ref_internal,
        bg_y_ref_internal,
        bg_x_ref_reload,
        bg_y_ref_reload,
        bg_rot_a,
        bg_rot_b,
        bg_rot_c,
        bg_rot_d,
        win0_coords,
        win1_coords,
        win_cnt,
        win0_active,
        win1_active,
        bg_mosaic_size,
        obj_mosaic_size,
        bg_mosaic_y,
        bg_mosaic_y_max,
        obj_mosaic_y,
        bg_mosaic_latch,
        obj_mosaic_latch,
        bg_mosaic_line,
        obj_mosaic_line,
        blend_cnt,
        blend_alpha,
        eva,
        evb,
        evy,
        bg_obj_line: _,
        window_mask: _,
        window_mask_is_all_ff,
        obj_line: _,
        obj_window: _,
        obj_window_dirty,
        obj_prio_mask,
        num_sprites,
        cached_oam_gen,
        active_sprites: _,
        active_sprite_count,
        line_sprite_mask,
        output_line: _,
    } = g;
    if io.loading() {
        *window_mask_is_all_ff = false;
        *obj_window_dirty = true;
        *obj_prio_mask = 0x0F;
        *cached_oam_gen = 0;
        *active_sprite_count = 0;
        line_sprite_mask.fill(0);
    }
    state_usize(num, io);
    enabled.state(io);
    disp_cnt.state(io);
    state_u32_slice(disp_cnt_latch, io);
    layer_enable.state(io);
    obj_enable.state(io);
    forced_blank.state(io);
    state_u16_slice(bg_cnt, io);
    state_u16_slice(bg_x_pos, io);
    state_u16_slice(bg_y_pos, io);
    state_i32_slice(bg_x_ref, io);
    state_i32_slice(bg_y_ref, io);
    state_i32_slice(bg_x_ref_internal, io);
    state_i32_slice(bg_y_ref_internal, io);
    state_i32_slice(bg_x_ref_reload, io);
    state_i32_slice(bg_y_ref_reload, io);
    state_i16_slice(bg_rot_a, io);
    state_i16_slice(bg_rot_b, io);
    state_i16_slice(bg_rot_c, io);
    state_i16_slice(bg_rot_d, io);
    io.bytes(win0_coords);
    io.bytes(win1_coords);
    io.bytes(win_cnt);
    win0_active.state(io);
    win1_active.state(io);
    io.bytes(bg_mosaic_size);
    io.bytes(obj_mosaic_size);
    bg_mosaic_y.state(io);
    bg_mosaic_y_max.state(io);
    obj_mosaic_y.state(io);
    bg_mosaic_latch.state(io);
    obj_mosaic_latch.state(io);
    bg_mosaic_line.state(io);
    obj_mosaic_line.state(io);
    blend_cnt.state(io);
    blend_alpha.state(io);
    eva.state(io);
    evb.state(io);
    evy.state(io);
    num_sprites.state(io);
}

fn state_vertex(v: &mut Vertex, io: &mut StateIo) {
    let Vertex {
        position,
        color,
        tex_coords,
        clipped,
        final_position,
        final_color,
        hires_position,
    } = v;
    state_i32_slice(position, io);
    state_i32_slice(color, io);
    state_i16_slice(tex_coords, io);
    clipped.state(io);
    state_i32_slice(final_position, io);
    state_i32_slice(final_color, io);
    state_i32_slice(hires_position, io);
}

fn state_polygon(p: &mut Polygon, io: &mut StateIo) {
    let Polygon {
        vertices,
        num_vertices,
        final_z,
        final_w,
        w_buffer,
        attr,
        tex_param,
        tex_palette,
        degenerate,
        facing_view,
        translucent,
        is_shadow_mask,
        is_shadow,
        poly_type,
        v_top,
        v_bottom,
        y_top,
        y_bottom,
        x_top,
        x_bottom,
        sort_key,
    } = p;
    state_u32_slice(vertices, io);
    num_vertices.state(io);
    state_i32_slice(final_z, io);
    state_i32_slice(final_w, io);
    w_buffer.state(io);
    attr.state(io);
    tex_param.state(io);
    tex_palette.state(io);
    degenerate.state(io);
    facing_view.state(io);
    translucent.state(io);
    is_shadow_mask.state(io);
    is_shadow.state(io);
    poly_type.state(io);
    v_top.state(io);
    v_bottom.state(io);
    y_top.state(io);
    y_bottom.state(io);
    x_top.state(io);
    x_bottom.state(io);
    sort_key.state(io);
}

fn state_gpu3d(g: &mut Gpu3d, io: &mut StateIo) {
    io.section(*b"GX3D", 1, |io, _| {
        let Gpu3d {
            cmd_fifo,
            cmd_pipe,
            cmd_stall_queue,
            zero_dot_w_limit,
            gx_stat,
            exec_params,
            exec_param_count,
            cycle_count,
            vertex_pipeline,
            normal_pipeline,
            polygon_pipeline,
            vertex_slot_counter,
            vertex_slots_free,
            num_push_pop_commands,
            num_test_commands,
            matrix_mode,
            proj_matrix,
            pos_matrix,
            vec_matrix,
            tex_matrix,
            clip_matrix,
            clip_matrix_dirty,
            viewport,
            proj_matrix_stack,
            pos_matrix_stack,
            vec_matrix_stack,
            tex_matrix_stack,
            proj_stack_ptr,
            pos_stack_ptr,
            tex_stack_ptr,
            num_commands,
            cur_command,
            param_count,
            total_params,
            geometry_enabled,
            rendering_enabled,
            disp_cnt,
            alpha_ref_val,
            alpha_ref,
            toon_table,
            edge_table,
            fog_color,
            fog_offset,
            fog_density_table,
            clear_attr1,
            clear_attr2,
            render_disp_cnt,
            render_alpha_ref,
            render_toon_table,
            render_edge_table,
            render_fog_color,
            render_fog_offset,
            render_fog_shift,
            render_fog_density_table,
            render_clear_attr1,
            render_clear_attr2,
            render_frame_identical,
            render_x_pos,
            abort_frame,
            timestamp,
            polygon_mode,
            cur_vertex,
            vertex_color,
            tex_coords,
            raw_tex_coords,
            normal,
            light_direction,
            spec_recip,
            light_color,
            mat_diffuse,
            mat_ambient,
            mat_specular,
            mat_emission,
            use_shininess_table,
            shininess_table,
            polygon_attr,
            cur_polygon_attr,
            tex_param,
            tex_palette,
            pos_test_result,
            vec_test_result,
            temp_vertex_buffer,
            vertex_num,
            vertex_num_in_poly,
            num_consecutive_polygons,
            last_strip_polygon,
            num_opaque_polygons,
            vertex_ram,
            polygon_ram,
            num_vertices,
            num_polygons,
            cur_ram_bank,
            render_polygon_ram,
            render_num_polygons,
            flush_request,
            flush_attributes,
        } = g;

        state_fifo_gx(cmd_fifo, io);
        state_fifo_gx(cmd_pipe, io);
        state_fifo_gx(cmd_stall_queue, io);
        zero_dot_w_limit.state(io);
        gx_stat.state(io);
        state_u32_slice(exec_params, io);
        state_usize(exec_param_count, io);
        cycle_count.state(io);
        vertex_pipeline.state(io);
        normal_pipeline.state(io);
        polygon_pipeline.state(io);
        vertex_slot_counter.state(io);
        vertex_slots_free.state(io);
        num_push_pop_commands.state(io);
        num_test_commands.state(io);
        matrix_mode.state(io);
        state_i32_slice(proj_matrix, io);
        state_i32_slice(pos_matrix, io);
        state_i32_slice(vec_matrix, io);
        state_i32_slice(tex_matrix, io);
        state_i32_slice(clip_matrix, io);
        clip_matrix_dirty.state(io);
        state_u32_slice(viewport, io);
        state_i32_slice(proj_matrix_stack, io);
        for m in pos_matrix_stack.iter_mut() {
            state_i32_slice(m, io);
        }
        for m in vec_matrix_stack.iter_mut() {
            state_i32_slice(m, io);
        }
        state_i32_slice(tex_matrix_stack, io);
        proj_stack_ptr.state(io);
        pos_stack_ptr.state(io);
        tex_stack_ptr.state(io);
        num_commands.state(io);
        cur_command.state(io);
        param_count.state(io);
        total_params.state(io);
        geometry_enabled.state(io);
        rendering_enabled.state(io);
        disp_cnt.state(io);
        alpha_ref_val.state(io);
        alpha_ref.state(io);
        state_u16_slice(toon_table, io);
        state_u16_slice(edge_table, io);
        fog_color.state(io);
        fog_offset.state(io);
        io.bytes(fog_density_table);
        clear_attr1.state(io);
        clear_attr2.state(io);
        render_disp_cnt.state(io);
        render_alpha_ref.state(io);
        state_u16_slice(render_toon_table, io);
        state_u16_slice(render_edge_table, io);
        render_fog_color.state(io);
        render_fog_offset.state(io);
        render_fog_shift.state(io);
        io.bytes(render_fog_density_table);
        render_clear_attr1.state(io);
        render_clear_attr2.state(io);
        render_frame_identical.state(io);
        render_x_pos.state(io);
        abort_frame.state(io);
        timestamp.state(io);
        polygon_mode.state(io);
        state_i16_slice(cur_vertex, io);
        io.bytes(vertex_color);
        state_i16_slice(tex_coords, io);
        state_i16_slice(raw_tex_coords, io);
        state_i16_slice(normal, io);
        for dir in light_direction.iter_mut() {
            state_i16_slice(dir, io);
        }
        state_i32_slice(spec_recip, io);
        for col in light_color.iter_mut() {
            io.bytes(col);
        }
        io.bytes(mat_diffuse);
        io.bytes(mat_ambient);
        io.bytes(mat_specular);
        io.bytes(mat_emission);
        use_shininess_table.state(io);
        io.bytes(shininess_table);
        polygon_attr.state(io);
        cur_polygon_attr.state(io);
        tex_param.state(io);
        tex_palette.state(io);
        state_i32_slice(pos_test_result, io);
        state_i16_slice(vec_test_result, io);
        for v in temp_vertex_buffer.iter_mut() {
            state_vertex(v, io);
        }
        vertex_num.state(io);
        state_usize(vertex_num_in_poly, io);
        num_consecutive_polygons.state(io);
        state_opt_u32(last_strip_polygon, io);
        num_opaque_polygons.state(io);
        num_vertices.state(io);
        num_polygons.state(io);
        state_usize(cur_ram_bank, io);
        state_usize(render_num_polygons, io);
        flush_request.state(io);
        flush_attributes.state(io);

        // Save both vertex/polygon RAM banks cleanly (both active and render banks).
        let rend_bank = *cur_ram_bank ^ 1;
        let cur_v_base = *cur_ram_bank * 6144;
        let cur_p_base = *cur_ram_bank * 2048;
        let rend_v_base = rend_bank * 6144;
        let rend_p_base = rend_bank * 2048;

        let cur_v_len = (*num_vertices as usize).min(6144);
        for v in &mut vertex_ram[cur_v_base..cur_v_base + cur_v_len] {
            state_vertex(v, io);
        }
        let cur_p_len = (*num_polygons as usize).min(2048);
        for p in &mut polygon_ram[cur_p_base..cur_p_base + cur_p_len] {
            state_polygon(p, io);
        }

        let rend_p_len = (*render_num_polygons).min(2048);
        state_u32_slice(&mut render_polygon_ram[..rend_p_len], io);
        // Compute max vertex index referenced by the render bank.
        let mut rend_v_count: u32 = if !io.loading() {
            let mut max_idx = 0u32;
            for &pi in &render_polygon_ram[..rend_p_len] {
                let p = &polygon_ram[pi as usize];
                for &vi in &p.vertices[..(p.num_vertices as usize).min(10)] {
                    let local = vi.saturating_sub(rend_v_base as u32);
                    if local + 1 > max_idx {
                        max_idx = local + 1;
                    }
                }
            }
            max_idx.min(6144)
        } else {
            0
        };
        rend_v_count.state(io);
        let rend_v_len = (rend_v_count as usize).min(6144);
        for v in &mut vertex_ram[rend_v_base..rend_v_base + rend_v_len] {
            state_vertex(v, io);
        }
        for i in 0..rend_p_len {
            let pi = (render_polygon_ram[i] as usize).min(rend_p_base + 2047);
            state_polygon(&mut polygon_ram[pi], io);
        }
    });
}

fn state_gpu(gpu: &mut Gpu, io: &mut StateIo) {
    state_vram(&mut gpu.vram, io);
    io.section(*b"GPU2", 1, |io, _| {
        state_gpu2d(&mut gpu.gpu2d_a, io);
        state_gpu2d(&mut gpu.gpu2d_b, io);
        state_u16_slice(&mut gpu.disp_stat, io);
        state_u16_slice(&mut gpu.v_match, io);
        gpu.v_count.state(io);
        gpu.v_count_override.state(io);
        gpu.next_v_count.state(io);
        gpu.total_scanlines.state(io);
        gpu.master_brightness_a.state(io);
        gpu.master_brightness_b.state(io);
        gpu.capture_cnt.state(io);
        gpu.capture_enable.state(io);
        state_u16_slice(&mut gpu.disp_fifo, io);
        state_usize(&mut gpu.disp_fifo_read_ptr, io);
        state_usize(&mut gpu.disp_fifo_write_ptr, io);
        state_u16_slice(&mut gpu.disp_fifo_buffer, io);
        gpu.run_fifo.state(io);
        gpu.screens_enabled.state(io);
        gpu.screen_swap.state(io);
        state_usize(&mut gpu.back_buffer, io);
        let front = gpu.back_buffer ^ 1;
        state_u32_slice(&mut gpu.framebuffers[front][0][..], io);
        state_u32_slice(&mut gpu.framebuffers[front][1][..], io);
    });
    state_gpu3d(&mut gpu.gpu3d, io);
}

fn state_bus(bus: &mut Bus, io: &mut StateIo) {
    io.section(*b"BUS\0", 1, |io, _| {
        io.bytes(&mut bus.main_ram[..]);
        io.bytes(&mut bus.shared_wram[..]);
        io.bytes(&mut bus.arm7_wram[..]);
        bus.arm7_bios_prot.state(io);
        bus.wram_cnt.state(io);
        state_usize(&mut bus.cur_cpu, io);
        state_u64_slice(&mut bus.cpu_timestamp, io);
        state_u64_slice(&mut bus.cpu_target, io);
        state_u32_slice(&mut bus.ime, io);
        state_u32_slice(&mut bus.ie, io);
        state_u32_slice(&mut bus.if_reg, io);
        io.bytes(&mut bus.halt_req);
        bus.cpu_stop.state(io);
        state_u16_slice(&mut bus.ex_mem_cnt, io);
        bus.post_flag9.state(io);
        bus.post_flag7.state(io);
        bus.power_control9.state(io);
        bus.power_control7.state(io);
        bus.wifi_wait_cnt.state(io);
        bus.key_input.state(io);
        state_u16_slice(&mut bus.key_cnt, io);
        bus.rcnt.state(io);
        bus.gba_open_bus_decay.state(io);
        bus.running.state(io);
        bus.num_frames.state(io);
        bus.num_lag_frames.state(io);
        bus.lag_frame_flag.state(io);
        bus.frame_start_timestamp.state(io);
        bus.last_sys_clock_cycles.state(io);
        state_u32_slice(&mut bus.dma9_fill, io);
        for d in &mut bus.dmas {
            state_dma(d, io);
        }
    });
    state_scheduler(&mut bus.scheduler, io);
    state_timers(&mut bus.timers, io);
    state_ipc(&mut bus.ipc, io);
    state_math(&mut bus.math, io);
    state_wifi(&mut bus.wifi, io);
    state_rtc(&mut bus.rtc, io);
    state_spi(&mut bus.spi, io);
    state_cart_slot(&mut bus.cart_slot, io);
    state_spu(&mut bus.spu, io);
    state_gpu(&mut bus.gpu, io);
}

fn state_nds(nds: &mut Nds, io: &mut StateIo) {
    state_arm9(&mut nds.arm9, io);
    state_arm7(&mut nds.arm7, io);
    state_bus(&mut nds.bus, io);
}

impl Nds {
    /// Serializes the complete console state into a deterministic byte stream.
    #[must_use]
    pub fn save_state(&mut self) -> Vec<u8> {
        self.arm9.fill_pipeline(&mut self.bus);
        self.arm7.fill_pipeline(&mut self.bus);
        let mut io = StateIo::save();
        state_nds(self, &mut io);
        io.into_bytes()
    }

    /// Restores the complete console state from a byte stream produced by [`Nds::save_state`].
    ///
    /// # Errors
    /// Returns an error if the savestate framing is invalid, truncated, incompatible, or
    /// refers to a cartridge when none is inserted.
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), String> {
        forge_state::check(bytes)?;
        let mut io = StateIo::load(bytes.to_vec());
        state_nds(self, &mut io);
        if let Some(err) = io.failed() {
            return Err(err.to_string());
        }
        self.bus.rebuild_after_load();
        self.arm9.update_dtcm_setting();
        self.arm9.update_itcm_setting();
        self.arm9.update_pu_regions(&self.bus, true);
        self.bus.arm9_timings_dirty = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_synthetic_rom() -> Vec<u8> {
        let mut rom = vec![0u8; 0x20000];
        rom[0x00..0x0C].copy_from_slice(b"STATETEST   ");
        rom[0x0C..0x10].copy_from_slice(b"STST");
        rom[0x10..0x12].copy_from_slice(b"01");
        rom[0x14] = 0;

        rom[0x20..0x24].copy_from_slice(&0x8000u32.to_le_bytes());
        rom[0x24..0x28].copy_from_slice(&0x0200_0000u32.to_le_bytes());
        rom[0x28..0x2C].copy_from_slice(&0x0200_0000u32.to_le_bytes());
        rom[0x2C..0x30].copy_from_slice(&0x100u32.to_le_bytes());

        rom[0x30..0x34].copy_from_slice(&0x9000u32.to_le_bytes());
        rom[0x34..0x38].copy_from_slice(&0x0238_0000u32.to_le_bytes());
        rom[0x38..0x3C].copy_from_slice(&0x0238_0000u32.to_le_bytes());
        rom[0x3C..0x40].copy_from_slice(&0x100u32.to_le_bytes());

        rom[0x68..0x6C].copy_from_slice(&0x0000_0000u32.to_le_bytes());
        rom[0x80..0x84].copy_from_slice(&0x20000u32.to_le_bytes());
        rom[0x84..0x88].copy_from_slice(&0x200u32.to_le_bytes());

        // ARM9 increments backdrop color each frame in a tight loop.
        let arm9_code: [u32; 6] = [
            0xE3A0_0301, // mov r0, #0x04000000
            0xE3A0_1000, // mov r1, #0
            0xE3A0_2205, // mov r2, #0x05000000
            0xE281_1001, // loop: add r1, r1, #1
            0xE1C2_10B0, // strh r1, [r2]
            0xEAFF_FFFC, // b loop
        ];
        for (i, w) in arm9_code.iter().enumerate() {
            rom[0x8000 + i * 4..0x8004 + i * 4].copy_from_slice(&w.to_le_bytes());
        }
        // ARM7 tight idle loop.
        rom[0x9000..0x9004].copy_from_slice(&0xEAFF_FFFEu32.to_le_bytes());

        let crc = crate::spi::crc16(&rom[0..0x15E], 0xFFFF);
        rom[0x15E..0x160].copy_from_slice(&crc.to_le_bytes());
        rom
    }

    #[test]
    fn savestate_round_trip_is_deterministic() {
        let rom = make_synthetic_rom();
        let mut nds = Nds::new();
        nds.load_rom(&rom, None).unwrap();
        for _ in 0..3 {
            nds.run_frame();
        }
        let saved = nds.save_state();
        for _ in 0..3 {
            nds.run_frame();
        }
        let expected_top = *nds.framebuffer_top();
        let expected_a9_pc = nds.arm9.state.r[15];
        let expected_a9_r1 = nds.arm9.state.r[1];
        let expected_ts = nds.bus.cpu_timestamp;

        nds.load_state(&saved).unwrap();
        for _ in 0..3 {
            nds.run_frame();
        }
        assert_eq!(*nds.framebuffer_top(), expected_top);
        assert_eq!(nds.arm9.state.r[15], expected_a9_pc);
        assert_eq!(nds.arm9.state.r[1], expected_a9_r1);
        assert_eq!(nds.bus.cpu_timestamp, expected_ts);
    }

    #[test]
    fn savestate_rejects_truncated_data() {
        let mut nds = Nds::new();
        assert!(nds.load_state(b"BAD").is_err());
    }
}
