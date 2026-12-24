//! The light in the notification area: which picture stands for which state, and the
//! pictures, drawn here in the size Windows asks for.

use anyhow::{anyhow, Context, Result};
use lumaclip_core::{Lamp, RecorderHealth};
use windows::core::w;
use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, FindWindowW, HICON, ICONINFO, SM_CXSMICON,
};

/// More steps of the ring could not be told apart at 16 pixels, and each one is a new icon.
const RING_STEPS: u32 = 12;

/// What is drawn. The states differ in shape; the colours only help.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Picture {
    /// `filled` twelfths of the ring in cyan, clockwise from the top.
    Ring { filled: u8, disc: Disc },
    /// A part of a ring around an exclamation mark.
    Missing,
    /// A square with a cross.
    Stopped,
}

/// The middle of the ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Disc {
    /// Pictures are being recorded.
    Lit,
    /// The game is gone, its last minutes are still there.
    Grey,
    None,
}

pub(crate) fn picture_for(health: &RecorderHealth) -> Picture {
    match health.lamp {
        Lamp::Recording => Picture::Ring { filled: RING_STEPS as u8, disc: Disc::Lit },
        Lamp::Filling => Picture::Ring { filled: ring_steps(health), disc: Disc::Lit },
        Lamp::Closed => Picture::Ring { filled: ring_steps(health), disc: Disc::Grey },
        Lamp::Off | Lamp::Waiting | Lamp::Hidden => Picture::Ring { filled: 0, disc: Disc::None },
        Lamp::Missing => Picture::Missing,
        Lamp::Stopped => Picture::Stopped,
    }
}

/// How far a save would reach. A ring that looks whole promises the whole length, so the
/// last step waits until that is true.
fn ring_steps(health: &RecorderHealth) -> u8 {
    let (ready, target) = (health.ready_secs, health.target_secs);
    if target == 0 {
        return 0;
    }
    if ready >= target {
        return RING_STEPS as u8;
    }
    let nearest = (ready * RING_STEPS + target / 2) / target;
    nearest.min(RING_STEPS - 1) as u8
}

type Rgb = [u8; 3];
const CYAN: Rgb = [0x00, 0xcf, 0xfc];
/// Readable on the dark and on the light taskbar (about 4:1 and 3:1).
const GREY: Rgb = [0x7d, 0x87, 0x91];
const WHITE: Rgb = [0xf3, 0xf4, 0xf5];
const BLACK: Rgb = [0x1b, 0x1f, 0x24];
const RED: Rgb = [0xff, 0x74, 0x66];
const CROSS: Rgb = [0x16, 0x04, 0x03];

/// The picture is 22 units wide with 0, 0 in the middle; y grows downwards.
const HALF_WIDTH: f32 = 11.0;
const RING_RADIUS: f32 = 9.3;
const RING_WIDTH: f32 = 2.9;
const DISC_RADIUS: f32 = 4.4;

/// The colour at one point, `None` where the taskbar shows through.
fn colour_at(picture: Picture, light_taskbar: bool, x: f32, y: f32) -> Option<Rgb> {
    let from_middle = x.hypot(y);
    let on_ring = (from_middle - RING_RADIUS).abs() <= RING_WIDTH / 2.0;
    // Part of a full turn, clockwise from the top.
    let turn = (x.atan2(-y) / std::f32::consts::TAU).rem_euclid(1.0);
    match picture {
        Picture::Ring { filled, disc } => {
            if on_ring {
                let lit = turn * (RING_STEPS as f32) < filled as f32;
                return Some(if lit { CYAN } else { GREY });
            }
            match disc {
                Disc::Lit if from_middle <= DISC_RADIUS => Some(CYAN),
                Disc::Grey if from_middle <= DISC_RADIUS => Some(GREY),
                _ => None,
            }
        }
        Picture::Missing => {
            let mark = near_line(x, y, (0.0, -4.6), (0.0, 0.8), 1.45) || x.hypot(y - 4.7) <= 1.65;
            let ink = if light_taskbar { BLACK } else { WHITE };
            (mark || (on_ring && turn < 0.8)).then_some(ink)
        }
        Picture::Stopped => {
            const CORNER: f32 = 5.0;
            let to_corner = |v: f32| (v.abs() - (HALF_WIDTH - 1.0 - CORNER)).max(0.0);
            if to_corner(x).hypot(to_corner(y)) > CORNER {
                return None;
            }
            let cross = near_line(x, y, (-4.2, -4.2), (4.2, 4.2), 1.5)
                || near_line(x, y, (-4.2, 4.2), (4.2, -4.2), 1.5);
            Some(if cross { CROSS } else { RED })
        }
    }
}

/// Whether the point lies within `reach` of the line from `a` to `b`.
fn near_line(x: f32, y: f32, a: (f32, f32), b: (f32, f32), reach: f32) -> bool {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let along = (((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    (x - a.0 - along * dx).hypot(y - a.1 - along * dy) <= reach
}

/// The picture as rows of blue, green, red, opacity, from the top. Each pixel is the mean
/// of 8 by 8 points, which is what makes the edges smooth.
pub(crate) fn draw(picture: Picture, size: usize, light_taskbar: bool) -> Vec<u8> {
    const POINTS: usize = 8;
    let unit = 2.0 * HALF_WIDTH / (size * POINTS) as f32;
    let mut pixels = Vec::with_capacity(size * size * 4);
    for row in 0..size {
        for column in 0..size {
            let (mut sum, mut covered) = ([0u32; 3], 0u32);
            for point in 0..POINTS * POINTS {
                let x = ((column * POINTS + point % POINTS) as f32 + 0.5) * unit - HALF_WIDTH;
                let y = ((row * POINTS + point / POINTS) as f32 + 0.5) * unit - HALF_WIDTH;
                if let Some(colour) = colour_at(picture, light_taskbar, x, y) {
                    covered += 1;
                    for (total, part) in sum.iter_mut().zip(colour) {
                        *total += part as u32;
                    }
                }
            }
            let mean = sum.map(|total| (total / covered.max(1)) as u8);
            let opacity = covered * 255 / (POINTS * POINTS) as u32;
            pixels.extend([mean[2], mean[1], mean[0], opacity as u8]);
        }
    }
    pixels
}

/// What the picture is drawn for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Taskbar {
    pub(crate) icon_px: i32,
    pub(crate) light: bool,
}

/// The taskbar as it is now. LumaClip's own window may be on a screen with another
/// scaling, so the size comes from the taskbar itself.
pub(crate) fn taskbar() -> Taskbar {
    unsafe {
        let dpi = match FindWindowW(w!("Shell_TrayWnd"), None) {
            Ok(bar) => GetDpiForWindow(bar),
            Err(_) => 0,
        };
        let dpi = if dpi == 0 { GetDpiForSystem() } else { dpi };
        let (mut light, mut len) = (0u32, std::mem::size_of::<u32>() as u32);
        let read = RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut light as *mut u32 as *mut _),
            Some(&mut len),
        );
        Taskbar {
            icon_px: GetSystemMetricsForDpi(SM_CXSMICON, dpi).max(16),
            light: read.is_ok() && light != 0,
        }
    }
}

/// The picture as an icon. The caller destroys it.
pub(crate) fn icon(picture: Picture, taskbar: Taskbar) -> Result<HICON> {
    let size = taskbar.icon_px;
    let pixels = draw(picture, size as usize, taskbar.light);
    // Windows takes the shape from the opacity; the mask still has to be there. Its rows
    // are filled up to 16 bits.
    let mask = vec![0u8; (size as usize).div_ceil(16) * 2 * size as usize];
    unsafe {
        let colour = CreateBitmap(size, size, 1, 32, Some(pixels.as_ptr() as *const _));
        let mask = CreateBitmap(size, size, 1, 1, Some(mask.as_ptr() as *const _));
        let icon = if colour.is_invalid() || mask.is_invalid() {
            Err(anyhow!("no bitmap for the light"))
        } else {
            CreateIconIndirect(&ICONINFO {
                fIcon: true.into(),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask,
                hbmColor: colour,
            })
            .context("no icon for the light")
        };
        let _ = DeleteObject(colour);
        let _ = DeleteObject(mask);
        icon
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{GetBitmapBits, HGDIOBJ};
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo};

    fn health(lamp: Lamp, ready_secs: u32, target_secs: u32) -> RecorderHealth {
        RecorderHealth { lamp, ready_secs, target_secs, ..Default::default() }
    }

    const EVERY_PICTURE: [Picture; 6] = [
        Picture::Ring { filled: 12, disc: Disc::Lit },
        Picture::Ring { filled: 5, disc: Disc::Lit },
        Picture::Ring { filled: 5, disc: Disc::Grey },
        Picture::Ring { filled: 0, disc: Disc::None },
        Picture::Missing,
        Picture::Stopped,
    ];

    #[test]
    fn every_state_has_its_picture() {
        let ring = |filled, disc| Picture::Ring { filled, disc };
        for (lamp, ready, picture) in [
            (Lamp::Recording, 118, ring(12, Disc::Lit)),
            (Lamp::Filling, 60, ring(6, Disc::Lit)),
            (Lamp::Closed, 60, ring(6, Disc::Grey)),
            (Lamp::Closed, 120, ring(12, Disc::Grey)),
            (Lamp::Off, 0, ring(0, Disc::None)),
            (Lamp::Waiting, 0, ring(0, Disc::None)),
            (Lamp::Hidden, 90, ring(0, Disc::None)),
            (Lamp::Missing, 120, Picture::Missing),
            (Lamp::Stopped, 120, Picture::Stopped),
        ] {
            assert_eq!(picture_for(&health(lamp, ready, 120)), picture, "{lamp:?}");
        }
    }

    #[test]
    fn the_ring_is_whole_only_when_the_whole_length_is_ready() {
        for target in [15, 30, 120, 600, 1800] {
            let steps = |ready| ring_steps(&health(Lamp::Filling, ready, target));
            assert_eq!(steps(0), 0);
            assert_eq!(steps(target - 1), 11, "of {target}");
            assert_eq!(steps(target), 12);
            assert_eq!(steps(target * 2), 12);
            assert!((0..target).all(|s| steps(s) <= steps(s + 1)), "it never runs back");
        }
        assert_eq!(ring_steps(&health(Lamp::Filling, 10, 0)), 0);
    }

    /// The colour of the pixel at this part of the width and height, `None` where the
    /// taskbar shows through.
    fn at(picture: Picture, size: usize, light: bool, x: f32, y: f32) -> Option<Rgb> {
        let pixels = draw(picture, size, light);
        let i = ((y * size as f32) as usize * size + (x * size as f32) as usize) * 4;
        (pixels[i + 3] > 127).then_some([pixels[i + 2], pixels[i + 1], pixels[i]])
    }

    #[test]
    fn the_ring_fills_clockwise_from_the_top() {
        let quarter = Picture::Ring { filled: 3, disc: Disc::Lit };
        for size in [16, 20, 24, 32, 48] {
            let at = |x, y| at(quarter, size, false, x, y);
            assert_eq!(at(0.80, 0.20), Some(CYAN), "{size} px, upper right");
            assert_eq!(at(0.80, 0.80), Some(GREY), "{size} px, lower right");
            assert_eq!(at(0.20, 0.80), Some(GREY), "{size} px, lower left");
            assert_eq!(at(0.20, 0.20), Some(GREY), "{size} px, upper left");
            assert_eq!(at(0.50, 0.50), Some(CYAN), "{size} px, disc");
            assert_eq!(at(0.50, 0.24), None, "{size} px, between ring and disc");
            assert_eq!(at(0.01, 0.01), None, "{size} px, corner");
        }
    }

    /// Without any colour the states still differ: their outlines are not the same.
    #[test]
    fn the_states_differ_in_shape() {
        for size in [16, 20, 24, 32] {
            let shape = |p| draw(p, size, false).chunks(4).map(|px| px[3] > 127).collect::<Vec<_>>();
            let shapes = [
                shape(Picture::Ring { filled: 0, disc: Disc::None }),
                shape(Picture::Ring { filled: 12, disc: Disc::Lit }),
                shape(Picture::Missing),
                shape(Picture::Stopped),
            ];
            for (i, one) in shapes.iter().enumerate() {
                for other in &shapes[i + 1..] {
                    let different = one.iter().zip(other).filter(|(a, b)| a != b).count();
                    assert!(different * 10 >= size * size / 2, "{different} pixels at {size} px");
                }
            }
        }
    }

    #[test]
    fn the_exclamation_mark_is_dark_on_a_light_taskbar() {
        assert_eq!(at(Picture::Missing, 32, false, 0.5, 0.4), Some(WHITE));
        assert_eq!(at(Picture::Missing, 32, true, 0.5, 0.4), Some(BLACK));
    }

    #[test]
    fn windows_makes_an_icon_of_every_picture_and_keeps_its_pixels() {
        for picture in EVERY_PICTURE {
            for icon_px in [16, 20, 24, 32, 40, 48] {
                let icon = icon(picture, Taskbar { icon_px, light: false }).unwrap();
                let expected = draw(picture, icon_px as usize, false);
                let mut kept = vec![0u8; expected.len()];
                unsafe {
                    let mut info = ICONINFO::default();
                    GetIconInfo(icon, &mut info).unwrap();
                    GetBitmapBits(info.hbmColor, kept.len() as i32, kept.as_mut_ptr() as *mut _);
                    let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
                    let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
                    let _ = DestroyIcon(icon);
                }
                assert!(kept == expected, "{picture:?} at {icon_px} px");
            }
        }
    }

    #[test]
    #[ignore = "writes the pictures to the file named in LUMACLIP_LIGHT_SHEET, to look at"]
    fn sheet() {
        let Some(file) = std::env::var_os("LUMACLIP_LIGHT_SHEET") else { return };
        let mut out = Vec::new();
        for light in [false, true] {
            for size in [16usize, 20, 24, 32] {
                for step in 0..=12u8 {
                    out.push((size, light, Picture::Ring { filled: step, disc: Disc::Lit }));
                }
                for picture in EVERY_PICTURE {
                    out.push((size, light, picture));
                }
            }
        }
        let mut raw = Vec::new();
        for (size, light, picture) in out {
            raw.extend((size as u32).to_le_bytes());
            raw.extend((light as u32).to_le_bytes());
            raw.extend(draw(picture, size, light));
        }
        std::fs::write(file, raw).unwrap();
    }
}
