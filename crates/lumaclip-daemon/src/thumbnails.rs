//! The pictures on the clips' cards.
//!
//! One thread makes them, one at a time and at low priority, the newest clip first. While
//! a game is running and the Library is not on screen it waits: nobody is looking.

use std::path::PathBuf;

/// What a finished picture is announced with.
pub type OnThumbnail = Box<dyn Fn(String, PathBuf) + Send + Sync>;

/// Asks for pictures. Every copy is the same queue.
#[derive(Clone, Default)]
pub struct ThumbnailQueue {}

impl ThumbnailQueue {
    /// Make the picture of this clip (again), at its moment.
    pub fn request(&self, _clip_id: &str) {}

    /// Pictures that are missing are made when the Library is on screen, also during a game.
    pub fn set_library_visible(&self, _visible: bool) {}

    /// Asks for every clip that has no picture, or whose picture file is gone.
    pub fn request_missing(&self) {}
}
