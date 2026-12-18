//! The pixels of one captured frame in main memory, as a screenshot gets them.

/// How the pixels of a [`RawFrame`] are stored. These are the three formats the capture
/// sources deliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawPixelFormat {
    /// 8 bits per channel, bytes in the order blue, green, red, alpha.
    Bgra8,
    /// One little-endian `u32` per pixel: red in bits 0-9, green in 10-19, blue in 20-29,
    /// alpha in 30-31.
    Rgb10A2,
    /// Four little-endian half floats per pixel: red, green, blue, alpha.
    RgbaF16,
}

impl RawPixelFormat {
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Bgra8 | Self::Rgb10A2 => 4,
            Self::RgbaF16 => 8,
        }
    }
}

/// The pixels of one frame: rows from top to bottom with no padding between them, so
/// `data.len() == width * height * format.bytes_per_pixel()`.
#[derive(Debug, Clone)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub format: RawPixelFormat,
    pub data: Vec<u8>,
}

impl RawFrame {
    /// Whether `data` has exactly the size the other fields describe.
    pub fn is_consistent(&self) -> bool {
        self.width > 0
            && self.height > 0
            && (self.width as usize)
                .checked_mul(self.height as usize)
                .and_then(|px| px.checked_mul(self.format.bytes_per_pixel()))
                == Some(self.data.len())
    }
}
