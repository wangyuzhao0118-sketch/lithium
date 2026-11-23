//! 线框、方块、盲文点阵和 Powerline 符号按格子自绘。
//!
//! 字体里的这些字形撑不满行高，htop / tmux / vim 分屏的边框上下行之间会出现缝隙，
//! btop 的盲文图表也会对不齐。这里直接画矩形和路径，相邻格子严丝合缝。
use gpui::{Bounds, Hsla, PathBuilder, Pixels, Window, fill, point, px};

/// 这个字符是否由这里自绘
pub fn handles(c: char) -> bool {
    matches!(c as u32, 0x2500..=0x259F | 0x2801..=0x28FF | 0xE0B0..=0xE0B7)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum W {
    N,
    L,
    H,
    D,
}

/// U+2500–U+257F 中由直线组成的字符：上、右、下、左四个方向各自的线型
fn line_spec(c: char) -> Option<[W; 4]> {
    // 每 4 个字符描述一个码位（上 右 下 左）：0 无，L 细，H 粗，D 双线；空格表示不在此表
    const T1: &str = concat!(
        "0L0L0H0HL0L0H0H0", // 2500-2503
        "                                ", // 2504-250B 虚线
        "0LL00HL00LH00HH0", // 250C-250F
        "00LL00LH00HL00HH", // 2510-2513
        "LL00LH00HL00HH00", // 2514-2517
        "L00LL00HH00LH00H", // 2518-251B
        "LLL0LHL0HLL0LLH0", // 251C-251F
        "HLH0HHL0LHH0HHH0", // 2520-2523
        "L0LLL0LHH0LLL0HL", // 2524-2527
        "H0HLH0LHL0HHH0HH", // 2528-252B
        "0LLL0LLH0HLL0HLH", // 252C-252F
        "0LHL0LHH0HHL0HHH", // 2530-2533
        "LL0LLL0HLH0LLH0H", // 2534-2537
        "HL0LHL0HHH0LHH0H", // 2538-253B
        "LLLLLLLHLHLLLHLH", // 253C-253F
        "HLLLLLHLHLHLHLLH", // 2540-2543
        "HHLLLLHHLHHLHHLH", // 2544-2547
        "LHHHHLHHHHHLHHHH", // 2548-254B
    );
    const T2: &str = concat!(
        "0D0DD0D00DL00LD0", // 2550-2553
        "0DD000LD00DL00DD", // 2554-2557
        "LD00DL00DD00L00D", // 2558-255B
        "D00LD00DLDL0DLD0", // 255C-255F
        "DDD0L0LDD0DLD0DD", // 2560-2563
        "0DLD0LDL0DDDLD0D", // 2564-2567
        "DL0LDD0DLDLDDLDL", // 2568-256B
        "DDDD",             // 256C
    );
    const T3: &str = concat!(
        "000LL0000L0000L0", // 2574-2577
        "000HH0000H0000H0", // 2578-257B
        "0H0LL0H00L0HH0L0", // 257C-257F
    );
    let u = c as u32;
    let (table, idx) = match u {
        0x2500..=0x254B => (T1, u - 0x2500),
        0x2550..=0x256C => (T2, u - 0x2550),
        0x2574..=0x257F => (T3, u - 0x2574),
        _ => return None,
    };
    let s = &table.as_bytes()[idx as usize * 4..idx as usize * 4 + 4];
    if s[0] == b' ' {
        return None;
    }
    let w = |b: u8| match b {
        b'L' => W::L,
        b'H' => W::H,
        b'D' => W::D,
        _ => W::N,
    };
    Some([w(s[0]), w(s[1]), w(s[2]), w(s[3])])
}

/// 绘制用到的格子几何（逻辑像素，已对齐到物理像素）
struct Cell {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    cx: f32,
    cy: f32,
    light: f32,
    heavy: f32,
    scale: f32,
}

impl Cell {
    fn snap(&self, v: f32) -> f32 {
        (v * self.scale).round() / self.scale
    }

    fn rect(&self, window: &mut Window, color: Hsla, x0: f32, y0: f32, x1: f32, y1: f32) {
        let (x0, x1) = (self.snap(x0.min(x1)), self.snap(x0.max(x1)));
        let (y0, y1) = (self.snap(y0.min(y1)), self.snap(y0.max(y1)));
        if x1 > x0 && y1 > y0 {
            window.paint_quad(fill(Bounds::from_corners(point(px(x0), px(y0)), point(px(x1), px(y1))), color));
        }
    }

    fn thick(&self, w: W) -> f32 {
        match w {
            W::N => 0.0,
            W::L | W::D => self.light,
            W::H => self.heavy,
        }
    }

    /// 双线两条线的中心到中线的距离
    fn gap(&self) -> f32 {
        self.light
    }
}

pub fn paint(c: char, bounds: Bounds<Pixels>, font_size: f32, color: Hsla, window: &mut Window) {
    let scale = window.scale_factor();
    let snap = |v: f32| (v * scale).round() / scale;
    let x0 = snap(f32::from(bounds.origin.x));
    let y0 = snap(f32::from(bounds.origin.y));
    let x1 = snap(f32::from(bounds.origin.x + bounds.size.width));
    let y1 = snap(f32::from(bounds.origin.y + bounds.size.height));
    let light = snap((font_size / 13.0).max(1.0)).max(1.0 / scale);
    let heavy = snap(light * 2.0);
    // 让线条中心落在像素网格上，细线才清晰
    let center = |a: f32, b: f32| {
        let lo = snap((a + b) / 2.0 - light / 2.0);
        lo + light / 2.0
    };
    let cell = Cell { x0, y0, x1, y1, cx: center(x0, x1), cy: center(y0, y1), light, heavy, scale };
    let u = c as u32;

    if let Some(spec) = line_spec(c) {
        lines(&cell, spec, color, window);
        return;
    }
    match u {
        0x2504..=0x250B | 0x254C..=0x254F => dashes(&cell, u, color, window),
        0x256D..=0x2570 => arc(&cell, u, color, window),
        0x2571..=0x2573 => diagonal(&cell, u, color, window),
        0x2580..=0x259F => block(&cell, u, color, window),
        0x2801..=0x28FF => braille(&cell, u, color, window),
        0xE0B0..=0xE0B7 => powerline(&cell, u, color, window),
        _ => {}
    }
}

#[derive(Clone, Copy)]
enum Dir {
    Up,
    Right,
    Down,
    Left,
}

fn lines(c: &Cell, [u, r, d, l]: [W; 4], color: Hsla, window: &mut Window) {
    for (dir, w, o, pm, pp) in [
        (Dir::Up, u, d, l, r),
        (Dir::Right, r, l, u, d),
        (Dir::Down, d, u, l, r),
        (Dir::Left, l, r, u, d),
    ] {
        if w == W::N {
            continue;
        }
        for (across, t, start) in segment(c, w, o, pm, pp) {
            // across：垂直于线方向的偏移（左/上为负）；start：从中心沿线方向的起点
            match dir {
                Dir::Right => c.rect(window, color, c.cx + start, c.cy + across - t / 2.0, c.x1, c.cy + across + t / 2.0),
                Dir::Left => c.rect(window, color, c.x0, c.cy + across - t / 2.0, c.cx - start, c.cy + across + t / 2.0),
                Dir::Down => c.rect(window, color, c.cx + across - t / 2.0, c.cy + start, c.cx + across + t / 2.0, c.y1),
                Dir::Up => c.rect(window, color, c.cx + across - t / 2.0, c.y0, c.cx + across + t / 2.0, c.cy - start),
            }
        }
    }
}

/// 一个方向上的线段由哪些直线组成：(横向偏移, 粗细, 起点)。
/// o 为对面方向的线型，pm / pp 为两侧（左或上 / 右或下）垂直方向的线型。
fn segment(c: &Cell, w: W, o: W, pm: W, pp: W) -> Vec<(f32, f32, f32)> {
    let g = c.gap();
    let lt = c.light;
    if w != W::D {
        let t = c.thick(w);
        let start = if pm == W::D || pp == W::D {
            if o != W::N {
                -(g + lt / 2.0) // 穿过双线
            } else if pm == W::D && pp == W::D {
                g - lt / 2.0 // 丁字：停在近侧那条线
            } else {
                -(g + lt / 2.0) // 拐角：延伸到远侧那条线
            }
        } else if pm == W::N && pp == W::N {
            0.0
        } else {
            -(c.thick(pm).max(c.thick(pp)) / 2.0)
        };
        return vec![(0.0, t, start)];
    }
    let mut out = Vec::with_capacity(2);
    for (s, ps, po) in [(-1.0f32, pm, pp), (1.0, pp, pm)] {
        let start = match ps {
            W::D => g - lt / 2.0, // 内侧拐角
            W::L | W::H => {
                if o != W::N {
                    0.0
                } else {
                    -c.thick(ps) / 2.0
                }
            }
            W::N => match po {
                W::D => -(g + lt / 2.0), // 外侧拐角
                W::L | W::H => -c.thick(po) / 2.0,
                W::N => 0.0,
            },
        };
        out.push((s * g, lt, start));
    }
    out
}

fn dashes(c: &Cell, u: u32, color: Hsla, window: &mut Window) {
    let (n, heavy, vertical) = match u {
        0x2504 => (3, false, false),
        0x2505 => (3, true, false),
        0x2506 => (3, false, true),
        0x2507 => (3, true, true),
        0x2508 => (4, false, false),
        0x2509 => (4, true, false),
        0x250A => (4, false, true),
        0x250B => (4, true, true),
        0x254C => (2, false, false),
        0x254D => (2, true, false),
        0x254E => (2, false, true),
        _ => (2, true, true),
    };
    let t = if heavy { c.heavy } else { c.light };
    let (a0, a1) = if vertical { (c.y0, c.y1) } else { (c.x0, c.x1) };
    let step = (a1 - a0) / n as f32;
    let gap = (step * 0.35).max(1.0);
    for i in 0..n {
        let s = a0 + step * i as f32 + gap / 2.0;
        let e = a0 + step * (i + 1) as f32 - gap / 2.0;
        if vertical {
            c.rect(window, color, c.cx - t / 2.0, s, c.cx + t / 2.0, e);
        } else {
            c.rect(window, color, s, c.cy - t / 2.0, e, c.cy + t / 2.0);
        }
    }
}

fn pt(x: f32, y: f32) -> gpui::Point<Pixels> {
    point(px(x), px(y))
}

fn stroke(window: &mut Window, color: Hsla, width: f32, build: impl FnOnce(&mut PathBuilder)) {
    let mut b = PathBuilder::stroke(px(width));
    build(&mut b);
    if let Ok(p) = b.build() {
        window.paint_path(p, color);
    }
}

fn fill_path(window: &mut Window, color: Hsla, build: impl FnOnce(&mut PathBuilder)) {
    let mut b = PathBuilder::fill();
    build(&mut b);
    if let Ok(p) = b.build() {
        window.paint_path(p, color);
    }
}

fn arc(c: &Cell, u: u32, color: Hsla, window: &mut Window) {
    let r = ((c.x1 - c.x0) / 2.0).min((c.y1 - c.y0) / 2.0);
    // (水平方向那端的 x, 竖直方向那端的 y)
    let (hx, hsign, vy, vsign) = match u {
        0x256D => (c.x1, 1.0, c.y1, 1.0),  // ╭ 向右、向下
        0x256E => (c.x0, -1.0, c.y1, 1.0), // ╮ 向左、向下
        0x256F => (c.x0, -1.0, c.y0, -1.0), // ╯ 向左、向上
        _ => (c.x1, 1.0, c.y0, -1.0),      // ╰ 向右、向上
    };
    stroke(window, color, c.light, |b| {
        b.move_to(pt(hx, c.cy));
        b.line_to(pt(c.cx + hsign * r, c.cy));
        b.curve_to(pt(c.cx, c.cy + vsign * r), pt(c.cx, c.cy));
        b.line_to(pt(c.cx, vy));
    });
}

fn diagonal(c: &Cell, u: u32, color: Hsla, window: &mut Window) {
    stroke(window, color, c.light, |b| {
        if u == 0x2571 || u == 0x2573 {
            b.move_to(pt(c.x1, c.y0));
            b.line_to(pt(c.x0, c.y1));
        }
        if u == 0x2572 || u == 0x2573 {
            b.move_to(pt(c.x0, c.y0));
            b.line_to(pt(c.x1, c.y1));
        }
    });
}

fn block(c: &Cell, u: u32, color: Hsla, window: &mut Window) {
    let (w, h) = (c.x1 - c.x0, c.y1 - c.y0);
    let lower = |f: f32, window: &mut Window| c.rect(window, color, c.x0, c.y1 - h * f, c.x1, c.y1);
    let left = |f: f32, window: &mut Window| c.rect(window, color, c.x0, c.y0, c.x0 + w * f, c.y1);
    match u {
        0x2580 => c.rect(window, color, c.x0, c.y0, c.x1, c.y0 + h / 2.0),
        0x2581..=0x2588 => lower((u - 0x2580) as f32 / 8.0, window),
        0x2589..=0x258F => left((0x2590 - u) as f32 / 8.0, window),
        0x2590 => c.rect(window, color, c.x0 + w / 2.0, c.y0, c.x1, c.y1),
        0x2591..=0x2593 => {
            let a = (u - 0x2590) as f32 * 0.25;
            c.rect(window, color.opacity(a), c.x0, c.y0, c.x1, c.y1);
        }
        0x2594 => c.rect(window, color, c.x0, c.y0, c.x1, c.y0 + h / 8.0),
        0x2595 => c.rect(window, color, c.x1 - w / 8.0, c.y0, c.x1, c.y1),
        _ => {
            // 象限：左上 1，右上 2，左下 4，右下 8
            let bits = match u {
                0x2596 => 4,
                0x2597 => 8,
                0x2598 => 1,
                0x2599 => 1 | 4 | 8,
                0x259A => 1 | 8,
                0x259B => 1 | 2 | 4,
                0x259C => 1 | 2 | 8,
                0x259D => 2,
                0x259E => 2 | 4,
                _ => 2 | 4 | 8,
            };
            let (mx, my) = (c.snap(c.x0 + w / 2.0), c.snap(c.y0 + h / 2.0));
            if bits & 1 != 0 { c.rect(window, color, c.x0, c.y0, mx, my); }
            if bits & 2 != 0 { c.rect(window, color, mx, c.y0, c.x1, my); }
            if bits & 4 != 0 { c.rect(window, color, c.x0, my, mx, c.y1); }
            if bits & 8 != 0 { c.rect(window, color, mx, my, c.x1, c.y1); }
        }
    }
}

fn braille(c: &Cell, u: u32, color: Hsla, window: &mut Window) {
    let bits = u - 0x2800;
    let (w, h) = (c.x1 - c.x0, c.y1 - c.y0);
    let dot = c.snap((w / 2.0).min(h / 4.0) * 0.75).max(1.0 / c.scale);
    // 点位编号：1 2 3 7 在左列从上到下，4 5 6 8 在右列
    const POS: [(u32, usize, usize); 8] = [(0x01, 0, 0), (0x02, 0, 1), (0x04, 0, 2), (0x40, 0, 3), (0x08, 1, 0), (0x10, 1, 1), (0x20, 1, 2), (0x80, 1, 3)];
    for (bit, col, row) in POS {
        if bits & bit == 0 {
            continue;
        }
        let x = c.snap(c.x0 + w * (0.25 + 0.5 * col as f32) - dot / 2.0);
        let y = c.snap(c.y0 + h * (0.125 + 0.25 * row as f32) - dot / 2.0);
        window.paint_quad(
            fill(Bounds::from_corners(pt(x, y), pt(x + dot, y + dot)), color).corner_radii(px(dot / 2.0)),
        );
    }
}

fn powerline(c: &Cell, u: u32, color: Hsla, window: &mut Window) {
    let (x0, y0, x1, y1, cy) = (c.x0, c.y0, c.x1, c.y1, (c.y0 + c.y1) / 2.0);
    let (w, hh) = (x1 - x0, (y1 - y0) / 2.0);
    const K: f32 = 0.5523; // 用三次贝塞尔近似四分之一椭圆
    match u {
        0xE0B0 => fill_path(window, color, |b| b.add_polygon(&[pt(x0, y0), pt(x1, cy), pt(x0, y1)], true)),
        0xE0B2 => fill_path(window, color, |b| b.add_polygon(&[pt(x1, y0), pt(x0, cy), pt(x1, y1)], true)),
        0xE0B1 => stroke(window, color, c.light, |b| b.add_polygon(&[pt(x0, y0), pt(x1, cy), pt(x0, y1)], false)),
        0xE0B3 => stroke(window, color, c.light, |b| b.add_polygon(&[pt(x1, y0), pt(x0, cy), pt(x1, y1)], false)),
        _ => {
            // 半圆：E0B4 / E0B5 向右凸，E0B6 / E0B7 向左凸
            let (base, dir) = if u <= 0xE0B5 { (x0, 1.0) } else { (x1, -1.0) };
            let tip = base + dir * w;
            let build = |b: &mut PathBuilder| {
                b.move_to(pt(base, y0));
                b.cubic_bezier_to(pt(tip, cy), pt(base + dir * K * w, y0), pt(tip, cy - K * hh));
                b.cubic_bezier_to(pt(base, y1), pt(tip, cy + K * hh), pt(base + dir * K * w, y1));
            };
            if u == 0xE0B4 || u == 0xE0B6 {
                fill_path(window, color, |b| {
                    build(b);
                    b.close();
                });
            } else {
                stroke(window, color, c.light, build);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_table() {
        use W::*;
        assert_eq!(line_spec('─'), Some([N, L, N, L]));
        assert_eq!(line_spec('┌'), Some([N, L, L, N]));
        assert_eq!(line_spec('┼'), Some([L, L, L, L]));
        assert_eq!(line_spec('┣'), Some([H, H, H, N]));
        assert_eq!(line_spec('┡'), Some([H, H, L, N]));
        assert_eq!(line_spec('╋'), Some([H, H, H, H]));
        assert_eq!(line_spec('╔'), Some([N, D, D, N]));
        assert_eq!(line_spec('╡'), Some([L, N, L, D]));
        assert_eq!(line_spec('╬'), Some([D, D, D, D]));
        assert_eq!(line_spec('╿'), Some([H, N, L, N]));
        assert_eq!(line_spec('┄'), None);
        assert_eq!(line_spec('╭'), None);
        assert!(handles('█') && handles('⣿') && handles('\u{E0B0}'));
        assert!(!handles('a') && !handles('\u{2800}'));
    }
}
