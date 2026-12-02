//! CPU / RAM dials, sparklines, disks, network and top processes.

use super::*;
use crate::scene::{fmt_bytes, fmt_rate, load_color, spark_points, Cmd};

pub fn build(c: &mut C, v: &HubView, mut y: f32) -> f32 {
    let (pal, lux) = (c.pal, c.lux);
    let s = v.snapshot;

    let cw = (IW - 10.0) / 2.0;
    let cpu_sub = format!("{:.2} GHz", s.cpu.freq_mhz as f32 / 1000.0);
    let ram_sub = format!("{} / {}", fmt_bytes(s.memory.used_bytes), fmt_bytes(s.memory.total_bytes));
    for (x, name, sub, pct, hist, color) in [
        (L, "CPU", cpu_sub, s.cpu.usage_pct, &s.cpu_history, pal.accent),
        (L + cw + 10.0, "RAM", ram_sub, s.memory.usage_pct, &s.ram_history, lux),
    ] {
        c.card(Rect::new(x, y, cw, 148.0));
        c.text(Rect::new(x + 12.0, y + 10.0, 56.0, 20.0), name, Font::UiBold, color, Align::Left);
        c.text(Rect::new(x + 68.0, y + 10.0, cw - 80.0, 20.0), sub, Font::Small, pal.muted, Align::Right);
        let value = format!("{pct:.0}%");
        c.text(Rect::new(x + 12.0, y + 32.0, 96.0, 30.0), value, Font::MonoBig, pal.text, Align::Left);
        c.progress(Rect::new(x + 12.0, y + 68.0, cw - 24.0, 6.0), pct, load_color(&pal, pct));
        let g = Rect::new(x + 12.0, y + 84.0, cw - 24.0, 52.0);
        for i in 0..=2 {
            let ly = g.y + g.h * i as f32 / 2.0;
            let lc = ThemePalette::with_alpha(pal.border, 0x28);
            c.push(Cmd::Line { a: (g.x, ly), b: (g.right(), ly), color: lc, width: 1.0 });
        }
        let points = spark_points(hist, 60, g);
        if !points.is_empty() {
            c.push(Cmd::Spark { points, color, fill: ThemePalette::with_alpha(color, 0x55), base_y: g.bottom() });
        }
    }
    y += 158.0;

    // Live GPU load, dedicated VRAM, FPS and frame times (zero injection).
    let g = &s.gpu;
    c.card(Rect::new(L, y, IW, 114.0));
    let gpu_tint = if g.active { load_color(&pal, g.load_pct) } else { pal.muted };
    c.text(Rect::new(L + 12.0, y + 10.0, 120.0, 20.0), "GPU and frames", Font::UiBold, pal.text, Align::Left);
    let gpu_right = if g.active {
        let vram = if g.vram_used_bytes > 0 {
            format!("{} VRAM", fmt_bytes(g.vram_used_bytes))
        } else {
            "VRAM --".into()
        };
        if g.process_name.is_empty() { vram } else { format!("{} · {vram}", g.process_name) }
    } else {
        "Idle / desktop".into()
    };
    c.text(Rect::new(L + 136.0, y + 10.0, IW - 148.0, 20.0), gpu_right, Font::Small, pal.muted, Align::Right);
    c.text(Rect::new(L + 12.0, y + 32.0, 88.0, 28.0), format!("{:.0}%", g.load_pct), Font::MonoBig, gpu_tint, Align::Left);
    let (frame_info, has_fps) = match (g.fps, g.frame_time_ms, g.frame_time_p99_ms) {
        (Some(fps), Some(ft), Some(p99)) => {
            let low = (1000.0 / p99.max(0.1)).clamp(0.0, fps);
            (format!("{fps:.0} FPS · {ft:.1} ms  (1% low {low:.0})"), true)
        }
        (Some(fps), Some(ft), None) => (format!("{fps:.0} FPS · {ft:.1} ms"), true),
        _ if g.active => ("GPU active · RTSS / PresentMon standby".into(), false),
        _ => ("Zero-injection PDH standby".into(), false),
    };
    c.text(
        Rect::new(L + 104.0, y + 36.0, IW - 116.0, 22.0),
        frame_info,
        if has_fps { Font::UiBold } else { Font::Small },
        if has_fps { pal.text } else { pal.muted },
        Align::Right,
    );
    c.progress(Rect::new(L + 12.0, y + 63.0, IW - 24.0, 5.0), g.load_pct, gpu_tint);
    let sg = Rect::new(L + 12.0, y + 74.0, IW - 24.0, 30.0);
    c.push(Cmd::Line {
        a: (sg.x, sg.y + sg.h * 0.5),
        b: (sg.right(), sg.y + sg.h * 0.5),
        color: ThemePalette::with_alpha(pal.border, 0x28),
        width: 1.0,
    });
    let g_points = spark_points(&s.gpu_history, 60, sg);
    if !g_points.is_empty() {
        c.push(Cmd::Spark { points: g_points, color: pal.accent, fill: ThemePalette::with_alpha(pal.accent, 0x45), base_y: sg.bottom() });
    }
    y += 124.0;

    // Per-core bars, wrapped at 32 per row.
    let n = s.cpu.per_core.len();
    y = section(c, y, &format!("{n} logical cores"), &s.cpu.brand);
    for row in s.cpu.per_core.chunks(32) {
        let bw = IW / n.clamp(1, 32) as f32;
        for (i, pct) in row.iter().enumerate() {
            let slot = Rect::new(L + bw * i as f32 + 1.0, y, (bw - 2.0).max(1.0), 30.0);
            c.fill(slot, 2.0, pal.pill_bg);
            let pct = if pct.is_finite() { pct.clamp(0.0, 100.0) } else { 0.0 };
            let fh = slot.h * pct / 100.0;
            if fh >= 1.0 {
                c.fill(Rect::new(slot.x, slot.bottom() - fh, slot.w, fh), 1.5, load_color(&pal, pct));
            }
        }
        y += 34.0;
    }
    y += 4.0;

    y = section(c, y, "Storage", "");
    let swap = format!("{} / {}", fmt_bytes(s.memory.swap_used_bytes), fmt_bytes(s.memory.swap_total_bytes));
    y = usage_row(c, y, "Swap", percent(s.memory.swap_used_bytes, s.memory.swap_total_bytes), &swap);
    for d in s.disks.iter().take(8) {
        let used = d.total_bytes.saturating_sub(d.available_bytes);
        let detail = format!("{} free / {}", fmt_bytes(d.available_bytes), fmt_bytes(d.total_bytes));
        y = usage_row(c, y, d.mount.trim_end_matches('\\'), percent(used, d.total_bytes), &detail);
    }
    y += 6.0;

    c.card(Rect::new(L, y, IW, 34.0));
    let net = format!("↓ {}/s   ↑ {}/s", fmt_rate(s.network.rx_bytes_per_sec), fmt_rate(s.network.tx_bytes_per_sec));
    c.text(Rect::new(L + 12.0, y, 200.0, 34.0), net, Font::UiBold, pal.text, Align::Left);
    let iface = s.network.interface_name.clone();
    c.text(Rect::new(L + 220.0, y, IW - 232.0, 34.0), iface, Font::Small, pal.muted, Align::Right);
    y += 44.0;

    y = section(c, y, "Top processes", "by memory");
    let right = R;
    for p in s.top_processes.iter().take(8) {
        let r = Rect::new(L, y, IW, 24.0);
        if c.hovered(&r) {
            c.fill(r, 5.0, pal.pill_bg);
        }
        let cpu = format!("{:.1}%", p.cpu_pct);
        c.text(Rect::new(L + 6.0, y, IW - 206.0, 24.0), &*p.name, Font::Ui, pal.text, Align::Left);
        c.text(Rect::new(right - 196.0, y, 58.0, 24.0), cpu, Font::Mono, pal.muted, Align::Right);
        let mem = fmt_bytes(p.memory_bytes);
        c.text(Rect::new(right - 136.0, y, 72.0, 24.0), mem, Font::Mono, pal.text, Align::Right);
        let armed = v.armed_kill == Some(p.pid);
        c.button(
            Rect::new(right - 56.0, y + 2.0, 52.0, 20.0),
            if armed { "Sure?" } else { "Kill" },
            Font::Small,
            pal.crit,
            armed,
            HubAction::Kill { pid: p.pid, name: p.name.clone() },
        );
        y += 25.0;
    }
    y
}

fn usage_row(c: &mut C, y: f32, label: &str, pct: f32, detail: &str) -> f32 {
    let pal = c.pal;
    c.text(Rect::new(L, y, 46.0, 20.0), label, Font::Small, pal.text, Align::Left);
    c.progress(Rect::new(L + 50.0, y + 7.0, IW - 220.0, 7.0), pct, load_color(&pal, pct));
    c.text(Rect::new(R - 164.0, y, 164.0, 20.0), detail, Font::Small, pal.muted, Align::Right);
    y + 21.0
}
