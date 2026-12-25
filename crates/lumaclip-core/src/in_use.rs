//! Clips that something is working with right now.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The clips that are open in the editor, being exported, shrunk, posted or copied. The
/// storage rule and the Recycle Bin leave them alone. Every copy is the same list.
#[derive(Debug, Clone, Default)]
pub struct ClipsInUse(Arc<Mutex<HashMap<String, usize>>>);

/// Keeps one clip on the list until it is dropped.
#[derive(Debug)]
pub struct ClipHold {
    list: ClipsInUse,
    id: String,
}

impl ClipsInUse {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn hold(&self, id: &str) -> ClipHold {
        *self.map().entry(id.to_string()).or_default() += 1;
        ClipHold {
            list: self.clone(),
            id: id.to_string(),
        }
    }

    pub fn contains(&self, id: &str) -> bool {
        self.map().contains_key(id)
    }
}

impl Drop for ClipHold {
    fn drop(&mut self) {
        let mut map = self.list.map();
        if let Some(n) = map.get_mut(&self.id) {
            *n -= 1;
            if *n == 0 {
                map.remove(&self.id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clip_is_in_use_until_the_last_one_lets_go() {
        let list = ClipsInUse::default();
        let editor = list.hold("a");
        let export = list.clone().hold("a");
        assert!(list.contains("a") && !list.contains("b"));
        drop(editor);
        assert!(list.contains("a"));
        drop(export);
        assert!(!list.contains("a"));
    }
}
