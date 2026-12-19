//! Colors and sizes shared across the UI: a dark, poster-first look built for a
//! TV across the room.

pub const BG: u32 = 0x111316;
/// The navigation rail, drawn over the backdrop.
pub const RAIL_BG: u32 = 0x0b0d0fe0;
pub const HEADER_BG: u32 = 0x1a1e23;
pub const CARD_BG: u32 = 0x22272d;
pub const INPUT_BG: u32 = 0x15191d;
pub const BORDER: u32 = 0x313840;
/// Translucent fill for chips and secondary buttons over artwork.
pub const CHIP_BG: u32 = 0xffffff24;
pub const CHIP_HOVER: u32 = 0xffffff3d;
pub const TEXT: u32 = 0xeef1f4;
pub const TEXT_DIM: u32 = 0xa7b0ba;
pub const ACCENT: u32 = 0x5ccfe6;
pub const ACCENT_HOVER: u32 = 0x86dcee;
/// Text on an ACCENT fill.
pub const ON_ACCENT: u32 = 0x00303a;
pub const DANGER: u32 = 0xe5646e;
/// The remote's highlight ring.
pub const FOCUS: u32 = 0xffffff;

pub const RAIL_W: f32 = 90.;
/// Poster (2:3) and landscape (16:9) card sizes, in logical pixels.
pub const POSTER_W: f32 = 180.;
pub const POSTER_H: f32 = 270.;
pub const WIDE_W: f32 = 300.;
pub const WIDE_H: f32 = 169.;
pub const GRID_GAP: f32 = 20.;
pub const PAGE_PAD: f32 = 32.;
